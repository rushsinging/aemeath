use super::UpdateResult;
use crate::tui::app::App;
use crate::tui::effect::effect::Effect;
use crate::tui::model::conversation::block::AskUserPhase;
use crate::tui::model::conversation::intent::*;
use crate::tui::update::intent::AgentIntent;
use crossterm::event::{KeyCode, KeyModifiers};
use log;

impl App {
    pub(super) fn update_ask_user_key(
        &mut self,
        key: crossterm::event::KeyEvent,
    ) -> Option<UpdateResult> {
        // Ctrl+C during AskUser: cancel the interaction (not the run).
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c') {
            return self.cancel_ask_user_batch();
        }

        if super::key_scroll::handle_scroll_key(self, key, key.modifiers) {
            return Some(UpdateResult::none());
        }
        let snapshot = self.model.conversation.ask_user_snapshot();
        if matches!(
            key.code,
            KeyCode::Up | KeyCode::Down | KeyCode::Enter | KeyCode::Esc | KeyCode::Char(' ')
        ) || snapshot.as_ref().is_some_and(|s| s.chat_input_active)
        {
            if self.view_state.output.history_window_tail_offset != 0 {
                self.mark_output_dirty();
            }
            self.view_state.output.request_ask_focus_visible();
        }

        if key.modifiers == KeyModifiers::NONE && key.code == KeyCode::Esc {
            let snap = snapshot.as_ref()?;
            if snap.chat_input_active && snap.options_count > 0 {
                self.set_ask_user_chat_input(false);
                return Some(UpdateResult::none());
            }
            let previous = match snap.phase {
                AskUserPhase::Confirming => self
                    .model
                    .conversation
                    .ask_user_slot_count()?
                    .checked_sub(1),
                AskUserPhase::Answering => snap.active_index.checked_sub(1),
            };
            let Some(index) = previous else {
                return self.cancel_ask_user_batch();
            };
            self.apply_agent_intent(AgentIntent::Conversation(
                ConversationIntent::NavigateAskUserTo(NavigateAskUserTo { index }),
            ));
            return Some(UpdateResult::none());
        }
        if snapshot.as_ref().is_some_and(|s| s.chat_input_active) {
            return self.update_ask_user_chat_input_key(key);
        }

        let phase = snapshot
            .as_ref()
            .map(|s| s.phase)
            .unwrap_or(AskUserPhase::Answering);

        match phase {
            AskUserPhase::Answering => self.update_ask_user_answering_key(key, &snapshot),
            AskUserPhase::Confirming => self.update_ask_user_confirming_key(key),
        }
    }

    fn update_ask_user_answering_key(
        &mut self,
        key: crossterm::event::KeyEvent,
        snapshot: &Option<crate::tui::model::conversation::ask_user::AskUserSnapshot>,
    ) -> Option<UpdateResult> {
        let snap = match snapshot.as_ref() {
            Some(s) => s,
            None => return Some(UpdateResult::none()),
        };
        let options_count = snap.options_count;
        let multi_select = snap.multi_select;
        let cursor = snap.cursor;
        let llm_option_count = snap.llm_option_count;

        match key.code {
            KeyCode::Up if key.modifiers == KeyModifiers::NONE => {
                if options_count > 0 {
                    let next = if cursor == 0 {
                        options_count - 1
                    } else {
                        cursor - 1
                    };
                    self.set_ask_user_cursor(next);
                }
            }
            KeyCode::Down if key.modifiers == KeyModifiers::NONE => {
                if options_count > 0 {
                    let next = (cursor + 1) % options_count;
                    self.set_ask_user_cursor(next);
                }
            }
            KeyCode::Char(' ') if key.modifiers == KeyModifiers::NONE && multi_select => {
                if cursor >= llm_option_count {
                    return Some(UpdateResult::none());
                }
                self.toggle_ask_user_selected(cursor);
            }
            KeyCode::Enter if key.modifiers == KeyModifiers::NONE => {
                if cursor >= llm_option_count && options_count > 0 {
                    // "Type something..." 被选中 → 切换到自由输入子态
                    self.set_ask_user_chat_input(true);
                    return Some(UpdateResult::none());
                }

                // 从 timeline AskUserBatch 的 slots 获取选项全名后回填 answer
                let answer = if multi_select {
                    let chosen: Vec<String> = snap
                        .selected
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| **s)
                        .filter_map(|(i, _)| self.model.conversation.ask_user_batch_option_text(i))
                        .collect();
                    if chosen.is_empty() {
                        return Some(UpdateResult::none());
                    }
                    chosen.join(", ")
                } else if options_count > 0 {
                    self.model
                        .conversation
                        .ask_user_batch_option_text(cursor)
                        .unwrap_or_default()
                } else {
                    return Some(UpdateResult::none());
                };

                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::AnswerCurrentAskUser(AnswerCurrentAskUser { answer }),
                ));
                return self.maybe_auto_confirm_ask_user();
            }
            _ => {}
        }
        Some(UpdateResult::none())
    }

    fn update_ask_user_confirming_key(
        &mut self,
        key: crossterm::event::KeyEvent,
    ) -> Option<UpdateResult> {
        let snapshot = self.model.conversation.ask_user_snapshot();
        let confirm_cursor = snapshot.as_ref().map(|s| s.confirm_cursor).unwrap_or(0);
        let n = self.model.conversation.ask_user_slot_count().unwrap_or(0);

        match key.code {
            KeyCode::Up if key.modifiers == KeyModifiers::NONE => {
                let next = if confirm_cursor == 0 {
                    n + 1
                } else {
                    confirm_cursor - 1
                };
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::SetAskUserConfirmCursor(SetAskUserConfirmCursor {
                        cursor: next,
                    }),
                ));
            }
            KeyCode::Down if key.modifiers == KeyModifiers::NONE => {
                let next = (confirm_cursor + 1) % (n + 2);
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::SetAskUserConfirmCursor(SetAskUserConfirmCursor {
                        cursor: next,
                    }),
                ));
            }
            KeyCode::Enter if key.modifiers == KeyModifiers::NONE => {
                if confirm_cursor < n {
                    self.apply_agent_intent(AgentIntent::Conversation(
                        ConversationIntent::NavigateAskUserTo(NavigateAskUserTo {
                            index: confirm_cursor,
                        }),
                    ));
                } else if confirm_cursor == n {
                    return self.confirm_ask_user_batch();
                } else {
                    return self.cancel_ask_user_batch();
                }
            }
            _ => {}
        }
        Some(UpdateResult::none())
    }

    fn maybe_auto_confirm_ask_user(&mut self) -> Option<UpdateResult> {
        let has_active_batch = self.model.conversation.ask_user_snapshot().is_some();
        if !has_active_batch {
            self.confirm_ask_user_batch()
        } else {
            Some(UpdateResult::none())
        }
    }

    fn confirm_ask_user_batch(&mut self) -> Option<UpdateResult> {
        self.view_state.output.scroll_to_bottom();
        let interaction = self
            .model
            .conversation
            .active_interaction()
            .map(|i| (i.request_id().clone(), i.run_id().clone()));
        log::info!(
            target: crate::LOG_TARGET,
            "[ask_user] confirm_ask_user_batch active_interaction={:?}",
            interaction.as_ref().map(|(id, _)| id.as_str()),
        );
        let Some((request_id, _run_id)) = interaction else {
            self.apply_agent_intent(AgentIntent::Conversation(
                ConversationIntent::ConfirmAskUserBatch(ConfirmAskUserBatch),
            ));
            return Some(UpdateResult::none());
        };

        let answers = self.model.conversation.ask_user_batch_answers(&request_id);
        let Some(answers) = answers else {
            // active_interaction 存在但 batch 答案不完整：静默吞掉会导致
            // 提交空答案或发不出 reply effect，必须留下可定位证据。
            log::warn!(
                target: crate::LOG_TARGET,
                "[ask_user] answers lookup failed request_id={} — reply would be empty",
                request_id.as_str(),
            );
            self.apply_agent_intent(AgentIntent::Conversation(
                ConversationIntent::ConfirmAskUserBatch(ConfirmAskUserBatch),
            ));
            return Some(UpdateResult::none());
        };
        let answer_lengths: Vec<usize> = answers
            .iter()
            .map(|answer| answer.chars().count())
            .collect();
        log::debug!(
            target: crate::LOG_TARGET,
            "[ask_user] reply prepared request_id={} answer_count={} answer_lengths={answer_lengths:?}",
            request_id.as_str(),
            answers.len(),
        );

        self.apply_agent_intent(AgentIntent::Conversation(
            ConversationIntent::ConfirmAskUserBatch(ConfirmAskUserBatch),
        ));

        let reply =
            crate::tui::model::conversation::interaction::UiInteractionReply::UserAnswers(answers);
        Some(UpdateResult {
            effects: vec![Effect::ReplyInteraction { request_id, reply }],
            spawn_effect: None,
        })
    }

    fn cancel_ask_user_batch(&mut self) -> Option<UpdateResult> {
        let interaction = self
            .model
            .conversation
            .active_interaction()
            .map(|i| i.request_id().clone());
        log::info!(
            target: crate::LOG_TARGET,
            "[ask_user] cancel_ask_user_batch active_interaction={:?}",
            interaction.as_ref().map(|id| id.as_str()),
        );
        self.dismiss_ask_user_block();
        if let Some(request_id) = interaction {
            Some(UpdateResult {
                effects: vec![Effect::CancelInteraction {
                    request_id,
                    reason: crate::tui::model::conversation::interaction::UiInteractionCancelReason::UserCancelled,
                }],
                spawn_effect: None,
            })
        } else {
            Some(UpdateResult::none())
        }
    }

    fn update_ask_user_chat_input_key(
        &mut self,
        key: crossterm::event::KeyEvent,
    ) -> Option<UpdateResult> {
        // Cmd+V / Ctrl+V：与主输入区共用同一投递决策——读取剪贴板后由
        // `route_paste` 按焦点把文本送入自由输入框。
        if key.code == KeyCode::Char('v')
            && matches!(key.modifiers, KeyModifiers::CONTROL | KeyModifiers::SUPER)
            && !self.input.just_pasted
        {
            self.input.just_pasted = true;
            return Some(UpdateResult::one(Effect::ReadClipboardImage));
        }
        match key.code {
            KeyCode::Enter if key.modifiers == KeyModifiers::NONE => {
                let text = self
                    .model
                    .conversation
                    .ask_user_chat_text()
                    .unwrap_or_default();
                if !text.trim().is_empty() {
                    let answer_length = text.chars().count();
                    log::debug!(
                        target: crate::LOG_TARGET,
                        "[ask_user] free-text answer committed answer_length={answer_length}",
                    );
                    self.apply_agent_intent(AgentIntent::Conversation(
                        ConversationIntent::AnswerCurrentAskUser(AnswerCurrentAskUser {
                            answer: text,
                        }),
                    ));
                    let result = self.maybe_auto_confirm_ask_user();
                    let effect_count = result
                        .as_ref()
                        .map(|result| result.effects.len())
                        .unwrap_or_default();
                    log::debug!(
                        target: crate::LOG_TARGET,
                        "[ask_user] free-text confirmation reduced effect_count={effect_count}",
                    );
                    return result;
                }
                // 空文本 Enter：退出自由输入子态回到选项列表，避免交互卡死
                self.set_ask_user_chat_input(false);
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::DeleteAskUserChatWord(DeleteAskUserChatWord),
                ));
            }
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::MoveAskUserChatCursorEnd(MoveAskUserChatCursorEnd {
                        to_end: false,
                    }),
                ));
            }
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::MoveAskUserChatCursorEnd(MoveAskUserChatCursorEnd {
                        to_end: true,
                    }),
                ));
            }
            KeyCode::Backspace if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::DeleteAskUserChatWord(DeleteAskUserChatWord),
                ));
            }
            KeyCode::Backspace if key.modifiers == KeyModifiers::NONE => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::DeleteAskUserChatChar(DeleteAskUserChatChar),
                ));
            }
            KeyCode::Char(c)
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
            {
                let ch = if key.modifiers.contains(KeyModifiers::SHIFT) {
                    c.to_ascii_uppercase()
                } else {
                    c
                };
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::AppendAskUserChatChar(AppendAskUserChatChar { ch }),
                ));
            }
            KeyCode::Left if key.modifiers == KeyModifiers::NONE => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::MoveAskUserChatCursor(MoveAskUserChatCursor { delta: -1 }),
                ));
            }
            KeyCode::Right if key.modifiers == KeyModifiers::NONE => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::MoveAskUserChatCursor(MoveAskUserChatCursor { delta: 1 }),
                ));
            }
            KeyCode::Home if key.modifiers == KeyModifiers::NONE => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::MoveAskUserChatCursorEnd(MoveAskUserChatCursorEnd {
                        to_end: false,
                    }),
                ));
            }
            KeyCode::End if key.modifiers == KeyModifiers::NONE => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::MoveAskUserChatCursorEnd(MoveAskUserChatCursorEnd {
                        to_end: true,
                    }),
                ));
            }
            KeyCode::Up => {
                // 选择题返回选项列表，开放题保持编辑。
                self.set_ask_user_chat_input(false);
            }
            _ => {}
        }
        Some(UpdateResult::none())
    }
}
