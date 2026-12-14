//! canonical 原文只读访问（#2160 §15.9 / `workflow_fetch_trace` 的生产实现）。
//!
//! 路线 1：按 `EvidenceLocator` 直接从 canonical 会话存档读取 step 成员，
//! **不导入也不导出明文**——原文只在 Tool 结果里返回给 LLM。
//!
//! 边界：
//! - 只读；不修改存档，不触发写回；
//! - 只解析当前项目身份下的 session（跨项目按 `Unavailable` 明确报错）；
//! - 分页与单条预算由 tools 侧统一裁剪并显式标记 `truncated`。

use std::sync::Arc;

use async_trait::async_trait;
use context::{CanonicalSession, CommittedRunStep, SessionManagementPort};
use share::message::{ContentBlock, Message};
use workflow::{
    TraceContentError, TraceContentPage, TraceContentQuery, TraceMessageData,
    WorkflowTraceContentPort,
};

/// 基于 canonical session 存档的原文读取实现。
pub struct CanonicalTraceContent {
    session_management: Arc<dyn SessionManagementPort>,
    project: share::session_types::ProjectIdentityData,
}

impl CanonicalTraceContent {
    pub fn new(
        session_management: Arc<dyn SessionManagementPort>,
        project: share::session_types::ProjectIdentityData,
    ) -> Self {
        Self {
            session_management,
            project,
        }
    }

    fn resolve_step<'a>(
        session: &'a CanonicalSession,
        run_id: &str,
        step_id: &str,
    ) -> Option<&'a CommittedRunStep> {
        session
            .run_slices
            .slices()
            .iter()
            .find(|slice| slice.run_id == run_id)?
            .steps
            .iter()
            .find(|step| step.step_id == step_id)
    }
}

/// 把一条消息渲染为可读文本（thinking / tool_use / tool_result 都带标签，
/// 便于 LLM 分辨这是过程而非结论）。
fn message_text(message: &Message) -> String {
    let mut parts: Vec<String> = Vec::new();
    for block in &message.content {
        match block {
            ContentBlock::Text { text } => parts.push(text.clone()),
            ContentBlock::Thinking { thinking, .. } => {
                if !thinking.trim().is_empty() {
                    parts.push(format!("[thinking] {thinking}"));
                }
            }
            ContentBlock::ToolUse { name, input, .. } => {
                parts.push(format!("[tool_use] {name} {input}"));
            }
            ContentBlock::ToolResult {
                text: Some(text), ..
            } => parts.push(format!("[tool_result] {text}")),
            ContentBlock::ToolResult { content, .. } => {
                parts.push(format!("[tool_result] {content}"));
            }
            ContentBlock::Image { .. } => parts.push("[image]".to_owned()),
            ContentBlock::Reminder { body, .. } => parts.push(format!("[reminder] {body}")),
        }
    }
    parts.join("\n")
}

fn role_label(message: &Message) -> String {
    match message.role {
        share::message::Role::User => "user",
        share::message::Role::Assistant => "assistant",
    }
    .to_owned()
}

/// 对单条消息应用续读字节偏移；偏移必须落在 UTF-8 边界内。
fn apply_message_offset(
    message: &mut TraceMessageData,
    offset: u32,
    locator: &workflow::EvidenceLocator,
) -> Result<(), TraceContentError> {
    let start = offset as usize;
    if start > message.text.len() || !message.text.is_char_boundary(start) {
        return Err(TraceContentError::LocatorMalformed(format!(
            "{}/{}/{} message {}: byte offset {offset} is out of range or not a UTF-8 boundary",
            locator.session_id, locator.run_id, locator.step_id, message.index
        )));
    }
    if start > 0 {
        message.text = message.text[start..].to_owned();
    }
    Ok(())
}

/// 从已加载的 canonical session 里解析出请求的页（纯函数，便于单测）。
pub(crate) fn fetch_from_session(
    session: &CanonicalSession,
    query: &TraceContentQuery,
) -> Result<TraceContentPage, TraceContentError> {
    {
        let session_id = query.locator.session_id.to_string();
        let run_id = query.locator.run_id.to_string();
        let step_id = query.locator.step_id.to_string();
        let Some(step) = CanonicalTraceContent::resolve_step(session, &run_id, &step_id) else {
            return Err(TraceContentError::LocatorNotFound(format!(
                "{session_id}/{run_id}/{step_id}"
            )));
        };

        // 消息顺序 = 本 step 接收的输入 + 产出；index 是这条序列的下标。
        let mut messages: Vec<TraceMessageData> = Vec::new();
        let mut push = |message: &Message, index: u32| {
            messages.push(TraceMessageData {
                index,
                role: role_label(message),
                text: message_text(message),
            });
        };
        let mut index = 0u32;
        if let Some(input) = &step.accepted_input {
            for message in input.messages.iter() {
                push(message, index);
                index += 1;
            }
        }
        if let Some(outcome) = &step.outcome {
            for message in outcome.messages.iter() {
                push(message, index);
                index += 1;
            }
        }
        let total = messages.len() as u32;
        if messages.is_empty() {
            return Err(TraceContentError::LocatorNotFound(format!(
                "{session_id}/{run_id}/{step_id}: no committed messages"
            )));
        }

        // 单条模式：取该 index 一条。
        if let Some(wanted) = query.index {
            let Some(mut message) = messages.into_iter().find(|item| item.index == wanted) else {
                return Err(TraceContentError::LocatorNotFound(format!(
                    "{session_id}/{run_id}/{step_id}: message index {wanted} out of range (total {total})"
                )));
            };
            if let Some(offset) = query.message_offset {
                apply_message_offset(&mut message, offset, &query.locator)?;
            }
            return Ok(TraceContentPage {
                messages: vec![message],
                total,
                truncated: false,
                next_page: None,
            });
        }

        // 分页模式：`page` 实际是起始消息下标（不是页码）。tools 侧按字节
        // 预算截断后可用真实消费位置续读，避免固定 20 条分页跳读漏内容。
        const PAGE_SIZE: u32 = 20;
        let start = query.page.unwrap_or(0);
        let mut page_messages: Vec<TraceMessageData> = messages
            .into_iter()
            .skip(start as usize)
            .take(PAGE_SIZE as usize)
            .collect();
        if page_messages.is_empty() {
            return Err(TraceContentError::LocatorNotFound(format!(
                "{session_id}/{run_id}/{step_id}: page {start} out of range (total {total})"
            )));
        }
        if let (Some(first), Some(offset)) = (page_messages.first_mut(), query.message_offset) {
            apply_message_offset(first, offset, &query.locator)?;
        }
        let next_page = if start + (page_messages.len() as u32) < total {
            Some(start + page_messages.len() as u32)
        } else {
            None
        };
        Ok(TraceContentPage {
            messages: page_messages,
            total,
            truncated: next_page.is_some(),
            next_page,
        })
    }
}

#[async_trait]
impl WorkflowTraceContentPort for CanonicalTraceContent {
    async fn fetch(&self, query: TraceContentQuery) -> Result<TraceContentPage, TraceContentError> {
        let session_id = query.locator.session_id.to_string();
        let session = match self
            .session_management
            .load_for_project(&session_id, &self.project)
            .await
        {
            Ok(session) => session,
            Err(context::SessionManagementError::NotFound(_)) => self
                .session_management
                .load_subrun_for_project(&session_id, &self.project)
                .await
                .map_err(|error| match error {
                    context::SessionManagementError::NotFound(_) => TraceContentError::Cleaned(
                        format!("{session_id}: canonical source was cleaned"),
                    ),
                    other => TraceContentError::Unavailable(format!("{session_id}: {other}")),
                })?,
            Err(error) => {
                return Err(TraceContentError::Unavailable(format!(
                    "{session_id}: {error}"
                )))
            }
        };
        fetch_from_session(&session, &query)
    }
}

#[cfg(test)]
#[path = "workflow_trace_content_tests.rs"]
mod tests;
