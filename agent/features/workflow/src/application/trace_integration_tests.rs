//! 轨迹索引写入挂点测试（#2160 §15.9 / #2164）。
//!
//! 断言 backend 在 create / 节点收口时写入事件，且索引失败不影响业务结果
//! （fail-open）。

use std::sync::Arc;

use super::*;
use crate::adapters::FileWorkflowTraceStore;
use crate::domain::tool_data::{
    CreateWorkflowSpec, NodeAction, QueryWorkflowQuery, UpdateNodeCommand,
};
use crate::domain::{AttemptState, NodeKind, Role, TraceEvent};
use crate::ports::{WorkflowStateProbe, WorkflowToolBackend, WorkflowTracePort};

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
