use super::*;
use crate::tui::adapter::runtime_view::{TuiChatMessage, TuiContentBlock, TuiMessageSource};
use std::path::PathBuf;

#[test]
fn startup_backing_keeps_window_outside_payload_out_of_conversation_model() {
    let mut app = App::new(
        "session-bootstrap".to_string(),
        PathBuf::from("/tmp"),
        "model".to_string(),
    );
    let shared_messages: std::sync::Arc<[sdk::LocalResumeMessage]> = vec![
        sdk::LocalResumeMessage::user("first"),
        sdk::LocalResumeMessage {
            role: sdk::LocalResumeRole::Assistant,
            content: vec![sdk::LocalResumeContentBlock::Text {
                text: "second".to_string(),
            }],
            metadata: None,
        },
    ]
    .into();
    app.restore_startup_backing(sdk::LocalSessionResumeBacking {
        steps: vec![sdk::LocalResumedSessionStep {
            agent_sub_sessions: Default::default(),
            run_id: "run-1".to_string(),
            step_id: "step-1".to_string(),
            message_segments: vec![std::sync::Arc::clone(&shared_messages)],
            finalize_cause: Some(sdk::ResumedStepFinalizeCause::Completed),
            duration_ms: Some(10),
        }],
        display_history: None,
        session_id: "session-resumed".to_string(),
        created_at: 42,
        compacted: false,
    });

    assert_eq!(app.model.conversation.chats.len(), 0);
    assert_eq!(app.model.display_history.loaded_step_count_for_test(), 1);
    assert!(std::sync::Arc::ptr_eq(
        &shared_messages,
        &app.model
            .display_history
            .step(0)
            .expect("history step")
            .message_segments[0]
    ));
}

#[test]
fn startup_index_restores_input_history_from_all_display_steps() {
    let mut app = App::new(
        "session-bootstrap".to_string(),
        PathBuf::from("/tmp"),
        "model".to_string(),
    );
    app.restore_startup_backing(sdk::LocalSessionResumeBacking {
        steps: Vec::new(),
        display_history: Some(sdk::DisplayHistoryIndex {
            session_id: "session-resumed".to_string(),
            generation_revision: 42,
            steps: vec![
                sdk::DisplayHistoryStepReference {
                    run_id: "run-1".to_string(),
                    step_id: "step-1".to_string(),
                    member_name: "step-1.json".to_string(),
                    estimated_lines: 1,
                    has_agent_call: false,
                    last_agent_sub_session_id: None,
                    user_input_history: vec!["older input".to_string()],
                    finalize_cause: None,
                    duration_ms: None,
                },
                sdk::DisplayHistoryStepReference {
                    run_id: "run-2".to_string(),
                    step_id: "step-2".to_string(),
                    member_name: "step-2.json".to_string(),
                    estimated_lines: 1,
                    has_agent_call: false,
                    last_agent_sub_session_id: None,
                    user_input_history: vec!["latest input".to_string()],
                    finalize_cause: None,
                    duration_ms: None,
                },
            ],
        }),
        session_id: "session-resumed".to_string(),
        created_at: 42,
        compacted: false,
    });

    assert_eq!(
        app.model.input.history.entries,
        vec!["older input".to_string(), "latest input".to_string()]
    );
    assert_eq!(app.model.input.history.selected_index, None);
    assert_eq!(app.model.input.history.saved_input, "");
}

#[test]
fn test_extract_user_input_history_keeps_user_text_in_order() {
    let messages = vec![
        TuiChatMessage::user_text("first"),
        TuiChatMessage::assistant_text("answer"),
        TuiChatMessage::user_text("second"),
    ];

    let history = extract_user_input_history(&messages);

    assert_eq!(history, vec!["first".to_string(), "second".to_string()]);
}

#[test]
fn test_extract_user_input_history_skips_empty_user_text() {
    let messages = vec![
        TuiChatMessage::user_text(""),
        TuiChatMessage::user_text("   "),
        TuiChatMessage::user_text("keep"),
    ];

    let history = extract_user_input_history(&messages);

    assert_eq!(history, vec!["keep".to_string()]);
}

#[test]
fn test_extract_user_input_history_joins_text_blocks_only() {
    let messages = vec![TuiChatMessage {
        role: "user".to_string(),
        content: vec![
            TuiContentBlock::text("hello "),
            TuiContentBlock::Image {
                media_type: "image/png".to_string(),
                base64: "abc".to_string(),
                placeholder: None,
            },
            TuiContentBlock::text("world"),
        ],
        source: TuiMessageSource::User,
        hook_notice: None,
        skill_request: None,
        input_id: None,
    }];

    let history = extract_user_input_history(&messages);

    assert_eq!(history, vec!["hello world".to_string()]);
}

#[test]
fn resume_session_history_leaves_runtime_spinner_idle() {
    let mut app = App::new(
        "new-session".to_string(),
        PathBuf::from("/tmp/aemeath"),
        "test-model".to_string(),
    );

    app.resume_session_messages(
        "resumed-session",
        vec![TuiResumedSessionStep {
            agent_sub_sessions: Default::default(),
            run_id: "run-1".to_string(),
            step_id: "step-1".to_string(),
            messages: vec![
                TuiChatMessage::user_text("历史问题"),
                TuiChatMessage::assistant_text("历史回答"),
            ],
            finalize_cause: None,
            duration_ms: None,
        }],
        None,
        "2026-01-01T00:00:00Z".to_string(),
        false,
    );
    assert!(app
        .model
        .conversation
        .activity_observations()
        .activities()
        .is_empty());
}
