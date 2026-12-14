//! S3：崩溃恢复矩阵与幂等（#2224）。

use std::sync::Arc;

use crate::adapters::FileWorkflowPersistence;
use crate::application::{InMemoryWorkflowBackend, InMemoryWorkflowStore};
use crate::domain::tool_data::{CreateWorkflowSpec, NodeAction, UpdateNodeCommand};
use crate::domain::{AttemptExecutionState, AttemptRecovery, NodeId, NodeKind, Role};
use crate::ports::{
    WorkflowDraftSink, WorkflowPersistence, WorkflowStateProbe, WorkflowToolBackend,
};

fn spec() -> CreateWorkflowSpec {
    CreateWorkflowSpec {
        name: "recovery".to_owned(),
        objective: "o".to_owned(),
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

async fn started(
    dir: &tempfile::TempDir,
) -> (
    Arc<FileWorkflowPersistence>,
    Arc<InMemoryWorkflowStore>,
    NodeId,
) {
    let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));
    let store = Arc::new(InMemoryWorkflowStore::with_persistence(
        persistence.clone(),
        "session_recovery",
    ));
    let backend = InMemoryWorkflowBackend::new(
        store.clone(),
        Box::new(|| "wf_recovery".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    backend.create(spec()).await.expect("create");
    let binding = store.serving_node().expect("serving");
    store.begin_dispatch(&binding).expect("begin dispatch");
    (persistence, store, binding.node_id)
}

/// 中断点：开始执行后进程退出。恢复只解除 Running 假象，不自动重放。
#[tokio::test]
async fn running_attempt_recovers_as_interrupted_without_auto_replay() {
    let dir = tempfile::tempdir().expect("dir");
    let (persistence, _store, node_id) = started(&dir).await;

    let reloaded = InMemoryWorkflowStore::with_persistence(persistence.clone(), "session_recovery");
    let aggregate = reloaded.get("wf_recovery").expect("workflow");
    let aggregate = aggregate.lock().expect("lock");
    let record = aggregate
        .attempt_record(node_id.as_str(), 1)
        .expect("record");
    assert_eq!(record.state, AttemptExecutionState::Abandoned);
    assert_eq!(record.recovery, AttemptRecovery::Interrupted);
    assert!(record.draft.is_none(), "不得伪造结果");
    assert!(
        aggregate.node_status(node_id.as_str()) == Some(crate::domain::NodeStatus::Active),
        "恢复不得自动完成节点"
    );
    drop(aggregate);
    let advice = reloaded.finalization_advice().expect("recovery notice");
    assert!(advice.contains("上次执行中断"), "{advice}");
    assert!(advice.contains(node_id.as_str()), "{advice}");
    let revision = reloaded
        .get("wf_recovery")
        .unwrap()
        .lock()
        .unwrap()
        .to_snapshot()
        .revision;
    drop(reloaded);

    // 幂等：再次启动不再发现 Running，不重复推进 revision。
    let again = InMemoryWorkflowStore::with_persistence(persistence, "session_recovery");
    let revision_again = again
        .get("wf_recovery")
        .unwrap()
        .lock()
        .unwrap()
        .to_snapshot()
        .revision;
    assert_eq!(revision_again, revision, "重复恢复不得重复执行");
}

/// 中断点：占位后未启动。Reserved 是正常待派发状态，不产生中断提示。
#[tokio::test]
async fn reserved_attempt_is_not_treated_as_interrupted() {
    let dir = tempfile::tempdir().expect("dir");
    let persistence = Arc::new(FileWorkflowPersistence::new(dir.path()));
    let store = Arc::new(InMemoryWorkflowStore::with_persistence(
        persistence.clone(),
        "session_reserved",
    ));
    let backend = InMemoryWorkflowBackend::new(
        store,
        Box::new(|| "wf_reserved".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    backend.create(spec()).await.expect("create");

    let reloaded = InMemoryWorkflowStore::with_persistence(persistence, "session_reserved");
    let aggregate = reloaded.get("wf_reserved").expect("workflow");
    let aggregate = aggregate.lock().expect("lock");
    let record = aggregate
        .attempt_record(NodeId::new("plan").as_str(), 1)
        .expect("reserved");
    assert_eq!(record.state, AttemptExecutionState::Reserved);
    assert_eq!(record.recovery, AttemptRecovery::Clean);
    drop(aggregate);
    assert!(reloaded.finalization_advice().is_none());
}

/// 中断点：草稿已写但 main 未收到回执。恢复保留草稿，同时提示人工核对。
#[tokio::test]
async fn running_with_draft_preserves_draft_and_requires_review() {
    let dir = tempfile::tempdir().expect("dir");
    let (persistence, store, node_id) = started(&dir).await;
    let mut snapshot = store
        .get("wf_recovery")
        .expect("workflow")
        .lock()
        .expect("lock")
        .to_snapshot();
    snapshot.revision = snapshot.revision.saturating_add(1);
    let entry = snapshot
        .node_entries
        .iter_mut()
        .find(|entry| entry.node_id == node_id)
        .expect("entry");
    let record = entry.attempts.get_mut(&1).expect("attempt");
    record.draft = Some("partial result".to_owned());
    persistence
        .save("session_recovery", &snapshot)
        .expect("save half state");

    let reloaded = InMemoryWorkflowStore::with_persistence(persistence, "session_recovery");
    let aggregate = reloaded.get("wf_recovery").expect("workflow");
    let aggregate = aggregate.lock().expect("lock");
    let record = aggregate
        .attempt_record(node_id.as_str(), 1)
        .expect("record");
    assert_eq!(record.draft.as_deref(), Some("partial result"));
    assert_eq!(record.state, AttemptExecutionState::Abandoned);
    assert_eq!(record.recovery, AttemptRecovery::Interrupted);
}

/// 中断点：canonical 可能已完成，但草稿未写。恢复只保留事实，不自动采用未确认结果。
#[tokio::test]
async fn canonical_without_draft_is_not_auto_completed() {
    let dir = tempfile::tempdir().expect("dir");
    let (persistence, store, node_id) = started(&dir).await;
    let mut snapshot = store
        .get("wf_recovery")
        .expect("workflow")
        .lock()
        .expect("lock")
        .to_snapshot();
    snapshot.revision = snapshot.revision.saturating_add(1);
    let entry = snapshot
        .node_entries
        .iter_mut()
        .find(|entry| entry.node_id == node_id)
        .expect("entry");
    let record = entry.attempts.get_mut(&1).expect("attempt");
    record
        .evidence_refs
        .push(crate::domain::tool_data::EvidenceRef {
            locator: crate::domain::EvidenceLocator {
                session_id: share::ids::SessionId::new("ses_sub"),
                run_id: share::ids::RunId::new("run_sub"),
                step_id: share::ids::RunStepId::new("stp_sub"),
                message_index: 0,
            },
            kind: crate::domain::tool_data::EvidenceKind::SubAgentOutput,
        });
    persistence
        .save("session_recovery", &snapshot)
        .expect("save canonical evidence");

    let reloaded = InMemoryWorkflowStore::with_persistence(persistence, "session_recovery");
    let aggregate = reloaded.get("wf_recovery").expect("workflow");
    let aggregate = aggregate.lock().expect("lock");
    let record = aggregate
        .attempt_record(node_id.as_str(), 1)
        .expect("record");
    assert_eq!(record.state, AttemptExecutionState::Abandoned);
    assert_eq!(record.recovery, AttemptRecovery::Interrupted);
    assert!(record.draft.is_none(), "不得把 canonical 自动当成草稿");
    assert_eq!(record.evidence_refs.len(), 1, "事实证据必须保留");
    assert_eq!(
        aggregate.node_status(node_id.as_str()),
        Some(crate::domain::NodeStatus::Active),
        "不得自动完成节点"
    );
}

/// 恢复后显式 redispatch：旧中断记录保留，新 attempt 干净且提示消失。
#[tokio::test]
async fn redispatch_after_recovery_clears_notice_and_opens_clean_attempt() {
    let dir = tempfile::tempdir().expect("dir");
    let (persistence, _store, node_id) = started(&dir).await;
    let reloaded = Arc::new(InMemoryWorkflowStore::with_persistence(
        persistence,
        "session_recovery",
    ));
    let backend = InMemoryWorkflowBackend::new(
        reloaded.clone(),
        Box::new(|| "wf_next".to_owned()),
        Box::new(|| "t".to_owned()),
    );
    backend
        .node_update(UpdateNodeCommand {
            workflow_id: "wf_recovery".to_owned(),
            node_id: node_id.clone(),
            action: NodeAction::Redispatch,
            conclusion: String::new(),
            evidence_refs: Vec::new(),
            successors: Vec::new(),
            supersedes: Vec::new(),
            resolved_revision: None,
        })
        .await
        .expect("redispatch");

    let aggregate = reloaded.get("wf_recovery").expect("workflow");
    let aggregate = aggregate.lock().expect("lock");
    let old = aggregate.attempt_record(node_id.as_str(), 1).expect("old");
    assert_eq!(old.state, AttemptExecutionState::Abandoned);
    assert_eq!(old.recovery, AttemptRecovery::Interrupted);
    let new = aggregate.attempt_record(node_id.as_str(), 2).expect("new");
    assert_eq!(new.state, AttemptExecutionState::Reserved);
    assert_eq!(new.recovery, AttemptRecovery::Clean);
    drop(aggregate);
    assert!(
        reloaded.finalization_advice().is_none(),
        "显式重派后不再提示中断"
    );

    // S4：旧绑定失效后写工具被拒；新 attempt 只有 Running 后才放行。
    let old_binding = crate::ports::ServingNodeHint {
        workflow_id: "wf_recovery".to_owned(),
        node_id: node_id.clone(),
        attempt: 1,
        role: Role::Implementer,
        draft_pending: false,
    };
    assert!(reloaded.validate_attempt(&old_binding).is_err());
    let new_binding = reloaded.serving_node().expect("new serving");
    assert_eq!(new_binding.attempt, 2);
    assert!(
        reloaded.validate_attempt(&new_binding).is_err(),
        "Reserved 尚未启动，不得放行写工具"
    );
    reloaded.begin_dispatch(&new_binding).expect("begin new");
    assert!(reloaded.validate_attempt(&new_binding).is_ok());
}
