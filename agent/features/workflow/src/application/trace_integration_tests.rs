//! 轨迹索引写入挂点测试（#2160 §15.9 / #2164）。
//!
//! 断言 backend 在 create / 节点收口时写入事件，且索引失败不影响业务结果
//! （fail-open）。

use std::sync::Arc;

use super::*;
use crate::adapters::FileWorkflowTraceStore;
use crate::domain::tool_data::{
    CreateWorkflowSpec, NodeAction, QueryWorkflowQuery, RejoinEdge, ReplanBoundary,
    ReplanWorkflowCommand, UpdateNodeCommand,
};
use crate::domain::{AttemptState, NodeKind, Role, TraceEvent};
use crate::ports::{WorkflowDraftSink, WorkflowStateProbe, WorkflowToolBackend, WorkflowTracePort};

fn nid(name: &str) -> crate::domain::NodeId {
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

fn minimal_spec() -> CreateWorkflowSpec {
    CreateWorkflowSpec {
        name: "min".to_owned(),
        objective: "ship".to_owned(),
        root_node_id: nid("root"),
        nodes: vec![
            node("root", NodeKind::Work),
            node("done", NodeKind::Complete),
        ],
        edges: vec![crate::domain::EdgeDefinition {
            from_node_id: nid("root"),
            to_node_id: nid("done"),
        }],
    }
}

fn backend_with_trace() -> (
    tempfile::TempDir,
    InMemoryWorkflowBackend,
    Arc<FileWorkflowTraceStore>,
) {
    let dir = tempfile::tempdir().expect("temp root");
    let trace = Arc::new(FileWorkflowTraceStore::new(dir.path()));
    let backend = InMemoryWorkflowBackend::new(
        Arc::new(InMemoryWorkflowStore::new()),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    )
    .with_trace(trace.clone());
    (dir, backend, trace)
}

/// R4/R10：A 被重派废弃、B 完成后重建，两个 attempt 的 main span 与 sub
/// 证据必须各自保留，不能全部记到 B。
#[tokio::test]
async fn rebuild_preserves_abandoned_and_current_attempt_history() {
    let (dir, backend, trace) = backend_with_trace();
    backend.create(minimal_spec()).await.expect("create");
    let store = backend.store().clone();
    let evidence = |suffix: &str| crate::domain::tool_data::EvidenceRef {
        locator: crate::domain::EvidenceLocator {
            session_id: share::ids::SessionId::new(format!("ses_{suffix}")),
            run_id: share::ids::RunId::new(format!("run_{suffix}")),
            step_id: share::ids::RunStepId::new(format!("stp_{suffix}")),
            message_index: 0,
        },
        kind: crate::domain::tool_data::EvidenceKind::SubAgentOutput,
    };
    let span = |suffix: &str| crate::domain::StepSpan {
        session_id: "ses_main".to_owned(),
        run_id: "run_main".to_owned(),
        step_id: format!("stp_main_{suffix}"),
        message_count: None,
    };

    store.bind_main_step(&span("a"));
    let first = WorkflowStateProbe::serving_node(store.as_ref()).expect("attempt A");
    store.begin_dispatch(&first).unwrap();
    store
        .finish_dispatch(
            &first,
            "A result",
            &[evidence("a")],
            crate::domain::AttemptTerminal::Returned,
        )
        .unwrap();
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: first.node_id.clone(),
            action: NodeAction::Redispatch,
            conclusion: String::new(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("redispatch");

    store.bind_main_step(&span("b"));
    let second = WorkflowStateProbe::serving_node(store.as_ref()).expect("attempt B");
    store.begin_dispatch(&second).unwrap();
    store
        .finish_dispatch(
            &second,
            "B result",
            &[evidence("b")],
            crate::domain::AttemptTerminal::Returned,
        )
        .unwrap();
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: second.node_id.clone(),
            action: NodeAction::Complete,
            conclusion: "B done".to_owned(),
            evidence_refs: vec![evidence("b")],
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "finish".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete B");

    std::fs::remove_file(dir.path().join("trace/wf_1.jsonl")).unwrap();
    backend.rebuild_trace("wf_1").expect("rebuild");
    let attempts = trace.attempts("wf_1", &nid("root")).expect("attempts");
    assert_eq!(attempts.len(), 2, "attempts: {attempts:?}");
    assert_eq!(attempts[0].attempt, 1);
    assert_eq!(attempts[0].state, AttemptState::Abandoned);
    assert!(attempts[0]
        .spans
        .iter()
        .any(|span| span.step_id == "stp_main_a"));
    assert_eq!(
        attempts[0].sub_run_ids,
        vec![share::ids::SessionId::new("ses_a").to_string()]
    );
    assert_eq!(attempts[1].attempt, 2);
    assert_eq!(attempts[1].state, AttemptState::Completed);
    assert!(attempts[1]
        .spans
        .iter()
        .any(|span| span.step_id == "stp_main_b"));
    assert_eq!(
        attempts[1].sub_run_ids,
        vec![share::ids::SessionId::new("ses_b").to_string()]
    );
}

/// R18：replan 激活的新入口必须立即登记 SegmentOpened，后续完成可回查。
#[tokio::test]
async fn replan_entry_writes_segment_opened() {
    let (_dir, backend, trace) = backend_with_trace();
    let edge = |from: &str, to: &str| crate::domain::EdgeDefinition {
        from_node_id: nid(from),
        to_node_id: nid(to),
    };
    let spec = CreateWorkflowSpec {
        name: "replan".to_owned(),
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
    };
    backend.create(spec).await.expect("create");
    let select = |id: &str| crate::domain::tool_data::SuccessorDecision::Select {
        node_id: nid(id),
        reason: "go".to_owned(),
    };
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            action: NodeAction::Complete,
            conclusion: "fork".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![select("left"), select("right")],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .unwrap();
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("left"),
            action: NodeAction::Fail,
            conclusion: "broken".to_owned(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .unwrap();
    backend
        .replan(ReplanWorkflowCommand {
            workflow_id: "wf_1".to_owned(),
            boundary: ReplanBoundary {
                trigger_node_id: nid("left"),
                stopped_node_ids: vec![nid("right")],
                frozen_fact_refs: Vec::new(),
            },
            new_nodes: vec![node("fix", NodeKind::Work)],
            new_edges: Vec::new(),
            entry_node_ids: vec![nid("fix")],
            rejoin_edges: vec![RejoinEdge {
                from_node_id: nid("fix"),
                target_node_id: nid("join"),
            }],
            pending_rewrites: None,
        })
        .await
        .expect("replan");
    let latest = trace
        .latest("wf_1", &nid("fix"))
        .expect("latest")
        .expect("replan entry indexed");
    assert_eq!(latest.attempt, 1);
    assert_eq!(latest.state, AttemptState::Opened);
}

#[tokio::test]
async fn create_writes_segment_opened() {
    let (_dir, backend, trace) = backend_with_trace();
    backend.create(minimal_spec()).await.expect("create");
    let events = trace.read_events("wf_1").expect("read");
    assert_eq!(events.len(), 1);
    match &events[0] {
        TraceEvent::SegmentOpened {
            node_id, attempt, ..
        } => {
            assert_eq!(node_id, &nid("root"));
            assert_eq!(*attempt, 1);
        }
        other => panic!("expected SegmentOpened, got {other:?}"),
    }
    // 从未激活的 Pending CompleteNode 不得在重建时产生虚假 attempt。
    std::fs::remove_file(_dir.path().join("trace/wf_1.jsonl")).unwrap();
    backend.rebuild_trace("wf_1").expect("rebuild");
    assert!(
        trace.latest("wf_1", &nid("done")).unwrap().is_none(),
        "pending node must not be fabricated"
    );
}

#[tokio::test]
async fn completing_node_writes_attempt_closed_with_conclusion() {
    let (_dir, backend, trace) = backend_with_trace();
    backend.create(minimal_spec()).await.expect("create");
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            action: NodeAction::Complete,
            conclusion: "shipped".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "test reaches done".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete");

    let latest = trace
        .latest("wf_1", &nid("root"))
        .expect("latest")
        .expect("some");
    assert_eq!(latest.state, AttemptState::Completed);
    assert_eq!(latest.conclusion.as_deref(), Some("shipped"));
    assert!(latest.closed_at.is_some());
}

/// 删除 trace journal 后可从实体快照重建（R10）。
#[tokio::test]
async fn rebuild_trace_from_snapshot_restores_index() {
    let (dir, backend, trace) = backend_with_trace();
    backend.create(minimal_spec()).await.expect("create");
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            action: NodeAction::Complete,
            conclusion: "rebuilt".to_owned(),
            evidence_refs: vec![crate::domain::tool_data::EvidenceRef {
                locator: crate::domain::EvidenceLocator {
                    session_id: share::ids::SessionId::new("ses_sub"),
                    run_id: share::ids::RunId::new("run_sub"),
                    step_id: share::ids::RunStepId::new("stp_sub"),
                    message_index: 0,
                },
                kind: crate::domain::tool_data::EvidenceKind::SubAgentOutput,
            }],
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "finish".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete");
    std::fs::remove_file(dir.path().join("trace/wf_1.jsonl")).expect("drop index");
    assert!(
        trace.latest("wf_1", &nid("root")).unwrap().is_none(),
        "索引已删除"
    );
    backend.rebuild_trace("wf_1").expect("rebuild");
    let restored = trace
        .latest("wf_1", &nid("root"))
        .expect("latest")
        .expect("restored");
    assert_eq!(restored.state, AttemptState::Completed);
    assert_eq!(restored.conclusion.as_deref(), Some("rebuilt"));
    // 恢复幂等：重复重建不产生重复事件或二次副作用。
    backend.rebuild_trace("wf_1").expect("rebuild again");
    let restored_again = trace
        .latest("wf_1", &nid("root"))
        .expect("latest")
        .expect("restored again");
    assert_eq!(restored_again, restored, "重复重建必须幂等");
    assert_eq!(
        restored.sub_run_ids,
        vec![share::ids::SessionId::new("ses_sub").to_string()],
        "spans={:?}",
        restored.spans
    );
}

/// main Span 与 sub evidence 在节点完成时进入轨迹，locate_trace 可回查。
#[tokio::test]
async fn completing_node_indexes_main_span_and_sub_evidence() {
    let dir = tempfile::tempdir().expect("temp root");
    let trace = Arc::new(FileWorkflowTraceStore::new(dir.path()));
    let store = Arc::new(InMemoryWorkflowStore::new());
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    )
    .with_trace(trace.clone());
    backend.create(minimal_spec()).await.expect("create");
    store.bind_main_step(&crate::domain::StepSpan {
        session_id: "ses_main".to_owned(),
        run_id: "run_main".to_owned(),
        step_id: "stp_main".to_owned(),
        message_count: None,
    });
    let evidence = crate::domain::tool_data::EvidenceRef {
        locator: crate::domain::EvidenceLocator {
            session_id: share::ids::SessionId::new("ses_sub"),
            run_id: share::ids::RunId::new("run_sub"),
            step_id: share::ids::RunStepId::new("stp_sub"),
            message_index: 0,
        },
        kind: crate::domain::tool_data::EvidenceKind::SubAgentOutput,
    };
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            action: NodeAction::Complete,
            conclusion: "shipped".to_owned(),
            evidence_refs: vec![evidence],
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "test reaches done".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete");

    let latest = trace
        .latest("wf_1", &nid("root"))
        .expect("latest")
        .expect("some");
    assert_eq!(latest.spans.len(), 2);
    assert!(latest.spans.iter().any(|span| span.step_id == "stp_main"));
    assert!(latest
        .spans
        .iter()
        .any(|span| span.step_id == share::ids::RunStepId::new("stp_sub").to_string()));
    assert_eq!(
        latest.sub_run_ids,
        vec![share::ids::SessionId::new("ses_sub").to_string()]
    );
}

#[tokio::test]
async fn trace_failure_does_not_block_business() {
    let backend = InMemoryWorkflowBackend::new(
        Arc::new(InMemoryWorkflowStore::new()),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    )
    .with_trace(Arc::new(FailingTrace));
    // 索引写入失败仍然成功创建。
    let summary = backend.create(minimal_spec()).await.expect("create");
    assert_eq!(summary.workflow_id, "wf_1");
    let detail = backend
        .query(QueryWorkflowQuery {
            workflow_id: "wf_1".to_owned(),
            include_facts: false,
        })
        .await
        .expect("query");
    assert_eq!(detail.nodes.len(), 2);
}

/// 恒失败的轨迹索引（验证 fail-open）。
struct FailingTrace;

impl WorkflowTracePort for FailingTrace {
    fn record(&self, _event: TraceEvent) -> Result<(), crate::ports::TraceError> {
        Err(crate::ports::TraceError::Io("boom".to_owned()))
    }

    fn attempts(
        &self,
        _workflow_id: &str,
        _node_id: &crate::domain::NodeId,
    ) -> Result<Vec<crate::domain::NodeAttemptTrace>, crate::ports::TraceError> {
        Ok(Vec::new())
    }

    fn latest(
        &self,
        _workflow_id: &str,
        _node_id: &crate::domain::NodeId,
    ) -> Result<Option<crate::domain::NodeAttemptTrace>, crate::ports::TraceError> {
        Ok(None)
    }

    fn nodes_for_step(
        &self,
        _step_id: &str,
    ) -> Result<Vec<crate::ports::StepOwner>, crate::ports::TraceError> {
        Ok(Vec::new())
    }
}

/// D4：Executing 且存在 Active Work 节点时才解析出服务节点。
#[tokio::test]
async fn serving_node_reports_active_work_node() {
    use crate::ports::WorkflowStateProbe;
    let store = Arc::new(InMemoryWorkflowStore::new());
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    backend.create(minimal_spec()).await.expect("create");

    let serving = store.serving_node().expect("serving node");
    assert_eq!(serving.workflow_id, "wf_1");
    assert_eq!(serving.node_id, nid("root"));
    assert_eq!(serving.attempt, 1);
}

/// Selecting / 无 Active Work 节点时返回 None（不注入归属）。
#[tokio::test]
async fn serving_node_is_none_when_not_executing() {
    use crate::ports::WorkflowStateProbe;
    let store = Arc::new(InMemoryWorkflowStore::new());
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    backend.create(minimal_spec()).await.expect("create");
    // root 完成后图中不再有 Active Work 节点。
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            action: NodeAction::Complete,
            conclusion: "done".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "test reaches done".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete");
    assert!(store.serving_node().is_none());
}

/// D4：agent 草稿写入后，main 用空 conclusion 提交时采纳草稿。
#[tokio::test]
async fn draft_is_adopted_when_main_submits_without_conclusion() {
    use crate::ports::WorkflowDraftSink;
    let store = Arc::new(InMemoryWorkflowStore::new());
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    backend.create(minimal_spec()).await.expect("create");
    store
        .write_draft("wf_1", &nid("root"), "agent 草稿结论")
        .expect("write draft");

    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            action: NodeAction::Complete,
            // main 未写 conclusion → 采纳草稿。
            conclusion: String::new(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "test reaches done".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete");

    let detail = backend
        .query(QueryWorkflowQuery {
            workflow_id: "wf_1".to_owned(),
            include_facts: false,
        })
        .await
        .expect("query");
    let root = detail
        .nodes
        .iter()
        .find(|node| node.node_id == nid("root"))
        .expect("root node");
    assert_eq!(root.conclusion.as_deref(), Some("agent 草稿结论"));
}

/// D4：草稿不改节点状态（写草稿不推进任何生命周期）。
#[tokio::test]
async fn writing_draft_does_not_change_node_status() {
    use crate::ports::WorkflowDraftSink;
    let store = Arc::new(InMemoryWorkflowStore::new());
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    backend.create(minimal_spec()).await.expect("create");
    store
        .write_draft("wf_1", &nid("root"), "draft")
        .expect("write draft");
    let detail = backend
        .query(QueryWorkflowQuery {
            workflow_id: "wf_1".to_owned(),
            include_facts: false,
        })
        .await
        .expect("query");
    let root = detail
        .nodes
        .iter()
        .find(|node| node.node_id == nid("root"))
        .expect("root node");
    assert_eq!(root.status, crate::domain::NodeStatus::Active);
    assert!(root.conclusion.is_none());
}

/// D4：收口推进 attempt 后，serving_node 反映新的 attempt。
#[tokio::test]
async fn advancing_attempt_updates_serving_node() {
    use crate::ports::{WorkflowDraftSink, WorkflowStateProbe};
    let store = Arc::new(InMemoryWorkflowStore::new());
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    backend.create(minimal_spec()).await.expect("create");
    assert_eq!(store.serving_node().expect("serving").attempt, 1);
    store
        .advance_attempt("wf_1", &nid("root"))
        .expect("advance");
    let serving = store.serving_node().expect("serving");
    assert_eq!(serving.attempt, 2);
    // 重派不改节点状态（仍 Active），不触发 replan。
    assert_eq!(store.serving_node().expect("serving").node_id, nid("root"));
}

/// 回归（端到端验收发现）：草稿写入后 MUST NOT 立刻递增 attempt——
/// 否则 AttemptClosed 会落到一个从未 SegmentOpened 的孤儿 attempt。
#[tokio::test]
async fn draft_write_does_not_advance_attempt() {
    use crate::ports::{WorkflowDraftSink, WorkflowStateProbe};
    let store = Arc::new(InMemoryWorkflowStore::new());
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    backend.create(minimal_spec()).await.expect("create");
    store
        .write_draft("wf_1", &nid("root"), "draft")
        .expect("write draft");
    assert_eq!(store.serving_node().expect("serving").attempt, 1);
}

/// 激活新节点时才开新 attempt，并写入配套的 SegmentOpened。
#[tokio::test]
async fn activating_node_opens_new_attempt_with_segment() {
    use crate::adapters::FileWorkflowTraceStore;
    use crate::domain::tool_data::NodeAction;
    use crate::ports::WorkflowTracePort;

    let dir = tempfile::tempdir().expect("temp root");
    let trace = Arc::new(FileWorkflowTraceStore::new(dir.path()));
    let store = Arc::new(InMemoryWorkflowStore::new());
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_1".to_owned()),
        Box::new(|| "t".to_owned()),
    )
    .with_trace(trace.clone());
    backend.create(minimal_spec()).await.expect("create");
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_1".to_owned(),
            node_id: nid("root"),
            action: NodeAction::Complete,
            conclusion: "done".to_owned(),
            evidence_refs: Vec::new(),
            successors: vec![crate::domain::tool_data::SuccessorDecision::Select {
                node_id: nid("done"),
                reason: "test reaches done".to_owned(),
            }],
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("complete");

    // root 收口段：attempt 1 有 opened + closed。
    let root = trace
        .latest("wf_1", &nid("root"))
        .expect("latest")
        .expect("some");
    assert_eq!(root.attempt, 1);
    assert_eq!(root.state, crate::domain::AttemptState::Completed);
    // 每个 attempt 都必须有对应 SegmentOpened（不出现孤儿 closed）。
    for attempt in trace.attempts("wf_1", &nid("root")).expect("attempts") {
        assert!(
            !attempt.opened_at.is_empty(),
            "attempt {} missing segment_opened",
            attempt.attempt
        );
    }
}
