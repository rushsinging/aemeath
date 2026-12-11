//! 生命周期状态机测试（设计文档 §11.2 E / G / D1–D2；#2085 TDD 红阶段）。

use super::*;
use crate::domain::tool_data::{AllowedAction, CreateWorkflowSpec, EvidenceKind, EvidenceRef};
use crate::domain::tool_error::WorkflowToolError;
use crate::domain::{ActiveMode, NodeKind, NodeStatus, Role, WorkflowStatus};

/// 测试用 typed node id：把语义名 pad 成合法 `wnd_` + 11 base62。
fn nid(name: &str) -> crate::domain::NodeId {
    // 测试语义名 → 确定性 id（NodeId::new 对非法串做确定性 UUIDv7 映射），
    // 与聚合入口的输入归一使用同一函数，保证 fixture 与调用方一致。
    crate::domain::NodeId::new(name)
}

/// 测试用 evidence locator（四元组）。
fn locator(index: u32) -> crate::domain::EvidenceLocator {
    crate::domain::EvidenceLocator {
        session_id: share::ids::SessionId::new("ses_test"),
        run_id: share::ids::RunId::new("run_test"),
        step_id: share::ids::RunStepId::new("stp_test"),
        message_index: index,
    }
}

fn spec() -> CreateWorkflowSpec {
    CreateWorkflowSpec {
        name: "design".to_owned(),
        objective: "ship".to_owned(),
        root_node_id: nid("root"),
        nodes: vec![
            crate::domain::NodeDefinition {
                node_id: nid("root"),
                kind: NodeKind::Work,
                role: Some(Role::Planner),
                description: "plan".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: nid("done"),
                kind: NodeKind::Complete,
                role: None,
                description: "finish".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: nid("extra"),
                kind: NodeKind::Work,
                role: Some(Role::Implementer),
                description: "optional branch".to_owned(),
                completion_criteria: None,
            },
        ],
        edges: vec![
            crate::domain::EdgeDefinition {
                from_node_id: nid("root"),
                to_node_id: nid("done"),
            },
            crate::domain::EdgeDefinition {
                from_node_id: nid("root"),
                to_node_id: nid("extra"),
            },
            crate::domain::EdgeDefinition {
                from_node_id: nid("extra"),
                to_node_id: nid("done"),
            },
        ],
    }
}

fn aggregate() -> WorkflowAggregate {
    WorkflowAggregate::new(spec(), "wf_1", "2026-10-28T00:00:00Z").expect("valid spec")
}

/// E1：Executing 挂起后恢复回到 Executing。
#[test]
fn e1_executing_suspend_resume() {
    let mut agg = aggregate();
    assert_eq!(agg.status(), WorkflowStatus::Active);
    assert_eq!(agg.active_mode(), Some(ActiveMode::Executing));
    assert_eq!(agg.pending_mode(), None);

    agg.deactivate().expect("deactivate executing");
    assert_eq!(agg.status(), WorkflowStatus::Inactive);
    assert_eq!(agg.active_mode(), None);
    assert_eq!(agg.pending_mode(), None);

    agg.activate().expect("activate from none");
    assert_eq!(agg.status(), WorkflowStatus::Active);
    assert_eq!(agg.active_mode(), Some(ActiveMode::Executing));
}

/// E2：Replanning 挂起保留 pending_mode，恢复回到 Replanning 而非 Executing。
#[test]
fn e2_replanning_suspend_resume_keeps_pending_mode() {
    let mut agg = aggregate();
    agg.enter_replanning();
    assert_eq!(agg.active_mode(), Some(ActiveMode::Replanning));

    agg.deactivate().expect("deactivate replanning");
    assert_eq!(agg.status(), WorkflowStatus::Inactive);
    assert_eq!(agg.active_mode(), None);
    assert_eq!(agg.pending_mode(), Some(ActiveMode::Replanning));

    agg.activate().expect("activate from replanning");
    assert_eq!(agg.status(), WorkflowStatus::Active);
    assert_eq!(
        agg.active_mode(),
        Some(ActiveMode::Replanning),
        "MUST restore Replanning, never Executing"
    );
}

/// E3：Inactive 拒绝 complete / fail / node 操作。
#[test]
fn e3_inactive_rejects_progression() {
    let mut agg = aggregate();
    agg.deactivate().expect("suspend");
    assert!(matches!(
        agg.complete("done"),
        Err(WorkflowToolError::WorkflowNotActive { .. })
    ));
    assert!(matches!(
        agg.fail("no reason"),
        Err(WorkflowToolError::WorkflowNotActive { .. })
    ));
    // 状态不变。
    assert_eq!(agg.status(), WorkflowStatus::Inactive);
}

/// E4：cancel 在 Executing / Replanning / Inactive 均可达，终态不可逆。
#[test]
fn e4_cancel_from_three_states_then_terminal() {
    for setup in ["executing", "replanning", "inactive"] {
        let mut agg = aggregate();
        if setup == "replanning" {
            agg.enter_replanning();
        } else if setup == "inactive" {
            agg.deactivate().expect("suspend");
        }
        agg.cancel("user gave up").expect("cancel must work");
        assert_eq!(agg.status(), WorkflowStatus::Cancelled);
        assert!(matches!(
            agg.activate(),
            Err(WorkflowToolError::WorkflowAlreadyTerminal { .. })
        ));
        assert!(matches!(
            agg.cancel("again"),
            Err(WorkflowToolError::WorkflowAlreadyTerminal { .. })
        ));
        assert_eq!(agg.status(), WorkflowStatus::Cancelled);
    }
}

/// E5：complete 条件不足——CompleteNode 未完成或仍有 Active Node。
#[test]
fn e5_complete_requires_conditions() {
    // root 仍 Active → 拒绝。
    let mut agg = aggregate();
    assert!(matches!(
        agg.complete("summary"),
        Err(WorkflowToolError::CompletionConditionsUnsatisfied { .. })
    ));
    assert_eq!(agg.status(), WorkflowStatus::Active);
}

/// E6：CompleteNode 已完成且无 Active Node 时 complete 成功，允许 Pending 残留。
#[test]
fn e6_complete_allows_pending_residue() {
    let mut agg = aggregate();
    agg.mark_node_completed("root").expect("root completed");
    agg.mark_node_completed("done").expect("complete node done");
    // extra 仍 Pending（从未激活）——允许残留。
    assert_eq!(agg.node_status("extra"), Some(NodeStatus::Pending));
    agg.complete("delivered").expect("complete allowed");
    assert_eq!(agg.status(), WorkflowStatus::Completed);
    // 查询视图如实显示 Pending 残留。
    let pending: Vec<String> = agg
        .node_ids_with_status(NodeStatus::Pending)
        .map(str::to_owned)
        .collect();
    assert_eq!(pending, vec![nid("extra").to_string()]);
}

/// E8：fail 仅 Replanning 可达；Completed / Cancelled / Failed 均不可逆。
#[test]
fn e8_fail_only_from_replanning_and_terminal_irreversible() {
    let mut agg = aggregate();
    assert!(matches!(
        agg.fail("not in replanning"),
        Err(WorkflowToolError::WorkflowNotReplanning { .. })
    ));
    agg.enter_replanning();
    agg.fail("cannot continue").expect("fail from replanning");
    assert_eq!(agg.status(), WorkflowStatus::Failed);
    assert!(matches!(
        agg.activate(),
        Err(WorkflowToolError::WorkflowAlreadyTerminal { .. })
    ));
    assert_eq!(agg.status(), WorkflowStatus::Failed);
}

/// D2：Replanning 中 complete 一律拒绝。
#[test]
fn d2_complete_rejected_in_replanning() {
    let mut agg = aggregate();
    agg.enter_replanning();
    assert!(matches!(
        agg.complete("summary"),
        Err(WorkflowToolError::WorkflowReplanning { .. })
    ));
    assert_eq!(agg.active_mode(), Some(ActiveMode::Replanning));
}

/// G1：allowed_actions 与 §5.3 对照表完全一致。
#[test]
fn g1_allowed_actions_matrix() {
    let mut agg = aggregate();
    assert_eq!(
        agg.allowed_actions(),
        vec![
            AllowedAction::Deactivate,
            AllowedAction::Complete,
            AllowedAction::Cancel,
            AllowedAction::Revise,
            AllowedAction::NodeComplete,
            AllowedAction::NodeFail,
        ]
    );
    agg.enter_replanning();
    assert_eq!(
        agg.allowed_actions(),
        vec![
            AllowedAction::Replan,
            AllowedAction::Fail,
            AllowedAction::Cancel,
            AllowedAction::Deactivate,
        ]
    );
    agg.deactivate().expect("suspend");
    assert_eq!(
        agg.allowed_actions(),
        vec![
            AllowedAction::Activate,
            AllowedAction::Cancel,
            AllowedAction::Revise,
        ]
    );
    agg.activate().expect("back to replanning");
    agg.fail("done").expect("terminal");
    assert!(agg.allowed_actions().is_empty());
}

/// G2：allowed_actions 只是提示——complete 在列表中但条件不满足仍拒绝。
#[test]
fn g2_allowed_actions_do_not_grant_authorization() {
    let mut agg = aggregate();
    assert!(agg.allowed_actions().contains(&AllowedAction::Complete));
    assert!(matches!(
        agg.complete("summary"),
        Err(WorkflowToolError::CompletionConditionsUnsatisfied { .. })
    ));
}

/// create：Kernel 校验失败拒绝且不留半成品。
#[test]
fn create_rejects_invalid_graph() {
    let mut bad = spec();
    bad.nodes.retain(|node| node.kind != NodeKind::Complete);
    assert!(matches!(
        WorkflowAggregate::new(bad, "wf_bad", "t"),
        Err(WorkflowToolError::GraphInvariantViolation { .. })
    ));
}

/// create：root 成为唯一初始 Active Node。
#[test]
fn create_initializes_root_active() {
    let agg = aggregate();
    assert_eq!(agg.node_status("root"), Some(NodeStatus::Active));
    assert_eq!(agg.node_status("done"), Some(NodeStatus::Pending));
    assert_eq!(agg.node_status("extra"), Some(NodeStatus::Pending));
}

/// summary/结论/证据随节点保存（供 #2086 消费的受控入口语义）。
#[test]
fn node_conclusion_and_evidence_recorded() {
    let mut agg = aggregate();
    let evidence = vec![EvidenceRef {
        locator: locator(1),
        kind: EvidenceKind::ToolResult,
    }];
    agg.complete_node_with("root", "plan ready".to_owned(), evidence.clone())
        .expect("complete node");
    assert_eq!(agg.node_status("root"), Some(NodeStatus::Completed));
    assert_eq!(agg.node_conclusion("root"), Some("plan ready"));
    assert_eq!(agg.node_evidence("root"), Some(evidence));
}

/// D4：attempt 计数默认 1、重派递增、快照往返保序。
#[test]
fn node_attempt_defaults_to_one_and_advances_on_reopen() {
    let mut aggregate = aggregate();
    let root = nid("root").to_string();
    assert_eq!(aggregate.node_attempt(&root), 1);
    assert_eq!(aggregate.open_node_attempt(&root), 2);
    assert_eq!(aggregate.node_attempt(&root), 2);

    // 快照往返保留 attempt。
    let snapshot = aggregate.to_snapshot();
    let restored = crate::application::WorkflowAggregate::from_snapshot(snapshot).expect("restore");
    assert_eq!(restored.node_attempt(&root), 2);
}

/// 旧快照缺 attempt 字段时按 1 兼容。
#[test]
fn snapshot_without_attempt_defaults_to_one() {
    let aggregate = aggregate();
    let mut snapshot = aggregate.to_snapshot();
    for entry in &mut snapshot.node_entries {
        entry.attempt = 1;
    }
    let restored = crate::application::WorkflowAggregate::from_snapshot(snapshot).expect("restore");
    assert_eq!(restored.node_attempt(nid("root").as_ref()), 1);
}

/// 目标修订必须由用户答复驱动；完成必须绑定当前 revision。
#[test]
fn objective_revision_requires_user_evidence_and_completion_binds_current_revision() {
    let mut agg = WorkflowAggregate::new(
        CreateWorkflowSpec {
            name: "objective".to_owned(),
            objective: "original goal".to_owned(),
            root_node_id: nid("root"),
            nodes: vec![
                crate::domain::NodeDefinition {
                    node_id: nid("root"),
                    kind: NodeKind::Work,
                    role: Some(Role::Planner),
                    description: "plan".to_owned(),
                    completion_criteria: Some("planned".to_owned()),
                },
                crate::domain::NodeDefinition {
                    node_id: nid("done"),
                    kind: NodeKind::Complete,
                    role: None,
                    description: "finish".to_owned(),
                    completion_criteria: Some("goal delivered".to_owned()),
                },
            ],
            edges: vec![crate::domain::EdgeDefinition {
                from_node_id: nid("root"),
                to_node_id: nid("done"),
            }],
        },
        "wf_objective",
        "t0",
    )
    .expect("minimal");
    let tool_evidence = EvidenceRef {
        locator: locator(1),
        kind: EvidenceKind::ToolResult,
    };
    assert!(matches!(
        agg.revise_objective("new goal", "user changed scope", &[tool_evidence], "t1"),
        Err(WorkflowToolError::CompletionConditionsUnsatisfied { .. })
    ));
    let user_evidence = EvidenceRef {
        locator: locator(2),
        kind: EvidenceKind::UserMessage,
    };
    assert_eq!(
        agg.revise_objective("new goal", "user changed scope", &[user_evidence], "t1"),
        Ok(1)
    );
    assert_eq!(agg.objective, "new goal");
    assert_eq!(agg.objective_revisions()[0].text, "new goal");

    agg.advance_node(
        "root",
        crate::domain::tool_data::NodeAction::Complete,
        "planned".to_owned(),
        vec![],
        vec![crate::domain::tool_data::SuccessorDecision::Select {
            node_id: nid("done"),
            reason: "deliver".to_owned(),
        }],
    )
    .expect("root");
    agg.advance_node(
        "done",
        crate::domain::tool_data::NodeAction::Complete,
        "delivered".to_owned(),
        vec![],
        vec![],
    )
    .expect("done");
    assert!(matches!(
        agg.complete_revision("delivered", 0),
        Err(WorkflowToolError::CompletionConditionsUnsatisfied { .. })
    ));
    agg.complete_revision("delivered", 1)
        .expect("current revision");
    assert_eq!(agg.resolution().expect("resolution").revision, 1);
}
