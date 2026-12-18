use super::{sdk_event_to_tui_event, SdkEventMapping};
use crate::tui::adapter::tui_runtime_event::{
    TuiActivityAudience, TuiActivityChangeKind, TuiActivityDetail, TuiActivityKind,
    TuiActivitySource, TuiActivityState, TuiCompactStage, TuiCompactWork, TuiHookPoint,
    TuiInteractionKind, TuiModelStreamState, TuiReflectionTrigger, TuiRunPhaseKind, TuiRunPurpose,
    TuiRuntimeEvent,
};

#[test]
fn assistant_and_thinking_deltas_keep_explicit_tui_fact_names() {
    let context = sdk::ChatEventContext::new(
        sdk::ChatId::new("chat-content-delta"),
        sdk::ChatRunId::new("run-content-delta"),
    );

    let assistant = sdk_event_to_tui_event(sdk::ChatEvent::AssistantTextDelta {
        context: context.clone(),
        delta: "answer".to_owned(),
    });
    let thinking = sdk_event_to_tui_event(sdk::ChatEvent::ThinkingDelta {
        context,
        delta: "reasoning".to_owned(),
    });

    assert!(matches!(
        assistant,
        SdkEventMapping::Runtime(TuiRuntimeEvent::AssistantTextDelta { delta, .. })
            if delta == "answer"
    ));
    assert!(matches!(
        thinking,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ThinkingDelta { delta, .. })
            if delta == "reasoning"
    ));
}

#[test]
fn legacy_content_variants_normalize_at_the_tui_boundary() {
    let context = sdk::ChatEventContext::new(
        sdk::ChatId::new("chat-legacy-content"),
        sdk::ChatRunId::new("run-legacy-content"),
    );

    let assistant = sdk_event_to_tui_event(sdk::ChatEvent::Token {
        context: context.clone(),
        text: "legacy answer".to_owned(),
    });
    let thinking = sdk_event_to_tui_event(sdk::ChatEvent::Thinking {
        context,
        text: "legacy reasoning".to_owned(),
    });

    assert!(matches!(
        assistant,
        SdkEventMapping::Runtime(TuiRuntimeEvent::AssistantTextDelta { delta, .. })
            if delta == "legacy answer"
    ));
    assert!(matches!(
        thinking,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ThinkingDelta { delta, .. })
            if delta == "legacy reasoning"
    ));
}

#[test]
fn tool_call_started_normalizes_new_and_legacy_sdk_inputs() {
    let context = sdk::ChatEventContext::new(
        sdk::ChatId::new("chat-tool-started"),
        sdk::ChatRunId::new("run-tool-started"),
    );
    let id = sdk::ToolCallId::new("tool-started");

    let started = sdk_event_to_tui_event(sdk::ChatEvent::ToolCallStarted {
        context: context.clone(),
        id: id.clone(),
        provider_id: Some("provider-started".to_owned()),
        name: "Grep".to_owned(),
        index: 3,
    });
    let legacy = sdk_event_to_tui_event(sdk::ChatEvent::ToolCallStart {
        context,
        id,
        provider_id: Some("provider-started".to_owned()),
        name: "Grep".to_owned(),
        index: 3,
    });

    assert!(matches!(
        started,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ToolCallStarted { name, index: 3, .. })
            if name == "Grep"
    ));
    assert!(matches!(
        legacy,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ToolCallStarted { name, index: 3, .. })
            if name == "Grep"
    ));
}

#[test]
fn tool_call_delta_and_state_keep_distinct_tui_fact_names() {
    let context = sdk::ChatEventContext::new(
        sdk::ChatId::new("chat-tool-split"),
        sdk::ChatRunId::new("run-tool-split"),
    );
    let id = sdk::ToolCallId::new("tool-split");

    let delta = sdk_event_to_tui_event(sdk::ChatEvent::ToolCallArgumentsDelta {
        context: context.clone(),
        id: id.clone(),
        provider_id: Some("provider-split".to_owned()),
        name: "Read".to_owned(),
        index: 2,
        delta: "{\"file_".to_owned(),
    });
    let state = sdk_event_to_tui_event(sdk::ChatEvent::ToolCallStateChanged {
        context,
        id,
        provider_id: Some("provider-split".to_owned()),
        name: "Read".to_owned(),
        index: 2,
        arguments: Some(serde_json::json!({"file_path": "src/lib.rs"})),
        status: sdk::ToolCallStatusView::Ready,
    });

    assert!(matches!(
        delta,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ToolCallArgumentsDelta {
            delta,
            ..
        }) if delta == "{\"file_"
    ));
    assert!(matches!(
        state,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ToolCallStateChanged {
            arguments: Some(arguments),
            status: crate::tui::adapter::tui_runtime_event::TuiToolCallStatus::Ready,
            ..
        }) if arguments["file_path"] == "src/lib.rs"
    ));
}

#[test]
fn tool_output_delta_normalizes_new_and_legacy_sdk_inputs() {
    let context = sdk::ChatEventContext::new(
        sdk::ChatId::new("chat-tool-output"),
        sdk::ChatRunId::new("run-tool-output"),
    );
    let tool_id = sdk::ToolCallId::new("tool-output");

    let delta = sdk_event_to_tui_event(sdk::ChatEvent::ToolOutputDelta {
        context: context.clone(),
        tool_id: tool_id.clone(),
        delta: "new output".to_owned(),
    });
    let legacy = sdk_event_to_tui_event(sdk::ChatEvent::ToolProgress {
        context,
        tool_id,
        event: sdk::ToolProgressEventView {
            text: "legacy output".to_owned(),
        },
    });

    assert!(matches!(
        delta,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ToolOutputDelta { delta, .. })
            if delta == "new output"
    ));
    assert!(matches!(
        legacy,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ToolOutputDelta { delta, .. })
            if delta == "legacy output"
    ));
}

#[test]
fn microcompact_completed_normalizes_new_and_legacy_sdk_inputs() {
    let messages = vec![sdk::ChatMessage::user_text("after compact")];

    let completed = sdk_event_to_tui_event(sdk::ChatEvent::MicrocompactCompleted {
        messages: messages.clone(),
        cleared_count: 2,
    });
    let legacy = sdk_event_to_tui_event(sdk::ChatEvent::MicrocompactDone {
        messages,
        cleared_count: 2,
    });

    assert!(matches!(
        completed,
        SdkEventMapping::Runtime(TuiRuntimeEvent::MicrocompactCompleted {
            cleared_count: 2,
            ..
        })
    ));
    assert!(matches!(
        legacy,
        SdkEventMapping::Runtime(TuiRuntimeEvent::MicrocompactCompleted {
            cleared_count: 2,
            ..
        })
    ));
}

#[test]
fn compact_operation_facts_normalize_new_and_legacy_sdk_inputs() {
    let messages = vec![sdk::ChatMessage::user_text("compact")];

    let rolled_back = sdk_event_to_tui_event(sdk::ChatEvent::CompactOperationRolledBack {
        messages: messages.clone(),
    });
    let legacy_rollback = sdk_event_to_tui_event(sdk::ChatEvent::CompactRollback {
        messages: messages.clone(),
    });
    let completed = sdk_event_to_tui_event(sdk::ChatEvent::CompactOperationCompleted {
        messages: messages.clone(),
        notice: "complete".to_owned(),
    });
    let legacy_finished = sdk_event_to_tui_event(sdk::ChatEvent::CompactFinished {
        messages,
        notice: "legacy complete".to_owned(),
    });

    assert!(matches!(
        rolled_back,
        SdkEventMapping::Runtime(TuiRuntimeEvent::CompactOperationRolledBack { .. })
    ));
    assert!(matches!(
        legacy_rollback,
        SdkEventMapping::Runtime(TuiRuntimeEvent::CompactOperationRolledBack { .. })
    ));
    assert!(matches!(
        completed,
        SdkEventMapping::Runtime(TuiRuntimeEvent::CompactOperationCompleted { notice, .. })
            if notice == "complete"
    ));
    assert!(matches!(
        legacy_finished,
        SdkEventMapping::Runtime(TuiRuntimeEvent::CompactOperationCompleted { notice, .. })
            if notice == "legacy complete"
    ));
}

#[test]
fn session_message_state_maps_count_and_revision_without_messages() {
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::SessionMessageStateChanged {
        message_count: 7,
        revision: 3,
    });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::SessionMessageStateChanged {
            message_count: 7,
            revision: 3,
        })
    ));
}

/// #1626：sdk 新增的 misconfigured_window 决策来源必须在 TUI 边界无损映射，
/// 不能被覆写或回落成其他来源（跨层链路中间层覆盖）。
#[test]
fn runtime_status_maps_misconfigured_window_source_without_loss() {
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::RuntimeStatusChanged {
        status: Box::new(sdk::RuntimeStatusView {
            session_id: "session".to_string(),
            revision: 2,
            heartbeat_sequence: 0,
            context_budget: sdk::ContextBudgetView {
                context_size: 512,
                effective_window: 374,
                decision_token_count: 120,
                threshold: 299,
                usage_permille: 320,
                compaction_needed: false,
                source: sdk::ContextDecisionSourceView::MisconfiguredWindow,
            },
        }),
    });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::RuntimeStatusChanged { status })
            if status.context_budget.source
                == crate::tui::adapter::runtime_status::TuiContextDecisionSource::MisconfiguredWindow
                && !status.context_budget.compaction_needed
    ));
}

#[test]
fn hook_notice_maps_point_kind_and_complete_payload() {
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::HookNotice {
        notice: sdk::HookNoticeView {
            point: "PreToolUse".to_string(),
            kind: sdk::HookNoticeKindView::Blocked,
            summary: "Stop hook 阻止了停止。".to_string(),
            command: "check-agent-stop.sh".to_string(),
            exit_code: Some(2),
            reason: "exit code 2".to_string(),
            stdout_preview: "stdout preview".to_string(),
            stderr_preview: "stderr preview".to_string(),
            stdout_truncated: true,
            stderr_truncated: false,
            output_file: Some("/tmp/stop-hook.txt".to_string()),
        },
    });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::HookNotice(feedback))
            if feedback.point == "PreToolUse"
                && feedback.kind == crate::tui::adapter::runtime_view::TuiHookNoticeKind::Blocked
                && feedback.summary == "Stop hook 阻止了停止。"
                && feedback.command == "check-agent-stop.sh"
                && feedback.exit_code == Some(2)
                && feedback.reason == "exit code 2"
                && feedback.stdout_preview == "stdout preview"
                && feedback.stderr_preview == "stderr preview"
                && feedback.stdout_truncated
                && !feedback.stderr_truncated
                && feedback.output_file.as_deref() == Some("/tmp/stop-hook.txt")
    ));
}

#[test]
fn activity_increment_maps_complete_typed_fact_without_sdk_types() {
    let run_id = sdk::RunId::new("run-activity");
    let step_id = sdk::RunStepId::new("step-activity");
    let activity_id = sdk::ActivityId::new("activity-model");
    let parent_activity_id = sdk::ActivityId::new("activity-root");
    let model_invocation_id = sdk::ModelInvocationId::new("model-invocation");
    let expected_model_invocation_id = model_invocation_id.as_str().to_string();
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::ActivityChanged {
        kind: sdk::ActivityChangeKind::Updated,
        activity: sdk::ActivityView {
            id: activity_id.clone(),
            run_id: run_id.clone(),
            run_step_id: Some(step_id.clone()),
            parent_activity_id: Some(parent_activity_id.clone()),
            source: sdk::ActivitySourceView::ModelInvocation(model_invocation_id),
            kind: sdk::ActivityKindView::ModelInvocation,
            state: sdk::ActivityStateView::Waiting,
            detail: sdk::ActivityDetailView::Model {
                model: "claude-sonnet".to_string(),
                attempt: 2,
                stream: sdk::ModelStreamStateView::Retrying,
            },
            audience: sdk::ActivityAudienceView::Operational,
            revision: 7,
            timing: sdk::ActivityTimingView {
                total_elapsed_ms: 1_500,
                active_elapsed_ms: 1_000,
                state_elapsed_ms: 500,
                started_at_unix_ms: Some(100),
                finished_at_unix_ms: None,
            },
        },
    });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ActivityChanged {
            kind: TuiActivityChangeKind::Updated,
            activity,
        }) if activity.id.as_str() == activity_id.as_str()
            && activity.run_id.as_str() == run_id.as_str()
            && activity.run_step_id.as_ref().is_some_and(|id| id.as_str() == step_id.as_str())
            && activity.parent_activity_id.as_ref().is_some_and(|id| id.as_str() == parent_activity_id.as_str())
            && matches!(activity.source, TuiActivitySource::ModelInvocation(ref id) if id == &expected_model_invocation_id)
            && activity.kind == TuiActivityKind::ModelInvocation
            && activity.state == TuiActivityState::Waiting
            && matches!(activity.detail, TuiActivityDetail::Model { ref model, attempt: 2, stream: TuiModelStreamState::Retrying } if model == "claude-sonnet")
            && activity.audience == TuiActivityAudience::Operational
            && activity.revision == 7
            && activity.timing.total_elapsed_ms == 1_500
            && activity.timing.active_elapsed_ms == 1_000
            && activity.timing.state_elapsed_ms == 500
            && activity.timing.started_at_unix_ms == Some(100)
            && activity.timing.finished_at_unix_ms.is_none()
    ));
}

#[test]
fn activity_snapshot_maps_all_closed_enum_variants() {
    let run_id = sdk::RunId::new("run-snapshot");
    let fixture = |index: usize,
                   source: sdk::ActivitySourceView,
                   kind: sdk::ActivityKindView,
                   state: sdk::ActivityStateView,
                   detail: sdk::ActivityDetailView,
                   audience: sdk::ActivityAudienceView| {
        sdk::ActivityView {
            id: sdk::ActivityId::new(format!("activity-{index}")),
            run_id: run_id.clone(),
            run_step_id: None,
            parent_activity_id: None,
            source,
            kind,
            state,
            detail,
            audience,
            revision: index as u64 + 1,
            timing: sdk::ActivityTimingView::default(),
        }
    };
    let tool_call_id = sdk::ToolCallId::new("tool-call");
    let expected_tool_call_id = tool_call_id.as_str().to_string();
    let interaction_id = sdk::InteractionRequestId::new("interaction");
    let expected_interaction_id = interaction_id.as_str().to_string();
    let phase_step_id = sdk::RunStepId::new("phase-step");
    let expected_phase_step_id = phase_step_id.as_str().to_string();
    let hook_dispatch_id = sdk::ActivityId::new("hook-dispatch");
    let expected_hook_dispatch_id = hook_dispatch_id.as_str().to_string();
    let compaction_id = sdk::ActivityId::new("compaction");
    let expected_compaction_id = compaction_id.as_str().to_string();
    let sub_run_id = sdk::RunId::new("child-run");
    let expected_sub_run_id = sub_run_id.as_str().to_string();
    let activities = vec![
        fixture(
            0,
            sdk::ActivitySourceView::Run,
            sdk::ActivityKindView::Run,
            sdk::ActivityStateView::Running,
            sdk::ActivityDetailView::Run {
                purpose: sdk::RunPurposeView::Main,
            },
            sdk::ActivityAudienceView::User,
        ),
        fixture(
            1,
            sdk::ActivitySourceView::RunStep(phase_step_id),
            sdk::ActivityKindView::RunPhase(sdk::RunPhaseKindView::Terminating),
            sdk::ActivityStateView::Succeeded,
            sdk::ActivityDetailView::Phase {
                phase: sdk::RunPhaseKindView::CancellingStep,
            },
            sdk::ActivityAudienceView::Diagnostic,
        ),
        fixture(
            2,
            sdk::ActivitySourceView::ToolCall(tool_call_id),
            sdk::ActivityKindView::ToolCall,
            sdk::ActivityStateView::Failed,
            sdk::ActivityDetailView::Tool {
                name: "Bash".to_string(),
                summary: Some("cargo test".to_string()),
                parallel_count: 3,
            },
            sdk::ActivityAudienceView::User,
        ),
        fixture(
            3,
            sdk::ActivitySourceView::HookDispatch(hook_dispatch_id),
            sdk::ActivityKindView::HookDispatch,
            sdk::ActivityStateView::Cancelled,
            sdk::ActivityDetailView::Hook {
                point: sdk::HookPointView::StopFailure,
                script: "check-stop-failure.sh".to_string(),
                attempt: 4,
            },
            sdk::ActivityAudienceView::Diagnostic,
        ),
        fixture(
            4,
            sdk::ActivitySourceView::Interaction(interaction_id),
            sdk::ActivityKindView::Interaction,
            sdk::ActivityStateView::Terminated,
            sdk::ActivityDetailView::Interaction {
                kind: sdk::InteractionKindView::UserQuestion,
            },
            sdk::ActivityAudienceView::Operational,
        ),
        fixture(
            5,
            sdk::ActivitySourceView::SubRun(sub_run_id),
            sdk::ActivityKindView::SubRun,
            sdk::ActivityStateView::Waiting,
            sdk::ActivityDetailView::SubRun {
                role: "reviewer".to_string(),
                model: "claude-opus".to_string(),
            },
            sdk::ActivityAudienceView::User,
        ),
        fixture(
            6,
            sdk::ActivitySourceView::Compaction(compaction_id),
            sdk::ActivityKindView::Compaction,
            sdk::ActivityStateView::Running,
            sdk::ActivityDetailView::Compact {
                stage: sdk::CompactStageView::Finalizing,
                work: sdk::CompactWorkView::Determinate {
                    completed: 2,
                    total: 3,
                },
            },
            sdk::ActivityAudienceView::Operational,
        ),
    ];

    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::ActivitySnapshot(
        sdk::ActivitySnapshotView {
            run_id: run_id.clone(),
            revision: 11,
            heartbeat_sequence: 4,
            activities,
        },
    ));

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ActivitySnapshot(snapshot))
            if snapshot.run_id.as_str() == run_id.as_str()
                && snapshot.revision == 11
                && snapshot.activities.len() == 7
                && snapshot.activities[0].source == TuiActivitySource::Run
                && matches!(snapshot.activities[0].detail, TuiActivityDetail::Run { purpose: TuiRunPurpose::Main })
                && matches!(snapshot.activities[1].source, TuiActivitySource::RunStep(ref id) if id.as_str() == expected_phase_step_id)
                && snapshot.activities[1].kind == TuiActivityKind::RunPhase(TuiRunPhaseKind::Terminating)
                && matches!(snapshot.activities[1].detail, TuiActivityDetail::Phase { phase: TuiRunPhaseKind::CancellingStep })
                && matches!(snapshot.activities[2].source, TuiActivitySource::ToolCall(ref id) if id == &expected_tool_call_id)
                && matches!(snapshot.activities[2].detail, TuiActivityDetail::Tool { ref name, parallel_count: 3, .. } if name == "Bash")
                && matches!(snapshot.activities[3].source, TuiActivitySource::HookDispatch(ref id) if id.as_str() == expected_hook_dispatch_id)
                && matches!(snapshot.activities[3].detail, TuiActivityDetail::Hook { point: TuiHookPoint::StopFailure, ref script, attempt: 4 } if script == "check-stop-failure.sh")
                && matches!(snapshot.activities[4].source, TuiActivitySource::Interaction(ref id) if id == &expected_interaction_id)
                && matches!(snapshot.activities[4].detail, TuiActivityDetail::Interaction { kind: TuiInteractionKind::UserQuestion })
                && matches!(snapshot.activities[5].source, TuiActivitySource::SubRun(ref id) if id.as_str() == expected_sub_run_id)
                && matches!(snapshot.activities[5].detail, TuiActivityDetail::SubRun { ref role, ref model } if role == "reviewer" && model == "claude-opus")
                && matches!(snapshot.activities[6].source, TuiActivitySource::Compaction(ref id) if id.as_str() == expected_compaction_id)
                && matches!(snapshot.activities[6].detail, TuiActivityDetail::Compact { stage: TuiCompactStage::Finalizing, work: TuiCompactWork::Determinate { completed: 2, total: 3 } })
    ));
}

#[test]
fn activity_reflection_variants_map_to_tui_enums() {
    // sdk Reflection activity → TUI 镜像枚举：kind / detail(trigger) / purpose / source。
    assert_eq!(
        super::activity_kind(sdk::ActivityKindView::Reflection),
        TuiActivityKind::Reflection
    );

    let triggers = [
        (
            sdk::ReflectionTriggerView::Interval,
            TuiReflectionTrigger::Interval,
        ),
        (
            sdk::ReflectionTriggerView::PreCompact,
            TuiReflectionTrigger::PreCompact,
        ),
        (
            sdk::ReflectionTriggerView::Manual,
            TuiReflectionTrigger::Manual,
        ),
    ];
    for (sdk_trigger, expected) in triggers {
        assert_eq!(
            super::activity_detail(sdk::ActivityDetailView::Reflection {
                trigger: sdk_trigger
            }),
            TuiActivityDetail::Reflection { trigger: expected }
        );
    }

    assert_eq!(
        super::activity_detail(sdk::ActivityDetailView::Run {
            purpose: sdk::RunPurposeView::Reflection,
        }),
        TuiActivityDetail::Run {
            purpose: TuiRunPurpose::Reflection,
        }
    );

    let reflection_id = sdk::ActivityId::new("reflection-source");
    let expected_reflection_id = reflection_id.as_str().to_string();
    assert!(matches!(
        super::activity_source(sdk::ActivitySourceView::Reflection(reflection_id)),
        TuiActivitySource::Reflection(id) if id.as_str() == expected_reflection_id
    ));
}

#[test]
fn activity_closed_enum_helpers_map_every_variant() {
    let phases = [
        (
            sdk::RunPhaseKindView::DrainingInput,
            TuiRunPhaseKind::DrainingInput,
        ),
        (
            sdk::RunPhaseKindView::PreparingContext,
            TuiRunPhaseKind::PreparingContext,
        ),
        (
            sdk::RunPhaseKindView::ApplyingResponse,
            TuiRunPhaseKind::ApplyingResponse,
        ),
        (
            sdk::RunPhaseKindView::AwaitingToolApproval,
            TuiRunPhaseKind::AwaitingToolApproval,
        ),
        (
            sdk::RunPhaseKindView::ExecutingTools,
            TuiRunPhaseKind::ExecutingTools,
        ),
        (
            sdk::RunPhaseKindView::FinalizingStep,
            TuiRunPhaseKind::FinalizingStep,
        ),
        (
            sdk::RunPhaseKindView::CancellingStep,
            TuiRunPhaseKind::CancellingStep,
        ),
        (
            sdk::RunPhaseKindView::Terminating,
            TuiRunPhaseKind::Terminating,
        ),
    ];
    for (sdk_phase, expected) in phases {
        assert_eq!(super::run_phase(sdk_phase), expected);
    }

    let hook_points = [
        sdk::HookPointView::PreToolUse,
        sdk::HookPointView::UserPromptSubmit,
        sdk::HookPointView::PreCompact,
        sdk::HookPointView::PermissionRequest,
        sdk::HookPointView::Elicitation,
        sdk::HookPointView::UserPromptExpansion,
        sdk::HookPointView::Stop,
        sdk::HookPointView::PostToolUse,
        sdk::HookPointView::PostToolUseFailure,
        sdk::HookPointView::PostCompact,
        sdk::HookPointView::PostToolBatch,
        sdk::HookPointView::ElicitationResult,
        sdk::HookPointView::SessionStart,
        sdk::HookPointView::SessionEnd,
        sdk::HookPointView::SubRunStart,
        sdk::HookPointView::SubRunStop,
        sdk::HookPointView::TaskCreated,
        sdk::HookPointView::TaskCompleted,
        sdk::HookPointView::Notification,
        sdk::HookPointView::InstructionsLoaded,
        sdk::HookPointView::StopFailure,
        sdk::HookPointView::PermissionDenied,
        sdk::HookPointView::ConfigChange,
        sdk::HookPointView::CwdChanged,
        sdk::HookPointView::FileChanged,
        sdk::HookPointView::TeammateIdle,
    ];
    for sdk_point in hook_points {
        let mapped = super::hook_point(sdk_point);
        assert!(matches!(
            mapped,
            TuiHookPoint::PreToolUse
                | TuiHookPoint::UserPromptSubmit
                | TuiHookPoint::PreCompact
                | TuiHookPoint::PermissionRequest
                | TuiHookPoint::Elicitation
                | TuiHookPoint::UserPromptExpansion
                | TuiHookPoint::Stop
                | TuiHookPoint::PostToolUse
                | TuiHookPoint::PostToolUseFailure
                | TuiHookPoint::PostCompact
                | TuiHookPoint::PostToolBatch
                | TuiHookPoint::ElicitationResult
                | TuiHookPoint::SessionStart
                | TuiHookPoint::SessionEnd
                | TuiHookPoint::SubRunStart
                | TuiHookPoint::SubRunStop
                | TuiHookPoint::TaskCreated
                | TuiHookPoint::TaskCompleted
                | TuiHookPoint::Notification
                | TuiHookPoint::InstructionsLoaded
                | TuiHookPoint::StopFailure
                | TuiHookPoint::PermissionDenied
                | TuiHookPoint::ConfigChange
                | TuiHookPoint::CwdChanged
                | TuiHookPoint::FileChanged
                | TuiHookPoint::TeammateIdle
        ));
    }
}

#[test]
fn tool_result_projection_keeps_bounded_payload_and_blob_reason() {
    let content = serde_json::json!({
        "text": "bounded preview",
        "truncated": true,
        "original_chars": 50_001,
        "original_bytes": 50_001,
        "omitted_chars": 47_501,
        "blob": {
            "status": "unavailable",
            "reason": "write_failed"
        }
    });
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::ToolResult {
        context: sdk::ChatEventContext::new(
            sdk::ChatId::new("chat-tool-result"),
            sdk::ChatRunId::new("turn-tool-result"),
        ),
        id: sdk::ToolCallId::new("runtime-call"),
        provider_id: "provider-call".to_string(),
        tool_name: "Bash".to_string(),
        output: "bounded preview".to_string(),
        content: content.clone(),
        is_error: false,
        images: Vec::new(),
        duration_ms: None,
    });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ToolResult {
            output,
            content: projected,
            ..
        }) if output == "bounded preview"
            && projected == content
            && projected.pointer("/blob/reason").and_then(serde_json::Value::as_str)
                == Some("write_failed")
    ));
}

/// #1666：SDK `ChatEvent::ToolResult` 的 duration_ms 必须透传到
/// `TuiRuntimeEvent::ToolResult`，NEVER 丢弃。
#[test]
fn tool_result_maps_duration_ms_to_tui() {
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::ToolResult {
        context: sdk::ChatEventContext::new(
            sdk::ChatId::new("chat-duration"),
            sdk::ChatRunId::new("turn-duration"),
        ),
        id: sdk::ToolCallId::new("runtime-call-duration"),
        provider_id: "provider-call".to_string(),
        tool_name: "Bash".to_string(),
        output: "ok".to_string(),
        content: serde_json::json!({ "text": "ok" }),
        is_error: false,
        images: Vec::new(),
        duration_ms: Some(1_240),
    });

    let SdkEventMapping::Runtime(TuiRuntimeEvent::ToolResult { duration_ms, .. }) = mapped else {
        panic!("expected TUI tool result event");
    };

    assert_eq!(
        duration_ms,
        Some(1_240),
        "TUI ToolResult 必须保留 supervisor 测量的耗时"
    );
}

#[test]
fn session_resume_keeps_context_run_step_boundaries_and_all_terminal_causes() {
    for (sdk_cause, tui_cause) in [
        (
            sdk::ResumedStepFinalizeCause::Completed,
            super::super::runtime_view::TuiResumedStepFinalizeCause::Completed,
        ),
        (
            sdk::ResumedStepFinalizeCause::UserCancelledStep,
            super::super::runtime_view::TuiResumedStepFinalizeCause::UserCancelledStep,
        ),
        (
            sdk::ResumedStepFinalizeCause::RunTerminated,
            super::super::runtime_view::TuiResumedStepFinalizeCause::RunTerminated,
        ),
    ] {
        let mapped = sdk_event_to_tui_event(sdk::ChatEvent::SessionResumed {
            workspace: sdk::WorkspaceContextView {
                path_base: "/linked/docs".into(),
                workspace_root: "/linked".into(),
                context_stack: vec![sdk::WorkspaceStackEntryView {
                    path_base: "/main/src".into(),
                    workspace_root: "/main".into(),
                }],
            },
            steps: vec![sdk::ResumedSessionStep {
                agent_sub_sessions: Default::default(),
                run_id: "run-1".into(),
                step_id: "step-1".into(),
                messages: vec![sdk::ChatMessage::user_text("hello")],
                finalize_cause: Some(sdk_cause),
                duration_ms: Some(125_000),
            }],
            display_history: None,
            session_id: "session-1".into(),
            created_at: 0,
            compacted: false,
        });
        assert!(matches!(
            mapped,
            SdkEventMapping::Runtime(TuiRuntimeEvent::SessionResumed { steps, workspace, .. })
                if workspace.path_base == "/linked/docs"
                    && workspace.workspace_root == "/linked"
                    && workspace.context_stack == [("/main/src".into(), "/main".into())]
                    && steps.len() == 1
                    && steps[0].run_id == "run-1"
                    && steps[0].step_id == "step-1"
                    && steps[0].finalize_cause == Some(tui_cause)
                    && steps[0].duration_ms == Some(125_000)
                    && steps[0].messages[0].text_content() == "hello"
        ));
    }
}

#[test]
fn authoritative_cancelled_terminal_maps_without_run_or_step_correlation() {
    let chat_id = sdk::ChatId::new("chat-cancelled");
    let run_id = sdk::ChatRunId::new("turn-cancelled");

    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::Cancelled {
        context: sdk::ChatEventContext::new(chat_id.clone(), run_id.clone()),
        duration_ms: 6_000,
    });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::Cancelled {
            context,
            duration_ms: 6_000,
        }) if context.chat_id == chat_id.as_str() && context.run_id == run_id.as_str()
    ));
}

#[test]
fn interaction_request_keeps_request_run_and_body_identity() {
    let request_id = sdk::InteractionRequestId::new("request-1");
    let run_id = sdk::RunId::new("run-1");
    let expected_request_id = request_id.as_str().to_string();
    let expected_run_id = run_id.as_str().to_string();
    let request = sdk::InteractionRequest {
        id: request_id,
        run_id,
        tool_call_id: None,
        body: sdk::InteractionRequestBody::ToolApproval(sdk::ToolApprovalPrompt {
            tool_name: "Bash".to_string(),
            args_summary: "rm -rf target".to_string(),
            risk_level: sdk::RiskLevel::High,
        }),
    };

    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::InteractionRequested { request });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::InteractionRequested(request))
            if request.request_id.as_str() == expected_request_id
                && request.run_id.as_str() == expected_run_id
    ));
}

#[test]
fn interaction_request_user_questions_keep_option_descriptions() {
    let request = sdk::InteractionRequest {
        id: sdk::InteractionRequestId::new("request-1"),
        run_id: sdk::RunId::new("run-1"),
        tool_call_id: Some("call-1".to_string()),
        body: sdk::InteractionRequestBody::UserQuestions(vec![sdk::UserQuestion {
            prompt: "choose".to_string(),
            options: vec![
                sdk::OptionItem::new("a", "first choice"),
                sdk::OptionItem::new("b", "second choice"),
            ],
            allow_multi: false,
            allow_free_input: false,
            default: Some("a".to_string()),
        }]),
    };

    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::InteractionRequested { request });

    match mapped {
        SdkEventMapping::Runtime(TuiRuntimeEvent::InteractionRequested(request)) => {
            match request.body {
                crate::tui::adapter::tui_runtime_event::TuiInteractionBody::UserQuestions(
                    questions,
                ) => {
                    assert_eq!(questions.len(), 1);
                    assert_eq!(questions[0].options.len(), 2);
                    assert_eq!(questions[0].options[0].title, "a");
                    assert_eq!(
                        questions[0].options[0].description.as_deref(),
                        Some("first choice")
                    );
                    assert_eq!(
                        questions[0].options[1].description.as_deref(),
                        Some("second choice")
                    );
                    assert!(!questions[0].allow_free_input);
                    assert_eq!(questions[0].default.as_deref(), Some("a"));
                }
                other => panic!("expected UserQuestions body, got {other:?}"),
            }
        }
        _other => panic!("expected InteractionRequested event, got a different mapping"),
    }
}

#[test]
fn interaction_request_keeps_multiple_questions_in_order() {
    let request = sdk::InteractionRequest {
        id: sdk::InteractionRequestId::new("request-multi"),
        run_id: sdk::RunId::new("run-1"),
        tool_call_id: Some("call-1".to_string()),
        body: sdk::InteractionRequestBody::UserQuestions(vec![
            sdk::UserQuestion {
                prompt: "first".to_string(),
                options: vec![sdk::OptionItem::new("a", "first choice")],
                allow_multi: false,
                allow_free_input: false,
                default: Some("first-default".to_string()),
            },
            sdk::UserQuestion {
                prompt: "second".to_string(),
                options: vec![sdk::OptionItem::new("b", "second choice")],
                allow_multi: true,
                allow_free_input: true,
                default: None,
            },
        ]),
    };

    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::InteractionRequested { request });

    match mapped {
        SdkEventMapping::Runtime(TuiRuntimeEvent::InteractionRequested(request)) => {
            match request.body {
                crate::tui::adapter::tui_runtime_event::TuiInteractionBody::UserQuestions(
                    questions,
                ) => {
                    assert_eq!(questions.len(), 2, "多题映射不得丢失第二题");
                    assert_eq!(questions[0].prompt, "first");
                    assert_eq!(questions[1].prompt, "second");
                    assert!(!questions[0].allow_multi);
                    assert!(
                        questions[1].allow_multi,
                        "per-question allow_multi 必须保真"
                    );
                    assert!(
                        !questions[0].allow_free_input,
                        "per-question allow_free_input 必须保真"
                    );
                    assert_eq!(questions[0].default.as_deref(), Some("first-default"));
                    assert!(questions[1].allow_free_input);
                    assert_eq!(questions[1].default, None);
                    assert_eq!(
                        questions[1].options[0].description.as_deref(),
                        Some("second choice")
                    );
                }
                other => panic!("expected UserQuestions body, got {other:?}"),
            }
        }
        _other => panic!("expected InteractionRequested event, got a different mapping"),
    }
}

#[test]
fn task_state_preserves_structured_payload() {
    let expected = sdk::TaskStateView::empty("session-a", 42);
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::TaskStateChanged {
        state: Box::new(expected.clone()),
    });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::TaskStateChanged { state })
            if state.session_id == "session-a" && state.revision == 42 && state.items.is_empty()
    ));
}

#[test]
fn config_reload_maps_spacing_policy_into_tui_owned_event() {
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::ConfigReloaded {
        event: sdk::ConfigReloadedEvent {
            changed_keys: vec!["ui.markdown_spacing".to_string()],
            scopes: vec![sdk::ConfigApplicationScopeView::Immediate],
            view: sdk::ConfigView {
                markdown_spacing: sdk::MarkdownSpacingModeView::Compact,
                ..Default::default()
            },
        },
    });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ConfigReloaded { view, .. })
            if view.markdown_spacing.mode()
                == crate::tui::render::output::spacing::MarkdownSpacingMode::Compact
    ));
}

#[test]
fn config_reload_preserves_permission_mode_in_tui_owned_event() {
    for permission_mode in ["ask", "auto_read", "allow_all"] {
        let mapped = sdk_event_to_tui_event(sdk::ChatEvent::ConfigReloaded {
            event: sdk::ConfigReloadedEvent {
                changed_keys: vec!["permissions.mode".to_string()],
                scopes: vec![sdk::ConfigApplicationScopeView::Run],
                view: sdk::ConfigView {
                    permission_mode: permission_mode.to_string(),
                    ..Default::default()
                },
            },
        });

        assert!(matches!(
            mapped,
            SdkEventMapping::Runtime(TuiRuntimeEvent::ConfigReloaded { view, .. })
                if view.permission_mode == permission_mode
        ));
    }
}

#[test]
fn config_reload_preserves_scopes_in_tui_owned_event() {
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::ConfigReloaded {
        event: sdk::ConfigReloadedEvent {
            changed_keys: vec![
                "config:reloaded".to_string(),
                "config:scope:run".to_string(),
                "config:scope:session_restart_required".to_string(),
            ],
            scopes: vec![
                sdk::ConfigApplicationScopeView::Run,
                sdk::ConfigApplicationScopeView::SessionRestartRequired,
            ],
            view: sdk::ConfigView::default(),
        },
    });

    let SdkEventMapping::Runtime(TuiRuntimeEvent::ConfigReloaded { scopes, .. }) = mapped else {
        panic!("ConfigReloaded must map to one runtime event");
    };
    assert_eq!(
        scopes,
        vec![
            crate::tui::adapter::tui_runtime_event::TuiConfigApplicationScope::Run,
            crate::tui::adapter::tui_runtime_event::TuiConfigApplicationScope::SessionRestartRequired,
        ]
    );
}

#[test]
fn model_invocation_retry_mapping_preserves_context_attempt_and_delay() {
    let expected_chat_id = sdk::ids::ChatId::new("chat-retry");
    let expected_run_id = sdk::ids::ChatRunId::new("turn-retry");
    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::ModelInvocationRetrying {
        context: sdk::ChatEventContext::new(expected_chat_id.clone(), expected_run_id.clone()),
        attempt: 2,
        delay: std::time::Duration::from_millis(10_250),
    });

    assert!(matches!(
        mapped,
        SdkEventMapping::Runtime(TuiRuntimeEvent::ModelInvocationRetrying {
            context,
            attempt: 2,
            delay_ms: 10_250,
        }) if context.chat_id == expected_chat_id.as_str()
            && context.run_id == expected_run_id.as_str()
    ));
}

/// #740：`ModelList` / `SessionList` 是 /model 对话框与 /resume 补全的唯一
/// 数据源，payload 必须逐字段映射到 TUI 侧 DTO，NEVER 丢弃或压平。
#[test]
fn model_and_session_list_map_every_field_to_tui_owned_dto() {
    let model_mapping = sdk_event_to_tui_event(sdk::ChatEvent::ModelList {
        models: vec![sdk::ModelSummary {
            provider: "anthropic".to_owned(),
            id: "claude-3-id".to_owned(),
            name: "Claude 3".to_owned(),
            context_window: 200_000,
            max_tokens: 8_000,
        }],
    });
    let SdkEventMapping::Runtime(TuiRuntimeEvent::ModelList { models }) = model_mapping else {
        panic!("ModelList must map to one runtime event");
    };
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].provider, "anthropic");
    assert_eq!(models[0].id, "claude-3-id");
    assert_eq!(models[0].name, "Claude 3");
    assert_eq!(models[0].context_window, 200_000);
    assert_eq!(models[0].max_tokens, 8_000);

    let session_mapping = sdk_event_to_tui_event(sdk::ChatEvent::SessionList {
        sessions: vec![sdk::SessionItemList {
            id: "s-100".to_owned(),
            title: Some("custom title".to_owned()),
            project: Some("/repo".to_owned()),
            model: Some("anthropic/claude-3".to_owned()),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            updated_at: "2026-01-02T00:00:00Z".to_owned(),
            message_count: 7,
            preview: Some("first user message".to_owned()),
            summary: "first session".to_owned(),
        }],
    });
    let SdkEventMapping::Runtime(TuiRuntimeEvent::SessionList { sessions }) = session_mapping
    else {
        panic!("SessionList must map to one runtime event");
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "s-100");
    assert_eq!(sessions[0].summary, "first session");
    assert_eq!(sessions[0].message_count, 7);
    assert_eq!(sessions[0].title.as_deref(), Some("custom title"));
}

/// #1816：命令队列快照跨 SDK 边界映射后保序保文本，UI 才能整列渲染。
#[test]
fn control_commands_queued_mapping_preserves_order_and_text() {
    let first_id = sdk::InputId::new("01920000-0000-7000-8000-000000000001");
    let second_id = sdk::InputId::new("01920000-0000-7000-8000-000000000002");
    let mapping = sdk_event_to_tui_event(sdk::ChatEvent::ControlCommandsQueued {
        queued: vec![
            (first_id.clone(), "/compact".to_owned()),
            (second_id.clone(), "/model anthropic/claude".to_owned()),
        ],
    });

    let SdkEventMapping::Runtime(TuiRuntimeEvent::ControlCommandsQueued { queued }) = mapping
    else {
        panic!("ControlCommandsQueued must map to one runtime event");
    };
    assert_eq!(queued.len(), 2);
    assert_eq!(queued[0].0.as_str(), first_id.as_str());
    assert_eq!(queued[0].1, "/compact");
    assert_eq!(queued[1].0.as_str(), second_id.as_str());
    assert_eq!(queued[1].1, "/model anthropic/claude");
}

/// 错误分类映射穷举：SDK view 的每个变体都有 TUI 镜像，
/// `Interrupted`（悬挂 running 收口）全链可达。
#[test]
fn reflection_error_category_variants_map_to_tui_mirror() {
    use super::reflection_error_category as map;
    use crate::tui::adapter::tui_runtime_event::TuiReflectionErrorCategory as Tui;
    use sdk::ReflectionErrorCategoryView as Sdk;

    for (source, expected) in [
        (Sdk::LlmCall, Tui::LlmCall),
        (Sdk::EmptyResponse, Tui::EmptyResponse),
        (Sdk::Parse, Tui::Parse),
        (Sdk::InvalidSuggestion, Tui::InvalidSuggestion),
        (Sdk::Apply, Tui::Apply),
        (Sdk::History, Tui::History),
        (Sdk::Cancelled, Tui::Cancelled),
        (Sdk::TimedOut, Tui::TimedOut),
        (Sdk::Interrupted, Tui::Interrupted),
    ] {
        assert_eq!(map(source), expected, "source={source:?}");
    }
}

#[test]
fn interaction_request_legacy_question_json_defaults_input_constraints() {
    let legacy_question: sdk::UserQuestion = serde_json::from_value(serde_json::json!({
        "prompt": "continue?",
        "options": [{"title": "yes", "description": "continue"}],
        "allow_multi": false
    }))
    .expect("legacy question should deserialize");
    let request = sdk::InteractionRequest {
        id: sdk::InteractionRequestId::new("request-legacy"),
        run_id: sdk::RunId::new("run-1"),
        tool_call_id: Some("call-1".to_string()),
        body: sdk::InteractionRequestBody::UserQuestions(vec![legacy_question]),
    };

    let mapped = sdk_event_to_tui_event(sdk::ChatEvent::InteractionRequested { request });

    match mapped {
        SdkEventMapping::Runtime(TuiRuntimeEvent::InteractionRequested(request)) => {
            match request.body {
                crate::tui::adapter::tui_runtime_event::TuiInteractionBody::UserQuestions(
                    questions,
                ) => {
                    assert!(questions[0].allow_free_input);
                    assert_eq!(questions[0].default, None);
                }
                other => panic!("expected UserQuestions body, got {other:?}"),
            }
        }
        _other => panic!("expected InteractionRequested event, got a different mapping"),
    }
}
