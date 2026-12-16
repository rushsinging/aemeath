use super::constants::MAX_RUNTIME_EVENTS_PER_FRAME;
use super::App;
use crate::tui::adapter::tui_runtime_event::TuiRuntimeEvent;
use crate::tui::app::event::UiEvent;
use crate::tui::effect::effect::Effect;
use crate::tui::effect::session::link_backend::LinkBackend;
use crate::tui::effect::session::processing;
use crate::tui::update::msg::TuiMsg;
use crossterm::event::{Event, EventStream};
use futures::StreamExt;
use ratatui::Terminal;
use std::io;
use std::time::Instant;

impl App {
    /// 打开 Provider Connect 向导：挂起主 TUI 终端（恢复 cooked 模式与主
    /// 屏幕）→ 全屏表单循环 → 恢复 TUI。保存成功后全局配置在下一轮对话
    /// 边界由 ConfigReader 指纹刷新生效（ConfigReloaded 事件）。
    pub(crate) async fn run_connect_wizard(
        &mut self,
        terminal: &mut Terminal<LinkBackend<io::Stdout>>,
    ) {
        let Some(forms) = self.connect_forms.clone() else {
            self.append_error_notice("Connect 向导未装配（forms 缺失）".to_string());
            return;
        };
        // 挂起主 TUI：恢复终端到普通模式，交由表单循环接管。
        let suspend_result = (|| -> io::Result<()> {
            crossterm::terminal::disable_raw_mode()?;
            terminal.backend_mut().reset_link();
            crossterm::execute!(
                terminal.backend_mut().writer_mut(),
                crossterm::event::DisableMouseCapture,
                crossterm::event::DisableBracketedPaste,
                crossterm::terminal::LeaveAlternateScreen,
            )?;
            terminal.show_cursor()?;
            Ok(())
        })();
        if let Err(error) = suspend_result {
            self.append_error_notice(format!("挂起终端失败：{error}"));
            return;
        }
        let wizard_result = crate::subcommand::connect_command::run_connect_command_with_origin(
            forms,
            sdk::ConfigFormOrigin::ExplicitCommand,
        )
        .await;
        // 恢复主 TUI。
        let resume_result = (|| -> io::Result<()> {
            crossterm::terminal::enable_raw_mode()?;
            crossterm::execute!(
                terminal.backend_mut().writer_mut(),
                crossterm::terminal::EnterAlternateScreen,
                crossterm::event::EnableBracketedPaste,
                crossterm::event::EnableMouseCapture,
            )?;
            terminal.clear()?;
            Ok(())
        })();
        if let Err(error) = resume_result {
            self.append_error_notice(format!("恢复终端失败：{error}"));
        }
        match wizard_result {
            Ok(sdk::ConfigFormTerminal::Completed { .. }) => {
                self.append_system_notice(
                    "Provider 配置已保存；下一次发送消息时自动生效。".to_string(),
                );
            }
            Ok(sdk::ConfigFormTerminal::Cancelled) => {}
            Err(error) => {
                self.append_error_notice(format!("Connect 向导失败：{error}"));
            }
        }
    }
}

use tokio::sync::mpsc;

fn collect_runtime_batch(
    first: TuiRuntimeEvent,
    runtime_rx: &mut mpsc::Receiver<TuiRuntimeEvent>,
) -> Vec<TuiRuntimeEvent> {
    let mut events = Vec::with_capacity(MAX_RUNTIME_EVENTS_PER_FRAME);
    let first_ends_batch = matches!(first, TuiRuntimeEvent::SessionReset);
    events.push(first);
    if first_ends_batch {
        return events;
    }
    while events.len() < MAX_RUNTIME_EVENTS_PER_FRAME {
        match runtime_rx.try_recv() {
            Ok(event) => {
                let ends_batch = matches!(event, TuiRuntimeEvent::SessionReset);
                events.push(event);
                if ends_batch {
                    break;
                }
            }
            Err(mpsc::error::TryRecvError::Empty | mpsc::error::TryRecvError::Disconnected) => {
                break;
            }
        }
    }
    events
}

pub(crate) fn tui_msg_name(msg: &TuiMsg) -> &'static str {
    match msg {
        TuiMsg::Key(_) => "Key",
        TuiMsg::Mouse(_) => "Mouse",
        TuiMsg::Paste(_) => "Paste",
        TuiMsg::Resize { .. } => "Resize",
        TuiMsg::SpinnerTick => "SpinnerTick",
        TuiMsg::MermaidFinished(_) => "MermaidFinished",
        TuiMsg::Ui(_) => "Ui",
        TuiMsg::RuntimeBatch(_) => "RuntimeBatch",
    }
}

impl App {
    /// #390 A1：建立常驻 chat() 处理回路（启动一次 + `/clear` 后自愈重建）。
    ///
    /// 经 `build_spawn_context` 建一条新的 input_events 通道（sender 存入
    /// `chat.input_event_tx`，port 随 `ChatRequest.ingress` 传给 runtime），
    /// 以当前历史 `messages` 调一次 `chat()` 并 spawn 长生命周期流消费任务。
    /// 已存在通道（`input_event_tx` 为 Some）时为 no-op，调用安全幂等。
    fn ensure_persistent_processing(&mut self, runtime_tx: &mpsc::Sender<TuiRuntimeEvent>) {
        if self.chat.input_event_tx.is_some() {
            return;
        }
        let spawn_refs = processing::SpawnContextRefs {
            agent_client: self.agent_client.clone(),
        };
        match self.build_spawn_context(runtime_tx, &spawn_refs) {
            Some(spawn_ctx) => {
                let handle = processing::spawn_processing(spawn_ctx);
                self.chat.set_processing_handle(handle);
            }
            None => self.append_error_notice("SDK agent client is unavailable"),
        }
    }

    pub(crate) async fn run_loop(
        &mut self,
        terminal: &mut Terminal<LinkBackend<io::Stdout>>,
    ) -> io::Result<()> {
        let (ui_tx, mut ui_rx) = mpsc::channel::<UiEvent>(256);
        let (runtime_tx, mut runtime_rx) = mpsc::channel::<TuiRuntimeEvent>(256);
        self.chat.stop_processing();

        // 启动时后台检查版本更新（非阻塞，失败静默降级）。
        self.spawn_update_check(ui_tx.clone());

        let mut event_stream = EventStream::new();
        let mut diagram_worker = tokio::task::JoinSet::new();
        let mut spinner_ticker = tokio::time::interval(std::time::Duration::from_millis(90));
        spinner_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // 独立 resize 轮询（500ms）：覆盖 Ghostty cmux / tmux 不发 SIGWINCH 的场景。
        // SpinnerTick 保持纯动画职责，不承担 resize 检测。
        let mut resize_ticker = tokio::time::interval(std::time::Duration::from_millis(500));
        resize_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_loop_iteration = Instant::now();

        // #636 D1: SIGTERM/SIGHUP graceful shutdown —— 收到信号后走正常 cleanup 路径，
        // 触发 runtime loop 退出 + auto-save，避免进程被 kill 时 session 丢失。
        let mut sig_term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let mut sig_hup =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

        // 工作区在 App 构造时已就绪。此时才有 UI 通道可以接收异步分支信息。
        let workspace = &self.model.workspace_provider;
        if let Some(root) = workspace.workspace_root() {
            self.execute_effect(
                Effect::ResolveWorkspaceMetadata {
                    root: root.to_owned(),
                    revision: workspace.revision(),
                },
                &ui_tx,
            )
            .await;
        }
        // 首帧渲染先建立 layout 尺寸，再按真实宽度刷新启动横幅 document。
        self.draw(terminal)?;
        if let Some(effect) = self.refresh_output_document_from_model() {
            self.execute_effect(effect, &ui_tx).await;
        }

        // #390 A1：常驻 chat() 模型——启动时调一次 chat()，常驻 loop 顶部 idle-wait
        // 直到首条 UserMessage 经 input_events 通道到达；此后每次提交（首条 / 插话）
        // 都复用此通道，不再 per-submit spawn。messages 为当前历史（新会话为空，
        // resume 为已加载历史）。
        self.ensure_persistent_processing(&runtime_tx);

        // #740：回路建立后异步预热 /model 与 /resume 的数据源（事件流请求，
        // 不阻塞启动；回填经 ModelList/SessionList 事件写入 SessionState 缓存）。
        if self.chat.input_event_tx.is_some() {
            for event in cache_warmup_events() {
                self.chat.push_input_event(event);
            }
        }

        loop {
            let loop_now = Instant::now();
            let loop_gap_ms = loop_now.duration_since(last_loop_iteration).as_millis();
            last_loop_iteration = loop_now;
            crate::tui::log_trace!(
                "tui.loop.frame_begin gap_ms={} dirty_output={} dirty_status={} dirty_input={} dirty_dialog={} run_activity_active={} spinner_frame={} output_lines={}",
                loop_gap_ms,
                self.view_state.dirty.output,
                self.view_state.dirty.status,
                self.view_state.dirty.input,
                self.view_state.dirty.dialog,
                self.view_state.run_activity.is_active(),
                self.view_state.animation.spinner_frame,
                self.output_area.document().total_lines()
            );

            let frame_effects = self.prepare_frame();
            // 启动向导（aemeath connect）：首轮直接打开 Connect 向导。
            if self.startup_connect {
                self.startup_connect = false;
                self.run_connect_wizard(terminal).await;
            }
            self.draw(terminal)?;
            for effect in frame_effects {
                // 向导独占终端（挂起主 TUI → 全屏表单 → 恢复），
                // 必须在有 terminal 借用的本层处理，不能进 async executor。
                if let Effect::OpenConnectWizard = effect {
                    self.run_connect_wizard(terminal).await;
                    continue;
                }
                self.execute_effect(effect, &ui_tx).await;
            }

            let spawn_refs = processing::SpawnContextRefs {
                agent_client: self.agent_client.clone(),
            };

            // 布局只占用一个 blocking worker，绘制和按键处理均不等待图表。
            if diagram_worker.is_empty() {
                if let Some(job) = self.output_document_renderer.next_mermaid_job() {
                    diagram_worker.spawn_blocking(move || job.render());
                }
            }

            terminal.backend_mut().start_file_checks();
            // --- TEA event collection: produce a TuiMsg ---
            let msg: Option<TuiMsg> = tokio::select! {
                biased;
                _ = terminal.backend_mut().receive_file_checks() => {
                    // 原生地址仅影响下一帧的终端元数据，无需改写会话或重建 Markdown。
                    continue;
                }
                Some(result) = diagram_worker.join_next(), if !diagram_worker.is_empty() => {
                    Some(TuiMsg::MermaidFinished(result.unwrap_or(Err(
                        crate::tui::render::output::mermaid::MermaidFailure::Unavailable,
                    ))))
                }
                ev = runtime_rx.recv() => {
                    ev.map(|first| TuiMsg::RuntimeBatch(collect_runtime_batch(first, &mut runtime_rx)))
                }
                ev = ui_rx.recv() => { ev.map(TuiMsg::Ui) }
                _ = async { match &mut sig_term { Some(s) => s.recv().await, None => std::future::pending().await } } => {
                    log::info!(target: crate::LOG_TARGET, "received SIGTERM, initiating graceful shutdown");
                    self.layout.should_exit = true;
                    Some(TuiMsg::SpinnerTick) // 唤醒主 loop 让它检查 should_exit
                }
                _ = async { match &mut sig_hup { Some(s) => s.recv().await, None => std::future::pending().await } } => {
                    log::info!(target: crate::LOG_TARGET, "received SIGHUP, initiating graceful shutdown");
                    self.layout.should_exit = true;
                    Some(TuiMsg::SpinnerTick)
                }
                ev = event_stream.next() => {
                    match ev {
                        Some(Ok(event)) => match event {
                            Event::Paste(text) => Some(TuiMsg::Paste(text)),
                            Event::Mouse(mouse) => Some(TuiMsg::Mouse(mouse)),
                            Event::Key(key) => Some(TuiMsg::Key(key)),
                            Event::Resize(width, height) => Some(TuiMsg::Resize { width, height }),
                            _ => None,
                        },
                        _ => None,
                    }
                }
                _ = spinner_ticker.tick() => { Some(TuiMsg::SpinnerTick) }
                _ = resize_ticker.tick() => {
                    // 检测终端实际尺寸是否变化（覆盖 Ghostty cmux / tmux 不发 SIGWINCH 的场景）
                    if let Ok((w, h)) = crossterm::terminal::size() {
                        let current = crate::tui::app::state::TerminalSize { width: w, height: h };
                        if self.layout.last_terminal_size != Some(current) {
                            Some(TuiMsg::Resize { width: w, height: h })
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
            };

            let Some(msg) = msg else {
                crate::tui::log_trace!("tui.loop.event msg=None");
                self.input.just_pasted = false;
                continue;
            };

            crate::tui::log_trace!(
                "tui.loop.event msg={} run_activity_active={} spinner_frame={}",
                tui_msg_name(&msg),
                self.view_state.run_activity.is_active(),
                self.view_state.animation.spinner_frame
            );
            // --- TEA update: state transition ---
            let update_start = Instant::now();
            let result = self.drive_frame(msg, &ui_tx, &spawn_refs);
            crate::tui::log_trace!(
                "tui.loop.update_complete elapsed_ms={} effects={} has_spawn_effect={} dirty_output={} dirty_status={} dirty_input={} dirty_dialog={} run_activity_active={} spinner_frame={}",
                update_start.elapsed().as_millis(),
                result.effects.len(),
                result.spawn_effect.is_some(),
                self.view_state.dirty.output,
                self.view_state.dirty.status,
                self.view_state.dirty.input,
                self.view_state.dirty.dialog,
                self.view_state.run_activity.is_active(),
                self.view_state.animation.spinner_frame
            );

            if let Some(spawn_effect) = result.spawn_effect {
                self.execute_spawn_effect(spawn_effect);
            }

            // --- TEA effect execution: handle side effects inline via AgentClient ---
            for effect in result.effects {
                if let Effect::OpenConnectWizard = effect {
                    self.run_connect_wizard(terminal).await;
                    continue;
                }
                self.execute_effect(effect, &ui_tx).await;
            }
            self.input.just_pasted = false;
            if self.layout.should_exit {
                break;
            }

            // 防御性重建：常驻 loop 异常退出（panic / receiver dropped）时 input_event_tx
            // 变 None，此处检测并重建，使后续提交仍可经事件通道驱动。正常 /clear 不再
            // drop tx（#391 S2 已统一为 runtime gate 清 messages，loop 存活）。
            if !self.layout.should_exit && self.chat.input_event_tx.is_none() {
                self.ensure_persistent_processing(&runtime_tx);
            }
        }

        // #390 A1 常驻 loop 退出收尾（覆盖所有退出路径：/exit、/quit、Ctrl+C 强退等）：
        // drop input_event_tx → 常驻 loop recv_next 收到 None（shutdown）→ loop 干净退出 →
        // spawn task 执行 auto-save。不再立即 abort——给 loop 时间退出 + save。
        // clear_input_event_buffer 幂等，重复调用安全。
        self.chat.clear_input_event_buffer();

        Ok(())
    }
}

/// #740：常驻 chat 回路建立后的缓存预热事件——立即请求模型列表，回填
/// /model 对话框数据源。session 列表不再预热：列表查询会触发磁盘扫描，
/// 且其结果只服务 /resume 补全（用户显式打开时按需拉取即可）。
pub(crate) fn cache_warmup_events() -> Vec<sdk::ChatInputEvent> {
    vec![sdk::ChatInputEvent::ListModels]
}

#[cfg(test)]
#[path = "run_loop_tests.rs"]
mod tests;
