use super::super::intent::{AppendUserMessage, AssistantText};
use super::{ConversationModel, OutputViewChange, OutputViewChanges, OUTPUT_VIEW_JOURNAL_CAPACITY};
use crate::tui::model::conversation::ids::{ChatId, ChatRunId, ToolCallId};
use crate::tui::model::conversation::intent::ToolCallStart;
use crate::tui::model::output_timeline::OutputTimelineItem;

#[test]
fn append_does_not_read_existing_timeline_identities() {
    for history_len in [0, 5_000] {
        let mut model = ConversationModel::default();
        for index in 0..history_len {
            model.timeline.push(OutputTimelineItem::UserMessage {
                id: format!("history-{index}"),
                text: String::new(),
            });
        }
        model.timeline.reset_identity_read_count();
        model.apply(AppendUserMessage {
            text: "incremental".to_string(),
        });
        assert!(matches!(
            model.timeline.item("user-1"),
            Some(OutputTimelineItem::UserMessage { text, .. }) if text == "incremental"
        ));
        assert_eq!(
            model.timeline.identity_read_count(),
            1,
            "push 只为新项取一次 ID，历史条数为 {history_len}"
        );
    }
}

#[test]
fn append_and_streaming_update_publish_payload_free_output_view_changes() {
    let mut model = ConversationModel::default();
    let cursor = model.output_view_cursor();

    model.apply(AppendUserMessage {
        text: "secret-user-payload".to_string(),
    });
    let (next_cursor, changes) = match model.output_view_changes_since(cursor) {
        OutputViewChanges::Delta {
            next_cursor,
            changes,
        } => (next_cursor, changes),
        OutputViewChanges::RebuildRequired { .. } => panic!("fresh cursor must receive delta"),
    };
    assert_eq!(
        changes,
        vec![OutputViewChange::Append {
            item_id: "user-1".to_string(),
        }]
    );
    assert!(!format!("{changes:?}").contains("secret-user-payload"));

    model.apply(AssistantText {
        chat_id: ChatId::new("chat-1"),
        run_id: ChatRunId::new("turn-1"),
        text: "first-secret-chunk".to_string(),
    });
    let (stream_cursor, first_stream_changes) = match model.output_view_changes_since(next_cursor) {
        OutputViewChanges::Delta {
            next_cursor,
            changes,
        } => (next_cursor, changes),
        OutputViewChanges::RebuildRequired { .. } => panic!("fresh cursor must receive delta"),
    };
    assert_eq!(
        first_stream_changes,
        vec![OutputViewChange::Append {
            item_id: "assistant-2".to_string(),
        }]
    );

    model.apply(AssistantText {
        chat_id: ChatId::new("chat-1"),
        run_id: ChatRunId::new("turn-1"),
        text: "second-secret-chunk".to_string(),
    });
    assert!(matches!(
        model.timeline.item("assistant-2"),
        Some(OutputTimelineItem::AssistantText { text, .. })
            if text == "first-secret-chunksecond-secret-chunk"
    ));
    let changes = match model.output_view_changes_since(stream_cursor) {
        OutputViewChanges::Delta { changes, .. } => changes,
        OutputViewChanges::RebuildRequired { .. } => panic!("fresh cursor must receive delta"),
    };
    assert_eq!(
        changes,
        vec![OutputViewChange::Update {
            item_id: "assistant-2".to_string(),
        }]
    );
    let debug = format!("{changes:?}");
    assert!(!debug.contains("first-secret-chunk"));
    assert!(!debug.contains("second-secret-chunk"));
}

#[test]
fn tool_progress_invalidates_the_existing_tool_root() {
    let mut model = ConversationModel::default();
    let chat_id = ChatId::new("chat-tool");
    let run_id = ChatRunId::new("turn-tool");
    let tool_id = ToolCallId::new("tool-progress");
    model.apply(ToolCallStart {
        chat_id: chat_id.clone(),
        run_id: run_id.clone(),
        id: tool_id.clone(),
        provider_id: None,
        name: "Agent".to_string(),
        index: 0,
    });
    let cursor = model.output_view_cursor();

    model.apply(
        crate::tui::model::conversation::intent::ConversationIntent::RecordAgentActivities(
            crate::tui::model::conversation::intent::RecordAgentActivities {
                chat_id,
                run_id,
                tool_id,
                activities: vec![
                    crate::tui::model::conversation::agent_activity::AgentActivityLine::message(
                        "reviewing".to_string(),
                    ),
                ],
            },
        ),
    );

    let changes = match model.output_view_changes_since(cursor) {
        OutputViewChanges::Delta { changes, .. } => changes,
        OutputViewChanges::RebuildRequired { .. } => panic!("fresh cursor must receive delta"),
    };
    assert_eq!(
        changes,
        vec![OutputViewChange::Update {
            item_id: "tool-call-chat-tool/turn-tool/tool-progress".to_string(),
        }]
    );
}

#[test]
fn expired_output_view_cursor_requires_rebuild() {
    let mut model = ConversationModel::default();
    let stale = model.output_view_cursor();
    for index in 0..=OUTPUT_VIEW_JOURNAL_CAPACITY {
        model.apply(AppendUserMessage {
            text: format!("message-{index}"),
        });
    }

    assert!(matches!(
        model.output_view_changes_since(stale),
        OutputViewChanges::RebuildRequired { .. }
    ));
}

#[test]
fn reset_clears_timeline_id_lookup_for_old_items() {
    let mut model = ConversationModel::default();
    model.apply(AppendUserMessage {
        text: "before-reset".to_string(),
    });
    let previous_id = model
        .timeline
        .items()
        .last()
        .expect("previous user message")
        .id()
        .into_owned();
    assert!(model.timeline.item(&previous_id).is_some());

    model.reset();

    assert!(model.timeline.item(&previous_id).is_none());
    model.apply(AppendUserMessage {
        text: "after-reset".to_string(),
    });
    let after_id = model
        .timeline
        .items()
        .last()
        .expect("new user message")
        .id()
        .into_owned();
    assert!(matches!(
        model.timeline.item(&after_id),
        Some(OutputTimelineItem::UserMessage { text, .. }) if text == "after-reset"
    ));
}
