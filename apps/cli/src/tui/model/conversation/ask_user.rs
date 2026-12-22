//! ConversationModel 的 AskUserQuestion 批量交互块逻辑。
//!
//! AskUserBatch 同一时刻至多一个未完成的交互块；已完成块以首个 slot id
//! 派生稳定身份保留在 timeline 中，管理多问 + 确认页状态机。

use super::block::{AskUserCompletion, AskUserPhase, AskUserSlot};
use super::change::ConversationChange;
use super::constants::ASK_USER_BLOCK_ID_PREFIX;
use super::interaction::UiInteractionRequestId;
use super::model::ConversationModel;
use crate::tui::model::output_timeline::OutputTimelineItem;

fn ask_user_block_id(slots: &[AskUserSlot]) -> String {
    slots
        .first()
        .map(|slot| format!("{ASK_USER_BLOCK_ID_PREFIX}{}", slot.id))
        .unwrap_or_else(|| "ask-user-empty".to_string())
}

fn slot_starts_in_chat_input(slot: Option<&AskUserSlot>) -> bool {
    slot.is_some_and(|slot| slot.options.is_empty())
}

enum AskUserAnswerOutcome {
    Updated,
    RestoreSlot(usize),
    Unchanged,
}

enum AskUserNavigateOutcome {
    NotEditing,
    Rejected,
    Applied,
}

/// AskUserBatch 块的可变交互状态快照，供控制器在提交/导航时读取。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AskUserSnapshot {
    pub active_index: usize,
    pub phase: AskUserPhase,
    pub cursor: usize,
    pub selected: Vec<bool>,
    pub chat_input_active: bool,
    /// Type something 输入框的光标位置（byte offset）。
    pub chat_input_cursor: usize,
    pub confirm_cursor: usize,
    /// 当前激活问题的 LLM 选项数。
    pub llm_option_count: usize,
    /// 当前激活问题的全部选项数。
    pub options_count: usize,
    /// 当前激活问题的 multi_select 标志。
    pub multi_select: bool,
    /// Runtime 确认的完成状态。
    pub completion: AskUserCompletion,
}

impl ConversationModel {
    /// 已结束的请求仍在当前会话的时间线里，迟到的重复事件不能重新打开它。
    pub(crate) fn ask_user_request_completed(&self, request_id: &UiInteractionRequestId) -> bool {
        self.timeline.items().iter().rev().any(|item| {
            matches!(
                item,
                OutputTimelineItem::AskUserBatch {
                    request_id: Some(id),
                    completion: AskUserCompletion::Answered | AskUserCompletion::Cancelled,
                    ..
                } if id == request_id
            )
        })
    }

    /// 获取当前 AskUserBatch 块的 slot 数（无块时返回 None）。
    pub fn ask_user_slot_count(&self) -> Option<usize> {
        self.timeline.items().iter().find_map(|item| {
            if let OutputTimelineItem::AskUserBatch {
                slots,
                completion: AskUserCompletion::Active,
                ..
            } = item
            {
                Some(slots.len())
            } else {
                None
            }
        })
    }

    /// 按 Interaction request identity 收集对应 AskUserBatch 的全部答案。
    pub fn ask_user_batch_answers(
        &self,
        request_id: &UiInteractionRequestId,
    ) -> Option<Vec<String>> {
        self.timeline.items().iter().find_map(|item| {
            if let OutputTimelineItem::AskUserBatch {
                request_id: Some(batch_request_id),
                slots,
                ..
            } = item
            {
                if batch_request_id != request_id {
                    return None;
                }
                let answers: Vec<String> = slots
                    .iter()
                    .filter_map(|slot| slot.answer.clone())
                    .collect();
                if answers.len() == slots.len() {
                    Some(answers)
                } else {
                    None
                }
            } else {
                None
            }
        })
    }

    /// 获取当前激活 slot 中指定索引的选项文本。
    pub fn ask_user_batch_option_text(&self, index: usize) -> Option<String> {
        self.timeline.items().iter().find_map(|item| {
            if let OutputTimelineItem::AskUserBatch {
                slots,
                active_index,
                completion: AskUserCompletion::Active,
                ..
            } = item
            {
                slots
                    .get(*active_index)
                    .and_then(|slot| slot.options.get(index).map(|o| o.title.clone()))
            } else {
                None
            }
        })
    }

    /// 读取当前 AskUserBatch 块的交互状态快照（无块时返回 None）。
    pub fn ask_user_snapshot(&self) -> Option<AskUserSnapshot> {
        self.timeline.items().iter().find_map(|item| {
            if let OutputTimelineItem::AskUserBatch {
                slots,
                active_index,
                phase,
                cursor,
                selected,
                chat_input_active,
                chat_input_cursor,
                confirm_cursor,
                completion: AskUserCompletion::Active,
                ..
            } = item
            {
                let slot = slots.get(*active_index);
                Some(AskUserSnapshot {
                    active_index: *active_index,
                    phase: *phase,
                    cursor: *cursor,
                    selected: selected.clone(),
                    chat_input_active: *chat_input_active,
                    chat_input_cursor: *chat_input_cursor,
                    confirm_cursor: *confirm_cursor,
                    llm_option_count: slot.map(|s| s.llm_option_count).unwrap_or(0),
                    options_count: slot.map(|s| s.options.len()).unwrap_or(0),
                    multi_select: slot.map(|s| s.multi_select).unwrap_or(false),
                    completion: AskUserCompletion::Active,
                })
            } else {
                None
            }
        })
    }

    /// 显示 AskUserBatch 交互块；若已存在则替换。
    pub(super) fn show_ask_user_batch(
        &mut self,
        request_id: UiInteractionRequestId,
        slots: Vec<AskUserSlot>,
    ) -> Vec<ConversationChange> {
        let id = ask_user_block_id(&slots);
        let first_total = slots.first().map(|s| s.options.len()).unwrap_or(0);
        let chat_input_active = slot_starts_in_chat_input(slots.first());
        self.clear_active_text_blocks();
        let removed_active_block = self.remove_active_ask_user_block();
        let n = slots.len();
        log::debug!(
            target: crate::LOG_TARGET,
            "[ask_user] show batch request_id={} slots={} removed_active_block={removed_active_block}",
            request_id.as_str(),
            n,
        );
        self.timeline.push(OutputTimelineItem::AskUserBatch {
            id: id.clone(),
            request_id: Some(request_id),
            selections: vec![None; n],
            slots,
            active_index: 0,
            phase: AskUserPhase::Answering,
            cursor: 0,
            selected: vec![false; first_total],
            chat_input_active,
            chat_input_text: String::new(),
            chat_input_cursor: 0,
            confirm_cursor: n,
            completion: AskUserCompletion::Active,
        });
        vec![
            ConversationChange::AskUserShown { id },
            ConversationChange::OutputDirty,
        ]
    }

    /// 回答当前激活问题，自动前进到下一题或进入确认页。
    pub(super) fn answer_current_ask_user(&mut self, answer: String) -> Vec<ConversationChange> {
        let Some(outcome) = self.update_active_ask_user_batch(|item| {
            let OutputTimelineItem::AskUserBatch {
                slots,
                active_index,
                phase,
                cursor,
                selected,
                chat_input_active,
                chat_input_text,
                chat_input_cursor,
                confirm_cursor,
                completion,
                selections,
                ..
            } = item
            else {
                return AskUserAnswerOutcome::Unchanged;
            };
            // 单题直接提交。收到回执前保留编辑状态，拒绝后可在原位置继续作答。
            if let [only] = slots.as_mut_slice() {
                only.answer = Some(answer);
                *completion = AskUserCompletion::ReplyPending;
                return AskUserAnswerOutcome::Updated;
            }
            let Some(slot) = slots.get_mut(*active_index) else {
                return AskUserAnswerOutcome::Unchanged;
            };
            selections[*active_index] = Some(super::block::AskUserSelection {
                cursor: *cursor,
                selected: std::mem::take(selected),
                free_text: *chat_input_active,
                draft: None,
                text_cursor: if *chat_input_text == answer {
                    *chat_input_cursor
                } else {
                    answer.len()
                },
            });
            slot.answer = Some(answer);
            *chat_input_active = false;
            chat_input_text.clear();
            *chat_input_cursor = 0;
            // 改答可直接返回确认页，Esc 留下的草稿仍需逐题确认。
            if let Some(next) = slots.iter().position(|slot| slot.answer.is_none()) {
                return AskUserAnswerOutcome::RestoreSlot(next);
            }
            *phase = AskUserPhase::Confirming;
            *confirm_cursor = slots.len(); // 默认停在「全部确认提交」
            AskUserAnswerOutcome::Updated
        }) else {
            return Vec::new();
        };
        match outcome {
            AskUserAnswerOutcome::Updated => self.ask_user_updated(),
            AskUserAnswerOutcome::RestoreSlot(next) => self.restore_ask_user_slot(next),
            AskUserAnswerOutcome::Unchanged => Vec::new(),
        }
    }

    /// 从确认页改答，或把正在编辑的题目留作草稿后退一步。
    pub(super) fn navigate_ask_user_to(&mut self, index: usize) -> Vec<ConversationChange> {
        let outcome = self.update_active_ask_user_batch(|item| {
            let OutputTimelineItem::AskUserBatch {
                slots,
                active_index,
                phase: AskUserPhase::Answering,
                cursor,
                selected,
                chat_input_active,
                chat_input_text,
                chat_input_cursor,
                selections,
                ..
            } = item
            else {
                return AskUserNavigateOutcome::NotEditing;
            };
            if active_index.checked_sub(1) != Some(index) {
                return AskUserNavigateOutcome::Rejected;
            }
            // 即使从确认页改答过，退回时也不能让旧答案跳过本次编辑。
            slots[*active_index].answer = None;
            selections[*active_index] = Some(super::block::AskUserSelection {
                cursor: *cursor,
                selected: std::mem::take(selected),
                free_text: *chat_input_active,
                draft: Some(std::mem::take(chat_input_text)),
                text_cursor: *chat_input_cursor,
            });
            AskUserNavigateOutcome::Applied
        });
        if matches!(outcome, Some(AskUserNavigateOutcome::Rejected)) {
            return Vec::new();
        }
        self.restore_ask_user_slot(index)
    }

    fn restore_ask_user_slot(&mut self, index: usize) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                slots,
                active_index,
                phase,
                cursor,
                selected,
                chat_input_active,
                chat_input_text,
                chat_input_cursor,
                selections,
                ..
            } = item
            else {
                return false;
            };
            let Some(slot) = slots.get_mut(index) else {
                return false;
            };
            *active_index = index;
            *phase = AskUserPhase::Answering;
            let answer = slot.answer.take();
            if let Some(saved) = selections[index].take() {
                *cursor = saved.cursor;
                *selected = saved.selected;
                *chat_input_active = saved.free_text;
                *chat_input_text = saved
                    .draft
                    .or_else(|| answer.filter(|_| saved.free_text))
                    .unwrap_or_default();
                *chat_input_cursor = saved.text_cursor.min(chat_input_text.len());
            } else {
                *cursor = 0;
                *selected = vec![false; slot.options.len()];
                *chat_input_active = slot.options.is_empty();
                chat_input_text.clear();
                *chat_input_cursor = 0;
            }
            true
        })
    }

    /// 更新当前激活问题的选项光标（越界自动夹取）。
    pub(super) fn set_ask_user_cursor(&mut self, cursor: usize) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                slots,
                active_index,
                cursor: current,
                ..
            } = item
            else {
                return false;
            };
            let total = slots
                .get(*active_index)
                .map(|slot| slot.options.len())
                .unwrap_or(0);
            if total == 0 {
                return false;
            }
            *current = cursor.min(total - 1);
            true
        })
    }

    /// 切换当前激活问题中某选项的勾选状态。内建选项不可勾选。
    pub(super) fn toggle_ask_user_selected(&mut self, index: usize) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                slots,
                active_index,
                selected,
                ..
            } = item
            else {
                return false;
            };
            let llm_count = slots
                .get(*active_index)
                .map(|slot| slot.llm_option_count)
                .unwrap_or(0);
            if index >= llm_count {
                return false;
            }
            if let Some(flag) = selected.get_mut(index) {
                *flag = !*flag;
                return true;
            }
            false
        })
    }

    /// 设置当前激活问题是否处于 Type something 子态。
    pub(super) fn set_ask_user_chat_input(&mut self, active: bool) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                slots,
                active_index,
                chat_input_active,
                ..
            } = item
            else {
                return false;
            };
            let Some(slot) = slots.get(*active_index) else {
                return false;
            };
            if slot.options.is_empty() || slot.options.len() == slot.llm_option_count {
                return false;
            }
            // 返回选项仅切换焦点，保留自由输入和字节光标。
            *chat_input_active = active;
            true
        })
    }

    /// 在 Type something 输入框当前光标位置插入字符。
    pub(super) fn append_ask_user_chat_char(&mut self, ch: char) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                chat_input_active,
                chat_input_text,
                chat_input_cursor,
                ..
            } = item
            else {
                return false;
            };
            if *chat_input_active {
                let pos = *chat_input_cursor;
                if pos <= chat_input_text.len() {
                    chat_input_text.insert(pos, ch);
                    *chat_input_cursor = pos + ch.len_utf8();
                    return true;
                }
            }
            false
        })
    }

    /// 在 Type something 输入框当前光标位置插入整段粘贴文本。
    ///
    /// 自由输入框按单行渲染，任何换行都会破坏显示，因此与主输入区的
    /// ">3 行才折叠" 规则不同：含换行即折叠为单空格。
    pub(super) fn insert_ask_user_chat_text(&mut self, text: String) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                chat_input_active,
                chat_input_text,
                chat_input_cursor,
                ..
            } = item
            else {
                return false;
            };
            if !*chat_input_active {
                return false;
            }
            let normalized = if text.contains(['\n', '\r']) {
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            } else {
                text
            };
            if normalized.is_empty() {
                return false;
            }
            let position = (*chat_input_cursor).min(chat_input_text.len());
            chat_input_text.insert_str(position, &normalized);
            *chat_input_cursor = position + normalized.len();
            true
        })
    }

    /// 删除 Type something 输入框光标前一个字符。
    pub(super) fn delete_ask_user_chat_char(&mut self) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                chat_input_active,
                chat_input_text,
                chat_input_cursor,
                ..
            } = item
            else {
                return false;
            };
            if *chat_input_active && *chat_input_cursor > 0 {
                let pos = *chat_input_cursor;
                // 找到光标前一个 char 的起始 byte 位置
                let prev_start = chat_input_text
                    .get(..pos)
                    .unwrap_or("")
                    .char_indices()
                    .last()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                chat_input_text.replace_range(prev_start..pos, "");
                *chat_input_cursor = prev_start;
                return true;
            }
            false
        })
    }

    /// 移动 Type something 输入框光标，delta 为 char 数偏移（负数向左、正数向右）。
    pub(super) fn move_ask_user_chat_cursor(&mut self, delta: isize) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                chat_input_active,
                chat_input_text,
                chat_input_cursor,
                ..
            } = item
            else {
                return false;
            };
            if *chat_input_active {
                let pos = *chat_input_cursor;
                let text_len = chat_input_text.len();
                let target = if delta < 0 {
                    // 向左回退 |delta| 个 char
                    let back = (-delta) as usize;
                    let bytes_before = chat_input_text.get(..pos).unwrap_or("");
                    let new_byte_pos = bytes_before
                        .char_indices()
                        .rev()
                        .nth(back.saturating_sub(1))
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    new_byte_pos
                } else if delta > 0 {
                    // 向右前进 delta 个 char
                    let bytes_after = chat_input_text.get(pos..).unwrap_or("");
                    let new_byte_pos = bytes_after
                        .char_indices()
                        .nth(delta as usize)
                        .map(|(i, _)| pos + i)
                        .unwrap_or(text_len);
                    new_byte_pos
                } else {
                    pos
                };
                if target != *chat_input_cursor {
                    *chat_input_cursor = target;
                    return true;
                }
            }
            false
        })
    }

    /// 将光标移到当前逻辑行的行首或行尾（以 `\n` 分界，不跨行）。
    pub(super) fn move_ask_user_chat_cursor_end(
        &mut self,
        to_end: bool,
    ) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                chat_input_active,
                chat_input_text,
                chat_input_cursor,
                ..
            } = item
            else {
                return false;
            };
            if *chat_input_active {
                let cursor = (*chat_input_cursor).min(chat_input_text.len());
                let target = if to_end {
                    chat_input_text[cursor..]
                        .find('\n')
                        .map(|idx| cursor + idx)
                        .unwrap_or(chat_input_text.len())
                } else {
                    chat_input_text[..cursor]
                        .rfind('\n')
                        .map(|idx| idx + 1)
                        .unwrap_or(0)
                };
                if target != *chat_input_cursor {
                    *chat_input_cursor = target;
                    return true;
                }
            }
            false
        })
    }

    /// 删除光标前一个单词（按 char 边界 + 空白）。
    pub(super) fn delete_ask_user_chat_word(&mut self) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                chat_input_active,
                chat_input_text,
                chat_input_cursor,
                ..
            } = item
            else {
                return false;
            };
            if *chat_input_active && *chat_input_cursor > 0 {
                let pos = *chat_input_cursor;
                let bytes = chat_input_text.as_bytes();
                let mut start = pos;
                // 跳过紧邻光标的空白
                while start > 0 && bytes[start - 1].is_ascii_whitespace() {
                    start -= 1;
                }
                // 回退一个非空白词
                while start > 0 && !bytes[start - 1].is_ascii_whitespace() {
                    start -= 1;
                }
                if start < pos {
                    chat_input_text.replace_range(start..pos, "");
                    *chat_input_cursor = start;
                    return true;
                }
            }
            false
        })
    }

    /// 获取 Type something 输入框文本。
    pub fn ask_user_chat_text(&self) -> Option<String> {
        self.timeline.items().iter().find_map(|item| {
            if let OutputTimelineItem::AskUserBatch {
                completion: AskUserCompletion::Active,
                chat_input_active: true,
                chat_input_text,
                ..
            } = item
            {
                Some(chat_input_text.clone())
            } else {
                None
            }
        })
    }

    /// 更新确认页导航光标（范围 0..=N+1）。
    pub(super) fn set_ask_user_confirm_cursor(&mut self, cursor: usize) -> Vec<ConversationChange> {
        self.apply_ask_user_batch_update(|item| {
            let OutputTimelineItem::AskUserBatch {
                slots,
                confirm_cursor,
                ..
            } = item
            else {
                return false;
            };
            let max = slots.len() + 1; // N 个问题项 + 提交 + 取消
            *confirm_cursor = cursor.min(max);
            true
        })
    }

    /// 标记 Ask 回答正在等待 Runtime 接受。
    pub(super) fn confirm_ask_user_batch(&mut self) -> Vec<ConversationChange> {
        self.set_ask_user_completion_for_active(AskUserCompletion::ReplyPending)
    }

    pub(super) fn set_ask_user_completion_for_request(
        &mut self,
        request_id: &UiInteractionRequestId,
        completion: AskUserCompletion,
    ) -> Vec<ConversationChange> {
        let id = self
            .timeline
            .update_first_matching(
                |item| {
                    matches!(
                        item,
                        OutputTimelineItem::AskUserBatch {
                            request_id: Some(batch_request_id),
                            ..
                        } if batch_request_id == request_id
                    )
                },
                |item| {
                    let OutputTimelineItem::AskUserBatch {
                        id,
                        completion: current,
                        slots,
                        selections,
                        selected,
                        chat_input_active,
                        chat_input_text,
                        chat_input_cursor,
                        ..
                    } = item
                    else {
                        return None;
                    };
                    if matches!(
                        completion,
                        AskUserCompletion::Answered | AskUserCompletion::Cancelled
                    ) {
                        selections.clear();
                        selected.clear();
                        *chat_input_active = false;
                        chat_input_text.clear();
                        *chat_input_cursor = 0;
                        if completion == AskUserCompletion::Cancelled {
                            for slot in slots {
                                slot.answer = None;
                            }
                        }
                    } else if *current == AskUserCompletion::ReplyPending
                        && completion.is_interactive()
                    {
                        if let [only] = slots.as_mut_slice() {
                            only.answer = None;
                        }
                    }
                    *current = completion;
                    Some(id.clone())
                },
            )
            .flatten();
        id.map_or_else(Vec::new, |id| {
            vec![
                ConversationChange::AskUserUpdated { id },
                ConversationChange::OutputDirty,
            ]
        })
    }

    pub(super) fn set_ask_user_completion_for_active(
        &mut self,
        completion: AskUserCompletion,
    ) -> Vec<ConversationChange> {
        let id = self
            .timeline
            .update_first_matching(
                |item| {
                    matches!(
                        item,
                        OutputTimelineItem::AskUserBatch {
                            completion: current,
                            ..
                        } if current.is_interactive()
                    )
                },
                |item| {
                    let OutputTimelineItem::AskUserBatch {
                        id,
                        completion: current,
                        ..
                    } = item
                    else {
                        return None;
                    };
                    *current = completion;
                    Some(id.clone())
                },
            )
            .flatten();
        id.map_or_else(Vec::new, |id| {
            vec![
                ConversationChange::AskUserUpdated { id },
                ConversationChange::OutputDirty,
            ]
        })
    }

    /// 标记 Ask 取消正在等待 Runtime 接受。
    pub(super) fn dismiss_ask_user_batch(&mut self) -> Vec<ConversationChange> {
        self.set_ask_user_completion_for_active(AskUserCompletion::CancelPending)
    }

    /// 追加一个仅用于历史展示的已完成 AskUserBatch。
    /// 历史块不对应当前可回复 Interaction，因此不保存 request identity。
    pub(crate) fn restore_answered_ask_user_batch(
        &mut self,
        slots: Vec<AskUserSlot>,
    ) -> Vec<ConversationChange> {
        if slots.is_empty() {
            return Vec::new();
        }
        let id = ask_user_block_id(&slots);
        self.timeline
            .push(super::ask_user_history::answered_item(id.clone(), slots));
        vec![
            ConversationChange::AskUserShown { id },
            ConversationChange::OutputDirty,
        ]
    }

    fn ask_user_updated(&mut self) -> Vec<ConversationChange> {
        let id = self
            .timeline
            .items()
            .iter()
            .find_map(|item| match item {
                OutputTimelineItem::AskUserBatch {
                    id,
                    completion: AskUserCompletion::Active,
                    ..
                } => Some(id.clone()),
                _ => None,
            })
            .unwrap_or_else(|| "ask-user-empty".to_string());
        vec![
            ConversationChange::AskUserUpdated { id },
            ConversationChange::OutputDirty,
        ]
    }

    fn update_active_ask_user_batch<R>(
        &mut self,
        update: impl FnOnce(&mut OutputTimelineItem) -> R,
    ) -> Option<R> {
        self.timeline.update_first_matching(
            |item| {
                matches!(
                    item,
                    OutputTimelineItem::AskUserBatch {
                        completion: AskUserCompletion::Active,
                        ..
                    }
                )
            },
            update,
        )
    }

    fn apply_ask_user_batch_update(
        &mut self,
        update: impl FnOnce(&mut OutputTimelineItem) -> bool,
    ) -> Vec<ConversationChange> {
        if self.update_active_ask_user_batch(update) == Some(true) {
            self.ask_user_updated()
        } else {
            Vec::new()
        }
    }

    /// 移除当前未完成的 AskUserBatch 块，返回是否实际移除。
    fn remove_active_ask_user_block(&mut self) -> bool {
        let before = self.timeline.items().len();
        self.timeline.retain(|item| {
            !matches!(
                item,
                OutputTimelineItem::AskUserBatch {
                    completion: AskUserCompletion::Active,
                    ..
                }
            )
        });
        before != self.timeline.items().len()
    }
}

#[cfg(test)]
#[path = "ask_user_tests.rs"]
mod tests;
