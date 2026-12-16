#[test]
fn drilldown_never_falls_back_past_an_unbound_live_agent() {
    let mut model = ConversationModel::default();
    let chat = super::ids::ChatId::new("chat");
    let run = super::ids::ChatRunId::new("run");
    model.ensure_runtime_turn(chat.clone(), run.clone());
    let latest = |model: &ConversationModel| {
        model.latest_sub_run_session_id(|| Some("history".into()))
    };
    assert_eq!(latest(&model).as_deref(), Some("history"));
    for (index, name, child, expected) in [
        (0, "Agent", Some("live"), Some("live")),
        (1, "Read", None, Some("live")),
        (2, "Agent", None, None),
    ] {
        let mut call = super::tool_call::ToolCall::pending(
            super::ids::ToolCallId::new(format!("call-{index}")),
            super::ids::ToolStreamKey::new(chat.clone(), run.clone(), name, index),
        );
        call.sub_session_id = child.map(str::to_owned);
        model.runtime_turn_mut(&chat, &run).unwrap().tool_calls.push(call);
        assert_eq!(latest(&model).as_deref(), expected);
    }
}

#[test]
fn test_conversation_observes_tool_lifecycle() {
    let mut model = ConversationModel::default();
    model.ensure_runtime_turn(
        crate::tui::model::conversation::ids::ChatId::new("session-1"),
        crate::tui::model::conversation::ids::ChatRunId::new("turn-1"),
    );
    model.apply(AppendUserMessage { text: "read file".to_string() });

    model.apply(ToolCallStart {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("tool-1"),
        provider_id: None,
        name: "Read".to_string(),
        index: 0,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: Some("provider-1".to_string()),
        id: super::ids::ToolCallId::new("tool-1"),
        name: "Read".to_string(),
        index: 0,
        arguments: None,
        status: ToolCallStatus::Ready,
    });
    let changes = model.apply(ToolResult {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: "provider-1".to_string(),
        id: super::ids::ToolCallId::new("tool-1"),
        tool_name: "Read".to_string(),
        output: "ok".to_string(),
        content: serde_json::json!({ "text": "test output" }),
        is_error: false,
        image_count: 0,
        duration_ms: None,
    });

    assert!(changes.iter().any(|change| matches!(
        change,
        ConversationChange::ToolCallCompleted { status, .. } if *status == ToolCallStatus::Success
    )));
}

#[test]
fn test_conversation_reports_orphan_tool_result() {
    let mut model = ConversationModel::default();
    model.ensure_runtime_turn(
        crate::tui::model::conversation::ids::ChatId::new("session-1"),
        crate::tui::model::conversation::ids::ChatRunId::new("turn-1"),
    );
    model.apply(AppendUserMessage { text: "read file".to_string() });
    let missing_id = super::ids::ToolCallId::new("missing");
    let changes = model.apply(ToolResult {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: "provider-1".to_string(),
        id: missing_id.clone(),
        tool_name: "Read".to_string(),
        output: "late".to_string(),
        content: serde_json::json!({ "text": "test output" }),
        is_error: false,
        image_count: 0,
        duration_ms: None,
    });
    assert!(changes.iter().any(|change| matches!(
        change,
        ConversationChange::OrphanToolResultObserved { id } if *id == missing_id.to_string()
    )));
}

#[test]
fn test_conversation_reused_runtime_ids_across_turns_do_not_overwrite_earlier_blocks() {
    let mut model = ConversationModel::default();
    model.ensure_runtime_turn(
        crate::tui::model::conversation::ids::ChatId::new("session-1"),
        crate::tui::model::conversation::ids::ChatRunId::new("turn-1"),
    );
    model.apply(AppendUserMessage { text: "load first skill".to_string() });
    model.apply(ToolCallStart {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("tool-1"),
        provider_id: None,
        name: "Skill".to_string(),
        index: 0,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("tool-1"),
        provider_id: None,
        name: "Skill".to_string(),
        index: 0,
        arguments: Some(r#"{"skill":"superpowers:using-superpowers"}"#.to_string()),
        status: ToolCallStatus::Ready,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: Some("call-using".to_string()),
        id: super::ids::ToolCallId::new("tool-1"),
        name: "Skill".to_string(),
        index: 0,
        arguments: None,
        status: ToolCallStatus::Ready,
    });
    model.apply(CompleteChat {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
    });

    model.ensure_runtime_turn(
        crate::tui::model::conversation::ids::ChatId::new("session-1"),
        crate::tui::model::conversation::ids::ChatRunId::new("turn-1"),
    );
    model.apply(AppendUserMessage { text: "load second skill".to_string() });
    model.apply(ToolCallStart {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("tool-3"),
        provider_id: None,
        name: "Skill".to_string(),
        index: 0,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("tool-3"),
        provider_id: None,
        name: "Skill".to_string(),
        index: 0,
        arguments: Some(r#"{"skill":"superpowers:brainstorming"}"#.to_string()),
        status: ToolCallStatus::Ready,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: Some("call-brainstorm".to_string()),
        id: super::ids::ToolCallId::new("tool-3"),
        name: "Skill".to_string(),
        index: 0,
        arguments: None,
        status: ToolCallStatus::Ready,
    });

    let chat_id = super::ids::ChatId::new("chat-1");
    let run_id = super::ids::ChatRunId::new("turn-1");
    let chat = model.chats.iter().find(|c| c.id == chat_id).unwrap();
    let turn = chat.runs.iter().find(|t| t.id == run_id).unwrap();
    let summaries: Vec<_> = turn
        .tool_calls
        .iter()
        .filter(|call| call.name == "Skill")
        .map(|call| call.args_preview.as_str())
        .collect();

    assert_eq!(summaries.len(), 2);
    assert!(summaries[0].contains("superpowers:using-superpowers"));
    assert!(summaries[1].contains("superpowers:brainstorming"));
}

#[test]
fn test_conversation_observe_tool_events_use_explicit_runtime_context_when_active_turn_drifted() {
    let mut model = ConversationModel::default();
    let live_chat = super::ids::ChatId::new("session-live");
    let live_turn = super::ids::ChatRunId::new("turn-2");
    let stale_chat = super::ids::ChatId::new("session-stale");
    let stale_turn = super::ids::ChatRunId::new("turn-55");

    model.ensure_runtime_turn(live_chat.clone(), live_turn.clone());
    model.ensure_runtime_turn(stale_chat, stale_turn);

    model.apply(ToolCallStart {
        chat_id: live_chat.clone(),
        run_id: live_turn.clone(),
        id: super::ids::ToolCallId::new("tool-1"),
        provider_id: Some("call-read".to_string()),
        name: "Read".to_string(),
        index: 0,
    });
    model.apply(ToolCallUpdate {
        chat_id: live_chat.clone(),
        run_id: live_turn.clone(),
        id: super::ids::ToolCallId::new("tool-1"),
        provider_id: Some("call-read".to_string()),
        name: "Read".to_string(),
        index: 0,
        arguments: Some(r#"{"file_path":"Cargo.toml"}"#.to_string()),
        status: ToolCallStatus::Ready,
    });
    model.apply(ToolResult {
        chat_id: live_chat.clone(),
        run_id: live_turn.clone(),
        id: super::ids::ToolCallId::new("tool-1"),
        provider_id: "call-read".to_string(),
        tool_name: "Read".to_string(),
        output: "workspace manifest".to_string(),
        content: serde_json::json!({ "text": "workspace manifest" }),
        is_error: false,
        image_count: 0,
        duration_ms: None,
    });

    let live_turn_model = model
        .chats
        .iter()
        .find(|chat| chat.id == live_chat)
        .and_then(|chat| chat.runs.iter().find(|turn| turn.id == live_turn))
        .expect("live runtime turn should exist");
    assert_eq!(live_turn_model.tool_calls.len(), 1);
    assert_eq!(
        live_turn_model.tool_calls[0]
            .result
            .as_ref()
            .map(|p| p.output.as_str()),
        Some("workspace manifest")
    );
    let tool_id = super::ids::ToolCallId::new("tool-1");
    let live_call =
        tool_call(&model, &live_chat, &live_turn, &tool_id).expect("live tool call should exist");
    assert_eq!(live_call.name, "Read");
    assert!(live_call.args_preview.contains("Cargo.toml"));
    assert!(timeline_tool_call_ref_exists(
        &model, &live_chat, &live_turn, &tool_id
    ));
    assert!(model.timeline.items().iter().any(|item| matches!(
        item,
        OutputTimelineItem::ToolResult { reference, .. }
            if reference.context.chat_id == live_chat
                && reference.context.run_id == live_turn
                && reference.tool_call_id == tool_id
    )));
}

#[test]
fn test_conversation_repeated_runtime_id_result_does_not_complete_previous_provider_tool() {
    let mut model = ConversationModel::default();
    model.ensure_runtime_turn(
        crate::tui::model::conversation::ids::ChatId::new("session-1"),
        crate::tui::model::conversation::ids::ChatRunId::new("turn-1"),
    );
    model.apply(AppendUserMessage { text: "load skill".to_string() });
    model.apply(ToolCallStart {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("tool-1"),
        provider_id: Some("call-skill".to_string()),
        name: "Skill".to_string(),
        index: 0,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("tool-1"),
        provider_id: Some("call-skill".to_string()),
        name: "Skill".to_string(),
        index: 0,
        arguments: Some(r#"{"skill":"superpowers:using-superpowers"}"#.to_string()),
        status: ToolCallStatus::Ready,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: Some("call-skill".to_string()),
        id: super::ids::ToolCallId::new("tool-1"),
        name: "Skill".to_string(),
        index: 0,
        arguments: None,
        status: ToolCallStatus::Ready,
    });
    model.apply(CompleteChat {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
    });

    model.ensure_runtime_turn(
        crate::tui::model::conversation::ids::ChatId::new("session-1"),
        crate::tui::model::conversation::ids::ChatRunId::new("turn-1"),
    );
    model.apply(AppendUserMessage { text: "read config".to_string() });
    model.apply(ToolResult {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("tool-2"),
        provider_id: "call-read".to_string(),
        tool_name: "Read".to_string(),
        output: "//! Configuration file management".to_string(),
        content: serde_json::json!({ "text": "test output" }),
        is_error: false,
        image_count: 0,
        duration_ms: None,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: Some("call-read".to_string()),
        id: super::ids::ToolCallId::new("tool-2"),
        name: "Read".to_string(),
        index: 0,
        arguments: None,
        status: ToolCallStatus::Ready,
    });

    let chat_id = super::ids::ChatId::new("chat-1");
    let run_id = super::ids::ChatRunId::new("turn-1");
    let chat = model.chats.iter().find(|c| c.id == chat_id).unwrap();
    let turn = chat.runs.iter().find(|t| t.id == run_id).unwrap();
    let skill_result = turn.tool_calls[0]
        .result
        .as_ref()
        .map(|p| p.output.as_str());
    assert_ne!(
        skill_result,
        Some("//! Configuration file management"),
        "Read 结果不应写入上一轮 Skill"
    );
    let chat_id = super::ids::ChatId::new("chat-1");
    let run_id = super::ids::ChatRunId::new("turn-1");
    let read_call = tool_call(
        &model,
        &chat_id,
        &run_id,
        &super::ids::ToolCallId::new("tool-2"),
    )
    .expect("Read tool call should exist");
    assert_eq!(read_call.name, "Read");
    assert!(timeline_tool_call_ref_exists(
        &model,
        &chat_id,
        &run_id,
        &super::ids::ToolCallId::new("tool-2")
    ));
    assert!(read_call
        .result
        .as_ref()
        .is_some_and(|p| p.output.contains("Configuration file management")));
}

#[test]
fn test_conversation_binds_tool_call_by_provider_id_when_runtime_id_changed() {
    let mut model = ConversationModel::default();
    model.ensure_runtime_turn(
        crate::tui::model::conversation::ids::ChatId::new("session-1"),
        crate::tui::model::conversation::ids::ChatRunId::new("turn-1"),
    );
    model.apply(AppendUserMessage { text: "load skill".to_string() });
    model.apply(ToolCallStart {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("call-provider-skill"),
        provider_id: Some("call-provider-skill".to_string()),
        name: "Skill".to_string(),
        index: 0,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("call-provider-skill"),
        provider_id: Some("call-provider-skill".to_string()),
        name: "Skill".to_string(),
        index: 0,
        arguments: Some(r#"{"skill":"superpowers:brainstorming"}"#.to_string()),
        status: ToolCallStatus::Ready,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: Some("call-provider-skill".to_string()),
        id: super::ids::ToolCallId::new("tool-99"),
        name: "Skill".to_string(),
        index: 0,
        arguments: None,
        status: ToolCallStatus::Ready,
    });

    let chat_id = super::ids::ChatId::new("chat-1");
    let run_id = super::ids::ChatRunId::new("turn-1");
    let chat = model.chats.iter().find(|c| c.id == chat_id).unwrap();
    let turn = chat.runs.iter().find(|t| t.id == run_id).unwrap();
    let provider_skill_id = super::ids::ToolCallId::new("call-provider-skill");
    let tool_calls: Vec<_> = turn
        .tool_calls
        .iter()
        .map(|call| {
            (
                call.id.as_ref().unwrap().as_ref(),
                call.args_preview.as_str(),
            )
        })
        .collect();

    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].0, provider_skill_id.to_string());
    assert!(tool_calls[0].1.contains("superpowers:brainstorming"));
}
#[test]
fn test_conversation_late_tool_call_binds_existing_result() {
    let mut model = ConversationModel::default();
    model.ensure_runtime_turn(
        crate::tui::model::conversation::ids::ChatId::new("session-1"),
        crate::tui::model::conversation::ids::ChatRunId::new("turn-1"),
    );
    model.apply(AppendUserMessage { text: "read file".to_string() });
    model.apply(ToolCallStart {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        id: super::ids::ToolCallId::new("tool-1"),
        provider_id: None,
        name: "Read".to_string(),
        index: 0,
    });
    model.apply(ToolResult {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: "provider-1".to_string(),
        id: super::ids::ToolCallId::new("tool-1"),
        tool_name: "Read".to_string(),
        output: "line1\nline2".to_string(),
        content: serde_json::json!({ "text": "test output" }),
        is_error: false,
        image_count: 0,
        duration_ms: None,
    });
    model.apply(ToolCallUpdate {
        chat_id: super::ids::ChatId::new("chat-1"),
        run_id: super::ids::ChatRunId::new("turn-1"),
        provider_id: Some("provider-1".to_string()),
        id: super::ids::ToolCallId::new("tool-1"),
        name: "Read".to_string(),
        index: 0,
        arguments: None,
        status: ToolCallStatus::Ready,
    });

    let tool_1_id = super::ids::ToolCallId::new("tool-1");
    assert!(!model.timeline.items().iter().any(|item| matches!(
        item,
        OutputTimelineItem::OrphanToolResult { id, .. } if id == "tool-1"
    )));
    assert!(model.timeline.items().iter().any(|item| matches!(
        item,
        OutputTimelineItem::ToolResult { reference, .. } if reference.tool_call_id == tool_1_id
    )));
    assert_eq!(
        model
            .chats
            .iter()
            .find(|c| c.id == super::ids::ChatId::new("chat-1"))
            .unwrap()
            .runs
            .iter()
            .find(|t| t.id == super::ids::ChatRunId::new("turn-1"))
            .unwrap()
            .tool_calls[0]
            .result
            .as_ref()
            .map(|p| p.output.as_str()),
        Some("line1\nline2")
    );
    assert_eq!(
        model
            .chats
            .iter()
            .find(|c| c.id == super::ids::ChatId::new("chat-1"))
            .unwrap()
            .runs
            .iter()
            .find(|t| t.id == super::ids::ChatRunId::new("turn-1"))
            .unwrap()
            .tool_calls[0]
            .status,
        ToolCallStatus::Success
    );
}

// ── issue #1666：duration_ms 事件流透传（model 层） ──

/// #1666：ToolResult intent 的 duration_ms 必须落到 ToolCall.result.payload，
/// NEVER 丢弃——这是 TUI 展示耗时的数据源。
#[test]
fn test_tool_result_intent_stores_duration_on_payload() {
    let mut model = ConversationModel::default();
    let chat_id = super::ids::ChatId::new("chat-dur");
    let run_id = super::ids::ChatRunId::new("turn-dur");
    let tool_id = super::ids::ToolCallId::new("tool-dur");
    model.ensure_runtime_turn(chat_id.clone(), run_id.clone());
    model.apply(ToolCallStart {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        id: tool_id.clone(),
        provider_id: None,
        name: "Bash".to_string(),
        index: 0,
    });
    model.apply(ToolCallUpdate {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        provider_id: Some("provider-dur".to_string()),
        id: tool_id.clone(),
        name: "Bash".to_string(),
        index: 0,
        arguments: None,
        status: ToolCallStatus::Ready,
    });
    model.apply(ToolResult {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        provider_id: "provider-dur".to_string(),
        id: tool_id.clone(),
        tool_name: "Bash".to_string(),
        output: "ok".to_string(),
        content: serde_json::json!({ "text": "ok" }),
        is_error: false,
        image_count: 0,
        duration_ms: Some(1_240),
    });

    let call = model
        .chats
        .iter()
        .find(|chat| chat.id == chat_id)
        .and_then(|chat| chat.runs.iter().find(|turn| turn.id == run_id))
        .and_then(|turn| {
            turn.tool_calls
                .iter()
                .find(|call| call.id.as_ref() == Some(&tool_id))
        })
        .expect("tool call should exist");

    assert_eq!(
        call.result.as_ref().and_then(|payload| payload.duration_ms),
        Some(1_240),
        "payload 必须保留 intent 携带的耗时"
    );
}

/// #1666：orphan 链——result 先于 call 到达暂存 timeline，call 到达 promote 时
/// duration 必须读回，NEVER 丢失。
#[test]
fn test_orphan_tool_result_promote_preserves_duration() {
    let mut model = ConversationModel::default();
    let chat_id = super::ids::ChatId::new("chat-orphan-dur");
    let run_id = super::ids::ChatRunId::new("turn-orphan-dur");
    let tool_id = super::ids::ToolCallId::new("tool-late-dur");
    model.ensure_runtime_turn(chat_id.clone(), run_id.clone());

    // result 先到 → orphan 暂存（duration 挂在 item 上）
    model.apply(ToolResult {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        provider_id: "provider-1".to_string(),
        id: tool_id.clone(),
        tool_name: "Read".to_string(),
        output: "late".to_string(),
        content: serde_json::json!({ "text": "late" }),
        is_error: false,
        image_count: 0,
        duration_ms: Some(880),
    });

    // call 后到 → promote 读回 duration（promote 在 ToolCallUpdate 绑定时触发）
    model.apply(ToolCallStart {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        id: tool_id.clone(),
        provider_id: None,
        name: "Read".to_string(),
        index: 0,
    });
    model.apply(ToolCallUpdate {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        provider_id: Some("provider-1".to_string()),
        id: tool_id.clone(),
        name: "Read".to_string(),
        index: 0,
        arguments: None,
        status: ToolCallStatus::Ready,
    });

    let call = model
        .chats
        .iter()
        .find(|chat| chat.id == chat_id)
        .and_then(|chat| chat.runs.iter().find(|turn| turn.id == run_id))
        .and_then(|turn| {
            turn.tool_calls
                .iter()
                .find(|call| call.id.as_ref() == Some(&tool_id))
        })
        .expect("promoted tool call should exist");

    assert_eq!(
        call.result.as_ref().and_then(|payload| payload.duration_ms),
        Some(880),
        "promote 必须从 orphan item 读回耗时"
    );
}
