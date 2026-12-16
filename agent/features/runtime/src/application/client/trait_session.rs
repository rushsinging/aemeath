//! session 相关方法实际逻辑。

use sdk::{DisplayHistoryWindowRequest, SdkError, SessionItemList};

use super::accessors::AgentClientImpl;
use super::mapping;

pub(super) async fn load_display_history_window_impl(
    me: &AgentClientImpl,
    request: DisplayHistoryWindowRequest,
) -> Result<sdk::DisplayHistoryWindow, SdkError> {
    let session_management = me.inner.shell.session_management.clone();
    let project = me.inner.shell.session_switch.project_identity();
    let window = me
        .inner
        .shell
        .session_switch
        .with_shared(async move {
            session_management
                .load_display_history_steps(
                    &request.session_id,
                    &project,
                    request.generation_revision,
                    &request.member_names,
                )
                .await
        })
        .await
        .map_err(|error| SdkError::Session(error.to_string()))?
        .map_err(|error| SdkError::Session(error.to_string()))?;
    Ok(mapping::display_history_window_to_sdk(window))
}

pub(super) async fn load_subrun_history_impl(
    me: &AgentClientImpl,
    sub_run_id: &str,
) -> Result<sdk::SubRunHistoryView, SdkError> {
    let session_management = me.inner.shell.session_management.clone();
    let project = me.inner.shell.session_switch.project_identity();
    let session = me
        .inner
        .shell
        .session_switch
        .with_shared(async move {
            let child = session_management
                .load_subrun_for_project(sub_run_id, &project)
                .await?;
            if child.metadata.parent_session_id.as_deref() != Some(me.session_id().as_str()) {
                return Err(context::SessionManagementError::ProjectMismatch(
                    sub_run_id.to_owned(),
                ));
            }
            Ok(child)
        })
        .await
        .map_err(|error| SdkError::Session(error.to_string()))?
        .map_err(|error| SdkError::Session(error.to_string()))?;
    let messages = session
        .structured_messages()
        .into_iter()
        .filter_map(subrun_message_view)
        .collect();
    Ok(sdk::SubRunHistoryView {
        session_id: sub_run_id.to_owned(),
        messages,
    })
}

fn subrun_message_view(message: share::message::Message) -> Option<sdk::SubRunHistoryMessageView> {
    let role = match message.role {
        share::message::Role::User => "user",
        share::message::Role::Assistant => "assistant",
    }
    .to_owned();
    let mut parts = Vec::new();
    for block in message.content {
        match block {
            share::message::ContentBlock::Text { text } if !text.trim().is_empty() => {
                parts.push(text)
            }
            share::message::ContentBlock::Thinking { thinking, .. }
                if !thinking.trim().is_empty() =>
            {
                parts.push(format!("[thinking] {thinking}"));
            }
            share::message::ContentBlock::ToolUse { name, input, .. } => {
                parts.push(format!("[tool_use] {name} {input}"));
            }
            share::message::ContentBlock::ToolResult { text, content, .. } => {
                parts.push(format!(
                    "[tool_result] {}",
                    text.unwrap_or_else(|| content.to_string())
                ));
            }
            share::message::ContentBlock::Image { .. } => parts.push("[image]".to_owned()),
            share::message::ContentBlock::Reminder { body, .. } => {
                parts.push(format!("[reminder] {body}"))
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(sdk::SubRunHistoryMessageView {
        role,
        kind: "message".to_owned(),
        text: parts.join("\n"),
    })
}

pub(super) async fn list_sessions_impl(
    me: &AgentClientImpl,
) -> Result<Vec<SessionItemList>, SdkError> {
    let session_management = me.inner.shell.session_management.clone();
    let project = me.inner.shell.session_switch.project_identity();
    let sessions = me
        .inner
        .shell
        .session_switch
        .with_shared(async move { session_management.list_for_project(&project).await })
        .await
        .map_err(|error| SdkError::Session(error.to_string()))?
        .map_err(|error| SdkError::Session(error.to_string()))?;
    Ok(sessions.into_iter().collect())
}
