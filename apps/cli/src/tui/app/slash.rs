pub(crate) mod constants;
mod dialog;
pub mod help;
mod help_display;
mod reflection;
mod suggestions;

use super::update::UpdateResult;
use crate::tui::app::App;
use crate::tui::effect::effect::Effect;

pub(crate) fn resolve_slash_for_delivery(
    router: &dyn sdk::CommandRouterPort,
    input: &str,
) -> Result<sdk::CommandRoute, sdk::CommandParseError> {
    router.resolve(sdk::SlashInput::new(input))
}

impl App {
    /// 纯同步 slash 分发：只做状态写入并返回 `UpdateResult`，所有 I/O
    /// 经 `Effect` 由 run_loop 的统一 effect 循环执行。
    pub(crate) fn handle_slash_command(&mut self, input: &str) -> UpdateResult {
        let route = if let Some(request) = self.skill_completion_catalog.resolve(input) {
            sdk::CommandRoute::SkillRequest(request)
        } else {
            match self.command_router.as_deref() {
                Some(router) => match resolve_slash_for_delivery(router, input) {
                    Ok(route) => route,
                    Err(error) => {
                        self.append_error_notice(error.to_string());
                        return UpdateResult::none();
                    }
                },
                None => {
                    self.append_error_notice("Command router unavailable.");
                    return UpdateResult::none();
                }
            }
        };
        let command = match &route {
            sdk::CommandRoute::SkillRequest(command) => command.command.as_str(),
            sdk::CommandRoute::SnapshotQuery { command, .. } => command.command.as_str(),
            sdk::CommandRoute::ApplicationControl { command, .. } => command.command.as_str(),
        };
        let arguments = match &route {
            sdk::CommandRoute::SkillRequest(command) => command.arguments.as_slice(),
            sdk::CommandRoute::SnapshotQuery { command, .. } => command.arguments.as_slice(),
            sdk::CommandRoute::ApplicationControl { command, .. } => command.arguments.as_slice(),
        };
        let has_args = !arguments.is_empty();
        let args = arguments.join(" ");

        if command == "model" && !has_args {
            // #740：用已回填缓存呈现对话框（或挂起等待），并附带 ListModels 刷新。
            return UpdateResult::one(self.open_model_selection_dialog());
        }
        if command == "think" && !has_args {
            // #2032：档位全集固定，直接打开选择对话框（无需异步回填）。
            self.open_think_level_dialog();
            return UpdateResult::none();
        }

        match command {
            _command if matches!(route, sdk::CommandRoute::SkillRequest(_)) => {
                let sdk::CommandRoute::SkillRequest(request) = route else {
                    unreachable!("matched SkillRequest route")
                };
                crate::tui::log_debug!(
                    "skill_request boundary=tui_slash_to_runtime skill={} arguments_len={} raw_input_len={} raw_input_preview={:?}",
                    request.skill,
                    args.len(),
                    input.len(),
                    input.chars().take(120).collect::<String>()
                );
                // skill 请求与普通用户消息同属「用户消息」语义：提交即建排队占位，
                // 由 runtime 的 UserMessagesAdopted 按同一 input_id 清除（NEVER 走
                // 控制命令队列——那里不显示 skill 请求，界面会静默）。
                let input_id = sdk::InputId::new_v7();
                self.enqueue_submission_echo(&input_id, input.to_string());
                let event = sdk::ChatInputEvent::SkillRequest(sdk::SkillRequest {
                    input_id,
                    skill: request.skill,
                    arguments: args,
                    raw_input: input.to_string(),
                });
                UpdateResult::one(Effect::SendChatInputEvent { event })
            }
            "exit" => {
                self.layout.request_exit();
                UpdateResult::none()
            }
            "clear" => {
                let effects = self.clear_conversation().into_iter().collect();
                self.append_system_notice("[conversation cleared]");
                UpdateResult {
                    effects,
                    spawn_effect: None,
                }
            }
            "compact" => {
                // 走 Runtime typed 事件流（ChatInputEvent::Compact → manual_compact），
                // 不在 TUI 直接压缩；进度与结果仅由 Runtime Activity/结果事件驱动。
                UpdateResult::one(Effect::SendChatInputEvent {
                    event: sdk::ChatInputEvent::Compact,
                })
            }
            "reflect-now" => {
                // #1289：走 Runtime typed 事件流（ChatInputEvent::ReflectNow →
                // Manual reflection 单槽提交）；受理提示由 Runtime 回传，
                // 结果只写入 reflection history（/reflect 查询）。
                UpdateResult::one(Effect::SendChatInputEvent {
                    event: sdk::ChatInputEvent::ReflectNow,
                })
            }
            "help" => {
                self.show_slash_help();
                UpdateResult::none()
            }
            "usage" | "cost" => {
                let usage = &self.model.conversation.runtime.usage;
                let total = usage.input_tokens + usage.output_tokens;
                self.append_system_notice(format!(
                    "API calls: {} | Tokens: {} in / {} out / {} total",
                    usage.api_calls,
                    sdk::format_tokens(usage.input_tokens),
                    sdk::format_tokens(usage.output_tokens),
                    sdk::format_tokens(total)
                ));
                UpdateResult::none()
            }
            "context" => {
                // #567: EstimateContext 变体已删除，改为本地渲染消息计数。
                self.append_system_notice(format!(
                    "Messages: {}",
                    self.model.conversation.timeline.items().len()
                ));
                UpdateResult::none()
            }
            "reflect" => {
                let effects = self.handle_reflect_command(&args);
                UpdateResult {
                    effects,
                    spawn_effect: None,
                }
            }
            "update" => UpdateResult::one(Effect::RunSelfUpdate),
            "version" => {
                let info = format!(
                    "aemeath v{}

Build info:
  Rust version: stable
  Target: {}",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::ARCH
                );
                self.append_system_notice(&info);
                UpdateResult::none()
            }
            "doctor" => {
                let view = &self.config_view;
                let home = dirs::home_dir();
                let info = format!(
                    "🔧 Doctor\n\n                     \
                     Session Model: {}\n                     \
                     Configured Model: {}\n                     \
                     API Key: {}\n                     \
                     Permission: {}\n                     \
                     Home dir: {}\n                     \
                     Architecture: {}",
                    self.session.current_model_display,
                    view.model_name,
                    if view.has_api_key {
                        "✅ set"
                    } else {
                        "❌ not set"
                    },
                    view.permission_mode,
                    home.map(|path| path.display().to_string())
                        .unwrap_or_else(|| "unknown".to_string()),
                    std::env::consts::ARCH,
                );
                self.append_system_notice(&info);
                UpdateResult::none()
            }
            "config" => {
                // #567: QueryConfig 变体已删除，改为本地从 config_view 渲染。
                let view = &self.config_view;
                self.append_system_notice(format!(
                    "Session Model: {}\nConfigured Model: {}\nConfigured Provider: {}\nAPI Key: {}\nPermission: {}\nContext size: {}\nMarkdown: {}\nVerbose: {}\nLogging: {}",
                    self.session.current_model_display,
                    view.model_name,
                    view.provider.as_deref().unwrap_or("auto"),
                    if view.has_api_key { "✅ set" } else { "❌ not set" },
                    view.permission_mode,
                    view.context_size,
                    view.markdown,
                    view.verbose,
                    view.logging_level,
                ));
                UpdateResult::none()
            }
            "stats" => {
                // #567: QueryStats 变体已删除，改为本地从 model 状态渲染。
                let usage = &self.model.conversation.runtime.usage;
                self.append_system_notice(format!(
                    "Messages: {} | API calls: {} | Tokens: {} total",
                    self.model.conversation.timeline.items().len(),
                    usage.api_calls,
                    sdk::format_tokens(usage.input_tokens + usage.output_tokens)
                ));
                UpdateResult::none()
            }
            "connect" => UpdateResult::one(Effect::OpenConnectWizard),
            "init" => {
                let force = arguments.first().is_some_and(|param| param == "force");
                UpdateResult::one(Effect::SendChatInputEvent {
                    event: sdk::ChatInputEvent::InitProject { force },
                })
            }
            "session" => {
                let args = args.clone();
                UpdateResult::one(Effect::SendChatInputEvent {
                    event: sdk::ChatInputEvent::ManageSession { args },
                })
            }
            "resume" => {
                if let Some(id) = arguments.first() {
                    let id = id.to_string();
                    return UpdateResult::one(Effect::SendChatInputEvent {
                        event: sdk::ChatInputEvent::ResumeSession { id },
                    });
                }
                UpdateResult::none()
            }
            "model" if has_args => {
                // /model <name> — 解析参数并走 SwitchModel 事件流
                let effects = self.handle_model_with_args(&args).into_iter().collect();
                UpdateResult {
                    effects,
                    spawn_effect: None,
                }
            }
            "think" if has_args => {
                // /think <level> — 本地解析档位并走 SetThinking 事件流（#2032）
                let effects = self.handle_think_with_args(&args).into_iter().collect();
                UpdateResult {
                    effects,
                    spawn_effect: None,
                }
            }
            _ => {
                self.append_error_notice(format!("Unsupported command route: /{command}"));
                UpdateResult::none()
            }
        }
    }

    /// #391 方案 B：清空会话。
    ///
    /// 即时清 TUI 状态（messages/output/输入框），loop 运行时经
    /// `ChatInputEvent::Reset`（SendChatInputEvent Effect）让 runtime idle gate
    /// 统一清空 runtime messages；loop 未运行时 fallback 到 `reset_runtime_state`
    /// 本地清理。
    ///
    /// `SessionReset` 事件回来后经 `Effect::ResetRuntimeState` 再做完整清理
    ///（sync agent_client + clear_tasks）；loop 不再被 drop，保持存活。
    fn clear_conversation(&mut self) -> Option<Effect> {
        self.model.display_history.cancel_drilldown();
        self.handle_input_intent(crate::tui::model::input::intent::InputIntent::Clear);
        self.output_area.clear();
        if self.chat.input_event_tx.is_some() {
            // loop 运行中：发 Reset，由 runtime gate 统一清空。
            // cancel 通过 ProcessingHandle 管理（#567 S4），不再调 ac.cancel()。
            Some(Effect::SendChatInputEvent {
                event: sdk::ChatInputEvent::Reset,
            })
        } else {
            // loop 未运行（如启动前）→ 直接本地清理。
            self.reset_runtime_state();
            None
        }
    }

    /// 解析 /model <name> 参数，经 `SwitchModel` 事件流由 runtime 通过
    /// `resolve_model_selection` 解析（#567）。
    fn handle_model_with_args(&mut self, args: &str) -> Option<Effect> {
        let arg = args.trim();
        if arg.is_empty() {
            return None;
        }
        Some(Effect::SendChatInputEvent {
            event: sdk::ChatInputEvent::SwitchModel {
                selection: arg.to_string(),
            },
        })
    }

    /// 解析 /think <level> 参数（#2032）：合法档位直发 `SetThinking` 事件流；
    /// 非法档位本地报错（不发事件）。
    fn handle_think_with_args(&mut self, args: &str) -> Option<Effect> {
        let arg = args.trim();
        if arg.is_empty() {
            return None;
        }
        match sdk::ReasoningLevel::parse(arg) {
            Some(level) => Some(Effect::SendChatInputEvent {
                event: sdk::ChatInputEvent::SetThinking {
                    request: sdk::ThinkingRequest::Level(level),
                },
            }),
            None => {
                self.append_error_notice(format!(
                    "Unknown reasoning level: {arg}. Valid levels: off, minimal, low, medium, high, xhigh, max"
                ));
                None
            }
        }
    }

    /// 打开 /think 档位选择对话框（#2032）：固定 7 档全集；每档按当前模型
    /// 能力上限标注映射结果（`high → medium`）；当前档位（映射后）行以
    /// SUCCESS 高亮（NEVER 字符标记）；确认等价提交 `/think <level>`。
    fn open_think_level_dialog(&mut self) {
        let current = self.model.runtime_presentation.reasoning_level();
        let effort_map = self
            .model
            .runtime_presentation
            .reasoning_effort_map()
            .to_vec();
        let levels = sdk::ReasoningLevel::ALL;
        let to_view = crate::tui::adapter::event_mapping::reasoning_level_view;
        let mut current_index = 0;
        let options = levels
            .iter()
            .enumerate()
            .map(|(index, level)| {
                let level_view = to_view(*level);
                if level_view == current {
                    current_index = index;
                }
                let mut text = level_view.as_str().to_string();
                // 映射表由 runtime 权威 resolve（阶梯离散取值，含
                // minimal→off 类空隙降档），TUI 只查表渲染。
                if let Some((_, effective)) = effort_map
                    .iter()
                    .find(|(requested, _)| *requested == level_view)
                {
                    if *effective != level_view {
                        text.push_str(&format!(" → {}", effective.as_str()));
                    }
                }
                text
            })
            .collect::<Vec<_>>();
        let keys = levels
            .iter()
            .map(|level| level.as_str().to_string())
            .collect();
        self.layout.open_command_dialog(
            crate::tui::render::dialog::Dialog::select_with_current(
                "Select Reasoning Effort",
                options,
                current_index,
            ),
            keys,
            "/think",
        );
    }
}
