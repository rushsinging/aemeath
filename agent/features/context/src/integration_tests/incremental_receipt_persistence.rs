use std::sync::{Arc, RwLock};

use crate::domain::session::{
    observed_encoded_manifests, observed_encoded_steps, reset_wire_encoding_observation,
    SessionSnapshotState,
};
use crate::tool_receipt::ToolCallState;
use crate::{
    AcceptedInputRecord, CanonicalSession, CanonicalSessionRepository, CanonicalSessionWriter,
    CommittedRunSlice, CommittedRunStep, DatasetCanonicalSessionWriter, DatasetSessionReader,
    RunStepCursor, SessionCommitPlan, SessionGenerationCodec, SessionGenerationManifest,
    SessionRepository, ToolCallIdentityData, ToolReceiptMutationData,
};
use sdk::{RunId, RunStepId};
use share::ids::SessionId;
use share::message::Message;
use share::session_types::{
    PersistedWorkspaceContext, ProjectIdentityData, WorkspaceId, WorktreeKind,
};
use storage::{
    AtomicDatasetPort, DatasetKeyData, DatasetReadOutcomeData, SafePathSegmentData,
    StorageNamespaceData,
};
use task::TaskSnapshotData;

mod generation_race;

fn identity(index: usize) -> ToolCallIdentityData {
    ToolCallIdentityData {
        session_id: SessionId::new("receipt-session"),
        run_id: RunId::new(format!("run-{index}")),
        step_id: RunStepId::new(format!("step-{index}")),
        runtime_call_id: "call-1".to_string(),
        provider_call_id: Some("provider-1".to_string()),
        tool_name: "Glob".to_string(),
        call_index: 0,
        agent: false,
    }
}

fn cursor(index: usize) -> RunStepCursor {
    let call = identity(index);
    RunStepCursor {
        run_id: call.run_id.to_string(),
        step_id: call.step_id.to_string(),
    }
}

fn step_name(index: usize) -> SafePathSegmentData {
    SessionGenerationManifest::step_member_name(&cursor(index))
        .parse()
        .unwrap()
}

fn workspace() -> PersistedWorkspaceContext {
    let project_identity = ProjectIdentityData {
        initial_cwd: "/tmp/receipt-project".to_string(),
        git_common_dir: None,
    };
    PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&project_identity, "/tmp/receipt-project"),
        project_identity,
        path_base: "/tmp/receipt-project".to_string(),
        workspace_root: "/tmp/receipt-project".to_string(),
        worktree_kind: WorktreeKind::NonGit,
        context_stack: vec![],
    }
}

fn project_dir() -> SafePathSegmentData {
    crate::project_dir_segment(&workspace().project_identity)
}

fn session_with_steps(count: usize) -> CanonicalSession {
    let mut session = CanonicalSession::fixture(identity(0).session_id.as_str());
    session.revision = 1;
    session.tasks = SessionSnapshotState::Captured(TaskSnapshotData::empty());
    session.workspace = SessionSnapshotState::Captured(workspace());
    session.run_slices = (0..count)
        .map(|index| {
            let step = cursor(index);
            CommittedRunSlice::new(
                step.run_id,
                vec![CommittedRunStep::accepted_only(
                    step.step_id,
                    AcceptedInputRecord::new(
                        vec![Message::user(format!("prompt-{index}"))],
                        format!("fingerprint-{index}"),
                        1,
                    ),
                )],
            )
        })
        .collect();
    session
}

fn repository(
    writer: Arc<dyn CanonicalSessionWriter>,
    session: CanonicalSession,
) -> (
    CanonicalSessionRepository,
    Arc<RwLock<Arc<CanonicalSession>>>,
) {
    let holder = Arc::new(RwLock::new(Arc::new(session)));
    let repo = CanonicalSessionRepository::new(
        holder.clone(),
        task::wire_task().persist(),
        Arc::new(testkit::project::FixedWorkspaceWriter(workspace())),
        writer,
        Arc::default(),
    );
    (repo, holder)
}

struct Fixture {
    _root: tempfile::TempDir,
    dataset: Arc<dyn AtomicDatasetPort>,
    key: DatasetKeyData,
    writer: Arc<DatasetCanonicalSessionWriter>,
}

impl Fixture {
    async fn new(session: &CanonicalSession) -> Self {
        let root = tempfile::tempdir().unwrap();
        let dataset = storage::wire_file_system_dataset(root.path()).unwrap();
        let writer = Arc::new(DatasetCanonicalSessionWriter::new(dataset.clone()));
        writer.save_initial(session).await.unwrap();
        let key = DatasetKeyData::new(
            StorageNamespaceData::Session,
            vec![
                project_dir(),
                format!("{}.dataset", session.id).parse().unwrap(),
            ],
        )
        .unwrap();
        Self {
            _root: root,
            dataset,
            key,
            writer,
        }
    }

    async fn assert_manifest(&self, revision: u64, expected: &[RunStepCursor]) {
        let name = SessionGenerationManifest::manifest_member_name()
            .parse()
            .unwrap();
        let DatasetReadOutcomeData::Found(read) = self
            .dataset
            .read_consistent(&self.key, &[name])
            .await
            .unwrap()
        else {
            panic!("missing manifest")
        };
        let manifest = SessionGenerationCodec::decode_manifest(read.members()[0].bytes()).unwrap();
        assert_eq!(manifest.revision(), revision);
        assert_eq!(
            manifest
                .steps()
                .iter()
                .map(|reference| reference.cursor().clone())
                .collect::<Vec<_>>(),
            expected
        );
    }

    async fn reload(&self) -> CanonicalSession {
        DatasetSessionReader::new(self.dataset.clone(), None)
            .load(Some(&project_dir()), identity(0).session_id.as_str())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn high_frequency_receipt_encodes_only_advanced_step_and_round_trips() {
    const COUNT: usize = 256;
    let session = session_with_steps(COUNT);
    let fixture = Fixture::new(&session).await;
    let initial = fixture.dataset.read_manifest(&fixture.key).await.unwrap();
    let (repo, holder) = repository(fixture.writer.clone(), session);
    let call = identity(COUNT - 1);
    reset_wire_encoding_observation();
    let running = repo
        .advance_tool_receipt(ToolReceiptMutationData::running(call.clone()))
        .await
        .unwrap();
    assert!(running.changed);
    assert_eq!(running.receipt.state, ToolCallState::Running);
    assert_eq!(
        (observed_encoded_steps(), observed_encoded_manifests()),
        (1, 1)
    );
    assert_eq!(holder.read().unwrap().revision, 2);
    fixture
        .assert_manifest(2, &(0..COUNT).map(cursor).collect::<Vec<_>>())
        .await;
    let committed = fixture.dataset.read_manifest(&fixture.key).await.unwrap();
    for index in 0..COUNT - 1 {
        let name = step_name(index);
        assert_eq!(
            initial.member_evidence(&name).unwrap().member_digest(),
            committed.member_evidence(&name).unwrap().member_digest()
        );
    }
    reset_wire_encoding_observation();
    let terminal = repo
        .advance_tool_receipt(ToolReceiptMutationData::terminal(
            call.clone(),
            crate::ToolTerminalReceiptData::new(
                crate::ToolOutcomeKindData::Success,
                "done",
                tools::CleanupConfirmation::Confirmed,
            ),
        ))
        .await
        .unwrap();
    assert!(terminal.changed);
    assert_eq!(
        (observed_encoded_steps(), observed_encoded_manifests()),
        (1, 1)
    );
    let loaded = fixture.reload().await;
    let current = holder.read().unwrap();
    assert_eq!(loaded.revision, 3);
    assert_eq!(loaded.updated_at, current.updated_at);
    assert_eq!(loaded.tasks, current.tasks);
    assert_eq!(loaded.workspace, current.workspace);
    let steps = loaded
        .run_slices
        .iter()
        .flat_map(|slice| slice.steps.iter())
        .collect::<Vec<_>>();
    assert_eq!(steps.len(), COUNT);
    assert_eq!(
        steps[0].accepted_input.as_ref().unwrap().fingerprint,
        "fingerprint-0"
    );
    let advanced = steps[COUNT - 1];
    assert_eq!(advanced.step_id, call.step_id.as_str());
    assert_eq!(advanced.tool_receipts.len(), 1);
    assert_eq!(advanced.tool_receipts[0].identity, call);
    assert!(matches!(
        advanced.tool_receipts[0].state,
        ToolCallState::Terminal(_)
    ));
}

#[tokio::test]
async fn accept_and_cancel_encode_one_step_and_recover_the_committed_outcome() {
    let session = session_with_steps(8);
    let fixture = Fixture::new(&session).await;
    let (repo, _) = repository(fixture.writer.clone(), session);
    let call = identity(8);
    let input = crate::AcceptedInputAppendData {
        session_id: call.session_id,
        run_id: call.run_id,
        step_id: call.step_id,
        source_request_id: share::ids::InteractionRequestId::new_v7(),
        messages: vec![Message::user("cancel me")],
    };
    reset_wire_encoding_observation();
    repo.append_accepted_input(&input).await.unwrap();
    assert_eq!(
        (observed_encoded_steps(), observed_encoded_manifests()),
        (1, 1)
    );
    reset_wire_encoding_observation();
    repo.append_finalized(&crate::ContextAppendData {
        session_id: input.session_id,
        expected_revision: crate::SessionRevision::new(2),
        run_id: input.run_id,
        step_id: input.step_id,
        source_request_id: input.source_request_id,
        finalize_cause: crate::FinalizeCause::UserCancelledStep,
        duration_ms: Some(123),
        messages: vec![],
        receipts: vec![],
        api_input_tokens: None,
    })
    .await
    .unwrap();
    assert_eq!(
        (observed_encoded_steps(), observed_encoded_manifests()),
        (1, 1)
    );
    let loaded = fixture.reload().await;
    assert_eq!(loaded.revision, 3);
    let step = loaded
        .run_slices
        .iter()
        .flat_map(|run| run.steps.iter())
        .find(|step| step.step_id == cursor(8).step_id)
        .unwrap();
    assert_eq!(step.accepted_input.as_ref().unwrap().committed_revision, 2);
    let outcome = step.outcome.as_ref().unwrap();
    assert_eq!(outcome.committed_revision, 3);
    assert_eq!(
        outcome.finalize_cause,
        crate::FinalizeCause::UserCancelledStep
    );
    assert_eq!(outcome.duration_ms, Some(123));
}

#[tokio::test]
async fn receipt_advance_preserves_unloaded_history_and_writes_unpersisted_overlay_step() {
    let fixture = Fixture::new(&session_with_steps(3)).await;
    let initial = fixture.dataset.read_manifest(&fixture.key).await.unwrap();
    // 第三步仅在磁盘上，第四步仅在内存中。
    let mut session = session_with_steps(2);
    let overlay = cursor(3);
    session.append_accepted_input(
        &overlay.run_id,
        &overlay.step_id,
        AcceptedInputRecord::new(vec![Message::user("overlay")], "overlay", 1),
    );
    let (repo, _) = repository(fixture.writer.clone(), session);
    reset_wire_encoding_observation();
    repo.advance_tool_receipt(ToolReceiptMutationData::running(identity(1)))
        .await
        .unwrap();
    assert_eq!(
        (observed_encoded_steps(), observed_encoded_manifests()),
        (2, 1)
    );
    fixture
        .assert_manifest(2, &[cursor(0), cursor(1), cursor(2), overlay])
        .await;
    let committed = fixture.dataset.read_manifest(&fixture.key).await.unwrap();
    assert_eq!(
        initial
            .member_evidence(&step_name(2))
            .unwrap()
            .member_digest(),
        committed
            .member_evidence(&step_name(2))
            .unwrap()
            .member_digest()
    );
    assert!(committed.member_evidence(&step_name(3)).is_some());
}

#[tokio::test]
async fn late_receipt_preserves_a_disk_only_steps_input_outcome_and_other_calls() {
    let mut original = session_with_steps(3);
    let call = identity(2);
    let mut other = call.clone();
    other.runtime_call_id = "other".to_owned();
    other.provider_call_id = Some("other-provider".to_owned());
    other.call_index = 1;
    original
        .advance_tool_receipt(ToolReceiptMutationData::pending(other.clone(), "prior"))
        .unwrap();
    original.append_finalized_outcome(
        call.run_id.as_ref(),
        call.step_id.as_str(),
        crate::FinalizedOutcomeRecord {
            finalize_cause: crate::FinalizeCause::UserCancelledStep,
            duration_ms: Some(456),
            messages: vec![Message::user("old outcome")].into(),
            receipts: vec![],
            api_input_tokens: None,
            fingerprint: "old-final".into(),
            committed_revision: 1,
        },
    );
    let fixture = Fixture::new(&original).await;
    let (repo, holder) = repository(fixture.writer.clone(), session_with_steps(2));
    let mutation = ToolReceiptMutationData::running(call);
    assert!(
        repo.advance_tool_receipt(mutation.clone())
            .await
            .unwrap()
            .changed
    );
    assert!(!repo.advance_tool_receipt(mutation).await.unwrap().changed);
    let loaded = fixture.reload().await;
    let step = &loaded.run_slices[2].steps[0];
    assert_eq!(
        step.accepted_input.as_ref().unwrap().fingerprint,
        "fingerprint-2"
    );
    assert_eq!(step.outcome.as_ref().unwrap().fingerprint, "old-final");
    assert_eq!(step.tool_receipts.len(), 2);
    assert_eq!(step.tool_receipts[0].identity, other);
    assert_eq!(step.tool_receipts[1].state, ToolCallState::Running);
    assert_eq!(loaded.revision, 2);
    assert_eq!(holder.read().unwrap().run_slices.len(), 2);
}

#[tokio::test]
async fn replay_after_clear_cannot_replace_a_persisted_input_or_outcome() {
    let session = session_with_steps(1);
    let fixture = Fixture::new(&session).await;
    let (repo, holder) = repository(fixture.writer.clone(), session);
    let call = identity(1);
    let input = crate::AcceptedInputAppendData {
        session_id: call.session_id.clone(),
        run_id: call.run_id.clone(),
        step_id: call.step_id.clone(),
        source_request_id: share::ids::InteractionRequestId::new_v7(),
        messages: vec![Message::user("keep")],
    };
    let accepted = repo.append_accepted_input(&input).await.unwrap();
    repo.advance_tool_receipt(ToolReceiptMutationData::running(call.clone()))
        .await
        .unwrap();
    let outcome = crate::ContextAppendData {
        session_id: call.session_id.clone(),
        run_id: call.run_id,
        step_id: call.step_id,
        source_request_id: input.source_request_id.clone(),
        expected_revision: crate::SessionRevision::new(3),
        finalize_cause: crate::FinalizeCause::UserCancelledStep,
        duration_ms: Some(42),
        messages: vec![],
        receipts: vec![],
        api_input_tokens: None,
    };
    let finalized = repo.append_finalized(&outcome).await.unwrap();
    repo.clear(&call.session_id).await.unwrap();
    assert_eq!(repo.append_accepted_input(&input).await.unwrap(), accepted);
    assert_eq!(repo.append_finalized(&outcome).await.unwrap(), finalized);
    let mut conflicting = input;
    conflicting.messages.clear();
    assert!(matches!(
        repo.append_accepted_input(&conflicting).await,
        Err(crate::AcceptedInputError::ContentConflict { .. })
    ));
    let mut conflicting = outcome;
    conflicting.expected_revision = crate::SessionRevision::new(5);
    conflicting.duration_ms = None;
    assert!(matches!(
        repo.append_finalized(&conflicting).await,
        Err(crate::ContextAppendError::ContentConflict { .. })
    ));
    assert_eq!(holder.read().unwrap().revision, 5);
    assert!(holder.read().unwrap().run_slices.is_empty());
    assert!(fixture.reload().await.run_slices.is_empty());
}

#[tokio::test]
async fn receipt_batch_does_not_jump_a_queued_clear_or_revive_cleared_steps() {
    let session = session_with_steps(1);
    let fixture = Fixture::new(&session).await;
    let (repo, holder) = repository(fixture.writer.clone(), session);
    let first = ToolReceiptMutationData::running(parallel_identity(0));
    let last = ToolReceiptMutationData::running(parallel_identity(1));
    let session_id = first.identity.session_id.clone();
    let (a, clear, b) = tokio::join!(biased;
        repo.advance_tool_receipt(first),
        repo.clear(&session_id),
        repo.advance_tool_receipt(last.clone())
    );
    assert!(a.unwrap().changed);
    clear.unwrap();
    assert!(b.unwrap().changed);
    let loaded = fixture.reload().await;
    assert_eq!(
        loaded.revision, 4,
        "a receipt submitted after clear must commit separately"
    );
    assert_eq!(loaded.cleared_after, Some(cursor(0)));
    assert!(loaded.run_slices.is_empty());
    assert!(holder.read().unwrap().run_slices.is_empty());
    assert!(!repo.advance_tool_receipt(last).await.unwrap().changed);
    let DatasetReadOutcomeData::Found(read) = fixture
        .dataset
        .read_consistent(&fixture.key, &[step_name(0)])
        .await
        .unwrap()
    else {
        panic!("cleared step disappeared")
    };
    let member = SessionGenerationCodec::decode_step(read.members()[0].bytes()).unwrap();
    assert_eq!(member.step().tool_receipts.len(), 2);
    assert!(member.step().accepted_input.is_some());
}

#[tokio::test]
async fn cleared_step_missing_from_dataset_cannot_be_recreated_by_late_receipt() {
    let session = session_with_steps(2);
    let fixture = Fixture::new(&session).await;
    let (repo, holder) = repository(fixture.writer.clone(), session);
    repo.clear(&identity(0).session_id).await.unwrap();
    let before = holder.read().unwrap().clone();
    let manifest = fixture.dataset.read_manifest(&fixture.key).await.unwrap();
    let names = manifest
        .members()
        .iter()
        .filter(|name| **name != step_name(0))
        .cloned()
        .collect::<Vec<_>>();
    let DatasetReadOutcomeData::Found(kept) = fixture
        .dataset
        .read_consistent(&fixture.key, &names)
        .await
        .unwrap()
    else {
        panic!("missing generation")
    };
    let receipt = fixture
        .dataset
        .commit_atomic(
            &fixture.key,
            manifest.revision(),
            kept.members(),
            storage::WriteOptionsData::new(storage::DurabilityData::ProcessCrashSafe),
        )
        .await
        .unwrap();
    assert!(repo
        .advance_tool_receipt(ToolReceiptMutationData::running(identity(0)))
        .await
        .is_err());
    assert!(Arc::ptr_eq(&before, &holder.read().unwrap()));
    assert_eq!(
        fixture
            .dataset
            .read_manifest(&fixture.key)
            .await
            .unwrap()
            .revision(),
        receipt.revision()
    );
}

#[tokio::test]
async fn receipt_advance_after_clear_keeps_clear_boundary_and_manifest_order() {
    let session = session_with_steps(2);
    let fixture = Fixture::new(&session).await;
    let (repo, _) = repository(fixture.writer.clone(), session);
    repo.clear(&identity(0).session_id).await.unwrap();
    reset_wire_encoding_observation();
    repo.advance_tool_receipt(ToolReceiptMutationData::running(identity(2)))
        .await
        .unwrap();
    assert_eq!(
        (observed_encoded_steps(), observed_encoded_manifests()),
        (1, 1)
    );
    fixture
        .assert_manifest(3, &[cursor(0), cursor(1), cursor(2)])
        .await;
    let loaded = fixture.reload().await;
    assert_eq!(loaded.revision, 3);
    assert_eq!(loaded.cleared_after, Some(cursor(1)));
    let steps = loaded
        .run_slices
        .iter()
        .flat_map(|slice| slice.steps.iter())
        .collect::<Vec<_>>();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].step_id, cursor(2).step_id);
    assert_eq!(steps[0].tool_receipts.len(), 1);
}

fn parallel_identity(index: usize) -> ToolCallIdentityData {
    ToolCallIdentityData {
        runtime_call_id: format!("parallel-{index}"),
        provider_call_id: Some(format!("provider-{index}")),
        call_index: index,
        ..identity(0)
    }
}

#[tokio::test]
async fn parallel_receipts_commit_once_per_phase_and_recover_each_call() {
    let session = session_with_steps(2);
    let fixture = Fixture::new(&session).await;
    let (repo, _) = repository(fixture.writer.clone(), session);
    for phase in 0..3 {
        reset_wire_encoding_observation();
        let mutations = (0..5)
            .map(|i| {
                let call = parallel_identity(i);
                match phase {
                    0 => ToolReceiptMutationData::pending(call, format!("preview-{i}")),
                    1 => ToolReceiptMutationData::running(call),
                    _ => ToolReceiptMutationData::terminal(
                        call,
                        crate::ToolTerminalReceiptData::new(
                            crate::ToolOutcomeKindData::Success,
                            format!("done-{i}"),
                            tools::CleanupConfirmation::Confirmed,
                        ),
                    ),
                }
            })
            .collect::<Vec<_>>();
        let results = futures_util::future::join_all(
            mutations
                .iter()
                .cloned()
                .map(|mutation| repo.advance_tool_receipt(mutation)),
        )
        .await;
        assert_eq!(
            (observed_encoded_steps(), observed_encoded_manifests()),
            (1, 1)
        );
        let loaded = fixture.reload().await;
        assert_eq!(loaded.revision, 2 + phase);
        assert_eq!(loaded.run_slices[0].steps[0].tool_receipts.len(), 5);
        for (i, (mutation, result)) in mutations.iter().zip(results).enumerate() {
            let result = result.unwrap();
            assert!(result.changed);
            assert_eq!(result.receipt.identity, mutation.identity);
            assert_eq!(result.receipt.state, mutation.next);
            assert_eq!(result.receipt.input_preview, format!("preview-{i}"));
            assert_eq!(loaded.tool_receipt(mutation), Some(&result.receipt));
        }
    }
}

#[tokio::test]
async fn parallel_receipts_preserve_replay_errors_and_step_boundaries() {
    let session = session_with_steps(2);
    let fixture = Fixture::new(&session).await;
    let (repo, holder) = repository(fixture.writer.clone(), session);
    let first = ToolReceiptMutationData::running(parallel_identity(0));
    let (a, b, c) = tokio::join!(
        repo.advance_tool_receipt(first.clone()),
        repo.advance_tool_receipt(first),
        repo.advance_tool_receipt(ToolReceiptMutationData::running(identity(1))),
    );
    assert!(a.unwrap().changed);
    assert!(!b.unwrap().changed);
    assert!(c.unwrap().changed);
    assert_eq!(holder.read().unwrap().revision, 3);
    let (invalid, valid) = tokio::join!(
        repo.advance_tool_receipt(ToolReceiptMutationData::pending(
            parallel_identity(0),
            "replay"
        )),
        repo.advance_tool_receipt(ToolReceiptMutationData::pending(
            parallel_identity(1),
            "new"
        )),
    );
    assert_eq!(
        invalid,
        Err(crate::ToolReceiptMutationError::InvalidTransition)
    );
    assert!(valid.unwrap().changed);
    let loaded = fixture.reload().await;
    assert_eq!(loaded.revision, 4);
    assert_eq!(loaded.run_slices[0].steps[0].tool_receipts.len(), 2);
    assert_eq!(loaded.run_slices[1].steps[0].tool_receipts.len(), 1);
}

#[tokio::test]
async fn dropped_receipt_waiter_neither_blocks_peers_nor_writes_an_unaccepted_call() {
    for drop_first in [true, false] {
        let session = session_with_steps(1);
        let fixture = Fixture::new(&session).await;
        let (repo, _) = repository(fixture.writer.clone(), session);
        let enqueue =
            |i| repo.advance_tool_receipt(ToolReceiptMutationData::running(parallel_identity(i)));
        let mut first = enqueue(0);
        let mut second = enqueue(1);
        assert!(futures_util::poll!(&mut first).is_pending());
        assert!(futures_util::poll!(&mut second).is_pending());
        let (cancelled, survivor) = if drop_first {
            (first, second)
        } else {
            (second, first)
        };
        drop(cancelled);
        let receipt = tokio::time::timeout(std::time::Duration::from_secs(5), survivor)
            .await
            .expect("surviving call must not wait for a cancelled peer")
            .unwrap();
        assert!(receipt.changed);
        assert_eq!(
            receipt.receipt.identity,
            parallel_identity(usize::from(drop_first))
        );
        let loaded = fixture.reload().await;
        assert_eq!(loaded.revision, 2);
        assert_eq!(
            loaded.run_slices[0].steps[0].tool_receipts,
            vec![receipt.receipt]
        );
    }
}

#[tokio::test]
async fn parallel_receipts_do_not_merge_distinct_phases_or_agent_dispatches() {
    let session = session_with_steps(1);
    let fixture = Fixture::new(&session).await;
    let (repo, _) = repository(fixture.writer.clone(), session);
    let mut agent = parallel_identity(2);
    agent.agent = true;
    agent.tool_name = "Agent".to_owned();
    let (a, b, c) = tokio::join!(
        repo.advance_tool_receipt(ToolReceiptMutationData::running(parallel_identity(0))),
        repo.advance_tool_receipt(ToolReceiptMutationData::pending(
            parallel_identity(1),
            "pending"
        )),
        repo.advance_tool_receipt(ToolReceiptMutationData::pending(agent, "agent")),
    );
    assert!(a.unwrap().changed);
    assert!(b.unwrap().changed);
    let agent = c.unwrap().receipt;
    assert!(agent.sub_session_id.is_some());
    let loaded = fixture.reload().await;
    assert_eq!(loaded.revision, 4);
    assert!(loaded.run_slices[0].steps[0].tool_receipts.contains(&agent));
}

struct PausedRead {
    writer: Arc<DatasetCanonicalSessionWriter>,
    read: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl CanonicalSessionWriter for PausedRead {
    async fn load_persisted_step(
        &self,
        session: &CanonicalSession,
        cursor: &RunStepCursor,
    ) -> Result<Option<CommittedRunStep>, String> {
        let saved = self.writer.load_persisted_step(session, cursor).await?;
        assert!(saved.is_some());
        self.read.notify_one();
        self.resume.notified().await;
        Ok(saved)
    }

    async fn commit(&self, id: &str, revision: u64, plan: SessionCommitPlan) -> Result<(), String> {
        CanonicalSessionWriter::commit(self.writer.as_ref(), id, revision, plan).await
    }

    async fn commit_step_advance(
        &self,
        before: &CanonicalSession,
        after: &CanonicalSession,
        steps: &[RunStepCursor],
    ) -> Result<(), String> {
        self.writer.commit_step_advance(before, after, steps).await
    }

    async fn rebuild_empty_dataset(
        &self,
        id: &str,
        session: &CanonicalSession,
    ) -> Result<(), String> {
        self.writer.rebuild_empty_dataset(id, session).await
    }
}

#[tokio::test]
async fn receipt_race_dropping_waiter_during_history_read_skips_its_mutation() {
    let fixture = Fixture::new(&session_with_steps(1)).await;
    let writer = Arc::new(PausedRead {
        writer: fixture.writer.clone(),
        read: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
    });
    let (repo, _) = repository(writer.clone(), session_with_steps(0));
    let mut leader =
        repo.advance_tool_receipt(ToolReceiptMutationData::running(parallel_identity(0)));
    let mut peer =
        repo.advance_tool_receipt(ToolReceiptMutationData::running(parallel_identity(1)));
    assert!(futures_util::poll!(&mut leader).is_pending());
    assert!(futures_util::poll!(&mut peer).is_pending());
    tokio::select! {
        () = writer.read.notified() => {},
        result = &mut leader => panic!("补读暂停前提前返回：{result:?}"),
    }
    drop(peer);
    writer.resume.notify_one();
    let saved = leader.await.unwrap();
    let loaded = fixture.reload().await;
    assert_eq!(
        loaded.run_slices[0].steps[0].tool_receipts,
        vec![saved.receipt]
    );
}

#[tokio::test]
async fn receipt_race_missing_dataset_cannot_rebuild_from_a_pre_clear_step() {
    let session = session_with_steps(2);
    let fixture = Fixture::new(&session).await;
    let (repo, holder) = repository(fixture.writer.clone(), session);
    repo.clear(&identity(0).session_id).await.unwrap();
    let cleared = holder.read().unwrap().as_ref().clone();
    let writer = Arc::new(PausedRead {
        writer: fixture.writer.clone(),
        read: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
    });
    let (repo, holder) = repository(writer.clone(), cleared);
    let mut late = repo.advance_tool_receipt(ToolReceiptMutationData::running(identity(0)));
    tokio::select! {
        () = writer.read.notified() => {},
        result = &mut late => panic!("数据集删除前提前返回：{result:?}"),
    }
    fixture
        .dataset
        .delete_all_generations(&fixture.key, storage::DeleteOptionsData::default())
        .await
        .unwrap();
    writer.resume.notify_one();
    assert!(matches!(
        late.await,
        Err(crate::ToolReceiptMutationError::Storage(_))
    ));
    assert!(fixture
        .dataset
        .read_manifest(&fixture.key)
        .await
        .unwrap()
        .members()
        .is_empty());
    assert_eq!(holder.read().unwrap().revision, 2);
    assert_eq!(holder.read().unwrap().cleared_after, Some(cursor(1)));
}

#[tokio::test]
async fn dropped_commit_waiter_cannot_strand_an_already_persisted_receipt() {
    struct PausedAfterWrite {
        writer: Arc<DatasetCanonicalSessionWriter>,
        persisted: tokio::sync::Notify,
        resume: tokio::sync::Notify,
    }
    #[async_trait::async_trait]
    impl CanonicalSessionWriter for PausedAfterWrite {
        async fn commit(
            &self,
            id: &str,
            revision: u64,
            plan: SessionCommitPlan,
        ) -> Result<(), String> {
            self.writer.commit(id, revision, plan).await
        }
        async fn commit_step_advance(
            &self,
            before: &CanonicalSession,
            after: &CanonicalSession,
            steps: &[RunStepCursor],
        ) -> Result<(), String> {
            self.writer
                .commit_step_advance(before, after, steps)
                .await?;
            if before.revision == 1 {
                self.persisted.notify_one();
                self.resume.notified().await;
            }
            Ok(())
        }
    }
    let session = session_with_steps(1);
    let fixture = Fixture::new(&session).await;
    let writer = Arc::new(PausedAfterWrite {
        writer: fixture.writer.clone(),
        persisted: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
    });
    let (repo, holder) = repository(writer.clone(), session);
    let mut first =
        repo.advance_tool_receipt(ToolReceiptMutationData::running(parallel_identity(0)));
    tokio::select! {
        () = writer.persisted.notified() => {},
        result = &mut first => panic!("落盘后未暂停：{result:?}"),
    }
    drop(first);
    assert_eq!(fixture.reload().await.revision, 2);
    let mut second =
        repo.advance_tool_receipt(ToolReceiptMutationData::running(parallel_identity(1)));
    assert!(futures_util::poll!(&mut second).is_pending());
    writer.resume.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), second)
        .await
        .unwrap()
        .unwrap();
    let reloaded = fixture.reload().await;
    assert_eq!(reloaded.revision, 3);
    assert_eq!(reloaded.run_slices[0].steps[0].tool_receipts.len(), 2);
    assert_eq!(holder.read().unwrap().revision, reloaded.revision);
}

#[tokio::test]
async fn receipt_race_shared_session_serializes_distinct_repositories() {
    struct YieldingWriter;
    #[async_trait::async_trait]
    impl CanonicalSessionWriter for YieldingWriter {
        async fn commit(&self, _: &str, _: u64, _: SessionCommitPlan) -> Result<(), String> {
            tokio::task::yield_now().await;
            Ok(())
        }
    }
    let holder = Arc::new(RwLock::new(Arc::new(session_with_steps(1))));
    let gate = Arc::default();
    let make_repo = || {
        CanonicalSessionRepository::new(
            holder.clone(),
            task::wire_task().persist(),
            Arc::new(testkit::project::FixedWorkspaceWriter(workspace())),
            Arc::new(YieldingWriter),
            Arc::clone(&gate),
        )
    };
    let (first, second) = (make_repo(), make_repo());
    let (a, b) = tokio::join!(
        first.advance_tool_receipt(ToolReceiptMutationData::running(parallel_identity(0))),
        second.advance_tool_receipt(ToolReceiptMutationData::running(parallel_identity(1)))
    );
    assert!(a.unwrap().changed && b.unwrap().changed);
    let current = holder.read().unwrap();
    assert_eq!(current.revision, 3);
    assert_eq!(current.run_slices[0].steps[0].tool_receipts.len(), 2);
}

#[tokio::test]
async fn failed_parallel_commit_does_not_publish_or_acknowledge_any_change() {
    struct FailingWriter(std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl CanonicalSessionWriter for FailingWriter {
        async fn commit(&self, _: &str, _: u64, _: SessionCommitPlan) -> Result<(), String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Err("write failed".to_string())
        }
    }
    let writer = Arc::new(FailingWriter(std::sync::atomic::AtomicUsize::new(0)));
    let (repo, holder) = repository(writer.clone(), session_with_steps(1));
    let results = futures_util::future::join_all((0..5).map(|i| {
        repo.advance_tool_receipt(ToolReceiptMutationData::running(parallel_identity(i)))
    }))
    .await;
    for result in results {
        assert_eq!(
            result,
            Err(crate::ToolReceiptMutationError::Storage(
                "write failed".into()
            ))
        );
    }
    assert_eq!(writer.0.load(std::sync::atomic::Ordering::Relaxed), 1);
    let session = holder.read().unwrap();
    assert_eq!(session.revision, 1);
    assert!(session.run_slices[0].steps[0].tool_receipts.is_empty());
}

#[tokio::test]
async fn unsupported_writer_keeps_full_commit_plan_semantics() {
    #[derive(Default)]
    struct FullPlanWriter(std::sync::Mutex<Vec<SessionCommitPlan>>);
    #[async_trait::async_trait]
    impl CanonicalSessionWriter for FullPlanWriter {
        async fn commit(
            &self,
            _session_id: &str,
            _expected_revision: u64,
            plan: SessionCommitPlan,
        ) -> Result<(), String> {
            self.0.lock().unwrap().push(plan);
            Ok(())
        }
    }
    let writer = Arc::new(FullPlanWriter::default());
    let before = session_with_steps(4);
    let (repo, holder) = repository(writer.clone(), before.clone());
    repo.advance_tool_receipt(ToolReceiptMutationData::running(identity(2)))
        .await
        .unwrap();
    let after = holder.read().unwrap();
    assert_eq!(after.revision, 2);
    let expected = SessionCommitPlan::between_loaded_steps(&before, &after).unwrap();
    let saved = writer.0.lock().unwrap();
    assert_eq!(saved.as_slice(), &[expected]);
    assert!(saved[0]
        .changed_members()
        .iter()
        .any(|member| member.name() == step_name(2).as_str()));
    assert!(saved[0]
        .reused_members()
        .iter()
        .any(|name| name == step_name(0).as_str()));
}
