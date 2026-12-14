//! S4：失效 attempt 的写工具准入测试（#2225）。

use std::sync::Arc;

use super::Agent;
use crate::application::tool::agent::ToolCall;
use tools::composition::TestCatalogExecutionFactory;
use tools::published::execution::ToolExecutionOutcome;
use tools::{
    CancellationDeclaration, ConcurrencyDeclaration, InputSafetyDeclaration, ToolCapabilities,
    ToolDescriptor, ToolErrorKind, ToolName,
};
use workflow::ports::{AttemptInvalidated, ServingNodeHint, WorkflowStateHint, WorkflowStateProbe};

struct Probe {
    valid: bool,
}

impl WorkflowStateProbe for Probe {
    fn active_state(&self) -> Option<WorkflowStateHint> {
        None
    }

    fn validate_attempt(&self, binding: &ServingNodeHint) -> Result<(), AttemptInvalidated> {
        if self.valid {
            Ok(())
        } else {
            Err(AttemptInvalidated {
                workflow_id: binding.workflow_id.clone(),
                node_id: binding.node_id.to_string(),
                attempt: binding.attempt,
                reason: "attempt was redispatched".to_owned(),
            })
        }
    }
}

fn descriptor(name: &str, capabilities: ToolCapabilities) -> ToolDescriptor {
    ToolDescriptor {
        name: ToolName::new(name),
        description: name.to_owned(),
        input_schema: serde_json::json!({"type": "object"}),
        required_capabilities: capabilities,
        concurrency: ConcurrencyDeclaration::safe(),
        cancellation: CancellationDeclaration::Cooperative,
        timeout_secs: 30,
        max_timeout_secs: 300,
        read_only: capabilities == ToolCapabilities::Read,
        input_safety: InputSafetyDeclaration::Always,
        data_schema: serde_json::Value::Null,
        background_log_direct: false,
    }
}

fn agent(valid: bool) -> Agent {
    let temp = tempfile::tempdir().expect("workspace");
    let ctx = crate::application::run::workspace_test_support::test_tool_execution_context(
        temp.path().to_path_buf(),
        tokio_util::sync::CancellationToken::new(),
    );
    let registry = TestCatalogExecutionFactory::new();
    let mut agent = Agent::for_test(&registry, ctx, 1);
    agent.catalog.tools = vec![
        descriptor("Write", ToolCapabilities::Write),
        descriptor("Bash", ToolCapabilities::Execute | ToolCapabilities::Write),
        descriptor("Read", ToolCapabilities::Read),
        descriptor("Agent", ToolCapabilities::Dispatch),
        descriptor("TaskWrite", ToolCapabilities::TaskWrite),
    ];
    agent.workflow_binding = Some(ServingNodeHint {
        workflow_id: "wf_s4".to_owned(),
        node_id: workflow::NodeId::new("work"),
        attempt: 1,
        role: workflow::Role::Implementer,
        draft_pending: false,
    });
    agent.workflow_probe = Some(Arc::new(Probe { valid }));
    agent
}

fn call(name: &str) -> ToolCall {
    ToolCall {
        provider_id: "provider-test".to_owned(),
        id: sdk::ids::ToolCallId::from_legacy_or_new(name),
        name: name.to_owned(),
        index: 0,
        input: serde_json::json!({}),
    }
}

#[test]
fn invalid_attempt_rejects_write_and_execute_tools() {
    let agent = agent(false);
    for name in ["Write", "Bash", "Agent", "TaskWrite"] {
        let outcome = agent
            .stale_write_rejection(&call(name))
            .expect("write must be blocked");
        let failure = match outcome {
            ToolExecutionOutcome::Failure(failure) => failure,
            other => panic!("expected failure, got {other:?}"),
        };
        assert_eq!(failure.kind, ToolErrorKind::BlockedByState);
        assert!(
            failure.safe_message.contains("stale workflow attempt"),
            "{}",
            failure.safe_message
        );
    }
}

#[test]
fn invalid_attempt_allows_read_only_tools() {
    let agent = agent(false);
    assert!(
        agent.stale_write_rejection(&call("Read")).is_none(),
        "只读工具不得被拦截"
    );
}

/// 拒绝发生在工具执行前：工作区已有内容不被旧执行覆盖。
#[test]
fn stale_write_is_rejected_before_touching_workspace() {
    let dir = tempfile::tempdir().expect("workspace");
    let file = dir.path().join("shared.txt");
    std::fs::write(&file, "new work").expect("seed");
    let agent = agent(false);
    let outcome = agent
        .stale_write_rejection(&call("Write"))
        .expect("stale write must be blocked");
    assert!(matches!(outcome, ToolExecutionOutcome::Failure(_)));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new work");
}

#[test]
fn valid_attempt_allows_writes() {
    let agent = agent(true);
    assert!(agent.stale_write_rejection(&call("Write")).is_none());
    assert!(agent.stale_write_rejection(&call("Bash")).is_none());
}
