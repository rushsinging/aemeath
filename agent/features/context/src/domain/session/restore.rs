//! Canonical Session 恢复投影。

use super::envelope::RestoreStepSource;
use super::message_integrity::{check_message_integrity, deep_clean_messages, sanitize_messages};
use crate::domain::session::CanonicalSession;
use crate::domain::{ToolCallReceiptData, ToolCallState};
use std::sync::Arc;

use share::message::{ContentBlock, Message, Role};

#[derive(Debug, Clone)]
pub struct SessionRestoreStepData {
    pub run_id: String,
    pub step_id: String,
    pub message_segments: Vec<Arc<[Message]>>,
    /// 只在本步内以 tool_use id 查询，不向模型消息注入归档信息。
    pub agent_sub_sessions: std::collections::BTreeMap<String, String>,
    pub finalize_cause: Option<crate::domain::FinalizeCause>,
    pub duration_ms: Option<u64>,
}

impl SessionRestoreStepData {
    pub fn messages(&self) -> impl Iterator<Item = &Message> {
        self.message_segments
            .iter()
            .flat_map(|segment| segment.iter())
    }
}

/// 恢复结果（领域形态，含 message_segments 保真；对外视图由消费边界映射）。
#[derive(Debug, Clone)]
pub struct SessionRestore {
    pub session_id: String,
    pub display_history: Option<crate::domain::session::DisplayHistoryStepIndexData>,
    pub active_messages: Vec<Message>,
    pub display_steps: Vec<SessionRestoreStepData>,
    pub compacted: bool,
    pub created_at: String,
    pub trimmed: usize,
    pub repaired: usize,
}

impl SessionRestore {
    pub fn active_from_canonical(session: &CanonicalSession) -> Self {
        let (active_steps, active_trimmed, active_repaired) =
            clean_steps(session.restore_steps_from_marker());
        let active_messages = active_steps
            .iter()
            .flat_map(SessionRestoreStepData::messages)
            .cloned()
            .collect();
        Self {
            session_id: session.id.clone(),
            display_history: None,
            active_messages,
            display_steps: Vec::new(),
            compacted: session.compact.is_some(),
            created_at: session.created_at.clone(),
            trimmed: active_trimmed,
            repaired: active_repaired,
        }
    }

    /// 附带展示索引（resume 协议在 load 后回填）。
    pub fn with_display_history(
        mut self,
        index: crate::domain::session::DisplayHistoryStepIndexData,
    ) -> Self {
        self.display_history = Some(index);
        self
    }

    pub fn from_canonical(session: &CanonicalSession) -> Self {
        let (active_steps, active_trimmed, active_repaired) =
            clean_steps(session.restore_steps_from_marker());
        let (display_steps, _, _) = clean_steps(session.all_restore_steps());
        let active_messages = active_steps
            .iter()
            .flat_map(SessionRestoreStepData::messages)
            .cloned()
            .collect();
        Self {
            session_id: session.id.clone(),
            display_history: None,
            active_messages,
            display_steps,
            compacted: session.compact.is_some(),
            created_at: session.created_at.clone(),
            trimmed: active_trimmed,
            repaired: active_repaired,
        }
    }
}

pub(super) fn agent_sub_sessions<'a>(
    receipts: &[ToolCallReceiptData],
    messages: impl Iterator<Item = &'a Message>,
) -> std::collections::BTreeMap<String, String> {
    let mut links = std::collections::BTreeMap::new();
    let mut seen = std::collections::BTreeSet::new();
    for receipt in receipts {
        let id = crate::domain::tool_receipt::effective_call_id(&receipt.identity);
        if !seen.insert(id) {
            // 同一步内多个调用共用 id 时，任何一个都不能作为可靠的历史下钻入口。
            links.remove(id);
        } else if receipt.identity.agent && receipt.identity.tool_name == "Agent" && !id.is_empty()
        {
            if let Some(child) = &receipt.sub_session_id {
                links.insert(id.to_owned(), child.to_string());
            }
        }
    }
    if links.is_empty() {
        return links;
    }
    // 调用和回执必须一一对应。中断可能让同 ID 的多次调用只留下一份回执。
    let mut calls = std::collections::BTreeMap::new();
    for block in messages
        .filter(|message| message.role == Role::Assistant)
        .flat_map(|message| &message.content)
    {
        if let ContentBlock::ToolUse { id, name, .. } = block {
            if links.contains_key(id.as_str()) {
                calls
                    .entry(id.as_str())
                    .and_modify(|unique| *unique = false)
                    .or_insert(name == "Agent");
            }
        }
    }
    links.retain(|id, _| calls.get(id.as_str()) == Some(&true));
    links
}

fn clean_steps(raw_steps: Vec<RestoreStepSource>) -> (Vec<SessionRestoreStepData>, usize, usize) {
    let mut steps = Vec::with_capacity(raw_steps.len());
    let mut trimmed = 0;
    let mut repaired = 0;
    for RestoreStepSource {
        cursor,
        message_segments,
        tool_receipts,
        finalize_cause,
        duration_ms,
    } in raw_steps
    {
        // 清理可能合并消息或移除残缺调用，先从原始步骤判断是否存在歧义。
        let agent_sub_sessions = agent_sub_sessions(
            &tool_receipts,
            message_segments.iter().flat_map(|segment| segment.iter()),
        );
        let had_unfinished_receipts = has_unfinished_receipts(&tool_receipts);
        let needs_integrity_repair = message_segments_need_repair(&message_segments);
        let finalize_cause = finalize_cause.or_else(|| {
            had_unfinished_receipts.then_some(crate::domain::FinalizeCause::RunTerminated)
        });
        if !had_unfinished_receipts && !needs_integrity_repair {
            if !message_segments.iter().all(|segment| segment.is_empty()) {
                steps.push(SessionRestoreStepData {
                    run_id: cursor.run_id,
                    step_id: cursor.step_id,
                    agent_sub_sessions,
                    message_segments,
                    finalize_cause,
                    duration_ms,
                });
            }
            continue;
        }

        let mut messages = message_segments
            .iter()
            .flat_map(|segment| segment.iter().cloned())
            .collect::<Vec<_>>();
        project_unfinished_tool_results(&mut messages, &tool_receipts);
        let before = messages.len();
        sanitize_messages(&mut messages);
        trimmed += before.saturating_sub(messages.len());
        if check_message_integrity(&messages).has_issues() {
            repaired += deep_clean_messages(&mut messages);
        }
        if !messages.is_empty() {
            steps.push(SessionRestoreStepData {
                run_id: cursor.run_id,
                step_id: cursor.step_id,
                agent_sub_sessions,
                message_segments: vec![messages.into()],
                finalize_cause,
                duration_ms,
            });
        }
    }
    (steps, trimmed, repaired)
}

fn message_segments_need_repair(message_segments: &[Arc<[Message]>]) -> bool {
    let mut previous_role = None;
    let mut tool_use_ids = std::collections::HashSet::new();
    let mut tool_result_ids = std::collections::HashSet::new();
    for message in message_segments.iter().flat_map(|segment| segment.iter()) {
        if previous_role
            .as_ref()
            .is_some_and(|role| role == &message.role)
        {
            return true;
        }
        previous_role = Some(message.role.clone());
        tool_use_ids.extend(message.tool_use_ids().into_iter().map(str::to_string));
        tool_result_ids.extend(message.tool_result_ids().into_iter().map(str::to_string));
    }
    tool_result_ids
        .iter()
        .any(|tool_result_id| !tool_use_ids.contains(tool_result_id))
        || tool_use_ids
            .iter()
            .any(|tool_use_id| !tool_result_ids.contains(tool_use_id))
}

fn has_unfinished_receipts(receipts: &[ToolCallReceiptData]) -> bool {
    receipts.iter().any(|receipt| {
        matches!(
            receipt.state,
            ToolCallState::Pending
                | ToolCallState::Running
                // #252：转后台进程在 resume 时必然失效（执行体随原进程消亡）。
                | ToolCallState::Backgrounded
        )
    })
}

fn project_unfinished_tool_results(messages: &mut Vec<Message>, receipts: &[ToolCallReceiptData]) {
    let unresolved: Vec<&ToolCallReceiptData> = receipts
        .iter()
        .filter(|receipt| {
            matches!(
                receipt.state,
                ToolCallState::Pending | ToolCallState::Running | ToolCallState::Backgrounded
            )
        })
        .filter(|receipt| {
            let call_id = provider_call_id(receipt);
            !messages.iter().any(|message| {
                message
                    .tool_result_ids()
                    .into_iter()
                    .any(|id| id == call_id)
            })
        })
        .collect();
    if unresolved.is_empty() {
        return;
    }

    let missing_tool_uses: Vec<ContentBlock> = unresolved
        .iter()
        .filter(|receipt| {
            let call_id = provider_call_id(receipt);
            !messages
                .iter()
                .any(|message| message.tool_use_ids().into_iter().any(|id| id == call_id))
        })
        .map(|receipt| ContentBlock::ToolUse {
            id: provider_call_id(receipt).to_string(),
            name: receipt.identity.tool_name.clone(),
            input: restored_tool_input(receipt),
        })
        .collect();
    if !missing_tool_uses.is_empty() {
        messages.push(Message {
            role: Role::Assistant,
            content: missing_tool_uses,
            metadata: None,
        });
    }

    let blocks = unresolved
        .into_iter()
        .map(|receipt| {
            let call_id = provider_call_id(receipt).to_string();
            // #252：Backgrounded 语义独立——后台进程随会话进程退出失效
            // （执行体消亡、无清理确认问题），与取消不确定（Pending/Running）区分。
            let (outcome, message, text) = if matches!(receipt.state, ToolCallState::Backgrounded) {
                (
                    "BackgroundProcessInvalidated",
                    "background process was lost with the session process;                      inspect side effects via the workspace if relevant",
                    "Background process was lost with the session process.",
                )
            } else {
                (
                    "CancellationUnconfirmed",
                    "tool execution was interrupted; cleanup could not be confirmed",
                    "Tool execution was interrupted; cleanup could not be confirmed.",
                )
            };
            ContentBlock::ToolResult {
                tool_use_id: call_id.clone(),
                content: serde_json::json!({
                    "status": "error",
                    "outcome": outcome,
                    "message": message,
                    "unfinished_call_ids": [call_id],
                    "possible_side_effects": ["tool may still have observable side effects"]
                }),
                is_error: true,
                text: Some(text.to_string()),
            }
        })
        .collect();
    messages.push(Message {
        role: Role::User,
        content: blocks,
        metadata: None,
    });
}

fn restored_tool_input(receipt: &ToolCallReceiptData) -> serde_json::Value {
    serde_json::from_str(&receipt.input_preview)
        .ok()
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}))
}

fn provider_call_id(receipt: &ToolCallReceiptData) -> &str {
    // B3：回退规则收敛至 tool_receipt::effective_call_id 单一实现。
    crate::domain::tool_receipt::effective_call_id(&receipt.identity)
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod tests;
