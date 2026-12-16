pub(crate) use super::constants::CTRL_C_TIMEOUT_SECS;
use super::key_nav::handle_dialog_key;
use super::key_scroll::handle_scroll_key;
use super::UpdateResult;
use crate::tui::app::App;
use crate::tui::effect::effect::Effect;
use crate::tui::effect::session::processing::SpawnContextRefs;
use crate::tui::model::input::change::submitted_submission_from_changes;
use crate::tui::model::input::intent::InputIntent;
use crate::tui::model::runtime::status_notice::StatusNotice;
use crate::tui::update::intent::AgentIntent;
use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};

/// Ctrl+C 动作。
/// 提取为纯函数以便单元测试。
#[derive(Debug, Clone, PartialEq)]
pub(super) enum CtrlCAction {
    /// 清空 input area 内容
    ClearInput,
    /// 显示「再按一次退出」提示
    WarnExit,
    /// 退出 TUI
    Quit,
    /// 请求取消当前处理
    RequestCancel,
}

/// 根据 input 是否为空、上次 Ctrl+C 时间戳和执行生命周期状态决定动作。
/// `has_active_execution` 为「存在可取消的活跃执行」（turn processing 或快照中存在
/// live Main/Reflection Run root），此时 Ctrl+C 优先请求取消而非清空输入/退出。
fn ctrlc_action(
    input_empty: bool,
    last_ctrlc: Option<std::time::Instant>,
    has_active_execution: bool,
    _is_cancelling: bool,
) -> CtrlCAction {
    if has_active_execution {
        CtrlCAction::RequestCancel
    } else if !input_empty {
        CtrlCAction::ClearInput
    } else {
        let now = std::time::Instant::now();
        if let Some(last) = last_ctrlc {
            if now.duration_since(last).as_secs_f64() < CTRL_C_TIMEOUT_SECS {
                CtrlCAction::Quit
            } else {
                CtrlCAction::WarnExit
            }
        } else {
            CtrlCAction::WarnExit
        }
    }
}

impl App {
    /// 当前取消动作：统一发 `CancelCurrentRun`（无 identity，Runtime 控制面裁决
    /// 当前执行单元——有 step 走 CancelStep 协议，Manual Reflection 按 intent
    /// 取消执行体，Conversation 间隙 NoActiveStep）。调用点已用
    /// `is_processing || has_live_main_root` 门控，此处直接返回。
    fn cancel_active_execution_effect(&self) -> Option<Effect> {
        Some(Effect::CancelCurrentRun)
    }

    pub(crate) fn handle_input_intent(&mut self, intent: InputIntent) {
        self.apply_agent_intent(AgentIntent::Input(intent));
    }

    pub(super) fn submit_input_intent(
        &mut self,
    ) -> Option<crate::tui::model::input::submission::InputSubmission> {
        let result = self.apply_agent_intent(AgentIntent::Input(InputIntent::Submit));
        submitted_submission_from_changes(&result.input_changes)
    }

    pub(super) fn update_key(
        &mut self,
        key: crossterm::event::KeyEvent,
        _spawn_refs: &SpawnContextRefs,
    ) -> UpdateResult {
        if key.kind != KeyEventKind::Press {
            return UpdateResult::none();
        }

        if key.code == KeyCode::Esc {
            self.model.display_history.cancel_drilldown();
        }
        if self.layout.has_active_dialog() {
            return handle_dialog_key(self, key).unwrap_or_else(UpdateResult::none);
        }

        // AskUserBatch inline interaction: keyboard controls go to the block
        if self.model.conversation.ask_user_snapshot().is_some() {
            if let Some(result) = self.update_ask_user_key(key) {
                return result;
            }
        }

        // Shift+Enter / Alt+Enter = insert newline
        if (key.code == KeyCode::Enter || key.code == KeyCode::Char('\n'))
            && key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
        {
            self.handle_input_intent(InputIntent::InsertNewline);
            return UpdateResult::none();
        }

        let completion_visible = self.model.input.completion.visible;

        match (key.modifiers, key.code) {
            (KeyModifiers::CONTROL, KeyCode::Char('g'))
                if self.model.conversation.ask_user_snapshot().is_none() =>
            {
                self.model.display_history.cancel_drilldown();
                if let Some(sub_run_id) = self.model.conversation.latest_sub_run_session_id(|| {
                    self.model.display_history.latest_sub_run_session_id()
                }) {
                    let request = self.model.display_history.begin_drilldown(sub_run_id);
                    return UpdateResult::one(Effect::LoadSubRunHistory { request });
                }
                self.set_transient_notice(StatusNotice::warning(
                    "No sub-agent run available for drill-down",
                ));
                return UpdateResult::none();
            }
            (KeyModifiers::CONTROL, KeyCode::Char('o'))
                if self.model.conversation.ask_user_snapshot().is_none() =>
            {
                self.output_document_renderer.toggle_mermaid_source();
                self.output_area.reset_horizontal_scroll();
                self.view_state.output.clear_selection();
                self.mark_output_dirty();
                return UpdateResult::one(Effect::RequestRender);
            }
            (KeyModifiers::CONTROL, KeyCode::Char('c')) => {
                match ctrlc_action(
                    self.model.input.document.is_empty(),
                    self.layout.last_ctrlc,
                    self.chat.is_processing || self.model.conversation.has_live_main_root(),
                    self.chat.is_cancelling,
                ) {
                    CtrlCAction::RequestCancel => {
                        crate::tui::log_debug!(
                            "cancel_current_run key accepted: key=ctrl_c is_processing={} is_cancelling={} processing_handle_present={}",
                            self.chat.is_processing,
                            self.chat.is_cancelling,
                            self.chat.processing_handle.is_some()
                        );
                        self.layout.mark_ctrlc_now();
                        return self
                            .cancel_active_execution_effect()
                            .map_or_else(UpdateResult::none, UpdateResult::one);
                    }
                    CtrlCAction::ClearInput => {
                        self.handle_input_intent(InputIntent::Clear);
                        self.set_transient_notice(StatusNotice::warning(
                            "Input cleared (Ctrl+C again to exit)",
                        ));
                        self.layout.mark_ctrlc_now();
                    }
                    CtrlCAction::WarnExit => {
                        if completion_visible {
                            self.handle_input_intent(InputIntent::SetCompletions {
                                query: String::new(),
                                items: Vec::new(),
                            });
                        } else {
                            self.layout.mark_ctrlc_now();
                            self.set_transient_notice(StatusNotice::warning(
                                "Press Ctrl+C again to exit",
                            ));
                        }
                    }
                    CtrlCAction::Quit => {
                        return UpdateResult::one(Effect::QuitApplication);
                    }
                }
            }
            (KeyModifiers::NONE, KeyCode::Tab) => {
                if completion_visible {
                    self.apply_current_suggestion();
                } else {
                    self.update_suggestions();
                }
            }
            (KeyModifiers::NONE, KeyCode::Esc) if completion_visible => {
                self.handle_input_intent(InputIntent::SetCompletions {
                    query: String::new(),
                    items: Vec::new(),
                });
            }
            (KeyModifiers::NONE, KeyCode::Esc)
                if self.chat.is_processing || self.model.conversation.has_live_main_root() =>
            {
                crate::tui::log_debug!(
                    "cancel_current_run key accepted: key=esc is_processing={} is_cancelling={} processing_handle_present={}",
                    self.chat.is_processing,
                    self.chat.is_cancelling,
                    self.chat.processing_handle.is_some()
                );
                return self
                    .cancel_active_execution_effect()
                    .map_or_else(UpdateResult::none, UpdateResult::one);
            }
            (_, KeyCode::Enter) if self.chat.is_processing => {
                if completion_visible {
                    self.apply_current_suggestion();
                    return UpdateResult::none();
                }
                let doc_empty = self.model.input.document.is_empty();
                crate::tui::log_debug!(
                    "mid_turn.enter is_processing=true doc_empty={} tx_available={}",
                    doc_empty,
                    self.chat.input_event_tx.is_some()
                );
                if !doc_empty {
                    let Some(submission) = self.submit_input_intent() else {
                        crate::tui::log_debug!(
                            "mid_turn.enter submission=None (no changes from Submit)"
                        );
                        return UpdateResult::none();
                    };
                    let is_slash = submission.text.starts_with('/');
                    crate::tui::log_debug!(
                        "mid_turn.enter is_slash={} text_preview={:?}",
                        is_slash,
                        &submission.text[..submission.text.floor_char_boundary(60)]
                    );
                    // slash 命令无论 idle/busy 都由统一 CommandRouter 解析，再由各 owner
                    // 产生 typed ChatInputEvent。直接压成 ControlCommand 会丢失 `/compact`
                    // 等应用命令的业务语义，导致 busy 后静默无动作。
                    if submission.text.starts_with('/') {
                        return self.handle_slash_command(&submission.text);
                    }
                    // 忙时普通消息：与首条提交统一经事件通道发 UserMessage。
                    self.set_transient_notice(StatusNotice::warning("message event queued"));
                    return self.submit_user_input_event(submission);
                }
            }
            (_, KeyCode::Enter) if !self.chat.is_processing => {
                if completion_visible {
                    self.apply_current_suggestion();
                } else if !self.model.input.document.is_empty() {
                    return self.update_enter();
                }
            }
            _ if handle_scroll_key(self, key, key.modifiers) => {}
            (KeyModifiers::NONE | KeyModifiers::SHIFT, KeyCode::Char(c)) => {
                let ch = if key.modifiers.contains(KeyModifiers::SHIFT) {
                    c.to_ascii_uppercase()
                } else {
                    c
                };
                self.handle_input_intent(InputIntent::InsertChar(ch));
                self.update_suggestions();
            }
            (KeyModifiers::NONE, KeyCode::Backspace) => {
                self.handle_input_intent(InputIntent::DeleteBackward);
                self.update_suggestions();
            }
            (KeyModifiers::NONE, KeyCode::Left) => {
                self.handle_input_intent(InputIntent::MoveCursorLeft);
            }
            (KeyModifiers::NONE, KeyCode::Right) => {
                self.handle_input_intent(InputIntent::MoveCursorRight);
            }
            (KeyModifiers::NONE, KeyCode::Up) => {
                if completion_visible {
                    self.handle_input_intent(InputIntent::SelectCompletionPrevious);
                } else if self.chat.is_processing
                    && !(self.model.conversation.queued_submissions.is_empty()
                        && self.model.conversation.queued_commands.is_empty())
                {
                    // #391 S3：busy + 有 pending → 发 WithdrawAll（runtime gate 批量撤回 +
                    // 回传 texts → handler 清占位 + join("\n") 还原输入框）。
                    //
                    // #589 改进：乐观即时清空。Up 键发送 WithdrawAll 的同时，
                    // 本地立即清空 queued 显示 + 还原输入框，避免等待 runtime
                    // round-trip 期间 UI 卡顿。runtime 回传 UserMessagesWithdrawn
                    // 时 sync_queued_from_runtime 做权威校正（若状态漂移则修正）。
                    //
                    // #1816：撤回覆盖排队的控制命令，按入队序号合并成提交顺序还原。
                    let texts = self.queued_input_texts_by_arrival_order();
                    let restored_input = texts.join("\n");
                    // 乐观清空 queued 占位（消息与命令各自清空）
                    self.apply_agent_intent(AgentIntent::Conversation(
                        crate::tui::model::conversation::intent::ConversationIntent::ClearAllQueuedSubmissions(
                            crate::tui::model::conversation::intent::ClearAllQueuedSubmissions,
                        ),
                    ));
                    self.apply_agent_intent(AgentIntent::Conversation(
                        crate::tui::model::conversation::intent::ConversationIntent::ClearQueuedCommands(
                            crate::tui::model::conversation::intent::ClearQueuedCommands,
                        ),
                    ));
                    // 还原输入框（合并所有 queued 文本到 input buffer）
                    if !restored_input.is_empty() {
                        self.handle_input_intent(
                            crate::tui::model::input::intent::InputIntent::ReplaceText(
                                restored_input,
                            ),
                        );
                    }
                    return UpdateResult::one(Effect::SendChatInputEvent {
                        event: sdk::ChatInputEvent::WithdrawAll,
                    });
                } else {
                    self.handle_input_intent(InputIntent::MoveCursorUp);
                }
            }
            (KeyModifiers::NONE, KeyCode::Down) => {
                if completion_visible {
                    self.handle_input_intent(InputIntent::SelectCompletionNext);
                } else {
                    self.handle_input_intent(InputIntent::MoveCursorDown);
                }
            }
            (KeyModifiers::CONTROL, KeyCode::Char('a')) => {
                self.handle_input_intent(InputIntent::MoveCursorLineHome);
            }
            (KeyModifiers::CONTROL, KeyCode::Char('e')) => {
                self.handle_input_intent(InputIntent::MoveCursorLineEnd);
            }
            (KeyModifiers::CONTROL, KeyCode::Char('w')) => {
                self.handle_input_intent(InputIntent::DeleteWordBeforeCursor);
            }
            (KeyModifiers::CONTROL | KeyModifiers::SUPER, KeyCode::Char('v'))
                if !self.chat.is_processing && !self.input.just_pasted =>
            {
                self.input.just_pasted = true;
                // 删：[reading clipboard image...] —— 同 paste_handler.rs 路径（#fix-tui-image-input-output）
                return UpdateResult::one(Effect::ReadClipboardImage);
            }
            (KeyModifiers::NONE, KeyCode::Home) => {
                self.handle_input_intent(InputIntent::MoveCursorLineHome);
            }
            (KeyModifiers::NONE, KeyCode::End) => {
                self.handle_input_intent(InputIntent::MoveCursorLineEnd);
            }
            _ => {}
        }

        UpdateResult::none()
    }
}

#[cfg(test)]
#[path = "key_tests.rs"]
mod key_tests;
