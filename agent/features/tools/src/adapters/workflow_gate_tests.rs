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
