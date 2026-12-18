use super::map_runtime_event;
use crate::tui::adapter::tui_runtime_event::{
    TuiActivityAudience, TuiActivityChangeKind, TuiActivityDetail, TuiActivityKind,
    TuiActivityObservation, TuiActivitySnapshot, TuiActivitySource, TuiActivityState,
    TuiActivityTiming, TuiInteractionBody, TuiInteractionRequest, TuiOptionItem, TuiRunEvent,
    TuiRunPurpose, TuiRunStepEvent, TuiRuntimeEvent, TuiToolApprovalPrompt, TuiUserQuestion,
    TuiWorkspaceSnapshot, UiActivityId,
};
use crate::tui::model::conversation::intent::{
    ConversationIntent, ObserveActivityChange, PresentCancelledStep, ReplaceActivitySnapshot,
    ShowInteraction,
};
use crate::tui::model::conversation::interaction::{
    UiInteractionRequestId, UiRiskLevel, UiRunId, UiRunStepId,
};
use crate::tui::model::workspace_provider::WorkspaceIntent;

fn activity(run_id: &str, activity_id: &str, revision: u64) -> TuiActivityObservation {
    TuiActivityObservation {
        id: UiActivityId::from(activity_id),
        run_id: UiRunId::from(run_id),
        run_step_id: None,
        parent_activity_id: None,
        source: TuiActivitySource::Run,
        kind: TuiActivityKind::Run,
        state: TuiActivityState::Running,
        detail: TuiActivityDetail::Run {
            purpose: TuiRunPurpose::Main,
        },
        audience: TuiActivityAudience::User,
        revision,
        timing: TuiActivityTiming::default(),
    }
}

#[test]
fn activity_events_map_to_dedicated_conversation_intents() {
    let changed = map_runtime_event(&TuiRuntimeEvent::ActivityChanged {
        kind: TuiActivityChangeKind::Updated,
        activity: activity("run-1", "activity-1", 2),
    });
    assert!(matches!(
        changed.conversation.as_slice(),
        [ConversationIntent::ObserveActivityChange(ObserveActivityChange {
            kind: TuiActivityChangeKind::Updated,
            activity,
        })] if activity.id.as_str() == "activity-1" && activity.revision == 2
    ));

    let snapshot = map_runtime_event(&TuiRuntimeEvent::ActivitySnapshot(TuiActivitySnapshot {
        run_id: UiRunId::from("run-1"),
        revision: 3,
        heartbeat_sequence: 0,
        activities: vec![activity("run-1", "activity-1", 3)],
    }));
    assert!(matches!(
        snapshot.conversation.as_slice(),
        [ConversationIntent::ReplaceActivitySnapshot(ReplaceActivitySnapshot { snapshot })]
            if snapshot.run_id.as_str() == "run-1"
                && snapshot.revision == 3
                && snapshot.activities.len() == 1
    ));
}

#[test]
fn runtime_run_and_step_lifecycle_are_observational_only() {
    let run_id = UiRunId::from("run-1");
    let run_mapping = map_runtime_event(&TuiRuntimeEvent::Run {
        run_id: run_id.clone(),
        parent_run_id: None,
        event: TuiRunEvent::TerminationRequested {
            reason: crate::tui::adapter::tui_runtime_event::TuiRunTerminationReason::UserExit,
            deadline_unix_millis: 42,
        },
    });
    assert!(run_mapping.conversation.is_empty());

    let step_mapping = map_runtime_event(&TuiRuntimeEvent::RunStep {
        run_id,
        parent_run_id: None,
        step_id: UiRunStepId::from("step-1"),
        event: TuiRunStepEvent::CancellationRequested,
    });
    assert!(step_mapping.conversation.is_empty());
}

#[test]
fn runtime_cancelled_step_maps_to_presentation_only_intent() {
    let mapping = map_runtime_event(&TuiRuntimeEvent::RunStep {
        run_id: UiRunId::from("run-1"),
        parent_run_id: None,
        step_id: UiRunStepId::from("step-1"),
        event: TuiRunStepEvent::Cancelled {
            terminal:
                crate::tui::adapter::tui_runtime_event::TuiRunStepCancellationTerminal::Cancelled,
        },
    });

    assert!(matches!(
        mapping.conversation.as_slice(),
        [ConversationIntent::PresentCancelledStep(
            PresentCancelledStep { confirmed: true }
        )]
    ));
}

#[test]
fn child_cancelled_step_remains_observational_only() {
    let mapping = map_runtime_event(&TuiRuntimeEvent::RunStep {
        run_id: UiRunId::from("child-run"),
        parent_run_id: Some(UiRunId::from("root-run")),
        step_id: UiRunStepId::from("child-step"),
        event: TuiRunStepEvent::Cancelled {
            terminal:
                crate::tui::adapter::tui_runtime_event::TuiRunStepCancellationTerminal::Cancelled,
        },
    });

    assert!(mapping.conversation.is_empty());
}

#[test]
fn runtime_user_questions_preserve_input_constraints() {
    let mapping = map_runtime_event(&TuiRuntimeEvent::InteractionRequested(
        TuiInteractionRequest {
            request_id: UiInteractionRequestId::from("request-2"),
            run_id: UiRunId::from("run-1"),
            tool_call_id: Some("call-1".to_string()),
            body: TuiInteractionBody::UserQuestions(vec![TuiUserQuestion {
                prompt: "describe".to_string(),
                options: vec![TuiOptionItem {
                    title: "yes".to_string(),
                    description: Some("ok".to_string()),
                }],
                allow_multi: false,
                allow_free_input: false,
                default: Some("yes".to_string()),
            }]),
        },
    ));

    assert!(matches!(
        mapping.conversation.as_slice(),
        [ConversationIntent::ShowInteraction(ShowInteraction { request })]
            if matches!(
                &request.body,
                crate::tui::model::conversation::interaction::InteractionBody::UserQuestions(questions)
                    if !questions[0].allow_free_input
                        && questions[0].default.as_deref() == Some("yes")
            )
    ));
}

#[test]
fn runtime_interaction_maps_to_sender_free_show_interaction() {
    let mapping = map_runtime_event(&TuiRuntimeEvent::InteractionRequested(
        TuiInteractionRequest {
            request_id: UiInteractionRequestId::from("request-1"),
            run_id: UiRunId::from("run-1"),
            tool_call_id: None,
            body: TuiInteractionBody::ToolApproval(TuiToolApprovalPrompt {
                tool_name: "Bash".to_string(),
                args_summary: "rm -rf target".to_string(),
                risk_level: crate::tui::adapter::tui_runtime_event::TuiRiskLevel::High,
            }),
        },
    ));

    assert!(matches!(
        mapping.conversation.as_slice(),
        [ConversationIntent::ShowInteraction(ShowInteraction { request })]
            if request.request_id.as_str() == "request-1"
                && request.run_id.as_str() == "run-1"
                && matches!(request.body, crate::tui::model::conversation::interaction::InteractionBody::ToolApproval(ref prompt) if prompt.risk == UiRiskLevel::High)
    ));
}

#[test]
fn compact_finished_syncs_messages_and_appends_runtime_notice_once() {
    let mapping = map_runtime_event(&TuiRuntimeEvent::CompactOperationCompleted {
        messages: Vec::new(),
        notice: "✓ 上下文压缩完成".to_string(),
    });

    assert!(matches!(
        mapping.conversation.as_slice(),
        [ConversationIntent::AppendSystemMessage(message)]
            if message.text == "✓ 上下文压缩完成"
    ));
    assert_eq!(mapping.session.len(), 1);
}

#[test]
fn runtime_workspace_snapshot_maps_without_git_metadata() {
    let mapping = map_runtime_event(&TuiRuntimeEvent::WorkspaceSnapshot(TuiWorkspaceSnapshot {
        path_base: "/repo/.worktrees/feature".to_string(),
        workspace_root: "/repo".to_string(),
        context_stack: vec![("/repo".to_string(), "/repo".to_string())],
    }));

    assert_eq!(
        mapping.workspace,
        vec![WorkspaceIntent::ApplySnapshot {
            path_base: Some("/repo/.worktrees/feature".to_string()),
            workspace_root: Some("/repo".to_string()),
        }]
    );
}

#[test]
fn runtime_tool_output_delta_maps_to_record_tool_streaming_output_intent() {
    let mapping = map_runtime_event(&TuiRuntimeEvent::ToolOutputDelta {
        context: crate::tui::adapter::tui_runtime_event::TuiRunContext {
            chat_id: "chat-1".to_string(),
            run_id: "run-1".to_string(),
        },
        tool_id: "bash-1".to_string(),
        delta: "line of stdout\n".to_string(),
    });

    assert!(matches!(
        mapping.conversation.as_slice(),
        [ConversationIntent::RecordToolStreamingOutput(intent)]
            if intent.chat_id.as_ref() == "chat-1"
                && intent.run_id.as_ref() == "run-1"
                && intent.tool_id.as_ref() == "bash-1"
                && intent.text == "line of stdout\n"
    ));
}

fn empty_config_view() -> crate::tui::adapter::tui_runtime_event::TuiConfigView {
    let markdown_spacing = crate::tui::view_model::markdown_spacing::MarkdownSpacingPolicy::from(
        &sdk::ConfigView::default(),
    );
    crate::tui::adapter::tui_runtime_event::TuiConfigView {
        model_name: String::new(),
        provider: None,
        has_api_key: false,
        permission_mode: "ask".to_string(),
        markdown: false,
        verbose: false,
        markdown_spacing,
        context_size: 0,
        logging_level: String::new(),
    }
}

#[test]
fn config_reloaded_does_not_append_system_message() {
    use crate::tui::adapter::tui_runtime_event::TuiConfigApplicationScope;
    use crate::tui::model::conversation::intent::AppendSystemMessage;

    // 可见回显由 runtime 以 SystemMessage 生成（含 i18n 与生效边界），
    // ConfigReloaded 只负责状态/缓存更新，NEVER 再产生第二条文本。
    let mapping = map_runtime_event(&TuiRuntimeEvent::ConfigReloaded {
        changed_keys: vec!["config:reloaded".to_string()],
        scopes: vec![
            TuiConfigApplicationScope::Run,
            TuiConfigApplicationScope::SessionRestartRequired,
        ],
        view: empty_config_view(),
    });

    assert!(
        mapping.conversation.iter().all(|intent| !matches!(
            intent,
            ConversationIntent::AppendSystemMessage(AppendSystemMessage { .. })
        )),
        "ConfigReloaded 不得再追加可见文本，实际: {:?}",
        mapping.conversation
    );
}
