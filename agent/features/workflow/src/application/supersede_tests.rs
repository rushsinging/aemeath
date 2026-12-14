//! S5：无可汇入点的跨图延续（#2221）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::application::{InMemoryWorkflowBackend, InMemoryWorkflowStore};
use crate::domain::tool_data::{
    CreateWorkflowSpec, EvidenceKind, EvidenceLocator, EvidenceRef, NodeAction, SuccessorDecision,
    UpdateNodeCommand,
};
use crate::domain::{ActiveMode, NodeId, NodeKind, Role, SessionWorkflowMode, WorkflowStatus};
use crate::ports::WorkflowToolBackend;

fn spec(name: &str, objective: &str) -> CreateWorkflowSpec {
    CreateWorkflowSpec {
        name: name.to_owned(),
        objective: objective.to_owned(),
        root_node_id: NodeId::new("plan"),
        nodes: vec![
            crate::domain::NodeDefinition {
                node_id: NodeId::new("plan"),
                kind: NodeKind::Work,
                role: Some(Role::Planner),
                description: "plan".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: NodeId::new("done"),
                kind: NodeKind::Complete,
                role: None,
                description: "done".to_owned(),
                completion_criteria: None,
            },
        ],
        edges: vec![crate::domain::EdgeDefinition {
            from_node_id: NodeId::new("plan"),
            to_node_id: NodeId::new("done"),
        }],
    }
}

fn backend() -> (Arc<InMemoryWorkflowStore>, InMemoryWorkflowBackend) {
    let store = Arc::new(InMemoryWorkflowStore::new());
    let next = Arc::new(AtomicUsize::new(1));
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(move || format!("wf_{}", next.fetch_add(1, Ordering::SeqCst))),
        Box::new(|| "t".to_owned()),
    );
    (store, backend)
}

async fn fail_root(backend: &InMemoryWorkflowBackend, workflow_id: &str) {
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: workflow_id.to_owned(),
            node_id: NodeId::new("plan"),
            action: NodeAction::Fail,
            conclusion: "implement failed".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("fail root");
}

#[tokio::test]
async fn supersede_atomically_cancels_old_and_inherits_current_objective() {
    let (store, backend) = backend();
    backend
        .create(spec("old", "original"))
        .await
        .expect("create old");
    backend
        .update(crate::domain::tool_data::UpdateWorkflowCommand {
            workflow_id: "wf_1".to_owned(),
            action: crate::domain::tool_data::LifecycleAction::Revise,
            summary: Some("goal refined".to_owned()),
            evidence_refs: vec![EvidenceRef {
                locator: EvidenceLocator {
                    session_id: share::ids::SessionId::new("ses_main"),
                    run_id: share::ids::RunId::new("run_main"),
                    step_id: share::ids::RunStepId::new("stp_main"),
                    message_index: 0,
                },
                kind: EvidenceKind::UserMessage,
            }],
            objective: Some("refined".to_owned()),
            resolved_revision: None,
            superseded_by: None,
        })
        .await
        .expect("revise");
    fail_root(&backend, "wf_1").await;

    let summary = backend
        .create_superseding(spec("new", "ignored"), Some("wf_1".to_owned()))
        .await
        .expect("supersede");

    assert_eq!(summary.workflow_id, "wf_2");
    {
        let old = store.get("wf_1").unwrap();
        let old = old.lock().unwrap();
        assert_eq!(old.status(), WorkflowStatus::Cancelled);
        assert_eq!(old.superseded_by(), Some("wf_2"));
        assert_eq!(old.objective, "refined", "旧图目标不被改写");
    }

    {
        let new = store.get("wf_2").unwrap();
        let new = new.lock().unwrap();
        assert_eq!(new.status(), WorkflowStatus::Active);
        assert_eq!(new.active_mode(), Some(ActiveMode::Executing));
        assert_eq!(new.supersedes(), Some("wf_1"));
        let inherited = new.inherited_objective().expect("inherited");
        assert_eq!(inherited.from_workflow_id, "wf_1");
        assert_eq!(inherited.revision, 1, "继承当前 revision 而非原始目标");
        assert_eq!(new.objective, "refined");
        assert!(new.objective_revisions().is_empty(), "新图版本线从空开始");
    }

    assert_eq!(
        store.context().mode(),
        SessionWorkflowMode::Executing,
        "不得出现 Selecting 中间态"
    );
    assert_eq!(store.active_workflow_id().as_deref(), Some("wf_2"));

    let old_detail = backend
        .query(crate::domain::tool_data::QueryWorkflowQuery {
            workflow_id: "wf_1".to_owned(),
            include_facts: false,
        })
        .await
        .expect("old still queryable");
    assert_eq!(old_detail.status, WorkflowStatus::Cancelled);
    assert_eq!(old_detail.superseded_by.as_deref(), Some("wf_2"));
    let new_detail = backend
        .query(crate::domain::tool_data::QueryWorkflowQuery {
            workflow_id: "wf_2".to_owned(),
            include_facts: false,
        })
        .await
        .expect("new queryable");
    assert_eq!(new_detail.supersedes.as_deref(), Some("wf_1"));
    assert_eq!(
        new_detail
            .inherited_objective
            .as_ref()
            .map(|inherited| inherited.revision),
        Some(1)
    );
}

#[tokio::test]
async fn supersede_requires_failed_evidence() {
    let (store, backend) = backend();
    backend.create(spec("old", "o")).await.expect("create old");
    store
        .get("wf_1")
        .unwrap()
        .lock()
        .unwrap()
        .enter_replanning();
    let error = backend
        .create_superseding(spec("new", "ignored"), Some("wf_1".to_owned()))
        .await
        .expect_err("no failed node");
    assert!(matches!(
        error,
        crate::domain::WorkflowToolError::SupersedeWithoutEvidence { .. }
    ));
}

#[tokio::test]
async fn supersede_chain_over_three_is_rejected() {
    let (_store, backend) = backend();
    let mut current = backend
        .create(spec("w1", "o"))
        .await
        .expect("create")
        .workflow_id;
    for index in 2..=4 {
        fail_root(&backend, &current).await;
        current = backend
            .create_superseding(spec(&format!("w{index}"), "ignored"), Some(current))
            .await
            .expect("supersede")
            .workflow_id;
    }
    fail_root(&backend, &current).await;
    let error = backend
        .create_superseding(spec("w5", "ignored"), Some(current))
        .await
        .expect_err("chain too long");
    assert!(matches!(
        error,
        crate::domain::WorkflowToolError::SupersedeChainTooLong { depth: 4, .. }
    ));
}

#[tokio::test]
async fn new_graph_can_reference_old_graph_evidence_locator() {
    let (store, backend) = backend();
    backend.create(spec("old", "o")).await.expect("create old");
    fail_root(&backend, "wf_1").await;
    let new_id = backend
        .create_superseding(spec("new", "ignored"), Some("wf_1".to_owned()))
        .await
        .expect("supersede")
        .workflow_id;
    let locator = EvidenceLocator {
        session_id: share::ids::SessionId::new("ses_old"),
        run_id: share::ids::RunId::new("run_old"),
        step_id: share::ids::RunStepId::new("stp_old"),
        message_index: 7,
    };
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: new_id.clone(),
            node_id: NodeId::new("plan"),
            action: NodeAction::Complete,
            conclusion: "reused old evidence".to_owned(),
            evidence_refs: vec![EvidenceRef {
                locator: locator.clone(),
                kind: EvidenceKind::SubAgentOutput,
            }],
            successors: vec![SuccessorDecision::Select {
                node_id: NodeId::new("done"),
                reason: "finish".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete");

    let detail = backend
        .query(crate::domain::tool_data::QueryWorkflowQuery {
            workflow_id: new_id,
            include_facts: false,
        })
        .await
        .expect("query");
    let evidence = &detail
        .nodes
        .iter()
        .find(|node| node.node_id == NodeId::new("plan"))
        .expect("plan")
        .evidence_refs;
    assert_eq!(evidence[0].locator, locator);
    let old = store.get("wf_1").unwrap();
    assert_eq!(old.lock().unwrap().status(), WorkflowStatus::Cancelled);
}

/// R5：跨图取代只接受仍 Active(Replanning) 的旧图；原图 fail 与 supersede 是互斥路径。
#[tokio::test]
async fn supersede_rejects_terminal_and_duplicate_old_graphs() {
    let (_store1, backend1) = backend();
    backend1.create(spec("old", "o")).await.expect("create");
    fail_root(&backend1, "wf_1").await;
    // 在原图上显式 fail 后进入终态，不能再 supersede。
    backend1
        .update(crate::domain::tool_data::UpdateWorkflowCommand {
            workflow_id: "wf_1".to_owned(),
            action: crate::domain::tool_data::LifecycleAction::Fail,
            summary: Some("abandoned".to_owned()),
            evidence_refs: Vec::new(),
            objective: None,
            resolved_revision: None,
            superseded_by: None,
        })
        .await
        .expect("fail old");
    let error = backend1
        .create_superseding(spec("new", "ignored"), Some("wf_1".to_owned()))
        .await
        .expect_err("terminal old graph cannot be superseded");
    assert!(matches!(
        error,
        crate::domain::WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));

    // 正常 supersede 成功后，同一旧图再次取代被拒绝（旧图已 Cancelled）。
    let (store2, backend2) = backend();
    backend2.create(spec("old", "o")).await.expect("create2");
    fail_root(&backend2, "wf_1").await;
    backend2
        .create_superseding(spec("new", "ignored"), Some("wf_1".to_owned()))
        .await
        .expect("first supersede");
    let error = backend2
        .create_superseding(spec("dup", "ignored"), Some("wf_1".to_owned()))
        .await
        .expect_err("duplicate supersede must fail");
    assert!(matches!(
        error,
        crate::domain::WorkflowToolError::CompletionConditionsUnsatisfied { .. }
    ));
    assert_eq!(
        store2.get("wf_1").unwrap().lock().unwrap().status(),
        WorkflowStatus::Cancelled
    );
}

/// RR7：旧图仍有合法 rejoin target 时禁止跨图取代；图内 replan 仍可成功。
#[tokio::test]
async fn supersede_requires_no_legal_rejoin_target() {
    let (store, backend1) = backend();
    let graph = CreateWorkflowSpec {
        name: "tail".to_owned(),
        objective: "ship".to_owned(),
        root_node_id: NodeId::new("a"),
        nodes: vec![
            crate::domain::NodeDefinition {
                node_id: NodeId::new("a"),
                kind: NodeKind::Work,
                role: Some(Role::Implementer),
                description: "a".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: NodeId::new("b"),
                kind: NodeKind::Work,
                role: Some(Role::Implementer),
                description: "b".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: NodeId::new("c"),
                kind: NodeKind::Work,
                role: Some(Role::Implementer),
                description: "c".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: NodeId::new("d"),
                kind: NodeKind::Work,
                role: Some(Role::Implementer),
                description: "d".to_owned(),
                completion_criteria: None,
            },
            crate::domain::NodeDefinition {
                node_id: NodeId::new("done"),
                kind: NodeKind::Complete,
                role: None,
                description: "done".to_owned(),
                completion_criteria: None,
            },
        ],
        edges: vec![
            crate::domain::EdgeDefinition {
                from_node_id: NodeId::new("a"),
                to_node_id: NodeId::new("b"),
            },
            crate::domain::EdgeDefinition {
                from_node_id: NodeId::new("b"),
                to_node_id: NodeId::new("c"),
            },
            crate::domain::EdgeDefinition {
                from_node_id: NodeId::new("c"),
                to_node_id: NodeId::new("d"),
            },
            crate::domain::EdgeDefinition {
                from_node_id: NodeId::new("d"),
                to_node_id: NodeId::new("done"),
            },
        ],
    };
    backend1.create(graph.clone()).await.expect("create");
    backend1
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: NodeId::new("a"),
            action: NodeAction::Complete,
            conclusion: "a done".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![SuccessorDecision::Select {
                node_id: NodeId::new("b"),
                reason: "next".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete a");
    backend1
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: NodeId::new("b"),
            action: NodeAction::Fail,
            conclusion: "b failed".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("fail b");

    let error = backend1
        .create_superseding(spec("replacement", "ignored"), Some("wf_1".to_owned()))
        .await
        .expect_err("replan is still possible");
    match error {
        crate::domain::WorkflowToolError::SupersedeBlockedByRejoin {
            workflow_id,
            rejoin_targets,
        } => {
            assert_eq!(workflow_id, "wf_1");
            assert_eq!(rejoin_targets.len(), 2, "c and d remain legal targets");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(
        store.get("wf_2").is_err(),
        "rejected supersede creates no new graph"
    );
    assert_eq!(
        store.get("wf_1").unwrap().lock().unwrap().status(),
        WorkflowStatus::Active
    );

    // 同源快照上的图内 replan 合法且可提交。
    let (_store2, backend2) = backend();
    backend2.create(graph).await.expect("create2");
    backend2
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: NodeId::new("a"),
            action: NodeAction::Complete,
            conclusion: "a done".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![SuccessorDecision::Select {
                node_id: NodeId::new("b"),
                reason: "next".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete a2");
    backend2
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: NodeId::new("b"),
            action: NodeAction::Fail,
            conclusion: "b failed".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("fail b2");
    backend2
        .replan(crate::domain::tool_data::ReplanWorkflowCommand {
            workflow_id: "wf_1".to_owned(),
            boundary: crate::domain::tool_data::ReplanBoundary {
                trigger_node_id: NodeId::new("b"),
                stopped_node_ids: Vec::new(),
                frozen_fact_refs: Vec::new(),
            },
            new_nodes: vec![crate::domain::NodeDefinition {
                node_id: NodeId::new("fix"),
                kind: NodeKind::Work,
                role: Some(Role::Implementer),
                description: "fix".to_owned(),
                completion_criteria: None,
            }],
            new_edges: Vec::new(),
            entry_node_ids: vec![NodeId::new("fix")],
            rejoin_edges: vec![crate::domain::tool_data::RejoinEdge {
                from_node_id: NodeId::new("fix"),
                target_node_id: NodeId::new("c"),
            }],
            pending_rewrites: None,
        })
        .await
        .expect("legal replan succeeds");
}
