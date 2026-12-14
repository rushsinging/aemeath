//! Replanning continuation 测试（设计文档 §11.2 D3–D10；#2087 TDD 红阶段）。

use super::*;
use crate::domain::tool_data::{
    CreateWorkflowSpec, NodeAction, PendingNodeUpdate, PendingRewrites, RejoinEdge, ReplanBoundary,
    ReplanWorkflowCommand,
};
use crate::domain::tool_error::WorkflowToolError;
use crate::domain::{ActiveMode, NodeKind, NodeStatus, Role, WorkflowStatus};

/// 测试用 typed node id：把语义名 pad 成合法 `wnd_` + 11 base62。
fn nid(name: &str) -> crate::domain::NodeId {
    // 测试语义名 → 确定性 id（NodeId::new 对非法串做确定性 UUIDv7 映射），
    // 与聚合入口的输入归一使用同一函数，保证 fixture 与调用方一致。
    crate::domain::NodeId::new(name)
}

fn node(node_id: &str, kind: NodeKind) -> crate::domain::NodeDefinition {
    crate::domain::NodeDefinition {
        node_id: nid(node_id),
        kind,
        role: if kind == NodeKind::Work {
            Some(Role::Implementer)
        } else {
            None
        },
        description: node_id.to_owned(),
        completion_criteria: None,
    }
}

fn edge(from: &str, to: &str) -> crate::domain::EdgeDefinition {
    crate::domain::EdgeDefinition {
        from_node_id: nid(from),
        to_node_id: nid(to),
    }
}

/// 菱形：root → left / right → join → done。
fn spec() -> CreateWorkflowSpec {
    CreateWorkflowSpec {
        name: "d".to_owned(),
        objective: "o".to_owned(),
        root_node_id: nid("root"),
        nodes: vec![
            node("root", NodeKind::Work),
            node("left", NodeKind::Work),
            node("right", NodeKind::Work),
            node("join", NodeKind::Work),
            node("done", NodeKind::Complete),
        ],
        edges: vec![
            edge("root", "left"),
            edge("root", "right"),
            edge("left", "join"),
            edge("right", "join"),
            edge("join", "done"),
        ],
    }
}

/// root 完成分叉后 fail left：right 转 Stopped，join/done Pending，全局 Replanning。
fn replanning_aggregate() -> WorkflowAggregate {
    let mut agg = WorkflowAggregate::new(spec(), "wf_1", "t0").expect("valid");
    agg.advance_node(
        "root",
        NodeAction::Complete,
        "fork".to_owned(),
        vec![],
        vec![decision("left"), decision("right")],
    )
    .expect("fork");
    agg.advance_node(
        "left",
        NodeAction::Fail,
        "left broken".to_owned(),
        vec![],
        vec![],
    )
    .expect("fail left");
    assert_eq!(agg.active_mode(), Some(ActiveMode::Replanning));
    assert_eq!(agg.node_status("right"), Some(NodeStatus::Stopped));
    agg
}

fn decision(node_id: &str) -> crate::domain::tool_data::SuccessorDecision {
    crate::domain::tool_data::SuccessorDecision::Select {
        node_id: nid(node_id),
        reason: "go".to_owned(),
    }
}

fn fix_node(node_id: &str) -> crate::domain::NodeDefinition {
    crate::domain::NodeDefinition {
        node_id: nid(node_id),
        kind: NodeKind::Work,
        role: Some(Role::Planner),
        description: "continuation".to_owned(),
        completion_criteria: None,
    }
}

fn replan_command(
    new_nodes: Vec<crate::domain::NodeDefinition>,
    rejoin: Vec<(&str, &str)>,
    entries: Vec<&str>,
) -> ReplanWorkflowCommand {
    ReplanWorkflowCommand {
        workflow_id: "wf_1".to_owned(),
        boundary: ReplanBoundary {
            trigger_node_id: nid("left"),
            stopped_node_ids: vec![nid("right")],
            frozen_fact_refs: vec![],
        },
        new_nodes,
        new_edges: vec![],
        entry_node_ids: entries.into_iter().map(nid).collect(),
        rejoin_edges: rejoin
            .into_iter()
            .map(|(from, target)| RejoinEdge {
                from_node_id: nid(from),
                target_node_id: nid(target),
            })
            .collect(),
        pending_rewrites: None,
    }
}

/// D3：合法 continuation——fix rejoin 到既有 Pending join，回 Executing。
#[test]
fn d3_valid_continuation_resumes_executing() {
    let mut agg = replanning_aggregate();
    let outcome = agg
        .replan(replan_command(
            vec![fix_node("fix")],
            vec![("fix", "join")],
            vec!["fix"],
        ))
        .expect("replan");
    assert_eq!(agg.active_mode(), Some(ActiveMode::Executing));
    assert_eq!(outcome.activated_node_ids, vec![nid("fix")]);
    assert_eq!(agg.node_status("fix"), Some(NodeStatus::Active));
    assert_eq!(
        agg.node_status("join"),
        Some(NodeStatus::Pending),
        "rejoin target 不激活"
    );
    // 冻结历史不变。
    assert_eq!(agg.node_status("left"), Some(NodeStatus::Failed));
    assert_eq!(agg.node_status("right"), Some(NodeStatus::Stopped));
}

/// RRR7：有合法候选时，错误目标/非法输入是 InvalidReplanInput，不是无路可走。
#[test]
fn d4_invalid_target_reports_legal_candidates() {
    let mut agg = replanning_aggregate();
    let error = agg
        .replan(replan_command(
            vec![fix_node("fix")],
            vec![("fix", "ghost")],
            vec!["fix"],
        ))
        .expect_err("must reject");
    match error {
        WorkflowToolError::InvalidReplanInput {
            subject,
            legal_rejoin_targets,
            suggested_actions,
        } => {
            assert!(subject.contains("illegal rejoin target"), "{subject}");
            assert!(
                legal_rejoin_targets
                    .iter()
                    .any(|target| target == &nid("join").to_string()),
                "{legal_rejoin_targets:?}"
            );
            assert!(
                suggested_actions
                    .iter()
                    .any(|action| action.contains("do not call supersede")),
                "{suggested_actions:?}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(agg.active_mode(), Some(ActiveMode::Replanning));
}

/// D5：直连 CompleteNode 被拒（存在合法候选时给输入错误与候选）。
#[test]
fn d5_direct_complete_node_rejected() {
    let mut agg = replanning_aggregate();
    let error = agg
        .replan(replan_command(
            vec![fix_node("fix")],
            vec![("fix", "done")],
            vec!["fix"],
        ))
        .expect_err("must reject");
    assert!(
        matches!(error, WorkflowToolError::InvalidReplanInput { .. }),
        "{error:?}"
    );
    assert_eq!(agg.active_mode(), Some(ActiveMode::Replanning));
}

/// D6：非法 target——Failed / Stopped / Completed / Active / 本次新建。
#[test]
fn d6_illegal_targets_rejected() {
    let mut agg = replanning_aggregate();
    for target in ["left", "right", "root", "fix"] {
        let error = agg
            .replan(replan_command(
                vec![fix_node("fix")],
                vec![("fix", target)],
                vec!["fix"],
            ))
            .expect_err(target);
        assert!(
            matches!(error, WorkflowToolError::InvalidReplanInput { .. }),
            "{target}: {error:?}"
        );
    }
    assert_eq!(agg.active_mode(), Some(ActiveMode::Replanning));
}

/// D7：entry 无有效到 CompleteNode 的路径 → 输入错误并列出候选。
#[test]
fn d7_entry_without_path_rejected() {
    let mut agg = replanning_aggregate();
    let error = agg
        .replan(replan_command(
            vec![fix_node("fix2")],
            vec![("fix", "join")],
            vec!["fix2"],
        ))
        .expect_err("must reject");
    assert!(
        matches!(error, WorkflowToolError::InvalidReplanInput { .. }),
        "{error:?}"
    );
}

/// 只有 Complete 仍 Pending（无任何合法候选）时才是 WorkflowCannotContinue。
#[test]
fn replan_without_any_legal_target_reports_cannot_continue() {
    let spec = CreateWorkflowSpec {
        name: "tail".to_owned(),
        objective: "o".to_owned(),
        root_node_id: nid("root"),
        nodes: vec![
            node("root", NodeKind::Work),
            node("done", NodeKind::Complete),
        ],
        edges: vec![edge("root", "done")],
    };
    let mut agg = WorkflowAggregate::new(spec, "wf_tail", "t0").expect("valid");
    agg.advance_node("root", NodeAction::Fail, "boom".to_owned(), vec![], vec![])
        .expect("fail root");
    let error = agg
        .replan(replan_command(
            vec![fix_node("fix")],
            vec![("fix", "done")],
            vec!["fix"],
        ))
        .expect_err("no legal target");
    match error {
        WorkflowToolError::WorkflowCannotContinue {
            suggested_actions,
            blocking_reason,
            ..
        } => {
            assert!(blocking_reason.contains("no pending"), "{blocking_reason}");
            assert!(
                suggested_actions
                    .iter()
                    .any(|action| action.contains("supersedes_workflow_id")),
                "{suggested_actions:?}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

/// D8：冻结历史不可改——rewrites 作用于 Failed 节点 / remove CompleteNode / 新边接冻结节点。
#[test]
fn d8_frozen_history_immutable() {
    let mut agg = replanning_aggregate();
    // rewrites.update 作用于 Failed 节点。
    let mut command = replan_command(vec![fix_node("fix")], vec![("fix", "join")], vec!["fix"]);
    command.pending_rewrites = Some(PendingRewrites {
        update: vec![PendingNodeUpdate {
            node_id: nid("left"),
            description: Some("rewrite frozen".to_owned()),
            role: None,
            completion_criteria: None,
        }],
        remove: vec![],
    });
    let error = agg.replan(command).expect_err("must reject");
    assert!(matches!(error, WorkflowToolError::NodeHistoryFrozen { .. }));

    // rewrites.remove 作用于 CompleteNode。
    let mut agg2 = replanning_aggregate();
    let mut command = replan_command(vec![fix_node("fix")], vec![("fix", "join")], vec!["fix"]);
    command.pending_rewrites = Some(PendingRewrites {
        update: vec![],
        remove: vec![nid("done")],
    });
    let error = agg2.replan(command).expect_err("must reject");
    assert!(matches!(error, WorkflowToolError::NodeHistoryFrozen { .. }));
}

/// D8 变体：new_nodes 含 CompleteNode → GraphInvariantViolation。
#[test]
fn d8_new_complete_node_rejected() {
    let mut agg = replanning_aggregate();
    let error = agg
        .replan(replan_command(
            vec![fix_node("fix"), node("done2", NodeKind::Complete)],
            vec![("fix", "join")],
            vec!["fix"],
        ))
        .expect_err("must reject");
    assert!(matches!(
        error,
        WorkflowToolError::GraphInvariantViolation { .. }
    ));
}

/// D9：Replan 后旧后继不被触发；join 的旧前驱（Failed/Stopped）不消耗 AND-join。
#[test]
fn d9_old_successors_not_triggered_after_replan() {
    let mut agg = replanning_aggregate();
    agg.replan(replan_command(
        vec![fix_node("fix")],
        vec![("fix", "join")],
        vec!["fix"],
    ))
    .expect("replan");
    // join 仍 Pending：其旧前驱 left(Failed)/right(Stopped) 不满足 join。
    assert_eq!(agg.node_status("join"), Some(NodeStatus::Pending));
    // fix 完成选择 join 后，join 的有效前驱（fix）满足 → 激活。
    agg.advance_node(
        "fix",
        NodeAction::Complete,
        "fixed".to_owned(),
        vec![],
        vec![decision("join")],
    )
    .expect("fix complete");
    // 合并图中 join 的有效前驱只有 fix（旧边 left→join / right→join 的 from 已冻结排除）。
    assert_eq!(
        agg.node_status("join"),
        Some(NodeStatus::Active),
        "有效前驱满足后 join 应激活"
    );
}

/// D10：Replanning 中 fail → 不可逆 Failed。
#[test]
fn d10_fail_from_replanning() {
    let mut agg = replanning_aggregate();
    agg.fail("cannot continue").expect("fail");
    assert_eq!(agg.status(), WorkflowStatus::Failed);
    assert!(matches!(
        agg.activate(),
        Err(WorkflowToolError::WorkflowAlreadyTerminal { .. })
    ));
}

/// 非 Replanning 提交 replan → WorkflowNotReplanning。
#[test]
fn replan_rejected_when_executing() {
    let mut agg = WorkflowAggregate::new(spec(), "wf_1", "t0").expect("valid");
    let error = agg
        .replan(replan_command(
            vec![fix_node("fix")],
            vec![("fix", "join")],
            vec!["fix"],
        ))
        .expect_err("must reject");
    assert!(matches!(
        error,
        WorkflowToolError::WorkflowNotReplanning { .. }
    ));
}

/// pending_rewrites：更新与退役未生效 Pending；retired 集合如实返回。
#[test]
fn rewrites_update_and_retire_pending() {
    let mut agg = replanning_aggregate();
    // 造一个可选分支 pending：root → extra → done（加入 spec 时不存在；直接用 join 的 rewrites）。
    let mut command = replan_command(vec![fix_node("fix")], vec![("fix", "join")], vec!["fix"]);
    command.pending_rewrites = Some(PendingRewrites {
        update: vec![PendingNodeUpdate {
            node_id: nid("join"),
            description: Some("re-scoped".to_owned()),
            role: None,
            completion_criteria: None,
        }],
        remove: vec![],
    });
    let outcome = agg.replan(command).expect("replan");
    assert!(outcome.applied_node_ids.contains(&nid("join")));
    assert!(agg.node_exits("join").is_none(), "join 仍 Pending 无出口");
    // 描述更新可在节点定义中查到（join 仍存在）。
    assert!(agg.nodes.iter().any(|n| n.node_id == nid("join")));
}

/// RRR7：空边、空入口、非法来源分别给出具体输入错误与合法候选，不滑动取代。
#[test]
fn rrr7_replan_input_errors_are_specific_and_do_not_advance() {
    let mut agg = replanning_aggregate();
    let cases = vec![
        (
            "rejoin_edges is required",
            replan_command(vec![fix_node("fix")], vec![], vec!["fix"]),
        ),
        (
            "entry_node_ids is required",
            replan_command(vec![fix_node("fix")], vec![("fix", "join")], vec![]),
        ),
        (
            "rejoin from_node must be a new continuation node",
            replan_command(vec![fix_node("fix")], vec![("ghost", "join")], vec!["fix"]),
        ),
    ];
    for (expected, command) in cases {
        let error = agg.replan(command).expect_err(expected);
        match error {
            WorkflowToolError::InvalidReplanInput {
                subject,
                legal_rejoin_targets,
                suggested_actions,
            } => {
                assert!(subject.contains(expected), "{subject}");
                assert!(
                    legal_rejoin_targets
                        .iter()
                        .any(|target| target == &nid("join").to_string()),
                    "{legal_rejoin_targets:?}"
                );
                assert!(
                    suggested_actions
                        .iter()
                        .any(|action| action.contains("do not call supersede")),
                    "{suggested_actions:?}"
                );
            }
            other => panic!("{expected}: unexpected error: {other:?}"),
        }
        assert_eq!(agg.active_mode(), Some(ActiveMode::Replanning));
        assert_eq!(agg.node_status("join"), Some(NodeStatus::Pending));
    }
    // 修正输入后同一快照可继续 replan。
    agg.replan(replan_command(
        vec![fix_node("fix")],
        vec![("fix", "join")],
        vec!["fix"],
    ))
    .expect("valid replan");
    assert_eq!(agg.active_mode(), Some(ActiveMode::Executing));
}
