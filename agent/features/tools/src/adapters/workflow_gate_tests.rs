//! Selecting gate 单测（#2160）：判定表 + 装饰器行为。

use super::*;
use crate::domain::ExecutionScope;
use workflow::SessionWorkflowMode;

fn scope() -> ExecutionScope {
    ExecutionScope::builder(
        "run_test",
        share::session_types::WorkspaceId::new("ws_test"),
        std::path::PathBuf::from("/tmp"),
    )
    .build()
}

fn call(tool: &str, input: serde_json::Value) -> ToolCall {
    ToolCall::new(tool, input, scope())
}

fn candidates() -> Vec<String> {
    vec!["wfl_a".to_owned(), "wfl_b".to_owned()]
}

#[test]
fn executing_allows_everything() {
    for tool in ["Bash", "Read", "workflow_create", "workflow_update"] {
        assert!(evaluate(
            &call(tool, serde_json::json!({})),
            SessionWorkflowMode::Executing,
            &candidates()
        )
        .is_none());
    }
}

#[test]
fn selecting_allows_only_the_four_entry_points() {
    for tool in ["workflow_create", "workflow_list", "workflow_query"] {
        assert!(
            evaluate(
                &call(tool, serde_json::json!({})),
                SessionWorkflowMode::Selecting,
                &candidates()
            )
            .is_none(),
            "{tool} must be allowed while selecting"
        );
    }
    assert!(evaluate(
        &call("workflow_update", serde_json::json!({"action": "activate"})),
        SessionWorkflowMode::Selecting,
        &candidates()
    )
    .is_none());
}

#[test]
fn selecting_blocks_everything_else_with_candidates() {
    for tool in [
        "Bash",
        "Read",
        "Agent",
        "workflow_replan",
        "workflow_update_node",
    ] {
        let reason = evaluate(
            &call(tool, serde_json::json!({})),
            SessionWorkflowMode::Selecting,
            &candidates(),
        )
        .unwrap_or_else(|| panic!("{tool} must be blocked while selecting"));
        assert!(reason.contains("wfl_a"), "{reason}");
        assert!(
            reason.contains("workflow_update(action=activate"),
            "{reason}"
        );
    }
}

#[test]
fn selecting_blocks_non_activate_actions_of_update() {
    for action in ["complete", "cancel", "deactivate", "fail"] {
        let reason = evaluate(
            &call("workflow_update", serde_json::json!({"action": action})),
            SessionWorkflowMode::Selecting,
            &candidates(),
        )
        .unwrap_or_else(|| panic!("action={action} must be blocked while selecting"));
        assert!(reason.contains("action=activate"), "{reason}");
    }
}

#[test]
fn empty_candidates_hint_points_to_create() {
    let reason = evaluate(
        &call("Bash", serde_json::json!({})),
        SessionWorkflowMode::Selecting,
        &[],
    )
    .expect("blocked");
    assert!(reason.contains("workflow_create"), "{reason}");
}

#[test]
fn missing_work_node_blocks_unattributed_agent() {
    let reason = evaluate_agent_dispatch(None).expect("no node must fail closed");
    assert!(reason.contains("serve"), "{reason}");
    assert!(reason.contains("Confirm"), "{reason}");
}

/// plan 只能规划，业务调研也必须先创建 research/work 节点。
#[test]
fn planner_agent_dispatch_is_rejected() {
    let reason = evaluate_agent_dispatch(Some(workflow::ServingNodeHint {
        workflow_id: "wf_1".to_owned(),
        node_id: workflow::NodeId::new("plan"),
        attempt: 1,
        role: workflow::Role::Planner,
        draft_pending: false,
    }))
    .expect("planner dispatch blocked");
    assert!(reason.contains("successors"), "{reason}");
}

/// 草稿未提交时禁止叠加另一个任务；显式 redispatch 是唯一重试入口。
#[test]
fn pending_draft_blocks_second_agent_dispatch() {
    let reason = evaluate_agent_dispatch(Some(workflow::ServingNodeHint {
        workflow_id: "wf_1".to_owned(),
        node_id: workflow::NodeId::new("research"),
        attempt: 1,
        role: workflow::Role::Explorer,
        draft_pending: true,
    }))
    .expect("pending draft blocked");
    assert!(reason.contains("redispatch"), "{reason}");
    assert!(evaluate_agent_dispatch(Some(workflow::ServingNodeHint {
        workflow_id: "wf_1".to_owned(),
        node_id: workflow::NodeId::new("research"),
        attempt: 2,
        role: workflow::Role::Explorer,
        draft_pending: false,
    }))
    .is_none());
}

// ── 装饰器级：真实包装行为 ─────────────────────────────────────────

use std::sync::atomic::{AtomicUsize, Ordering};

/// 本 crate 内异步执行替身：脚本返回 Future。
///
/// 不复用 testkit：tools dev-depend testkit 且 testkit depend tools，依赖图里
/// 存在两个 tools 实例，跨用替身会使 `ToolExecutionPort` trait 类型不一致。
struct ScriptedExecution<F> {
    script: F,
}

#[async_trait::async_trait]
impl<F, Fut> ToolExecutionPort for ScriptedExecution<F>
where
    F: for<'a> Fn(ToolInvocation, &'a ToolExecutionContext) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = ToolOutcome> + Send,
{
    async fn execute(
        &self,
        invocation: ToolInvocation,
        context: &ToolExecutionContext,
    ) -> ToolOutcome {
        (self.script)(invocation, context).await
    }
}

fn scripted_execution_async<F, Fut>(script: F) -> Arc<dyn ToolExecutionPort>
where
    F: for<'a> Fn(ToolInvocation, &'a ToolExecutionContext) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ToolOutcome> + Send,
{
    Arc::new(ScriptedExecution { script })
}

fn execution_context() -> crate::domain::ToolExecutionContext {
    let workspace = tempfile::tempdir().expect("workspace");
    crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
        .build()
}

/// 可编程的 Session 上下文端口替身。
struct FakeContextPort {
    mode: SessionWorkflowMode,
    candidates: Vec<String>,
}

impl workflow::WorkflowSessionContextPort for FakeContextPort {
    fn session_context(&self) -> workflow::SessionWorkflowContext {
        // 只读 mode；其余字段对 gate 无意义。
        let mut context = workflow::SessionWorkflowContext::new("ses_test");
        if self.mode == SessionWorkflowMode::Selecting {
            for id in &self.candidates {
                context.register(id.clone(), workflow::WorkflowStatus::Inactive);
            }
            context.reconcile(
                self.candidates
                    .iter()
                    .map(|id| (id.clone(), workflow::WorkflowStatus::Inactive)),
            );
        }
        context
    }

    fn reconcile_session_context(&self) -> SessionWorkflowMode {
        self.mode
    }

    fn selecting_candidates(&self) -> Vec<String> {
        self.candidates.clone()
    }
}

#[tokio::test]
async fn decorator_blocks_and_never_calls_inner_while_selecting() {
    let inner_calls = Arc::new(AtomicUsize::new(0));
    let counter = inner_calls.clone();
    let inner = scripted_execution_async(move |_invocation, _context| {
        counter.fetch_add(1, Ordering::SeqCst);
        let calls = counter.load(Ordering::SeqCst);
        async move { ToolOutcome::success_text(format!("inner-{calls}")) }
    });
    let gate = WorkflowGateExecution::new(
        inner,
        Arc::new(FakeContextPort {
            mode: SessionWorkflowMode::Selecting,
            candidates: candidates(),
        }),
    );
    let ctx = execution_context();
    let outcome = gate
        .execute(call("Bash", serde_json::json!({})), &ctx)
        .await;
    match outcome {
        ToolOutcome::Failure(failure) => {
            assert_eq!(failure.kind, ToolErrorKind::BlockedByState);
        }
        other => panic!("expected BlockedByState, got {other:?}"),
    }
    assert_eq!(inner_calls.load(Ordering::SeqCst), 0, "inner must not run");
}

#[tokio::test]
async fn decorator_passes_through_while_executing() {
    let inner_calls = Arc::new(AtomicUsize::new(0));
    let counter = inner_calls.clone();
    let inner = scripted_execution_async(move |_invocation, _context| {
        counter.fetch_add(1, Ordering::SeqCst);
        async move { ToolOutcome::success_text("passthrough") }
    });
    let gate = WorkflowGateExecution::new(
        inner,
        Arc::new(FakeContextPort {
            mode: SessionWorkflowMode::Executing,
            candidates: Vec::new(),
        }),
    );
    let ctx = execution_context();
    let outcome = gate
        .execute(call("Bash", serde_json::json!({})), &ctx)
        .await;
    assert!(matches!(outcome, ToolOutcome::Success(_)));
    assert_eq!(inner_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn decorator_allows_activate_but_blocks_other_update_actions() {
    let inner =
        scripted_execution_async(|_invocation, _context| async { ToolOutcome::success_text("ok") });
    let gate = WorkflowGateExecution::new(
        inner,
        Arc::new(FakeContextPort {
            mode: SessionWorkflowMode::Selecting,
            candidates: candidates(),
        }),
    );
    let ctx = execution_context();
    let activate = gate
        .execute(
            call(
                "workflow_update",
                serde_json::json!({"action": "activate", "workflow_id": "wfl_a"}),
            ),
            &ctx,
        )
        .await;
    assert!(matches!(activate, ToolOutcome::Success(_)));

    let complete = gate
        .execute(
            call("workflow_update", serde_json::json!({"action": "complete"})),
            &ctx,
        )
        .await;
    assert!(matches!(complete, ToolOutcome::Failure(_)));
}

/// 回归（端到端验收发现）：Selecting 下只读轨迹检索 MUST 放行——
/// 已完成 workflow 的结论与过程仍要能回查。
#[test]
fn selecting_allows_read_only_trace_tools() {
    for tool in [
        "workflow_query",
        "workflow_locate_trace",
        "workflow_fetch_trace",
        "workflow_list",
        "workflow_create",
    ] {
        let call = call(tool, serde_json::json!({}));
        assert!(
            evaluate(&call, workflow::SessionWorkflowMode::Selecting, &[]).is_none(),
            "{tool} must be allowed in Selecting"
        );
    }
}

/// 写类步骤工具仍然被拦。
#[test]
fn selecting_still_blocks_step_tools() {
    for tool in ["workflow_update_node", "workflow_replan"] {
        let call = call(tool, serde_json::json!({}));
        assert!(
            evaluate(&call, workflow::SessionWorkflowMode::Selecting, &[]).is_some(),
            "{tool} must be blocked in Selecting"
        );
    }
}
