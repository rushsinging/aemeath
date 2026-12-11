//! 节点推进与隐式 AND-join 测试（设计文档 §11.2 B1–B5、C3–C4；#2086 TDD 红阶段）。

use super::*;
use crate::domain::tool_data::{EvidenceKind, EvidenceRef, NodeAction, SuccessorDecision};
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

fn node(node_id: &str, kind: NodeKind, role: Option<Role>) -> crate::domain::NodeDefinition {
    crate::domain::NodeDefinition {
        node_id: nid(node_id),
        kind,
        role,
        description: format!("{node_id} work"),
        completion_criteria: Some(format!("{node_id} complete")),
    }
}

fn work(node_id: &str) -> crate::domain::NodeDefinition {
    node(node_id, NodeKind::Work, Some(Role::Implementer))
}

fn edge(from: &str, to: &str) -> crate::domain::EdgeDefinition {
    crate::domain::EdgeDefinition {
        from_node_id: nid(from),
        to_node_id: nid(to),
    }
}

fn successor(node_id: &str) -> SuccessorDecision {
    SuccessorDecision::Select {
        node_id: nid(node_id),
        reason: "next step".to_owned(),
    }
}

/// 菱形：root → left / right → join → done。
fn diamond() -> WorkflowAggregate {
    let spec = crate::domain::tool_data::CreateWorkflowSpec {
        name: "diamond".to_owned(),
        objective: "join".to_owned(),
        root_node_id: nid("root"),
        nodes: vec![
            work("root"),
            work("left"),
            work("right"),
            work("join"),
            node("done", NodeKind::Complete, None),
        ],
        edges: vec![
            edge("root", "left"),
            edge("root", "right"),
            edge("left", "join"),
            edge("right", "join"),
            edge("join", "done"),
        ],
    };
    WorkflowAggregate::new(spec, "wf_1", "t0").expect("valid diamond")
}

#[test]
fn captured_dispatch_binding_rejects_late_results_after_redispatch_or_completion() {
    let mut aggregate = diamond();
    let binding = crate::ports::ServingNodeHint {
        workflow_id: "wf_1".to_owned(),
        node_id: nid("root"),
        attempt: 1,
        role: Role::Implementer,
        draft_pending: false,
    };
    aggregate.check_dispatch_binding(&binding).unwrap();
    aggregate.set_node_draft(binding.node_id.as_str(), "first");
    aggregate.redispatch_node(binding.node_id.as_str()).unwrap();
    assert!(aggregate.check_dispatch_binding(&binding).is_err());
    let current = crate::ports::ServingNodeHint {
        attempt: 2,
        ..binding.clone()
    };
    aggregate.check_dispatch_binding(&current).unwrap();
    aggregate
        .advance_node(
            "root",
            NodeAction::Complete,
            "finished".to_owned(),
            vec![],
            vec![successor("left"), successor("right")],
        )
        .unwrap();
    assert!(aggregate.check_dispatch_binding(&current).is_err());
}

#[test]
fn parallel_active_nodes_require_explicit_service_selection_and_resume_preserves_it() {
    let mut aggregate = diamond();
    aggregate
        .advance_node(
            "root",
            NodeAction::Complete,
            "split".to_owned(),
            vec![],
            vec![successor("left"), successor("right")],
        )
        .unwrap();
    assert!(aggregate.serving_work_node().is_none());
    aggregate
        .select_serving_node(nid("right").as_str())
        .unwrap();
    assert_eq!(aggregate.serving_work_node().unwrap().node_id, nid("right"));
    let restored = WorkflowAggregate::from_snapshot(aggregate.to_snapshot()).unwrap();
    assert_eq!(restored.serving_work_node().unwrap().node_id, nid("right"));
    aggregate
        .advance_node(
            "right",
            NodeAction::Complete,
            "done".to_owned(),
            vec![],
            vec![successor("join")],
        )
        .unwrap();
    assert_eq!(aggregate.serving_work_node().unwrap().node_id, nid("left"));
    assert!(aggregate.select_serving_node(nid("done").as_str()).is_err());
}

/// 正常续接：完成 plan 时创建新 work 节点，不经过 fail/replan。
#[test]
fn complete_can_create_new_successor_and_activate_it() {
    let mut agg = WorkflowAggregate::new(
        crate::domain::tool_data::CreateWorkflowSpec {
            name: "minimal".to_owned(),
            objective: "task".to_owned(),
            root_node_id: nid("plan"),
            nodes: vec![
                node("plan", NodeKind::Work, Some(Role::Planner)),
                node("done", NodeKind::Complete, None),
            ],
            edges: vec![edge("plan", "done")],
        },
        "wf_1",
        "t0",
    )
    .expect("minimal");
    let research = node("research", NodeKind::Work, Some(Role::Explorer));
    let outcome = agg
        .advance_node(
            "plan",
            NodeAction::Complete,
            "先调研再实现".to_owned(),
            vec![],
            vec![SuccessorDecision::Create {
                node: research.clone(),
                next_node_id: nid("done"),
                reason: "先调研再实现".to_owned(),
            }],
        )
        .expect("create successor");
    assert_eq!(outcome.node_status, NodeStatus::Completed);
    assert_eq!(outcome.activated_node_ids, vec![research.node_id.clone()]);
    assert_eq!(agg.node_status("research"), Some(NodeStatus::Active));
    assert_eq!(agg.node_status("done"), Some(NodeStatus::Pending));
    assert_eq!(agg.active_mode(), Some(ActiveMode::Executing));
}

/// 新节点不允许取代唯一 CompleteNode，失败时原图保持不变。
#[test]
fn new_complete_successor_is_rejected_without_mutating_graph() {
    let mut agg = diamond();
    let before = agg.to_snapshot();
    let illegal = node("another_done", NodeKind::Complete, None);
    let error = agg
        .advance_node(
            "root",
            NodeAction::Complete,
            "invalid".to_owned(),
            vec![],
            vec![SuccessorDecision::Create {
                node: illegal,
                next_node_id: nid("join"),
                reason: "invalid".to_owned(),
            }],
        )
        .expect_err("second complete node must fail");
    assert!(matches!(error, WorkflowToolError::InvalidSuccessor { .. }));
    assert_eq!(agg.to_snapshot(), before);
}

/// B1：单后继完成 → 后继激活，activated 一致。
#[test]
fn b1_single_successor_activates_next() {
    let mut agg = diamond();
    let outcome = agg
        .advance_node(
            "root",
            NodeAction::Complete,
            "both ready".to_owned(),
            vec![],
            vec![successor("left")],
        )
        .expect("root complete");
    assert_eq!(outcome.node_status, NodeStatus::Completed);
    assert_eq!(outcome.activated_node_ids, vec![nid("left")]);
    assert_eq!(agg.node_status("left"), Some(NodeStatus::Active));
    assert_eq!(
        agg.node_status("right"),
        Some(NodeStatus::Skipped),
        "未选择且无其他活动入边的分支应跳过"
    );
    assert_eq!(agg.status(), WorkflowStatus::Active);
}

/// B2：非 CompleteNode complete 缺 successors → InvalidSuccessor，状态不变。
#[test]
fn b2_missing_successors_rejected() {
    let mut agg = diamond();
    let before = agg.node_status("root");
    assert!(matches!(
        agg.advance_node(
            "root",
            NodeAction::Complete,
            "done".to_owned(),
            vec![],
            vec![]
        ),
        Err(WorkflowToolError::InvalidSuccessor { .. })
    ));
    assert_eq!(agg.node_status("root"), before, "节点状态不变");
    assert_eq!(agg.node_status("left"), Some(NodeStatus::Pending));
}

/// B3：successors 指向非直接后继 → InvalidSuccessor，节点保持 Active。
#[test]
fn b3_non_adjacent_successor_rejected() {
    let mut agg = diamond();
    assert!(matches!(
        agg.advance_node(
            "root",
            NodeAction::Complete,
            "skip".to_owned(),
            vec![],
            vec![successor("join")]
        ),
        Err(WorkflowToolError::InvalidSuccessor { .. })
    ));
    assert_eq!(agg.node_status("root"), Some(NodeStatus::Active));
    // join 不得被激活。
    assert_eq!(agg.node_status("join"), Some(NodeStatus::Pending));
}

/// B4：并行 + AND-join——部分完成保持 Pending，全齐且均选择后只激活一次。
#[test]
fn b4_and_join_activates_once() {
    let mut agg = diamond();
    agg.advance_node(
        "root",
        NodeAction::Complete,
        "fork".to_owned(),
        vec![],
        vec![successor("left"), successor("right")],
    )
    .expect("root complete forks");
    assert_eq!(agg.node_status("left"), Some(NodeStatus::Active));
    assert_eq!(agg.node_status("right"), Some(NodeStatus::Active));

    // left 完成 → join 仍 Pending（right 未完成）。
    agg.advance_node(
        "left",
        NodeAction::Complete,
        "left done".to_owned(),
        vec![],
        vec![successor("join")],
    )
    .expect("left complete");
    assert_eq!(agg.node_status("join"), Some(NodeStatus::Pending));

    // right 完成 → join 激活（一次）。
    let outcome = agg
        .advance_node(
            "right",
            NodeAction::Complete,
            "right done".to_owned(),
            vec![],
            vec![successor("join")],
        )
        .expect("right complete");
    assert_eq!(outcome.activated_node_ids, vec![nid("join")]);
    assert_eq!(agg.node_status("join"), Some(NodeStatus::Active));
}

/// B5：CompleteNode 完成不提交 successors；Workflow 不自动 Completed。
#[test]
fn b5_complete_node_finish_without_successors() {
    let mut agg = diamond();
    agg.advance_node(
        "root",
        NodeAction::Complete,
        "fork".to_owned(),
        vec![],
        vec![successor("left"), successor("right")],
    )
    .expect("fork");
    agg.advance_node(
        "left",
        NodeAction::Complete,
        "l".to_owned(),
        vec![],
        vec![successor("join")],
    )
    .expect("left");
    agg.advance_node(
        "right",
        NodeAction::Complete,
        "r".to_owned(),
        vec![],
        vec![successor("join")],
    )
    .expect("right");
    agg.advance_node(
        "join",
        NodeAction::Complete,
        "joined".to_owned(),
        vec![],
        vec![successor("done")],
    )
    .expect("join complete");

    // done 是 CompleteNode：完成时不提交 successors（传了要拒）。
    assert!(matches!(
        agg.advance_node(
            "done",
            NodeAction::Complete,
            "delivered".to_owned(),
            vec![],
            vec![successor("done")]
        ),
        Err(WorkflowToolError::InvalidSuccessor { .. })
    ));
    let outcome = agg
        .advance_node(
            "done",
            NodeAction::Complete,
            "delivered".to_owned(),
            vec![],
            vec![],
        )
        .expect("complete node done");
    assert_eq!(outcome.node_status, NodeStatus::Completed);
    assert!(outcome.activated_node_ids.is_empty());
    assert_eq!(agg.status(), WorkflowStatus::Active, "不自动 Completed");
    assert_eq!(agg.active_mode(), Some(ActiveMode::Executing));
}

/// fail 携带 successors → InvalidSuccessor。
#[test]
fn fail_with_successors_rejected() {
    let mut agg = diamond();
    assert!(matches!(
        agg.advance_node(
            "root",
            NodeAction::Fail,
            "broken".to_owned(),
            vec![],
            vec![successor("left")]
        ),
        Err(WorkflowToolError::InvalidSuccessor { .. })
    ));
    assert_eq!(
        agg.node_status("root"),
        Some(NodeStatus::Active),
        "状态不变"
    );
}

/// 同一 successors 列表内重复 node_id → InvalidSuccessor。
#[test]
fn duplicate_successors_rejected() {
    let mut agg = diamond();
    assert!(matches!(
        agg.advance_node(
            "root",
            NodeAction::Complete,
            "dup".to_owned(),
            vec![],
            vec![successor("left"), successor("left")]
        ),
        Err(WorkflowToolError::InvalidSuccessor { .. })
    ));
}

/// C3：Stopped 节点不可更新。
#[test]
fn c3_stopped_node_rejected() {
    let mut agg = diamond();
    // 先 fork 出两个 Active，再 fail left → right 转 Stopped。
    agg.advance_node(
        "root",
        NodeAction::Complete,
        "fork".to_owned(),
        vec![],
        vec![successor("left"), successor("right")],
    )
    .expect("fork");
    agg.advance_node(
        "left",
        NodeAction::Fail,
        "left broken".to_owned(),
        vec![],
        vec![],
    )
    .expect("left fail");
    assert_eq!(agg.node_status("right"), Some(NodeStatus::Stopped));
    // fail 使全局进入 Replanning，node_update 被更外层 Replanning 不变量
    // 先拒（D1 优先）；Stopped → NodeNotActive 的独立断言在 #2087（Replan
    // 成功回 Executing 后对遗留 Stopped 节点提交）补测。
    assert!(matches!(
        agg.advance_node(
            "right",
            NodeAction::Complete,
            "late".to_owned(),
            vec![],
            vec![successor("join")]
        ),
        Err(WorkflowToolError::WorkflowReplanning { .. })
    ));
    assert_eq!(
        agg.node_status("right"),
        Some(NodeStatus::Stopped),
        "状态不变"
    );
}

/// C4：终态节点（Completed / Failed）不可更新。
#[test]
fn c4_terminal_nodes_rejected() {
    let mut agg = diamond();
    agg.advance_node(
        "root",
        NodeAction::Complete,
        "done".to_owned(),
        vec![],
        vec![successor("left")],
    )
    .expect("root complete");
    // root 已 Completed。
    assert!(matches!(
        agg.advance_node(
            "root",
            NodeAction::Complete,
            "again".to_owned(),
            vec![],
            vec![successor("left")]
        ),
        Err(WorkflowToolError::NodeHistoryFrozen { .. })
    ));
    // fail 节点为 Failed；fail 使全局进入 Replanning，node_update 被
    // 更外层的 Replanning 不变量先拒（D1 优先于节点级冻结）。
    agg.advance_node("left", NodeAction::Fail, "dead".to_owned(), vec![], vec![])
        .expect("left fail");
    assert_eq!(agg.node_status("left"), Some(NodeStatus::Failed));
    assert!(matches!(
        agg.advance_node(
            "left",
            NodeAction::Complete,
            "revive".to_owned(),
            vec![],
            vec![]
        ),
        Err(WorkflowToolError::WorkflowReplanning { .. })
    ));
}

/// 结论与证据记录；出口决定可通过查询视图读取。
#[test]
fn conclusion_evidence_and_exits_recorded() {
    let mut agg = diamond();
    let evidence = vec![EvidenceRef {
        locator: locator(1),
        kind: EvidenceKind::BackgroundTask,
    }];
    agg.advance_node(
        "root",
        NodeAction::Complete,
        "plan ok".to_owned(),
        evidence.clone(),
        vec![successor("left")],
    )
    .expect("complete");
    assert_eq!(agg.node_conclusion("root"), Some("plan ok"));
    assert_eq!(agg.node_evidence("root"), Some(evidence));
    assert_eq!(agg.node_exits("root"), Some(vec![successor("left")]));
}

/// Failed / Stopped 前驱不满足 AND-join（部分前驱永不完成 → 汇聚点保持 Pending）。
#[test]
fn stopped_predecessor_does_not_satisfy_join() {
    let mut agg = diamond();
    agg.advance_node(
        "root",
        NodeAction::Complete,
        "fork".to_owned(),
        vec![],
        vec![successor("left"), successor("right")],
    )
    .expect("fork");
    // left fail → right Stopped（并行全停）。join 的两个前驱都不满足 → Pending。
    agg.advance_node("left", NodeAction::Fail, "boom".to_owned(), vec![], vec![])
        .expect("fail");
    assert_eq!(agg.node_status("join"), Some(NodeStatus::Pending));
    assert_eq!(agg.active_mode(), Some(ActiveMode::Replanning));
}

/// 未选择分支 skipped 后不再阻塞 join。
#[test]
fn skipped_branch_does_not_block_join() {
    let mut agg = diamond();
    agg.advance_node(
        "root",
        NodeAction::Complete,
        "left only".to_owned(),
        vec![],
        vec![successor("left")],
    )
    .expect("root");
    assert_eq!(agg.node_status("right"), Some(NodeStatus::Skipped));
    agg.advance_node(
        "left",
        NodeAction::Complete,
        "left done".to_owned(),
        vec![],
        vec![successor("join")],
    )
    .expect("left");
    assert_eq!(agg.node_status("join"), Some(NodeStatus::Active));
}

/// select 与 create 同时选择表示并行路径；join 等新节点完成。
#[test]
fn select_and_create_are_parallel_paths() {
    let mut agg = WorkflowAggregate::new(
        crate::domain::tool_data::CreateWorkflowSpec {
            name: "parallel".to_owned(),
            objective: "parallel".to_owned(),
            root_node_id: nid("plan"),
            nodes: vec![
                node("plan", NodeKind::Work, Some(Role::Planner)),
                node("done", NodeKind::Complete, None),
            ],
            edges: vec![edge("plan", "done")],
        },
        "wf_parallel",
        "t0",
    )
    .expect("graph");
    let research = node("research", NodeKind::Work, Some(Role::Explorer));
    agg.advance_node(
        "plan",
        NodeAction::Complete,
        "parallel".to_owned(),
        vec![],
        vec![
            successor("done"),
            SuccessorDecision::Create {
                node: research.clone(),
                next_node_id: nid("done"),
                reason: "research in parallel".to_owned(),
            },
        ],
    )
    .expect("plan");
    assert_eq!(agg.node_status("research"), Some(NodeStatus::Active));
    assert_eq!(agg.node_status("done"), Some(NodeStatus::Pending));
    agg.advance_node(
        "research",
        NodeAction::Complete,
        "researched".to_owned(),
        vec![],
        vec![successor("done")],
    )
    .expect("research");
    assert_eq!(agg.node_status("done"), Some(NodeStatus::Active));
}

/// 多节点链逐个增量创建；每个新节点显式 next_node_id，始终保留 done 可达性。
#[test]
fn incremental_created_chain_keeps_complete_node_reachable() {
    let mut agg = WorkflowAggregate::new(
        crate::domain::tool_data::CreateWorkflowSpec {
            name: "chain".to_owned(),
            objective: "chain".to_owned(),
            root_node_id: nid("plan"),
            nodes: vec![
                node("plan", NodeKind::Work, Some(Role::Planner)),
                node("done", NodeKind::Complete, None),
            ],
            edges: vec![edge("plan", "done")],
        },
        "wf_chain",
        "t0",
    )
    .expect("graph");
    let first = node("first", NodeKind::Work, Some(Role::Explorer));
    agg.advance_node(
        "plan",
        NodeAction::Complete,
        "first".to_owned(),
        vec![],
        vec![SuccessorDecision::Create {
            node: first,
            next_node_id: nid("done"),
            reason: "start chain".to_owned(),
        }],
    )
    .expect("plan");
    let second = node("second", NodeKind::Work, Some(Role::Implementer));
    agg.advance_node(
        "first",
        NodeAction::Complete,
        "second".to_owned(),
        vec![],
        vec![SuccessorDecision::Create {
            node: second,
            next_node_id: nid("done"),
            reason: "continue chain".to_owned(),
        }],
    )
    .expect("first");
    assert_eq!(agg.node_status("second"), Some(NodeStatus::Active));
    agg.advance_node(
        "second",
        NodeAction::Complete,
        "finish".to_owned(),
        vec![],
        vec![successor("done")],
    )
    .expect("second");
    assert_eq!(agg.node_status("done"), Some(NodeStatus::Active));
}

/// create 的 next_node_id 必须是既有节点；失败不改图。
#[test]
fn create_requires_existing_next_node_and_is_atomic() {
    let mut agg = diamond();
    let before = agg.to_snapshot();
    let new_node = node("new", NodeKind::Work, Some(Role::Explorer));
    let error = agg
        .advance_node(
            "root",
            NodeAction::Complete,
            "invalid".to_owned(),
            vec![],
            vec![SuccessorDecision::Create {
                node: new_node,
                next_node_id: nid("missing"),
                reason: "invalid".to_owned(),
            }],
        )
        .expect_err("missing next");
    assert!(matches!(error, WorkflowToolError::InvalidSuccessor { .. }));
    assert_eq!(agg.to_snapshot(), before);
}

/// 持久化读取兼容旧 successor；新格式仍保持显式 select/create。
#[test]
fn successor_snapshot_reads_legacy_but_writes_discriminated_union() {
    let legacy = serde_json::json!({
        "node_id": nid("left").to_string(),
        "description": "legacy reason",
        "new_node": null
    });
    let decision: SuccessorDecision = serde_json::from_value(legacy).expect("legacy snapshot");
    assert!(matches!(decision, SuccessorDecision::Select { .. }));
    assert_eq!(decision.reason(), "legacy reason");

    let current = SuccessorDecision::Create {
        node: node("research", NodeKind::Work, Some(Role::Explorer)),
        next_node_id: nid("done"),
        reason: "research first".to_owned(),
    };
    let encoded = serde_json::to_value(&current).expect("encode");
    assert_eq!(encoded["action"], "create");
    assert_eq!(encoded["next_node_id"], nid("done").to_string());
    assert_eq!(
        serde_json::from_value::<SuccessorDecision>(encoded).expect("decode"),
        current
    );
}
