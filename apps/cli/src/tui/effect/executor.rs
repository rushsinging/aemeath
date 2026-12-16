use crate::tui::app::event::UiEvent;
use crate::tui::app::App;
use crate::tui::effect::constants::OPEN_COMMAND_TIMEOUT;
use crate::tui::effect::effect::{Effect, SpawnAgentChatEffect};
use crate::tui::effect::open_target::{
    interpret_open_output, resolve_open_target, OpenTargetError,
};
use crate::tui::effect::session::processing;
use crate::tui::model::conversation::intent::*;
use crate::tui::model::conversation::interaction::{
    InteractionCommandFailure, UiInteractionCancelReason, UiInteractionReply,
    UiInteractionRequestId,
};
use crate::tui::model::conversation::workspace::WorktreeKind;
use crate::tui::model::runtime::status_notice::StatusNotice;
use crate::tui::update::intent::AgentIntent;
use std::io;
use tokio::sync::mpsc;

fn interaction_reply_summary(reply: &UiInteractionReply) -> String {
    match reply {
        UiInteractionReply::UserAnswers(answers) => {
            let answer_lengths: Vec<usize> = answers
                .iter()
                .map(|answer| answer.chars().count())
                .collect();
            format!(
                "user_answers count={} lengths={answer_lengths:?}",
                answers.len()
            )
        }
    }
}

fn interaction_reply_to_sdk(reply: UiInteractionReply) -> sdk::InteractionReply {
    match reply {
        UiInteractionReply::UserAnswers(answers) => {
            sdk::InteractionReply::UserQuestions(answers.into_iter().map(sdk::UserAnswer).collect())
        }
    }
}

fn interaction_failure_from_sdk(
    outcome: sdk::InteractionCommandOutcome,
) -> InteractionCommandFailure {
    match outcome {
        sdk::InteractionCommandOutcome::InvalidReply(error) => {
            InteractionCommandFailure::InvalidReply(format!("{error:?}"))
        }
        sdk::InteractionCommandOutcome::NotFound => InteractionCommandFailure::NotFound,
        sdk::InteractionCommandOutcome::AlreadyCompleted => {
            InteractionCommandFailure::AlreadyCompleted
        }
        sdk::InteractionCommandOutcome::RunCancelling => InteractionCommandFailure::RunCancelling,
        sdk::InteractionCommandOutcome::Accepted => {
            unreachable!("accepted outcome is handled first")
        }
    }
}

fn git_output(root: &str, args: &[&str]) -> Option<composition::GitCommandOutcome> {
    match composition::run_git_command(std::path::Path::new(root), args) {
        Ok(outcome) if outcome.is_success() => Some(outcome),
        Ok(_) => None,
        Err(error) => {
            // TUI 展示数据不进 LLM：cwd 缺失时以归因日志供诊断，行为保持静默回退。
            match error {
                composition::GitOperationError::CwdGone(attribution) => {
                    log::warn!(target: crate::LOG_TARGET, "{attribution}");
                }
                spawn_error => {
                    log::warn!(
                        target: crate::LOG_TARGET,
                        "git metadata probe failed: root={root} error={spawn_error:?}"
                    );
                }
            }
            None
        }
    }
}

fn resolve_workspace_metadata(root: &str) -> (Option<String>, WorktreeKind) {
    let branch = git_output(root, &["branch", "--show-current"])
        .and_then(|outcome| String::from_utf8(outcome.stdout_bytes().to_vec()).ok())
        .map(|branch| branch.trim().to_string())
        .filter(|branch| !branch.is_empty());

    let kind = git_output(root, &["rev-parse", "--git-dir", "--git-common-dir"])
        .and_then(|outcome| String::from_utf8(outcome.stdout_bytes().to_vec()).ok())
        .map(|stdout| {
            let mut lines = stdout.lines().map(str::trim);
            match (lines.next(), lines.next()) {
                (Some(git_dir), Some(common_dir)) if git_dir != common_dir => {
                    WorktreeKind::LinkedWorktree
                }
                (Some(_), Some(_)) => WorktreeKind::MainCheckout,
                _ => WorktreeKind::Unknown,
            }
        })
        .unwrap_or(WorktreeKind::Unknown);

    (branch, kind)
}

impl App {
    pub(crate) fn execute_spawn_effect(&mut self, effect: SpawnAgentChatEffect) {
        if let Some(spawn_ctx) = effect.context {
            let handle = processing::spawn_processing(spawn_ctx);
            self.chat.set_processing_handle(handle);
        }
    }

    pub(crate) async fn execute_effect(&mut self, effect: Effect, ui_tx: &mpsc::Sender<UiEvent>) {
        match effect {
            Effect::RequestRender => {}
            // 独占终端的向导由 run_loop 层处理；executor 永不应收到本变体。
            Effect::OpenConnectWizard => {
                crate::tui::log_warn!(
                    "OpenConnectWizard 应由 run_loop 层处理，被误投递到 executor"
                );
            }
            Effect::QuitApplication => {
                // #390 A1 常驻 loop shutdown：drop input_event_tx → loop 干净退出 →
                // spawn task 执行 auto-save。退出路径在 session_lifecycle.rs 中 await 完成。
                self.chat.clear_input_event_buffer();
                self.layout.request_exit();
            }
            Effect::SendChatInputEvent { event } => self.send_chat_input_event(event),
            Effect::LoadDisplayHistoryWindow { request } => {
                self.load_display_history_window_effect(request, ui_tx)
            }
            Effect::LoadSubRunHistory { request } => {
                self.load_sub_run_history_effect(request, ui_tx).await
            }
            Effect::CancelCurrentRun => self.cancel_current_run_effect(),
            Effect::ReplyInteraction { request_id, reply } => {
                self.execute_interaction_reply(request_id, reply)
            }
            Effect::CancelInteraction { request_id, reason } => {
                self.execute_interaction_cancel(request_id, reason)
            }
            Effect::ResolveWorkspaceMetadata { root, revision } => {
                self.resolve_workspace_metadata_effect(root, revision, ui_tx)
            }
            Effect::RunHook { message, name } => self.run_hook_effect(message, name),
            Effect::ReadClipboardImage => self.read_clipboard_image_effect(ui_tx),
            Effect::ProcessImageFile {
                path,
                fallback_text,
            } => self.process_image_file_effect(path, fallback_text, ui_tx),
            Effect::QueryReflectionHistory { limit } => self.query_reflection_history_effect(limit),
            Effect::CopyToClipboard { text } => self.copy_to_clipboard_effect(&text),
            Effect::RunSelfUpdate => self.run_self_update_effect(ui_tx).await,
            Effect::ResetRuntimeState => self.reset_runtime_state(),
            Effect::OpenUrl { url } => self.open_url_effect(&url).await,
            Effect::SendTerminalNotification { title, body } => {
                self.send_terminal_notification_effect(&title, &body)
            }
        }
    }

    /// 写 OSC 777 通知到终端 stdout；失败仅记日志，NEVER 影响回合收口。
    fn send_terminal_notification_effect(&self, title: &str, body: &str) {
        let mut stdout = io::stdout();
        if let Err(error) = crate::tui::effect::terminal_notification::write_terminal_notification(
            &mut stdout,
            title,
            body,
        ) {
            crate::tui::log_warn!("terminal notification write failed: {error}");
        }
    }

    fn resolve_workspace_metadata_effect(
        &self,
        root: String,
        revision: u64,
        ui_tx: &mpsc::Sender<UiEvent>,
    ) {
        let ui_tx = ui_tx.clone();
        crate::tui::effect::spawn_guard::spawn_guarded("workspace_metadata", async move {
            let query_root = root.clone();
            let metadata =
                tokio::task::spawn_blocking(move || resolve_workspace_metadata(&query_root))
                    .await
                    .unwrap_or((None, WorktreeKind::Unknown));
            let _ = ui_tx
                .send(UiEvent::WorkspaceMetadataResolved(
                    crate::tui::app::event::WorkspaceMetadataResolved {
                        root,
                        revision,
                        branch: metadata.0,
                        kind: metadata.1,
                    },
                ))
                .await;
        });
    }

    fn execute_interaction_reply(
        &mut self,
        request_id: UiInteractionRequestId,
        reply: UiInteractionReply,
    ) {
        let sdk_request_id = match sdk::InteractionRequestId::parse(request_id.as_str()) {
            Ok(value) => value,
            Err(_) => {
                self.apply_interaction_failure(
                    request_id,
                    InteractionCommandFailure::InvalidRequestId("交互请求标识无效".to_string()),
                );
                return;
            }
        };
        let reply_summary = interaction_reply_summary(&reply);
        crate::tui::log_debug!(
            "reply_interaction effect dispatching: request_id={} reply={reply_summary}",
            request_id.as_str()
        );
        let outcome = match self.agent_client.as_ref() {
            Some(client) => {
                client.reply_interaction(&sdk_request_id, interaction_reply_to_sdk(reply))
            }
            None => {
                self.apply_interaction_failure(
                    request_id,
                    InteractionCommandFailure::CommandClientUnavailable,
                );
                return;
            }
        };
        crate::tui::log_debug!(
            "reply_interaction effect completed: request_id={} outcome={outcome:?}",
            request_id.as_str()
        );
        self.apply_interaction_outcome(request_id, outcome, false);
    }

    fn execute_interaction_cancel(
        &mut self,
        request_id: UiInteractionRequestId,
        reason: UiInteractionCancelReason,
    ) {
        let sdk_request_id = match sdk::InteractionRequestId::parse(request_id.as_str()) {
            Ok(value) => value,
            Err(_) => {
                self.apply_interaction_failure(
                    request_id,
                    InteractionCommandFailure::InvalidRequestId("交互请求标识无效".to_string()),
                );
                return;
            }
        };
        let outcome = match self.agent_client.as_ref() {
            Some(client) => client.cancel_interaction(
                &sdk_request_id,
                match reason {
                    UiInteractionCancelReason::UserCancelled => {
                        sdk::InteractionCancelReason::UserCancelled
                    }
                },
            ),
            None => {
                self.apply_interaction_failure(
                    request_id,
                    InteractionCommandFailure::CommandClientUnavailable,
                );
                return;
            }
        };
        self.apply_interaction_outcome(request_id, outcome, true);
    }

    fn apply_interaction_failure(
        &mut self,
        request_id: UiInteractionRequestId,
        failure: InteractionCommandFailure,
    ) {
        self.apply_agent_intent(AgentIntent::Conversation(
            ConversationIntent::InteractionReplyRejected(InteractionReplyRejected {
                request_id,
                failure,
            }),
        ));
    }

    fn apply_interaction_outcome(
        &mut self,
        request_id: UiInteractionRequestId,
        outcome: sdk::InteractionCommandOutcome,
        is_cancel: bool,
    ) {
        let intent = match outcome {
            sdk::InteractionCommandOutcome::Accepted if is_cancel => {
                ConversationIntent::InteractionCancelAccepted(InteractionCancelAccepted {
                    request_id,
                })
            }
            sdk::InteractionCommandOutcome::Accepted => {
                ConversationIntent::InteractionReplyAccepted(InteractionReplyAccepted {
                    request_id,
                })
            }
            outcome if is_cancel => {
                ConversationIntent::InteractionCancelRejected(InteractionCancelRejected {
                    request_id,
                    failure: interaction_failure_from_sdk(outcome),
                })
            }
            outcome => ConversationIntent::InteractionReplyRejected(InteractionReplyRejected {
                request_id,
                failure: interaction_failure_from_sdk(outcome),
            }),
        };
        self.apply_agent_intent(AgentIntent::Conversation(intent));
    }

    /// 无 identity 的当前 Run 取消（`Effect::CancelCurrentRun`）：Manual Reflection
    /// Run 不产生 RunStep、Main Run 存在 step 间隙，这两条路径没有可寻址 step，
    /// 由 Runtime 控制面裁决当前活跃 Main Run；TUI 只映射 outcome，不推断状态机。
    pub(crate) fn cancel_current_run_effect(&mut self) {
        let deadline = sdk::ControlDeadline::from_unix_millis(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_millis() as u64 + 10_000)
                .unwrap_or(0),
        );
        let outcome = self
            .agent_client
            .as_ref()
            .map(|client| client.cancel_current_run(deadline))
            .unwrap_or(sdk::CancelCurrentRunOutcome::NoActiveRun);
        match outcome {
            sdk::CancelCurrentRunOutcome::Accepted
            | sdk::CancelCurrentRunOutcome::AlreadyCancelling => {
                self.chat.start_cancelling();
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::SetStatusNotice(SetStatusNotice(StatusNotice::warning(
                        "Cancelling current response…",
                    ))),
                ));
            }
            sdk::CancelCurrentRunOutcome::RunTerminating => {
                self.chat.start_cancelling();
                self.set_transient_notice(StatusNotice::warning("Current run is terminating"));
            }
            // NoActiveStep：Runtime 裁决当前无可取消的执行体（防御分支，SDK 的
            // cancel_current_run 无 step 时已自行回落 root cancel，正常不可达）。
            sdk::CancelCurrentRunOutcome::NoActiveRun
            | sdk::CancelCurrentRunOutcome::NoActiveStep => {
                self.set_transient_notice(StatusNotice::warning("No active response to cancel"));
            }
            sdk::CancelCurrentRunOutcome::RunTerminal => {
                self.set_transient_notice(StatusNotice::warning("Current run already finished"));
            }
        }
    }

    async fn load_sub_run_history_effect(
        &self,
        request: std::sync::Arc<str>,
        ui_tx: &mpsc::Sender<UiEvent>,
    ) {
        let Some(client) = self.agent_client.clone() else {
            let _ = ui_tx
                .send(UiEvent::SubRunHistoryLoadFailed {
                    request,
                    message: "agent client 不可用".to_string(),
                })
                .await;
            return;
        };
        let ui_tx = ui_tx.clone();
        crate::tui::effect::spawn_guard::spawn_guarded("sub_run_history", async move {
            let event = match client.load_subrun_history(&request).await {
                Ok(history) => UiEvent::SubRunHistoryLoaded { request, history },
                Err(error) => UiEvent::SubRunHistoryLoadFailed {
                    request,
                    message: error.to_string(),
                },
            };
            let _ = ui_tx.send(event).await;
        });
    }

    fn load_display_history_window_effect(
        &self,
        request: sdk::DisplayHistoryWindowRequest,
        ui_tx: &mpsc::Sender<UiEvent>,
    ) {
        let Some(display_history_query) = self.display_history_query.clone() else {
            let ui_tx = ui_tx.clone();
            crate::tui::effect::spawn_guard::spawn_guarded(
                "display_history_unavailable",
                async move {
                    let _ = ui_tx
                        .send(UiEvent::DisplayHistoryWindowLoadFailed {
                            request,
                            message: "展示历史查询端口不可用".to_string(),
                        })
                        .await;
                },
            );
            return;
        };
        let ui_tx = ui_tx.clone();
        crate::tui::effect::spawn_guard::spawn_guarded("display_history_window", async move {
            match display_history_query
                .load_display_history_window(request.clone())
                .await
            {
                Ok(window) => {
                    let _ = ui_tx
                        .send(UiEvent::DisplayHistoryWindowLoaded { window })
                        .await;
                }
                Err(error) => {
                    let _ = ui_tx
                        .send(UiEvent::DisplayHistoryWindowLoadFailed {
                            request,
                            message: error.to_string(),
                        })
                        .await;
                }
            }
        });
    }

    pub(crate) fn send_chat_input_event(&mut self, event: sdk::ChatInputEvent) {
        if self.chat.input_event_tx.is_none() {
            crate::tui::log_debug!(
                "send_chat_input_event DROPPED tx=None event={:?}",
                std::mem::discriminant(&event)
            );
            self.append_error_notice("当前 Chat 输入通道不可用，已保留在队列中等待兜底 drain");
            return;
        }
        crate::tui::log_debug!(
            "send_chat_input_event sending event={:?}",
            std::mem::discriminant(&event)
        );
        if let sdk::ChatInputEvent::ResumeSession { id } = &event {
            if let Some(locks) = &mut self.session_locks {
                if let Err(message) = locks.prepare(id) {
                    self.append_error_notice(&message);
                    return;
                }
            }
            // 发送切换时立即使旧请求失效，避免在恢复回执到达前打开旧子档。
            self.model.display_history.cancel_drilldown();
            // 接收端可能在检查通道后退出。未发出的请求不会收到运行时回执。
            let target = id.clone();
            if self.chat.push_input_event(event) == 0 {
                if let Some(locks) = &mut self.session_locks {
                    locks.finish(&target, false);
                }
                self.append_error_notice("会话切换请求未发送，已保留当前会话，请稍后重试");
            }
            return;
        }
        self.chat.push_input_event(event);
    }

    fn run_hook_effect(&mut self, message: String, name: String) {
        // #567：notify_hook 删除——hook 是 runtime 内部行为，TUI 不参与。
        // hook 触发由 runtime 在消息变更时自行执行。
        let _ = (message, name);
    }

    fn read_clipboard_image_effect(&mut self, ui_tx: &mpsc::Sender<UiEvent>) {
        // #567 S10：read_clipboard_image 迁移到 TUI 本地
        let tx = ui_tx.clone();
        crate::tui::effect::spawn_guard::spawn_guarded("clipboard_image", async move {
            match crate::tui::render::input::clipboard::read_image().await {
                Ok(img) => {
                    use base64::Engine;
                    let view = sdk::ClipboardImageView {
                        base64: base64::engine::general_purpose::STANDARD.encode(&img.data),
                        media_type: img.media_type,
                        final_size: img.data.len(),
                        display_path: None,
                        width: None,
                        height: None,
                    };
                    let _ = tx.send(UiEvent::ClipboardImage(view)).await;
                }
                Err(e) => crate::tui::log_warn!("clipboard read failed: {e}"),
            }
        });
    }

    fn process_image_file_effect(
        &mut self,
        path: String,
        fallback_text: String,
        ui_tx: &mpsc::Sender<UiEvent>,
    ) {
        let tx = ui_tx.clone();
        crate::tui::effect::spawn_guard::spawn_guarded("image_file", async move {
            if !std::path::Path::new(&path).is_file() {
                // 终端粘贴的转义路径、已被清理的临时文件：回填原始文本，不丢用户输入。
                let _ = tx
                    .send(UiEvent::PasteFallbackToText {
                        text: fallback_text,
                    })
                    .await;
                return;
            }
            match crate::tui::render::input::clipboard::process_image_file(&path) {
                Ok(img) => {
                    use base64::Engine;
                    let view = sdk::ClipboardImageView {
                        base64: base64::engine::general_purpose::STANDARD.encode(&img.data),
                        media_type: img.media_type,
                        final_size: img.data.len(),
                        display_path: Some(path),
                        width: None,
                        height: None,
                    };
                    let _ = tx.send(UiEvent::ClipboardImage(view)).await;
                }
                Err(error) => {
                    let _ = tx
                        .send(UiEvent::Error(format!("图片加载失败：{error}")))
                        .await;
                }
            }
        });
    }

    /// 将文本复制到剪贴板（系统剪贴板不可用时降级终端 OSC 52），并据结果在 status bar 给出临时反馈。
    ///
    /// 成功一律提示「已复制选中内容」，仅失败时透出原因；降级到 OSC 52 只写日志诊断，
    /// **NEVER** 占用用户可见文案（终端是否支持 OSC 52 无法探测）。
    fn copy_to_clipboard_effect(&mut self, text: &str) {
        match crate::tui::render::input::clipboard::copy_text(text) {
            Ok(outcome) => {
                if matches!(
                    outcome,
                    crate::tui::render::input::clipboard::CopyOutcome::TerminalOsc52
                ) {
                    crate::tui::log_debug!("系统剪贴板不可用，已降级为终端 OSC 52 复制");
                }
                self.set_transient_notice(StatusNotice::success("已复制选中内容"));
            }
            Err(err) => {
                crate::tui::log_warn!("复制选中内容失败: {err}");
                self.set_transient_notice(StatusNotice::warning(err));
            }
        }
    }

    fn query_reflection_history_effect(&mut self, limit: usize) {
        self.chat
            .push_input_event(sdk::ChatInputEvent::QueryReflectionHistory { limit });
    }

    /// 本地二进制被替换时在状态栏标记 `restart to update`（内部节流，失败静默）。
    ///
    /// 只置状态、不向会话流追加提示；状态保持到进程退出（重启即消失）。
    pub(crate) fn poll_local_bin_update(&mut self) {
        if self.local_bin_restart_required {
            return;
        }
        if self
            .local_bin_watch
            .poll(std::time::Instant::now())
            .is_none()
        {
            return;
        }
        self.local_bin_restart_required = true;
        self.view_state.dirty.mark_status();
    }

    /// 启动时后台检查版本更新（非阻塞）。
    /// 使用 `force_check` 忽略缓存，确保每次启动都查最新状态。
    /// 失败时静默降级——版本检查不应影响正常使用。
    pub(crate) fn spawn_update_check(&self, ui_tx: mpsc::Sender<UiEvent>) {
        let service = composition::update::wire_update(self.user_agent.clone());
        crate::tui::effect::spawn_guard::spawn_guarded("update_check", async move {
            match service.force_check().await {
                Ok(check) if check.is_update_available => {
                    let _ = ui_tx
                        .send(UiEvent::UpdateAvailable {
                            current: check.current_version,
                            latest: check.latest_version,
                            release_url: check.release_url,
                        })
                        .await;
                }
                Ok(_) => {} // 已是最新，不提示
                Err(e) => {
                    crate::tui::log_warn!("版本检查失败（已忽略）: {e}");
                }
            }
        });
    }

    /// `/update` 命令触发的自动更新执行器。
    /// 在后台执行 perform_update，结果通过 UiEvent 回灌。
    async fn run_self_update_effect(&mut self, ui_tx: &mpsc::Sender<UiEvent>) {
        self.append_system_notice("[checking for updates...]".to_string());
        let service = composition::update::wire_update(self.user_agent.clone());
        let ui_tx = ui_tx.clone();
        crate::tui::effect::spawn_guard::spawn_guarded("self_update", async move {
            match service.perform_update().await {
                Ok(sdk::UpdateResult::Updated {
                    from,
                    to,
                    installed_path,
                }) => {
                    let _ = ui_tx
                        .send(UiEvent::SystemMessage(format!(
                            "✓ Updated aemeath {from} → {to}\nInstalled to: {installed_path}\nPlease restart aemeath to use the new version."
                        )))
                        .await;
                }
                Ok(sdk::UpdateResult::UpToDate { version }) => {
                    let _ = ui_tx
                        .send(UiEvent::SystemMessage(format!(
                            "Already up to date ({version})."
                        )))
                        .await;
                }
                Ok(sdk::UpdateResult::CheckOnly(_)) => {}
                Err(e) => {
                    let _ = ui_tx
                        .send(UiEvent::SystemMessage(format!("Update failed: {e}")))
                        .await;
                }
            }
        });
    }

    /// 用系统默认程序打开 URL 或本地文件路径（Cmd+Click markdown link / 行内代码路径）。
    ///
    /// 两个不变量（#2196）：
    /// 1. 本地路径必须先通过存在性校验，找不到就明确报「文件不存在」，**不得**先回「已打开」；
    /// 2. 系统打开器的退出码要参与判定——`open`/`xdg-open` 对不存在目标只写 stderr 并返回非 0，
    ///    spawn 成功不等于打开成功。
    async fn open_url_effect(&mut self, url: &str) {
        let process_cwd = std::env::current_dir().ok();
        let target = {
            let provider = &self.model.workspace_provider;
            resolve_open_target(
                url,
                provider.workspace_root(),
                provider.path_base(),
                provider.cwd(),
                process_cwd.as_deref(),
            )
        };

        let target = match target {
            Ok(target) => target,
            Err(OpenTargetError::Unrecognized(raw)) => {
                self.set_transient_notice(StatusNotice::warning(format!(
                    "无法识别的链接目标: {raw}"
                )));
                return;
            }
            Err(OpenTargetError::NotFound {
                requested,
                candidates,
            }) => {
                let candidates: Vec<String> = candidates
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect();
                crate::tui::log_warn!(
                    "本地路径不存在: requested={requested} candidates={candidates:?}"
                );
                let hint = candidates
                    .first()
                    .cloned()
                    .unwrap_or_else(|| requested.clone());
                self.set_transient_notice(StatusNotice::warning(format!("文件不存在: {hint}")));
                return;
            }
        };

        let spawn_arg = target.spawn_arg();

        #[cfg(target_os = "macos")]
        let cmd = "open";
        #[cfg(target_os = "linux")]
        let cmd = "xdg-open";
        #[cfg(target_os = "windows")]
        let cmd = "cmd";

        let mut command = tokio::process::Command::new(cmd);
        #[cfg(target_os = "windows")]
        command.args(["/C", "start", spawn_arg.as_str()]);
        #[cfg(not(target_os = "windows"))]
        command.arg(&spawn_arg);
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());

        if let Err(error) = utils::configure_tokio_noninteractive(&mut command) {
            crate::tui::log_warn!("打开失败: {error}");
            self.set_transient_notice(StatusNotice::warning(format!("打开失败: {error}")));
            return;
        }

        let opened = match tokio::time::timeout(OPEN_COMMAND_TIMEOUT, command.output()).await {
            // 打开器已退出：以退出码与 stderr 为准。
            Ok(Ok(output)) => interpret_open_output(
                output.status.success(),
                output.status.code(),
                &output.stderr,
            ),
            Ok(Err(error)) => Err(error.to_string()),
            // 打开器仍在运行（部分 Linux 实现会跟随应用生命周期）：视为已发起。
            Err(_) => Ok(()),
        };

        match opened {
            Ok(()) => {
                self.set_transient_notice(StatusNotice::success(format!("已打开: {url}")));
            }
            Err(reason) => {
                crate::tui::log_warn!("打开失败: url={url} reason={reason}");
                self.set_transient_notice(StatusNotice::warning(format!("打开失败: {reason}")));
            }
        }
    }
}

#[cfg(test)]
#[path = "executor_workspace_tests.rs"]
mod workspace_tests;

#[cfg(test)]
#[path = "executor_interaction_tests.rs"]
mod interaction_tests;

#[cfg(test)]
#[path = "executor_image_tests.rs"]
mod image_tests;

#[cfg(test)]
#[path = "executor_effect_tests.rs"]
mod effect_tests;
