//! `SessionWorkflowContext` 的单测（#2160 D1 / Selecting）。

use super::*;

fn status_of(
    map: &'static [(&'static str, WorkflowStatus)],
) -> impl Fn(&str) -> Option<WorkflowStatus> {
    move |id: &str| {
        map.iter()
            .find(|(candidate, _)| *candidate == id)
            .map(|(_, status)| *status)
    }
}

fn statuses(map: &'static [(&'static str, WorkflowStatus)]) -> Vec<(String, WorkflowStatus)> {
    map.iter()
        .map(|(id, status)| ((*id).to_string(), *status))
        .collect()
}

#[test]
fn new_context_is_executing_without_candidates() {
    let context = SessionWorkflowContext::new("ses_1");
    assert_eq!(context.mode(), SessionWorkflowMode::Executing);
    assert!(context.should_autostart_minimal_graph());
    assert!(context.active_workflow_id().is_none());
}

#[test]
fn register_active_sets_pointer_and_keeps_executing() {
    let mut context = SessionWorkflowContext::new("ses_1");
    context.register("wfl_a", WorkflowStatus::Active);
    assert_eq!(context.active_workflow_id(), Some("wfl_a"));
    assert!(!context.should_autostart_minimal_graph());
    let mode = context.reconcile(statuses(&[("wfl_a", WorkflowStatus::Active)]));
    assert_eq!(mode, SessionWorkflowMode::Executing);
}

#[test]
fn reconcile_enters_selecting_when_only_inactive_candidates() {
    let mut context = SessionWorkflowContext::new("ses_1");
    context.register("wfl_a", WorkflowStatus::Active);
    context.register("wfl_b", WorkflowStatus::Inactive);
    // 模拟 active 离开 Active（deactivate）
    context.register("wfl_a", WorkflowStatus::Inactive);
    let mode = context.reconcile(statuses(&[
        ("wfl_a", WorkflowStatus::Inactive),
        ("wfl_b", WorkflowStatus::Inactive),
    ]));
    assert_eq!(mode, SessionWorkflowMode::Selecting);
    assert_eq!(
        context.mode_reason(),
        Some(SessionWorkflowModeReason::InactiveCandidates)
    );
    assert_eq!(
        context.candidates(status_of(&[
            ("wfl_a", WorkflowStatus::Inactive),
            ("wfl_b", WorkflowStatus::Inactive),
        ])),
        vec!["wfl_a".to_string(), "wfl_b".to_string()]
    );
}

#[test]
fn terminal_workflows_are_not_candidates() {
    let mut context = SessionWorkflowContext::new("ses_1");
    context.register("wfl_done", WorkflowStatus::Completed);
    let mode = context.reconcile(statuses(&[("wfl_done", WorkflowStatus::Completed)]));
    assert_eq!(mode, SessionWorkflowMode::Executing);
    assert!(context
        .candidates(status_of(&[("wfl_done", WorkflowStatus::Completed)]))
        .is_empty());
}

#[test]
fn resolve_selecting_returns_to_executing() {
    let mut context = SessionWorkflowContext::new("ses_1");
    context.register("wfl_a", WorkflowStatus::Inactive);
    context.reconcile(statuses(&[("wfl_a", WorkflowStatus::Inactive)]));
    assert_eq!(context.mode(), SessionWorkflowMode::Selecting);

    context.resolve_selecting("wfl_a");
    assert_eq!(context.mode(), SessionWorkflowMode::Executing);
    assert_eq!(context.active_workflow_id(), Some("wfl_a"));
    assert_eq!(
        context.mode_reason(),
        Some(SessionWorkflowModeReason::Activated)
    );
}

#[test]
fn on_created_enters_executing() {
    let mut context = SessionWorkflowContext::new("ses_1");
    context.register("wfl_old", WorkflowStatus::Inactive);
    context.reconcile(statuses(&[("wfl_old", WorkflowStatus::Inactive)]));
    assert_eq!(context.mode(), SessionWorkflowMode::Selecting);

    context.on_created("wfl_new");
    assert_eq!(context.mode(), SessionWorkflowMode::Executing);
    assert_eq!(context.active_workflow_id(), Some("wfl_new"));
    assert!(context.workflow_ids().contains("wfl_new"));
}

#[test]
fn reset_clears_visibility_and_mode() {
    let mut context = SessionWorkflowContext::new("ses_1");
    context.on_created("wfl_a");
    context.reset();
    assert_eq!(context.mode(), SessionWorkflowMode::Executing);
    assert!(context.workflow_ids().is_empty());
    assert!(context.active_workflow_id().is_none());
    assert!(context.should_autostart_minimal_graph());
}

#[test]
fn mode_change_bumps_revision_but_reason_only_updates() {
    let mut context = SessionWorkflowContext::new("ses_1");
    assert_eq!(context.revision(), 0);
    context.on_created("wfl_a");
    assert_eq!(context.mode(), SessionWorkflowMode::Executing);
    // mode 未变（默认 Executing），revision 不变；reason 仍更新为 Created。
    assert_eq!(context.revision(), 0);
    assert_eq!(
        context.mode_reason(),
        Some(SessionWorkflowModeReason::Created)
    );

    context.register("wfl_a", WorkflowStatus::Inactive);
    context.reconcile(statuses(&[("wfl_a", WorkflowStatus::Inactive)]));
    assert_eq!(context.mode(), SessionWorkflowMode::Selecting);
    assert_eq!(context.revision(), 1);
}

#[test]
fn validate_rejects_dangling_active_pointer() {
    let mut context = SessionWorkflowContext::new("ses_1");
    context.active_workflow_id = Some("wfl_missing".to_string());
    assert!(context.validate().is_err());
}

#[test]
fn serde_roundtrip_and_legacy_compat() {
    let mut context = SessionWorkflowContext::new("ses_1");
    context.on_created("wfl_a");
    let json = serde_json::to_string(&context).expect("serialize");
    let restored: SessionWorkflowContext = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(restored, context);

    // 旧索引文件只有 workflow_ids / active_workflow_id：mode 缺省为 Executing。
    let legacy = r#"{"session_id":"ses_1","workflow_ids":["wfl_a"],"active_workflow_id":"wfl_a"}"#;
    let restored: SessionWorkflowContext = serde_json::from_str(legacy).expect("legacy");
    assert_eq!(restored.mode(), SessionWorkflowMode::Executing);
    assert_eq!(restored.active_workflow_id(), Some("wfl_a"));
    assert_eq!(restored.revision(), 0);
}
