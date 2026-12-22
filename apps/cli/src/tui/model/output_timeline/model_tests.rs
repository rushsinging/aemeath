use super::*;

fn chat() -> ChatId {
    ChatId::new("chat-1")
}

fn turn() -> ChatRunId {
    ChatRunId::new("turn-1")
}

#[test]
fn test_push_tool_call_ref_is_idempotent_for_same_context() {
    let mut model = OutputTimelineModel::default();
    model.push_tool_call_ref(chat(), turn(), ToolCallId::new("tool-1"));
    model.push_tool_call_ref(chat(), turn(), ToolCallId::new("tool-1"));
    assert_eq!(model.items().len(), 1);
}

#[test]
fn test_push_tool_call_ref_allows_same_id_different_turn() {
    let mut model = OutputTimelineModel::default();
    model.push_tool_call_ref(chat(), ChatRunId::new("turn-a"), ToolCallId::new("tool-1"));
    model.push_tool_call_ref(chat(), ChatRunId::new("turn-b"), ToolCallId::new("tool-1"));
    assert_eq!(model.items().len(), 2);
}

#[test]
fn test_move_tool_result_after_tool_call_reorders_matching_context_only() {
    let mut model = OutputTimelineModel::default();
    model.push(OutputTimelineItem::ToolResult {
        reference: TimelineToolCallRef::new(chat(), turn(), ToolCallId::new("tool-1")),
    });
    model.push_tool_call_ref(chat(), turn(), ToolCallId::new("tool-1"));
    model.move_tool_result_after_tool_call(&chat(), &turn(), &ToolCallId::new("tool-1"));
    assert!(matches!(
        model.items()[0],
        OutputTimelineItem::ToolCall { .. }
    ));
    assert!(matches!(
        model.items()[1],
        OutputTimelineItem::ToolResult { .. }
    ));
}

#[test]
fn tool_ref_index_stays_consistent_across_push_and_move() {
    let mut model = OutputTimelineModel::default();
    let chat = ChatId::new("chat-1");
    let turn = ChatRunId::new("turn-1");
    let tool = ToolCallId::new("tool-1");

    model.push_tool_call_ref(chat.clone(), turn.clone(), tool.clone());
    assert!(model.contains_tool_call(&chat, &turn, tool.as_ref()));
    assert!(!model.contains_tool_result(&chat, &turn, tool.as_ref()));

    model.push_tool_result_ref(chat.clone(), turn.clone(), tool.clone());
    assert!(model.contains_tool_call(&chat, &turn, tool.as_ref()));
    assert!(model.contains_tool_result(&chat, &turn, tool.as_ref()));

    // move 只搬移位置不增删，索引必须保持（remove+insert 后仍命中）。
    model.move_tool_result_after_tool_call(&chat, &turn, &tool);
    assert!(model.contains_tool_call(&chat, &turn, tool.as_ref()));
    assert!(model.contains_tool_result(&chat, &turn, tool.as_ref()));
}

#[test]
fn tool_ref_index_rebuilds_after_retain() {
    let mut model = OutputTimelineModel::default();
    let chat = ChatId::new("chat-1");
    let turn = ChatRunId::new("turn-1");
    let keep_tool = ToolCallId::new("tool-keep");
    let drop_tool = ToolCallId::new("tool-drop");

    model.push_tool_call_ref(chat.clone(), turn.clone(), keep_tool.clone());
    model.push_tool_call_ref(chat.clone(), turn.clone(), drop_tool.clone());
    assert!(model.contains_tool_call(&chat, &turn, drop_tool.as_ref()));

    model.retain(|item| {
        !matches!(item, OutputTimelineItem::ToolCall { reference }
                if reference.tool_call_id == drop_tool)
    });

    assert!(model.contains_tool_call(&chat, &turn, keep_tool.as_ref()));
    assert!(!model.contains_tool_call(&chat, &turn, drop_tool.as_ref()));
}

#[test]
fn item_lookup_at_16k_scale_does_not_scan_timeline_identities() {
    let mut model = OutputTimelineModel::default();
    for index in 0..16_000 {
        model.push(OutputTimelineItem::UserMessage {
            id: format!("history-{index}"),
            text: String::new(),
        });
    }
    model.reset_identity_read_count();
    assert_eq!(model.items()[0].id(), "history-0");
    assert_eq!(
        model.identity_read_count(),
        1,
        "probe must observe id() calls"
    );
    model.reset_identity_read_count();

    let last = model.item("history-15999").expect("last item must resolve");
    assert!(matches!(
        last,
        OutputTimelineItem::UserMessage { id, .. } if id == "history-15999"
    ));
    assert!(model.item("missing").is_none());
    assert_eq!(
        model.identity_read_count(),
        0,
        "item lookup must use the id index instead of scanning timeline identities"
    );
}

#[test]
fn tool_item_lookup_at_16k_scale_does_not_regenerate_dynamic_ids() {
    let mut model = OutputTimelineModel::default();
    for index in 0..8_000 {
        let chat = ChatId::new(format!("chat-{index}"));
        let turn = ChatRunId::new(format!("turn-{index}"));
        let tool = ToolCallId::new(format!("tool-{index}"));
        model.push_tool_call_ref(chat.clone(), turn.clone(), tool.clone());
        model.push_tool_result_ref(chat, turn, tool);
    }
    model.reset_identity_read_count();

    let result = model
        .item("tool-result-chat-7999/turn-7999/tool-7999")
        .expect("last tool result must resolve");
    assert!(matches!(result, OutputTimelineItem::ToolResult { .. }));
    assert_eq!(model.identity_read_count(), 0);
}

#[test]
fn item_lookup_returns_first_matching_duplicate_and_preserves_order_after_retain() {
    let mut model = OutputTimelineModel::default();
    model.push(OutputTimelineItem::UserMessage {
        id: "dup".to_string(),
        text: "first".to_string(),
    });
    model.push(OutputTimelineItem::UserMessage {
        id: "other".to_string(),
        text: "middle".to_string(),
    });
    model.push(OutputTimelineItem::UserMessage {
        id: "dup".to_string(),
        text: "second".to_string(),
    });

    assert!(matches!(
        model.item("dup"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "first"
    ));

    model.retain(
        |item| !matches!(item, OutputTimelineItem::UserMessage { text, .. } if text == "first"),
    );

    assert!(matches!(
        model.item("dup"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "second"
    ));
    assert!(matches!(
        &model.items()[0],
        OutputTimelineItem::UserMessage { id, .. } if id == "other"
    ));
    assert!(matches!(
        &model.items()[1],
        OutputTimelineItem::UserMessage { text, .. } if text == "second"
    ));
}

#[test]
fn update_item_reindexes_renamed_ids_and_preserves_first_match_order() {
    let mut model = OutputTimelineModel::default();
    model.push(OutputTimelineItem::UserMessage {
        id: "first-position".to_string(),
        text: "one".to_string(),
    });
    model.push(OutputTimelineItem::UserMessage {
        id: "dup".to_string(),
        text: "a".to_string(),
    });
    model.push(OutputTimelineItem::UserMessage {
        id: "dup".to_string(),
        text: "b".to_string(),
    });

    let _ = model.update_first_matching(
        |item| matches!(item, OutputTimelineItem::UserMessage { text, .. } if text == "b"),
        |item| {
            if let OutputTimelineItem::UserMessage { id, text, .. } = item {
                *id = "renamed".to_string();
                *text = "b-updated".to_string();
            }
        },
    );
    assert!(matches!(
        model.item("dup"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "a"
    ));
    assert!(matches!(
        model.item("renamed"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "b-updated"
    ));

    let _ = model.update_item("dup", |item| {
        if let OutputTimelineItem::UserMessage { id, .. } = item {
            *id = "first-position".to_string();
        }
    });
    assert!(model.item("dup").is_none());
    assert!(matches!(
        model.item("first-position"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "one"
    ));

    let _ = model.update_item("renamed", |item| {
        if let OutputTimelineItem::UserMessage { text, .. } = item {
            *text = "b-changed".to_string();
        }
    });
    assert!(matches!(
        model.item("renamed"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "b-changed"
    ));

    model.retain(
        |item| !matches!(item, OutputTimelineItem::UserMessage { text, .. } if text == "one"),
    );
    assert!(matches!(
        model.item("first-position"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "a"
    ));
}

#[test]
fn update_last_targets_tail_item_and_reindexes_changed_id() {
    let mut model = OutputTimelineModel::default();
    model.push(OutputTimelineItem::UserMessage {
        id: "dup".to_string(),
        text: "first".to_string(),
    });
    model.push(OutputTimelineItem::UserMessage {
        id: "dup".to_string(),
        text: "second".to_string(),
    });

    let _ = model.update_last(|item| {
        if let OutputTimelineItem::UserMessage { id, text, .. } = item {
            *id = "tail".to_string();
            *text = "second-updated".to_string();
        }
    });

    assert!(matches!(
        model.item("dup"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "first"
    ));
    assert!(matches!(
        model.item("tail"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "second-updated"
    ));
}

#[test]
fn update_item_keeps_tool_presence_index_consistent_with_replaced_variant() {
    let mut model = OutputTimelineModel::default();
    let chat = ChatId::new("chat-1");
    let turn = ChatRunId::new("turn-1");
    let tool = ToolCallId::new("tool-1");
    model.push_tool_call_ref(chat.clone(), turn.clone(), tool.clone());
    let call_id = "tool-call-chat-1/turn-1/tool-1";
    assert!(model.contains_tool_call(&chat, &turn, tool.as_ref()));

    let _ = model.update_item(call_id, |item| {
        *item = OutputTimelineItem::UserMessage {
            id: "replacement".to_string(),
            text: "replaced".to_string(),
        };
    });

    assert!(!model.contains_tool_call(&chat, &turn, tool.as_ref()));
    assert!(model.item(call_id).is_none());
    assert!(matches!(
        model.item("replacement"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "replaced"
    ));
}

#[test]
fn move_tool_result_after_tool_call_updates_positions_without_identity_scan() {
    let mut model = OutputTimelineModel::default();
    let chat = ChatId::new("chat-1");
    let turn = ChatRunId::new("turn-1");
    let tool = ToolCallId::new("tool-1");
    model.push(OutputTimelineItem::UserMessage {
        id: "head".to_string(),
        text: "head".to_string(),
    });
    model.push_tool_call_ref(chat.clone(), turn.clone(), tool.clone());
    model.push(OutputTimelineItem::UserMessage {
        id: "between".to_string(),
        text: "between".to_string(),
    });
    model.push_tool_result_ref(chat.clone(), turn.clone(), tool.clone());
    model.push(OutputTimelineItem::UserMessage {
        id: "tail".to_string(),
        text: "tail".to_string(),
    });
    model.reset_identity_read_count();

    model.move_tool_result_after_tool_call(&chat, &turn, &tool);

    assert!(matches!(
        model.items()[1],
        OutputTimelineItem::ToolCall { .. }
    ));
    assert!(matches!(
        model.items()[2],
        OutputTimelineItem::ToolResult { .. }
    ));
    assert!(matches!(
        &model.items()[3],
        OutputTimelineItem::UserMessage { id, .. } if id == "between"
    ));
    assert!(matches!(
        &model.items()[4],
        OutputTimelineItem::UserMessage { id, .. } if id == "tail"
    ));
    for id in [
        "head",
        "between",
        "tail",
        "tool-call-chat-1/turn-1/tool-1",
        "tool-result-chat-1/turn-1/tool-1",
    ] {
        assert!(model.item(id).is_some(), "missing lookup for {id}");
    }
    assert_eq!(model.identity_read_count(), 0);
}

#[test]
fn moving_result_preserves_duplicate_order_in_both_directions() {
    for result_first in [false, true] {
        let mut model = OutputTimelineModel::default();
        let tool = ToolCallId::new("tool");
        if result_first {
            model.push_tool_result_ref(chat(), turn(), tool.clone());
        } else {
            model.push_tool_call_ref(chat(), turn(), tool.clone());
        }
        for value in ["first", "second", "third"] {
            model.push(OutputTimelineItem::UserMessage {
                id: "dup".into(),
                text: value.into(),
            });
        }
        if result_first {
            model.push_tool_call_ref(chat(), turn(), tool.clone());
        } else {
            model.push_tool_result_ref(chat(), turn(), tool.clone());
        }
        model.move_tool_result_after_tool_call(&chat(), &turn(), &tool);
        for value in ["first", "second", "third"] {
            model
                .update_item("dup", |item| {
                    let OutputTimelineItem::UserMessage { id, text } = item else {
                        panic!("wrong position")
                    };
                    assert_eq!(text, value);
                    *id = value.into();
                })
                .expect("next duplicate");
        }
        assert!(model.item("dup").is_none());
    }
}

#[test]
fn clone_preserves_lookup_and_stays_independent_from_original_updates() {
    let mut model = OutputTimelineModel::default();
    model.push(OutputTimelineItem::UserMessage {
        id: "shared".to_string(),
        text: "original".to_string(),
    });
    let clone = model.clone();

    model.reset_identity_read_count();
    assert!(model.item("shared").is_some());
    assert_eq!(model, clone);
    assert!(matches!(
        clone.item("shared"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "original"
    ));

    let _ = model.update_item("shared", |item| {
        if let OutputTimelineItem::UserMessage { text, .. } = item {
            *text = "updated".to_string();
        }
    });
    model.push(OutputTimelineItem::UserMessage {
        id: "new-only".to_string(),
        text: "new".to_string(),
    });

    assert!(clone.item("new-only").is_none());
    assert!(matches!(
        clone.item("shared"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "original"
    ));
    assert!(matches!(
        model.item("shared"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "updated"
    ));
    assert_ne!(model, clone);

    model.retain(|_| false);
    assert!(model.item("shared").is_none());
    model.push(OutputTimelineItem::UserMessage {
        id: "shared".to_string(),
        text: "reborn".to_string(),
    });
    assert!(matches!(
        model.item("shared"),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "reborn"
    ));
}

#[test]
fn orphan_ids_index_tracks_pushed_and_retained_items() {
    let mut model = OutputTimelineModel::default();

    model.push(OutputTimelineItem::OrphanToolResult {
        id: "orphan-1".to_string(),
        tool_name: "Bash".to_string(),
        output: "out".to_string(),
        content: serde_json::json!({}),
        is_error: false,
        duration_ms: None,
    });
    assert!(model.contains_orphan("orphan-1"));

    model.retain(|item| !matches!(item, OutputTimelineItem::OrphanToolResult { .. }));
    assert!(!model.contains_orphan("orphan-1"));
}
