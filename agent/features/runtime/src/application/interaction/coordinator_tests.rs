use sdk::{
    InteractionCancelReason, InteractionReply, InteractionReplyError, InteractionRequestId, RunId,
    UserAnswer, UserQuestion,
};

use crate::application::interaction::coordinator::{
    ActiveInteractionAlreadyRegistered, CoordinationError, InteractionCoordinator,
};
use crate::application::interaction::port::{
    validate_reply, InteractionBridge, InteractionPort, InteractionRequestMetadata,
};
use crate::application::run::execution_state::RunExecutionState;

#[test]
fn p6_5_interaction_mailbox_and_completion_have_single_application_owner() {
    let coordinator = include_str!("coordinator.rs");
    let main_adapter = include_str!("../loop_engine/chat/main_run_port.rs");
    let sub_adapter = include_str!("../run/derived/loop_run.rs");
    let engine = include_str!("../loop_engine/engine.rs");

    assert!(!coordinator.contains("pub fn poll_mailbox"));
    assert!(!coordinator.contains("fn wait_mailbox"));
    assert!(coordinator.contains("pub(crate) async fn complete_tool_interaction"));
    for adapter in [main_adapter, sub_adapter] {
        assert!(!adapter.contains("async fn poll_interaction("));
        assert!(!adapter.contains("async fn finish_interaction_work("));
    }
    assert!(!engine.contains(".finish_interaction_work("));
}
use crate::domain::agent_run::{
    InteractionContinuation, ModelInvocation, Run, RunSpec, RunStatus, RunTransition,
};

/// Advance a fresh Run into ExecutingTools so `begin_interaction` with
/// `CompleteToolCall`/`ContinueToolApproval` is allowed.
fn run_in_executing_tools() -> Run {
    let mut run = Run::new(RunSpec::main(), None);
    // Created → DrainingInput
    run.transition(RunTransition::StartDraining).unwrap();
    // DrainingInput → PreparingContext
    run.transition(RunTransition::DrainInputs).unwrap();
    // PreparingContext → InvokingModel
    run.transition(RunTransition::ContextPrepared).unwrap();
    // Need an active step with invocation for ModelInvoked
    let step_id = run.begin_step().unwrap();
    run.record_model_invocation(&step_id, ModelInvocation::new("resp"))
        .unwrap();
    // InvokingModel → ApplyingResponse
    run.transition(RunTransition::ModelInvoked).unwrap();
    // ApplyingResponse → AwaitingToolApproval
    run.transition(RunTransition::ResponseWithTools).unwrap();
    // AwaitingToolApproval → ExecutingTools
    run.transition(RunTransition::ToolsApproved).unwrap();
    run
}

// ── Helpers ──

fn question_body() -> (sdk::InteractionRequestBody, InteractionContinuation) {
    (
        sdk::InteractionRequestBody::UserQuestions(vec![UserQuestion {
            prompt: "继续？".to_string(),
            options: vec![sdk::OptionItem::new("是", "同意")],
            allow_multi: false,
            allow_free_input: true,
            default: None,
        }]),
        InteractionContinuation::CompleteToolCall(sdk::ids::ToolCallId::from_legacy_or_new(
            "test-call",
        )),
    )
}

fn interaction_metadata(request_id: InteractionRequestId) -> InteractionRequestMetadata {
    let (body, continuation) = question_body();
    InteractionRequestMetadata::new(request_id, RunId::new_v7(), body, continuation)
}

#[test]
fn execution_rejects_second_active_interaction() {
    let mut execution = RunExecutionState::new();
    let first_request_id = InteractionRequestId::new_v7();
    let second_request_id = InteractionRequestId::new_v7();
    let (_first_sender, first_receiver) = tokio::sync::oneshot::channel();
    let (_second_sender, second_receiver) = tokio::sync::oneshot::channel();

    InteractionCoordinator::store_mailbox_receiver(
        &mut execution,
        interaction_metadata(first_request_id.clone()),
        first_receiver,
    )
    .unwrap();

    let error = InteractionCoordinator::store_mailbox_receiver(
        &mut execution,
        interaction_metadata(second_request_id),
        second_receiver,
    )
    .unwrap_err();

    assert_eq!(error, ActiveInteractionAlreadyRegistered);
    assert_eq!(
        execution
            .active_interaction_metadata()
            .map(|metadata| metadata.request_id.clone()),
        Some(first_request_id)
    );
}

// ── Begin tests ──

#[tokio::test]
async fn coordinator_begin_user_questions() {
    let mut run = run_in_executing_tools();
    let port = InteractionBridge::new();
    let (body, continuation) = question_body();
    let request_id = InteractionRequestId::new_v7();
    let run_id = RunId::new_v7();

    let (rid, _receiver) = InteractionCoordinator::begin(
        &mut run,
        &port,
        request_id.clone(),
        run_id,
        body,
        continuation,
    )
    .unwrap();

    assert_eq!(rid, request_id);
    assert!(run.pending_interaction().is_some());
    assert!(port.contains(&request_id));
}

// ── Atomic begin: compensation tests ──

#[tokio::test]
async fn coordinator_begin_fails_when_port_unavailable() {
    let mut run = run_in_executing_tools();
    let port = crate::application::interaction::port::UnavailableInteractionPort;
    let (body, continuation) = question_body();

    let err = InteractionCoordinator::begin(
        &mut run,
        &port,
        InteractionRequestId::new_v7(),
        RunId::new_v7(),
        body,
        continuation,
    )
    .unwrap_err();

    assert_eq!(err, CoordinationError::Unavailable);
    // Run must NOT be left in AwaitingUser — no state change happened
    assert!(run.pending_interaction().is_none());
    assert_ne!(run.status(), RunStatus::AwaitingUser);
}

#[tokio::test]
async fn coordinator_begin_fails_on_duplicate_registration() {
    let mut run = run_in_executing_tools();
    let port = InteractionBridge::new();
    let (body, continuation) = question_body();
    let request_id = InteractionRequestId::new_v7();
    let run_id = RunId::new_v7();

    // First begin succeeds
    let (rid1, _receiver1) = InteractionCoordinator::begin(
        &mut run,
        &port,
        request_id.clone(),
        run_id.clone(),
        body.clone(),
        continuation.clone(),
    )
    .unwrap();
    assert_eq!(rid1, request_id);

    // Completing this first interaction to free the run
    port.cancel(&request_id, InteractionCancelReason::UserCancelled);
    InteractionCoordinator::cancel(&mut run, &request_id).unwrap();

    // Start a new begin with the SAME request_id on the SAME port → duplicate
    let mut run2 = run_in_executing_tools();
    let request2_id = InteractionRequestId::new_v7();
    let (body2, continuation2) = question_body();

    // Register first manually, then try begin with same id on same port
    let req = sdk::InteractionRequest {
        id: request2_id.clone(),
        run_id: RunId::new_v7(),
        tool_call_id: None,
        body: body2.clone(),
    };
    let _pre_reg = port.register(req).unwrap();

    let err = InteractionCoordinator::begin(
        &mut run2,
        &port,
        request2_id.clone(),
        RunId::new_v7(),
        body2,
        continuation2,
    )
    .unwrap_err();

    assert_eq!(err, CoordinationError::AlreadyRegistered);
    // Run must NOT be left in AwaitingUser
    assert!(run2.pending_interaction().is_none());
}

#[tokio::test]
async fn coordinator_begin_fails_on_domain_rejection_with_compensation() {
    // Use a Run that isn't in ExecutingTools — domain will reject
    let mut run = Run::new(RunSpec::main(), None);
    assert_eq!(run.status(), RunStatus::Created);

    let port = InteractionBridge::new();
    let (body, continuation) = question_body();
    let request_id = InteractionRequestId::new_v7();

    let err = InteractionCoordinator::begin(
        &mut run,
        &port,
        request_id.clone(),
        RunId::new_v7(),
        body,
        continuation,
    )
    .unwrap_err();

    assert!(matches!(err, CoordinationError::RunError(_)));
    // Run must NOT be left in AwaitingUser
    assert!(run.pending_interaction().is_none());
    assert_eq!(run.status(), RunStatus::Created);
    // Port must be cleaned up — request_id should not be pending
    assert!(!port.contains(&request_id));
}

// ── Shared validate_reply via the public function ──

#[test]
fn shared_validate_user_questions_accepts_matching_reply() {
    let body = sdk::InteractionRequestBody::UserQuestions(vec![UserQuestion {
        prompt: "Q".into(),
        options: vec![],
        allow_multi: false,
        allow_free_input: true,
        default: None,
    }]);
    let reply = InteractionReply::UserQuestions(vec![UserAnswer("A".into())]);
    assert!(validate_reply(&body, &reply).is_ok());
}

#[test]
fn shared_validate_user_questions_rejects_wrong_count() {
    let body = sdk::InteractionRequestBody::UserQuestions(vec![
        UserQuestion {
            prompt: "Q1".into(),
            options: vec![],
            allow_multi: false,
            allow_free_input: true,
            default: None,
        },
        UserQuestion {
            prompt: "Q2".into(),
            options: vec![],
            allow_multi: false,
            allow_free_input: true,
            default: None,
        },
    ]);
    let reply = InteractionReply::UserQuestions(vec![UserAnswer("A1".into())]);
    assert_eq!(
        validate_reply(&body, &reply).unwrap_err(),
        InteractionReplyError::AnswerCountMismatch
    );
}

#[test]
fn shared_validate_rejects_variant_mismatch() {
    let body = sdk::InteractionRequestBody::UserQuestions(vec![UserQuestion {
        prompt: "Q".into(),
        options: vec![],
        allow_multi: false,
        allow_free_input: true,
        default: None,
    }]);
    let reply = InteractionReply::ToolApproval(sdk::ApprovalDecision::Approve);
    assert_eq!(
        validate_reply(&body, &reply).unwrap_err(),
        InteractionReplyError::VariantMismatch
    );
}

#[test]
fn shared_validate_tool_approval_accepts_matching() {
    let body = sdk::InteractionRequestBody::ToolApproval(sdk::ToolApprovalPrompt {
        tool_name: "bash".into(),
        args_summary: "...".into(),
        risk_level: sdk::RiskLevel::Low,
    });
    let reply = InteractionReply::ToolApproval(sdk::ApprovalDecision::Approve);
    assert!(validate_reply(&body, &reply).is_ok());
}

#[test]
fn shared_validate_tool_approval_rejects_variant_mismatch() {
    let body = sdk::InteractionRequestBody::ToolApproval(sdk::ToolApprovalPrompt {
        tool_name: "bash".into(),
        args_summary: "...".into(),
        risk_level: sdk::RiskLevel::Low,
    });
    let reply = InteractionReply::UserQuestions(vec![]);
    assert_eq!(
        validate_reply(&body, &reply).unwrap_err(),
        InteractionReplyError::VariantMismatch
    );
}

// ── Complete reply round-trip ──

#[tokio::test]
async fn coordinator_full_roundtrip_reply() {
    let mut run = run_in_executing_tools();
    let port = InteractionBridge::new();
    let (body, continuation) = question_body();
    let request_id = InteractionRequestId::new_v7();
    let run_id = RunId::new_v7();

    let (rid, receiver) = InteractionCoordinator::begin(
        &mut run,
        &port,
        request_id.clone(),
        run_id,
        body.clone(),
        continuation,
    )
    .unwrap();

    // Reply on the port (simulating TUI)
    port.reply(
        &request_id,
        InteractionReply::UserQuestions(vec![UserAnswer("是".into())]),
    );

    let completion = InteractionCoordinator::wait(receiver).await.unwrap();
    match &completion {
        crate::application::interaction::port::InteractionCompletion::Replied(reply) => {
            let result =
                InteractionCoordinator::complete_reply(&mut run, &rid, &body, reply).unwrap();
            assert_eq!(
                result,
                InteractionContinuation::CompleteToolCall(
                    sdk::ids::ToolCallId::from_legacy_or_new("test-call")
                )
            );
        }
        _ => panic!("expected Replied"),
    }
    assert!(run.pending_interaction().is_none());
}

#[tokio::test]
async fn coordinator_begin_then_cancel() {
    let mut run = run_in_executing_tools();
    let port = InteractionBridge::new();
    let (body, continuation) = question_body();
    let request_id = InteractionRequestId::new_v7();
    let run_id = RunId::new_v7();

    let (rid, _receiver) = InteractionCoordinator::begin(
        &mut run,
        &port,
        request_id.clone(),
        run_id,
        body.clone(),
        continuation,
    )
    .unwrap();

    // Cancel on the port
    port.cancel(&request_id, InteractionCancelReason::UserCancelled);

    let result = InteractionCoordinator::cancel(&mut run, &rid).unwrap();
    assert_eq!(
        result,
        InteractionContinuation::CompleteToolCall(sdk::ids::ToolCallId::from_legacy_or_new(
            "test-call"
        ))
    );
    assert!(run.pending_interaction().is_none());
    assert_eq!(run.status(), RunStatus::ExecutingTools);
}

// ── Cleanup: disconnect handling ──

#[test]
fn coordinator_cleanup_run_clears_pending_interaction_and_restores_continuation_phase() {
    let mut run = run_in_executing_tools();
    let port = InteractionBridge::new();
    let (body, continuation) = question_body();
    let request_id = InteractionRequestId::new_v7();
    let run_id = RunId::new_v7();

    let (_rid, _receiver) = InteractionCoordinator::begin(
        &mut run,
        &port,
        request_id.clone(),
        run_id.clone(),
        body,
        continuation,
    )
    .unwrap();

    assert_eq!(run.status(), RunStatus::AwaitingUser);
    assert!(run.pending_interaction().is_some());
    assert!(port.contains(&request_id));

    InteractionCoordinator::cleanup_run(
        &mut run,
        &mut RunExecutionState::new(),
        &port,
        &run_id,
        InteractionCancelReason::RunCancelled,
    );

    assert_eq!(run.status(), RunStatus::ExecutingTools);
    assert!(run.pending_interaction().is_none());
    assert!(!port.contains(&request_id));
}

#[test]
fn coordinator_cleanup_run_is_idempotent_on_terminal_run() {
    let mut run = run_in_executing_tools();
    let port = InteractionBridge::new();
    let run_id = RunId::new_v7();

    run.request_termination(
        sdk::RunTerminationReason::SessionShutdown,
        sdk::ControlDeadline::from_unix_millis(0),
    );
    run.finish_termination().unwrap();
    assert!(run.status().is_terminal());

    InteractionCoordinator::cleanup_run(
        &mut run,
        &mut RunExecutionState::new(),
        &port,
        &run_id,
        InteractionCancelReason::RunCancelled,
    );
    assert_eq!(run.status(), RunStatus::Terminated);
}

#[test]
fn cleanup_run_clears_execution_mailbox_and_queued_work() {
    let mut run = run_in_executing_tools();
    let port = InteractionBridge::new();
    let (body, continuation) = question_body();
    let request_id = InteractionRequestId::new_v7();
    let run_id = run.id().clone();
    let (_, receiver) = InteractionCoordinator::begin(
        &mut run,
        &port,
        request_id.clone(),
        run_id.clone(),
        body.clone(),
        continuation.clone(),
    )
    .unwrap();
    let mut execution = RunExecutionState::new();
    InteractionCoordinator::store_mailbox_receiver(
        &mut execution,
        InteractionRequestMetadata::new(request_id.clone(), run_id.clone(), body, continuation),
        receiver,
    )
    .unwrap();
    execution.set_pending_interaction_work(Default::default());

    InteractionCoordinator::cleanup_run(
        &mut run,
        &mut execution,
        &port,
        &run_id,
        InteractionCancelReason::RunCancelled,
    );

    assert!(execution.active_interaction_metadata().is_none());
    assert!(execution.pending_interaction_work().is_none());
    assert!(!port.contains(&request_id));
    assert!(run.pending_interaction().is_none());
    assert_eq!(run.status(), RunStatus::ExecutingTools);
}

// ── Parent adapter / channel drop via coordinator ──

#[tokio::test]
async fn parent_adapter_drop_via_coordinator_does_not_hang_run() {
    use std::sync::Arc;

    let parent_port: Arc<dyn InteractionPort> = Arc::new(InteractionBridge::new());
    let mut run = run_in_executing_tools();
    let (body, continuation) = question_body();
    let request_id = InteractionRequestId::new_v7();
    let run_id = RunId::new_v7();

    let (_rid, receiver) = InteractionCoordinator::begin(
        &mut run,
        &*parent_port,
        request_id.clone(),
        run_id.clone(),
        body,
        continuation,
    )
    .unwrap();

    parent_port.drain_run(&run_id, InteractionCancelReason::RunCancelled);

    let completion = InteractionCoordinator::wait(receiver).await.unwrap();
    assert_eq!(
        completion,
        crate::application::interaction::port::InteractionCompletion::Cancelled(
            InteractionCancelReason::RunCancelled
        )
    );

    InteractionCoordinator::cleanup_run(
        &mut run,
        &mut RunExecutionState::new(),
        &*parent_port,
        &run_id,
        InteractionCancelReason::RunCancelled,
    );

    assert_eq!(run.status(), RunStatus::ExecutingTools);
    assert!(run.pending_interaction().is_none());
}

#[tokio::test]
async fn parent_adapter_drop_does_not_hang_run_with_full_coordinator_api() {
    use std::sync::Arc;

    let parent_port: Arc<dyn InteractionPort> = Arc::new(InteractionBridge::new());
    let mut run = run_in_executing_tools();
    let (body, continuation) = question_body();
    let request_id = InteractionRequestId::new_v7();
    let run_id = RunId::new_v7();

    let (_rid, receiver) = InteractionCoordinator::begin(
        &mut run,
        &*parent_port,
        request_id,
        run_id,
        body,
        continuation,
    )
    .unwrap();

    drop(parent_port);

    let result = InteractionCoordinator::wait(receiver).await;
    assert!(
        matches!(result, Err(CoordinationError::WaiterDropped) | Ok(_)),
        "waiter should resolve or error, not hang"
    );

    let port = InteractionBridge::new();
    let run_id = RunId::new_v7();
    InteractionCoordinator::cleanup_run(
        &mut run,
        &mut RunExecutionState::new(),
        &port,
        &run_id,
        InteractionCancelReason::RunCancelled,
    );

    assert_eq!(run.status(), RunStatus::ExecutingTools);
    assert!(run.pending_interaction().is_none());
}

// ── approval 直连执行的 effective timeout ─────────────────────────

/// approval 直连执行不经 supervisor：catalog 查不到工具时 MUST 返回 `None`，
/// 由工具自身 `get_timeout_secs(None, false)` 回落默认档，而不是编造值。
#[test]
fn approval_path_returns_none_when_tool_missing_from_catalog() {
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = crate::application::run::workspace_test_support::test_tool_execution_context(
        std::path::PathBuf::from("/tmp"),
        cancel,
    );
    let catalog: std::sync::Arc<dyn tools::ToolCatalogPort> =
        std::sync::Arc::new(crate::application::run::run_factory_support::doubles::FakeToolCatalog);

    assert_eq!(
        super::resolve_approved_timeout(
            &catalog,
            &ctx,
            "Bash",
            &serde_json::json!({"timeout": 60})
        ),
        None,
        "catalog 无 descriptor 时 MUST 回落工具自身默认档"
    );
}

/// 固定返回指定 snapshot 的 catalog 桩（复用 tools 的测试 catalog 工厂）。
struct SnapshotToolCatalog(tools::ToolCatalogSnapshot);

impl tools::ToolCatalogPort for SnapshotToolCatalog {
    fn snapshot_with_backgrounding(
        &self,
        _scope: &tools::RegistryScopeName,
        _profile: &tools::ToolProfileName,
        _backgrounding_enabled: bool,
    ) -> Result<tools::ToolCatalogSnapshot, tools::ToolCatalogError> {
        Ok(self.0.clone())
    }
}

fn approval_timeout_fixture() -> (
    std::sync::Arc<dyn tools::ToolCatalogPort>,
    tools::published::execution::ToolExecutionContext,
) {
    let ctx = crate::application::run::workspace_test_support::test_tool_execution_context(
        std::path::PathBuf::from("/tmp"),
        tokio_util::sync::CancellationToken::new(),
    );
    let catalog: std::sync::Arc<dyn tools::ToolCatalogPort> = std::sync::Arc::new(
        SnapshotToolCatalog(testkit::tools::sequential_test_tool_catalog("Bash", 1800)),
    );
    (catalog, ctx)
}

#[test]
fn approval_path_resolves_explicit_timeout_like_supervisor() {
    let (catalog, ctx) = approval_timeout_fixture();
    assert_eq!(
        super::resolve_approved_timeout(
            &catalog,
            &ctx,
            "Bash",
            &serde_json::json!({"command": "ls", "timeout": 60}),
        ),
        Some(60),
        "显式 timeout MUST 被采纳（与 supervisor 同源）"
    );
}

#[test]
fn approval_path_clamps_timeout_and_falls_back_to_catalog_default() {
    let (catalog, ctx) = approval_timeout_fixture();
    assert_eq!(
        super::resolve_approved_timeout(
            &catalog,
            &ctx,
            "Bash",
            &serde_json::json!({"command": "ls", "timeout": 100_000}),
        ),
        Some(86_400),
        "超上限 MUST 被 clamp 到 max_timeout_secs"
    );
    assert_eq!(
        super::resolve_approved_timeout(
            &catalog,
            &ctx,
            "Bash",
            &serde_json::json!({"command": "ls"}),
        ),
        Some(1800),
        "缺省 MUST 用 descriptor.timeout_secs"
    );
}
