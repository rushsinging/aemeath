use super::resumed_history::{ResumedHistoryBacking, ResumedHistoryItemKind};
use crate::tui::adapter::runtime_view::{TuiChatMessage, TuiContentBlock, TuiMessageSource};
use crate::tui::view_model::OutputBlockKind;

fn index(session_id: &str, revision: u64, count: usize) -> sdk::DisplayHistoryIndex {
    sdk::DisplayHistoryIndex {
        session_id: session_id.to_string(),
        generation_revision: revision,
        steps: (0..count)
            .map(|step_index| sdk::DisplayHistoryStepReference {
                run_id: format!("run-{step_index}"),
                step_id: format!("step-{step_index}"),
                member_name: format!("step-{step_index}.json"),
                estimated_lines: 10,
                user_input_history: Vec::new(),
                has_agent_call: false,
                last_agent_sub_session_id: None,
                finalize_cause: None,
                duration_ms: None,
            })
            .collect(),
    }
}

fn window(
    session_id: &str,
    revision: u64,
    step_index: usize,
) -> crate::tui::adapter::runtime_view::TuiDisplayHistoryWindow {
    crate::tui::adapter::runtime_view::TuiDisplayHistoryWindow {
        session_id: session_id.to_string(),
        generation_revision: revision,
        steps: vec![crate::tui::adapter::runtime_view::TuiResumedSessionStep {
            agent_sub_sessions: Default::default(),
            run_id: format!("run-{step_index}"),
            step_id: format!("step-{step_index}"),
            messages: vec![
                crate::tui::adapter::runtime_view::TuiChatMessage::user_text(format!(
                    "body-{step_index}"
                )),
            ],
            finalize_cause: None,
            duration_ms: None,
        }],
    }
}

#[test]
fn drilldown_uses_the_last_agent_card_and_only_its_own_step_receipt() {
    let mut backing = ResumedHistoryBacking::from_index(index("session", 7, 4));
    for (i, name, child, expected) in [
        (0, "Agent", Some("child-1"), Some("child-1")),
        (1, "Read", Some("unrelated"), Some("child-1")),
        (2, "Agent", None, None),
        (3, "Agent", Some("child-2"), Some("child-2")),
    ] {
        let mut loaded = window("session", 7, i);
        let step = &mut loaded.steps[0];
        let mut msg = TuiChatMessage::assistant_text("agent");
        msg.content = vec![TuiContentBlock::ToolUse {
            id: "reused".to_string(),
            name: name.to_owned(),
            input: serde_json::json!({}),
        }];
        step.messages = vec![msg];
        if let Some(child) = child {
            step.agent_sub_sessions
                .insert("reused".to_owned(), child.to_owned());
        }
        assert!(backing.apply_window(loaded));
        assert_eq!(backing.latest_sub_run_session_id().as_deref(), expected);
    }
}

#[test]
fn drilldown_tracks_the_latest_card_before_loading_and_after_page_eviction() {
    let mut history = index("session", 7, 160);
    history.steps[159].has_agent_call = true;
    history.steps[159].last_agent_sub_session_id = Some("new".to_string());
    let mut backing = ResumedHistoryBacking::from_index(history);
    assert_eq!(backing.latest_sub_run_session_id().as_deref(), Some("new"));
    for i in (0..160).rev() {
        let mut page = window("session", 7, i);
        if i == 0 || i == 159 {
            let step = &mut page.steps[0];
            let mut msg = TuiChatMessage::assistant_text("agent");
            msg.content = vec![TuiContentBlock::ToolUse {
                id: "same".into(),
                name: "Agent".into(),
                input: serde_json::json!({}),
            }];
            step.messages = vec![msg];
            step.agent_sub_sessions
                .insert("same".into(), if i == 0 { "old" } else { "new" }.into());
        }
        assert!(backing.apply_window(page));
    }
    assert!(backing.step(159).is_none());
    assert_eq!(backing.latest_sub_run_session_id().as_deref(), Some("new"));
    let mut missing = index("session", 7, 2);
    missing.steps[0].has_agent_call = true;
    missing.steps[0].last_agent_sub_session_id = Some("old".to_string());
    missing.steps[1].has_agent_call = true;
    assert_eq!(
        ResumedHistoryBacking::from_index(missing).latest_sub_run_session_id(),
        None
    );
}

#[test]
fn index_requests_only_missing_selected_members() {
    let mut backing = ResumedHistoryBacking::from_index(index("session", 7, 3));
    let ids = vec!["history-step-1".to_string(), "history-step-2".to_string()];

    let first = backing
        .history_window_request(&ids)
        .expect("window request");
    assert_eq!(first.session_id, "session");
    assert_eq!(first.generation_revision, 7);
    assert_eq!(first.member_names, ["step-1.json", "step-2.json"]);

    assert!(backing.apply_window(window("session", 7, 1)));
    let second = backing
        .history_window_request(&ids)
        .expect("remaining request");
    assert_eq!(second.member_names, ["step-2.json"]);
}

#[test]
fn loaded_window_replaces_step_placeholder_with_renderable_items() {
    let mut backing = ResumedHistoryBacking::from_index(index("session", 7, 2));
    assert_eq!(backing.items().len(), 2);

    assert!(backing.apply_window(window("session", 7, 1)));

    assert_eq!(backing.items().len(), 2);
    assert_eq!(backing.items()[0].id, "history-step-0");
    assert_eq!(backing.items()[1].id, "history-1-message-0");
}

#[test]
fn apply_window_follows_newer_generation_revision() {
    let mut backing = ResumedHistoryBacking::from_index(index("session", 7, 2));

    assert!(
        backing.apply_window(window("session", 8, 1)),
        "stale pin must accept refreshed generation window"
    );
    assert_eq!(backing.items()[1].id, "history-1-message-0");
    let follow_up = backing
        .history_window_request(&["history-step-0".to_string()])
        .expect("still-missing step should request against refreshed revision");
    assert_eq!(follow_up.generation_revision, 8);
}

#[test]
fn loaded_window_excludes_llm_only_user_role_messages() {
    let mut backing = ResumedHistoryBacking::from_index(index("session", 7, 1));
    let mut hook_notice = TuiChatMessage::system_generated_user_text(
        "<system-reminder>blocked by hook</system-reminder>",
    );
    hook_notice.source = TuiMessageSource::Hook;
    hook_notice.hook_notice = None;
    let mut loaded = window("session", 7, 0);
    loaded.steps[0].messages = vec![
        TuiChatMessage::user_text("visible user input"),
        hook_notice,
        TuiChatMessage::system_generated_user_text(
            "<system-reminder>Skill loaded</system-reminder>",
        ),
        TuiChatMessage {
            role: "assistant".to_string(),
            content: vec![TuiContentBlock::text("assistant reply")],
            source: TuiMessageSource::User,
            hook_notice: None,
            skill_request: None,
            input_id: None,
        },
    ];

    assert!(backing.apply_window(loaded));

    assert_eq!(
        backing
            .items()
            .iter()
            .filter(|item| matches!(item.kind, ResumedHistoryItemKind::UserMessage { .. }))
            .count(),
        1
    );
    assert!(backing.user_input_history().is_empty());
}

#[test]
fn loaded_hook_window_assembles_dedicated_notice_block() {
    let mut display_history = crate::tui::model::display_history::DisplayHistoryModel::default();
    display_history.replace(ResumedHistoryBacking::from_index(index("session", 7, 1)));
    let feedback = crate::tui::adapter::runtime_view::TuiHookNotice {
        point: "Stop".to_string(),
        kind: crate::tui::adapter::runtime_view::TuiHookNoticeKind::Blocked,
        summary: "Stop hook prevented stopping.".to_string(),
        command: "check-agent-stop.sh".to_string(),
        exit_code: Some(1),
        reason: "exit code 1".to_string(),
        stdout_preview: "stdout".to_string(),
        stderr_preview: "stderr".to_string(),
        stdout_truncated: false,
        stderr_truncated: false,
        output_file: None,
    };
    let expected_body = feedback.display_text();
    let mut loaded = window("session", 7, 0);
    loaded.steps[0].messages = vec![TuiChatMessage::hook_notice("model feedback", feedback)];
    assert!(display_history.apply_window(loaded));

    let item = display_history
        .items()
        .iter()
        .find(|item| matches!(item.kind, ResumedHistoryItemKind::HookNotice { .. }))
        .expect("Stop Hook history item");
    let block = crate::tui::view_assembler::resumed_history::assemble_resumed_history_item(
        &display_history,
        item,
    )
    .expect("Stop Hook block");

    let OutputBlockKind::HookNotice(feedback_block) = block.kind else {
        panic!("expected dedicated Stop Hook feedback block");
    };
    assert_eq!(feedback_block.body, expected_body);
}

#[test]
fn loaded_window_projects_skill_as_user_message_and_hook_as_notice() {
    let mut backing = ResumedHistoryBacking::from_index(index("session", 7, 1));
    let mut loaded = window("session", 7, 0);
    loaded.steps[0].messages = vec![
        TuiChatMessage::user_text("visible user input"),
        TuiChatMessage::skill_request(
            "LLM skill prompt",
            crate::tui::adapter::runtime_view::TuiSkillRequestMetadata {
                skill: "superpowers:brainstorming".to_string(),
                arguments: "feature scope".to_string(),
                raw_input: "/superpowers:brainstorming feature scope".to_string(),
            },
        ),
        TuiChatMessage::hook_notice(
            "LLM hook prompt",
            crate::tui::adapter::runtime_view::TuiHookNotice {
                point: "Stop".to_string(),
                kind: crate::tui::adapter::runtime_view::TuiHookNoticeKind::Blocked,
                summary: "Stop hook prevented stopping.".to_string(),
                command: ".agents/hooks/check-agent-stop.sh".to_string(),
                exit_code: Some(2),
                reason: "guard failed".to_string(),
                stdout_preview: "details".to_string(),
                stderr_preview: "blocked".to_string(),
                stdout_truncated: false,
                stderr_truncated: false,
                output_file: None,
            },
        ),
    ];

    assert!(backing.apply_window(loaded));

    assert_eq!(
        backing
            .items()
            .iter()
            .filter(|item| matches!(item.kind, ResumedHistoryItemKind::UserMessage { .. }))
            .count(),
        2
    );
    let skill_item = backing
        .items()
        .iter()
        .find(|item| item.id.ends_with("-skill-request"))
        .expect("Skill 用户消息");
    let mut display_history = crate::tui::model::display_history::DisplayHistoryModel::default();
    display_history.replace(backing.clone());
    let block = crate::tui::view_assembler::resumed_history::assemble_resumed_history_item(
        &display_history,
        skill_item,
    )
    .expect("Skill 用户消息 block");
    let OutputBlockKind::UserMessage(skill_message) = block.kind else {
        panic!("expected Skill user message");
    };
    assert_eq!(
        skill_message.text,
        "/superpowers:brainstorming feature scope"
    );
    assert!(backing
        .items()
        .iter()
        .any(|item| matches!(item.kind, ResumedHistoryItemKind::HookNotice { .. })));
}

fn terminal_block(
    cause: crate::tui::adapter::runtime_view::TuiResumedStepFinalizeCause,
    duration_ms: Option<u64>,
) -> String {
    let mut display_history = crate::tui::model::display_history::DisplayHistoryModel::default();
    display_history.replace(ResumedHistoryBacking::from_index(index("session", 7, 1)));
    let mut loaded = window("session", 7, 0);
    loaded.steps[0].finalize_cause = Some(cause);
    loaded.steps[0].duration_ms = duration_ms;
    assert!(display_history.apply_window(loaded));
    let terminal_item = display_history
        .items()
        .iter()
        .find(|item| matches!(item.kind, ResumedHistoryItemKind::TerminalNotice))
        .expect("terminal history item");
    let block = crate::tui::view_assembler::resumed_history::assemble_resumed_history_item(
        &display_history,
        terminal_item,
    )
    .expect("terminal block");
    let OutputBlockKind::SystemNotice(notice) = block.kind else {
        panic!("expected terminal system notice");
    };
    notice.text
}

#[test]
fn lazy_loaded_terminal_blocks_share_live_semantics_for_completed_cancelled_and_terminated() {
    let completed = terminal_block(
        crate::tui::adapter::runtime_view::TuiResumedStepFinalizeCause::Completed,
        Some(125_000),
    );
    assert!(completed.starts_with("✻ "));
    assert!(completed.ends_with(" for 2m 5s"));
    assert!(!completed.contains("Completed"));
    assert!(!completed.contains("Cancelled"));

    let cancelled = terminal_block(
        crate::tui::adapter::runtime_view::TuiResumedStepFinalizeCause::UserCancelledStep,
        Some(125_000),
    );
    assert_eq!(cancelled, "✻ Cancelled, ran 2m 5s");
    assert!(!cancelled.contains("Completed"));
    assert!(!cancelled.contains(" for "));

    let terminated = terminal_block(
        crate::tui::adapter::runtime_view::TuiResumedStepFinalizeCause::RunTerminated,
        None,
    );
    assert_eq!(terminated, "此 Run 已终止");
    assert!(!terminated.contains("Completed"));
    assert!(!terminated.contains("Cancelled"));
}

#[test]
fn stale_window_cannot_pollute_replaced_session() {
    let mut backing = ResumedHistoryBacking::from_index(index("new-session", 11, 2));

    assert!(!backing.apply_window(window("old-session", 10, 0)));
    assert!(!backing.apply_window(window("new-session", 10, 0)));
}

#[test]
fn loaded_step_cache_is_bounded() {
    let mut backing = ResumedHistoryBacking::from_index(index("session", 9, 160));
    for step_index in 0..160 {
        assert!(backing.apply_window(window("session", 9, step_index)));
    }

    assert!(backing.step(0).is_none());
    assert!(backing.step(159).is_some());
    assert_eq!(backing.items()[0].id, "history-step-0");
}

// ── typed Reminder ContentBlock：resume / window 路径隐藏 ──

#[test]
fn reminder_messages_are_hidden_on_inline_resume() {
    let backing = sdk::LocalSessionResumeBacking {
        steps: vec![sdk::LocalResumedSessionStep {
            agent_sub_sessions: Default::default(),
            run_id: "run-1".to_string(),
            step_id: "step-1".to_string(),
            message_segments: vec![std::sync::Arc::from(vec![
                sdk::LocalResumeMessage::reminder(vec![sdk::LocalResumeContentBlock::reminder(
                    "background-process",
                    1,
                    "2026-10-13T15:10:41Z",
                    2,
                    "━━ Background process completed ━━",
                )]),
                sdk::LocalResumeMessage::user("visible input"),
            ])],
            finalize_cause: None,
            duration_ms: None,
        }],
        display_history: None,
        session_id: "session-1".to_string(),
        created_at: 0,
        compacted: false,
    };
    let resumed = ResumedHistoryBacking::from_sdk(backing);
    let user_message_items = resumed
        .items()
        .iter()
        .filter(|item| matches!(item.kind, ResumedHistoryItemKind::UserMessage { .. }))
        .count();
    assert_eq!(user_message_items, 1, "仅普通用户输入渲染，Reminder 隐藏");
}

#[test]
fn reminder_messages_are_hidden_on_display_history_window() {
    let mut backing = ResumedHistoryBacking::from_index(index("session", 7, 1));
    let mut loaded = window("session", 7, 0);
    loaded.steps[0].messages = vec![
        TuiChatMessage {
            role: "user".to_string(),
            content: vec![TuiContentBlock::Reminder {
                kind: "background-process".to_string(),
                version: 1,
                at: "2026-10-13T15:10:41Z".to_string(),
                seq: 2,
                body: "━━ Background process completed ━━".to_string(),
            }],
            input_id: None,
            source: TuiMessageSource::User,
            hook_notice: None,
            skill_request: None,
        },
        TuiChatMessage::user_text("visible user input"),
    ];
    assert!(backing.apply_window(loaded));
    let user_message_items = backing
        .items()
        .iter()
        .filter(|item| matches!(item.kind, ResumedHistoryItemKind::UserMessage { .. }))
        .count();
    assert_eq!(
        user_message_items, 1,
        "window 路径保留 Reminder 类型后必须隐藏，不能当普通用户消息"
    );
}

#[test]
fn blank_assistant_and_thinking_blocks_are_hidden_on_resume() {
    let mut backing = ResumedHistoryBacking::from_index(index("session", 7, 1));
    let mut loaded = window("session", 7, 0);
    loaded.steps[0].messages = vec![
        TuiChatMessage::user_text("visible user input"),
        TuiChatMessage {
            role: "assistant".to_string(),
            content: vec![TuiContentBlock::Thinking {
                // 真实 session 证据：tool_use 前 thinking 为单个空格。
                thinking: " ".to_string(),
                signature: None,
            }],
            input_id: None,
            source: TuiMessageSource::User,
            hook_notice: None,
            skill_request: None,
        },
        TuiChatMessage {
            role: "assistant".to_string(),
            content: vec![TuiContentBlock::text("\n\n")],
            input_id: None,
            source: TuiMessageSource::User,
            hook_notice: None,
            skill_request: None,
        },
        TuiChatMessage::assistant_text("real answer"),
    ];

    assert!(backing.apply_window(loaded));

    let thinking_items = backing
        .items()
        .iter()
        .filter(|item| matches!(item.kind, ResumedHistoryItemKind::Thinking { .. }))
        .count();
    assert_eq!(thinking_items, 0, "纯空白 thinking block 不应产生历史项");

    let assistant_items: Vec<_> = backing
        .items()
        .iter()
        .filter(|item| matches!(item.kind, ResumedHistoryItemKind::AssistantText { .. }))
        .collect();
    assert_eq!(
        assistant_items.len(),
        1,
        "纯空白 assistant block 不应产生历史项"
    );
    assert_eq!(
        assistant_items[0].estimated_lines, 2,
        "被跳过的空白块不得虚增行数估算"
    );
}
