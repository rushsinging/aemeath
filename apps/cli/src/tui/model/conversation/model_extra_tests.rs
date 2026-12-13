//! ConversationModel 辅助功能测试（reset、append_user_message）。

use super::change::ConversationChange;
use super::ids::{ChatId, ChatRunId, ToolCallId};
use super::model::ConversationModel;
use super::tool_call::ToolCallStatus;
use super::tool_result_payload::ToolResultPayload;
use crate::tui::model::conversation::intent::*;
use crate::tui::model::output_timeline::OutputTimelineItem;

#[test]
fn test_append_user_message_pushes_block_without_new_chat() {
    let mut model = ConversationModel::default();
    model.ensure_runtime_turn(
        crate::tui::model::conversation::ids::ChatId::new("session-1"),
        crate::tui::model::conversation::ids::ChatRunId::new("turn-1"),
    );
    model.apply(AppendUserMessage {
        text: "ask".to_string(),
    });
    let chats_before = model.chats.len();
    let active_before = model.active_chat_id.clone();

    let changes = model.apply(AppendUserMessage {
        text: "我的答复".to_string(),
    });

    // 正常路径：追加 UserMessage 块，但不新开 chat、不改 active_chat_id。
    assert_eq!(model.chats.len(), chats_before, "不应新建 chat");
    assert_eq!(
        model.active_chat_id, active_before,
        "active_chat_id 应保持不变"
    );
    assert!(changes
        .iter()
        .any(|change| matches!(change, ConversationChange::UserMessageAppended { .. })));
    assert!(model.timeline.items().iter().any(|item| matches!(
        item,
        OutputTimelineItem::UserMessage { text, .. } if text == "我的答复"
    )));
}

#[test]
fn test_append_user_message_on_empty_model_creates_block() {
    // 边界：尚无任何 chat 时也能回显（不依赖 active_chat）。
    let mut model = ConversationModel::default();
    model.apply(AppendUserMessage {
        text: "孤立回显".to_string(),
    });
    assert!(model.chats.is_empty(), "回显不应创建 chat");
    assert_eq!(model.timeline.items().len(), 1);
    assert!(model.timeline.items().iter().any(|item| matches!(
        item,
        OutputTimelineItem::UserMessage { text, .. } if text == "孤立回显"
    )));
}

#[test]
fn test_append_user_message_empty_text_still_creates_block() {
    // 错误/边界：空文本仍创建一个 UserMessage 块（渲染层负责显示 "> "）。
    let mut model = ConversationModel::default();
    let changes = model.apply(AppendUserMessage {
        text: String::new(),
    });
    assert_eq!(model.timeline.items().len(), 1);
    assert!(changes
        .iter()
        .any(|change| matches!(change, ConversationChange::OutputDirty)));
}

#[test]
fn test_conversation_reset_clears_all_blocks() {
    let mut model = ConversationModel::default();
    model.apply(
        crate::tui::model::conversation::intent::ConversationIntent::StartChat(
            crate::tui::model::conversation::intent::StartChat {
                submission: "hello".to_string(),
            },
        ),
    );
    model.apply(AppendSystemMessage {
        text: "note".to_string(),
    });
    assert!(!model.timeline.items().is_empty());
    assert!(model.active_chat_id.is_some());

    model.reset();

    assert!(model.timeline.items().is_empty());
    assert!(model.chats.is_empty());
    assert!(model.active_chat_id.is_none());
    assert!(model.queued_submissions.is_empty());
}

#[test]
fn test_conversation_reset_on_empty_is_noop() {
    let mut model = ConversationModel::default();
    model.reset();
    assert!(model.timeline.items().is_empty());
    assert!(model.active_chat_id.is_none());
}

#[test]
fn test_runtime_tool_event_creates_chat_from_runtime_context_without_active_chat() {
    let mut model = ConversationModel::default();

    let runtime_chat_id = ChatId::new("runtime-chat-1");
    let runtime_run_id = ChatRunId::new("runtime-turn-1");
    let expected_chat_id = runtime_chat_id.clone();
    let expected_run_id = runtime_run_id.clone();
    let expected_tool_id = ToolCallId::new("tool-1");
    model.ensure_runtime_turn(runtime_chat_id.clone(), runtime_run_id.clone());
    let changes = model.apply(ToolCallStart {
        chat_id: runtime_chat_id.clone(),
        run_id: runtime_run_id.clone(),
        id: ToolCallId::new("tool-1"),
        provider_id: None,
        name: "Bash".to_string(),
        index: 0,
    });
    model.apply(ToolCallUpdate {
        chat_id: runtime_chat_id,
        run_id: runtime_run_id,
        id: ToolCallId::new("tool-1"),
        provider_id: None,
        name: "Bash".to_string(),
        index: 0,
        arguments: Some(r#"{"command":"pwd"}"#.to_string()),
        status: ToolCallStatus::Ready,
    });

    assert!(model.active_chat_id.is_none());
    assert!(changes
        .iter()
        .any(|change| matches!(change, ConversationChange::ToolCallObserved { name, .. } if name == "Bash")));
    let tool_call = model
        .chats
        .iter()
        .find(|chat| chat.id == expected_chat_id)
        .and_then(|chat| chat.runs.iter().find(|turn| turn.id == expected_run_id))
        .and_then(|turn| {
            turn.tool_calls
                .iter()
                .find(|call| call.id.as_ref() == Some(&expected_tool_id))
        })
        .expect("tool call should exist");
    assert_eq!(tool_call.name, "Bash");
    assert!(tool_call.args_preview.contains("pwd"));
    assert!(model.timeline.items().iter().any(|item| matches!(
        item,
        OutputTimelineItem::ToolCall { reference }
            if reference.context.chat_id == expected_chat_id
                && reference.context.run_id == expected_run_id
                && reference.tool_call_id == expected_tool_id
    )));
}

/// A4.1 TDD：complete_tool_call 后对应 ChatRun.tool_calls[i].result 应为 Some(ToolResultPayload)
/// 且字段值正确（output / content / is_error / image_count 全部匹配）。
#[test]
fn test_tool_result_payload_stored_in_turn() {
    let mut model = ConversationModel::default();
    let chat_id = ChatId::new("chat-a41");
    let run_id = ChatRunId::new("turn-a41");
    let tool_id = ToolCallId::new("tool-a41");

    model.ensure_runtime_turn(chat_id.clone(), run_id.clone());

    // 登记 ToolCallStart
    model.apply(ToolCallStart {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        id: tool_id.clone(),
        provider_id: None,
        name: "Read".to_string(),
        index: 0,
    });

    let expected_output = "file contents here".to_string();
    let expected_content = serde_json::json!({ "text": "file contents here" });
    let expected_is_error = false;
    let expected_image_count = 0usize;

    // 登记 ToolResult
    model.apply(ToolResult {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        provider_id: "prov-a41".to_string(),
        id: tool_id.clone(),
        tool_name: "Read".to_string(),
        output: expected_output.clone(),
        content: expected_content.clone(),
        is_error: expected_is_error,
        image_count: expected_image_count,
        duration_ms: None,
    });

    // 断言：ToolCall.result 应为 Some(ToolResultPayload) 且字段正确
    let call = model
        .chats
        .iter()
        .find(|chat| chat.id == chat_id)
        .and_then(|chat| chat.runs.iter().find(|turn| turn.id == run_id))
        .and_then(|turn| {
            turn.tool_calls
                .iter()
                .find(|c| c.id.as_ref() == Some(&tool_id))
        })
        .expect("tool call should exist after complete_tool_call");

    let expected_payload = ToolResultPayload::new(
        expected_output,
        expected_content,
        expected_is_error,
        expected_image_count,
    );
    assert_eq!(
        call.result,
        Some(expected_payload),
        "tool_calls[i].result 应为 Some(ToolResultPayload) 且字段正确"
    );
}

// issue #646：update_agent_meta 测试
fn setup_turn_with_agent_tool() -> (ConversationModel, ChatId, ChatRunId, ToolCallId) {
    let mut model = ConversationModel::default();
    let chat_id = ChatId::new("chat-meta");
    let run_id = ChatRunId::new("turn-meta");
    let tool_id = ToolCallId::new("tool-meta");

    model.ensure_runtime_turn(chat_id.clone(), run_id.clone());
    model.apply(ToolCallStart {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        id: tool_id.clone(),
        provider_id: None,
        name: "Agent".to_string(),
        index: 0,
    });
    (model, chat_id, run_id, tool_id)
}

fn find_tool_call<'a>(
    model: &'a ConversationModel,
    chat_id: &ChatId,
    run_id: &ChatRunId,
    tool_id: &ToolCallId,
) -> Option<&'a super::tool_call::ToolCall> {
    model
        .chats
        .iter()
        .filter(|ch| ch.id == *chat_id)
        .flat_map(|ch| ch.runs.iter())
        .filter(|t| t.id == *run_id)
        .flat_map(|t| t.tool_calls.iter())
        .find(|c| {
            c.id.as_ref()
                .is_some_and(|id| id.as_ref() == tool_id.to_string())
        })
}

#[test]
fn tool_call_lookup_matches_full_runtime_identity() {
    let (model, chat_id, run_id, tool_id) = setup_turn_with_agent_tool();

    let found = model.tool_call(&chat_id, &run_id, &tool_id);

    assert_eq!(found.and_then(|call| call.id.as_ref()), Some(&tool_id));
    assert!(model
        .tool_call(&chat_id, &ChatRunId::new("other-turn"), &tool_id)
        .is_none());
    assert!(model
        .tool_call(&ChatId::new("other-chat"), &run_id, &tool_id)
        .is_none());
}

#[test]
fn test_update_agent_meta_writes_role_and_model() {
    let (mut model, chat_id, run_id, tool_id) = setup_turn_with_agent_tool();

    let changes = model.apply(UpdateAgentMeta {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        tool_id: tool_id.clone(),
        role: Some("coder".to_string()),
        model: "Zhipu/glm-5.2".to_string(),
        sub_session_id: String::new(),
    });

    // 应该触发 AgentMetaUpdated + OutputDirty
    assert!(
        changes
            .iter()
            .any(|c| matches!(c, ConversationChange::AgentMetaUpdated { .. })),
        "should emit AgentMetaUpdated"
    );

    // 验证写入
    let call = find_tool_call(&model, &chat_id, &run_id, &tool_id).expect("tool call should exist");
    let meta = call.agent_meta.as_ref().expect("agent_meta should be set");
    assert_eq!(meta.role.as_deref(), Some("coder"));
    assert_eq!(meta.model, "Zhipu/glm-5.2");
}

#[test]
fn test_update_agent_meta_without_role() {
    let (mut model, chat_id, run_id, tool_id) = setup_turn_with_agent_tool();

    model.apply(UpdateAgentMeta {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        tool_id: tool_id.clone(),
        role: None,
        model: "fallback-model".to_string(),
        sub_session_id: String::new(),
    });

    let call = find_tool_call(&model, &chat_id, &run_id, &tool_id).expect("tool call should exist");
    let meta = call.agent_meta.as_ref().expect("agent_meta should be set");
    assert!(meta.role.is_none());
    assert_eq!(meta.model, "fallback-model");
}

#[test]
fn test_update_agent_meta_does_not_overwrite_existing() {
    let (mut model, chat_id, run_id, tool_id) = setup_turn_with_agent_tool();

    // 第一次写入
    model.apply(UpdateAgentMeta {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        tool_id: tool_id.clone(),
        role: Some("coder".to_string()),
        model: "Zhipu/glm-5.2".to_string(),
        sub_session_id: String::new(),
    });

    // 第二次写入（不同值）——应该被忽略
    let changes = model.apply(UpdateAgentMeta {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        tool_id: tool_id.clone(),
        role: Some("reviewer".to_string()),
        model: "Other/model".to_string(),
        sub_session_id: String::new(),
    });

    // 不应再触发 AgentMetaUpdated
    assert!(
        !changes
            .iter()
            .any(|c| matches!(c, ConversationChange::AgentMetaUpdated { .. })),
        "should not emit AgentMetaUpdated when meta already set"
    );

    // 值应保持第一次的
    let call = find_tool_call(&model, &chat_id, &run_id, &tool_id).expect("tool call should exist");
    let meta = call.agent_meta.as_ref().expect("agent_meta should be set");
    assert_eq!(meta.role.as_deref(), Some("coder"));
    assert_eq!(meta.model, "Zhipu/glm-5.2");
}

#[test]
fn test_update_agent_meta_unknown_tool_id_is_noop() {
    let (mut model, chat_id, run_id, _tool_id) = setup_turn_with_agent_tool();
    let unknown_tool_id = ToolCallId::new("nonexistent");

    let changes = model.apply(UpdateAgentMeta {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        tool_id: unknown_tool_id,
        role: Some("coder".to_string()),
        model: "X".to_string(),
        sub_session_id: String::new(),
    });

    // 不应触发任何 change
    assert!(
        changes.is_empty(),
        "should emit no changes for unknown tool_id"
    );
}
