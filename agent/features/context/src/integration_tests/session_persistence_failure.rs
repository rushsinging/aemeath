//! 会话持久化磁盘故障与空数据集重建边界的真实反例测试。
//!
//! 使用真实 `FileSystemDatasetAdapter` 包一层可注入故障、可统计 I/O 的
//! `AtomicDatasetPort`，验证磁盘故障、版本冲突不会触发空集重建探测，
//! 同时保留外部清空后的安全全量重建语义。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use sdk::{RunId, RunStepId};
use share::error::DomainError;
use share::ids::InteractionRequestId;
use share::message::Message;
use share::session_types::{
    PersistedWorkspaceContext, ProjectIdentityData, WorkspaceId, WorktreeKind,
};
use storage::{
    AtomicDatasetPort, DatasetChangeSetData, DatasetCommitReceiptData, DatasetKeyData,
    DatasetManifestData, DatasetMemberData, DatasetReadOutcomeData, DatasetRevisionData,
    DeleteOptionsData, DeleteOutcomeData, GenerationData, QuarantineOutcomeData, QuarantineReason,
    SafePathSegmentData, StorageNamespaceData, TransactionScopeData, WriteOptionsData,
};

use crate::domain::session::SessionSnapshotState;
use crate::{
    AcceptedInputRecord, CommittedRunSlice, CommittedRunStep, ContextAppendData,
    ContextAppendError, ContextPortError, DatasetCanonicalSessionWriter, FinalizeCause,
    SessionRepository, SessionRevision,
};
use crate::{CanonicalSession, CanonicalSessionRepository};

#[derive(Default)]
struct IoCounters {
    read_manifest: AtomicUsize,
    read_consistent: AtomicUsize,
    commit_atomic: AtomicUsize,
    commit_incremental: AtomicUsize,
    commit_patch: AtomicUsize,
}

impl IoCounters {
    fn reset(&self) {
        self.read_manifest.store(0, Ordering::SeqCst);
        self.read_consistent.store(0, Ordering::SeqCst);
        self.commit_atomic.store(0, Ordering::SeqCst);
        self.commit_incremental.store(0, Ordering::SeqCst);
        self.commit_patch.store(0, Ordering::SeqCst);
    }

    fn write_attempts(&self) -> usize {
        self.commit_atomic.load(Ordering::SeqCst)
            + self.commit_incremental.load(Ordering::SeqCst)
            + self.commit_patch.load(Ordering::SeqCst)
    }
}

struct FaultInjectingDataset {
    inner: Arc<dyn AtomicDatasetPort>,
    counters: Arc<IoCounters>,
    write_fault: Mutex<Option<DomainError>>,
}

impl FaultInjectingDataset {
    fn new(inner: Arc<dyn AtomicDatasetPort>) -> Self {
        Self {
            inner,
            counters: Arc::new(IoCounters::default()),
            write_fault: Mutex::new(None),
        }
    }

    fn fail_writes(&self, error: DomainError) {
        *self.write_fault.lock().unwrap() = Some(error);
    }

    fn clear_fault(&self) {
        *self.write_fault.lock().unwrap() = None;
    }

    fn before_write(&self) -> Result<(), DomainError> {
        if let Some(error) = self.write_fault.lock().unwrap().as_ref() {
            return Err(error.clone());
        }
        Ok(())
    }
}

#[async_trait]
impl AtomicDatasetPort for FaultInjectingDataset {
    async fn read_manifest(
        &self,
        dataset: &DatasetKeyData,
    ) -> Result<DatasetManifestData, DomainError> {
        self.counters.read_manifest.fetch_add(1, Ordering::SeqCst);
        self.inner.read_manifest(dataset).await
    }

    async fn list_datasets(
        &self,
        namespace: StorageNamespaceData,
    ) -> Result<Vec<DatasetKeyData>, DomainError> {
        self.inner.list_datasets(namespace).await
    }

    async fn delete_all_generations(
        &self,
        dataset: &DatasetKeyData,
        options: DeleteOptionsData,
    ) -> Result<DeleteOutcomeData, DomainError> {
        self.inner.delete_all_generations(dataset, options).await
    }

    async fn read_consistent(
        &self,
        dataset: &DatasetKeyData,
        members: &[SafePathSegmentData],
    ) -> Result<DatasetReadOutcomeData, DomainError> {
        self.counters.read_consistent.fetch_add(1, Ordering::SeqCst);
        self.inner.read_consistent(dataset, members).await
    }

    async fn read_previous(
        &self,
        dataset: &DatasetKeyData,
        members: &[SafePathSegmentData],
    ) -> Result<DatasetReadOutcomeData, DomainError> {
        self.inner.read_previous(dataset, members).await
    }

    async fn commit_atomic(
        &self,
        dataset: &DatasetKeyData,
        expected: &DatasetRevisionData,
        members: &[DatasetMemberData],
        options: WriteOptionsData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        self.counters.commit_atomic.fetch_add(1, Ordering::SeqCst);
        self.before_write()?;
        self.inner
            .commit_atomic(dataset, expected, members, options)
            .await
    }

    async fn commit_incremental(
        &self,
        dataset: &DatasetKeyData,
        changes: &DatasetChangeSetData,
        options: WriteOptionsData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        self.counters
            .commit_incremental
            .fetch_add(1, Ordering::SeqCst);
        self.before_write()?;
        self.inner
            .commit_incremental(dataset, changes, options)
            .await
    }

    async fn commit_patch(
        &self,
        dataset: &DatasetKeyData,
        expected: &DatasetRevisionData,
        replacements: &[DatasetMemberData],
        options: WriteOptionsData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        self.counters.commit_patch.fetch_add(1, Ordering::SeqCst);
        self.before_write()?;
        self.inner
            .commit_patch(dataset, expected, replacements, options)
            .await
    }

    async fn promote_previous(
        &self,
        dataset: &DatasetKeyData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        self.inner.promote_previous(dataset).await
    }

    async fn quarantine(
        &self,
        dataset: &DatasetKeyData,
        generation: GenerationData,
        scope: TransactionScopeData,
        reason: QuarantineReason,
    ) -> Result<QuarantineOutcomeData, DomainError> {
        self.inner
            .quarantine(dataset, generation, scope, reason)
            .await
    }
}

fn workspace() -> PersistedWorkspaceContext {
    let project_identity = ProjectIdentityData {
        initial_cwd: "/tmp/disk-failure-project".to_string(),
        git_common_dir: None,
    };
    PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&project_identity, "/tmp/disk-failure-project"),
        project_identity,
        path_base: "/tmp/disk-failure-project".to_string(),
        workspace_root: "/tmp/disk-failure-project".to_string(),
        worktree_kind: WorktreeKind::NonGit,
        context_stack: vec![],
    }
}

fn project_dir() -> SafePathSegmentData {
    crate::project_dir_segment(&workspace().project_identity)
}

fn session_id_string() -> String {
    share::ids::SessionId::new("session").to_string()
}

fn session_with_steps(revision: u64) -> CanonicalSession {
    let mut session = CanonicalSession::fixture(&session_id_string());
    session.revision = revision;
    session.tasks = SessionSnapshotState::Captured(task::TaskSnapshotData::empty());
    session.workspace = SessionSnapshotState::Captured(workspace());
    session
}

fn dataset_key() -> DatasetKeyData {
    DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec![
            project_dir(),
            format!("{}.dataset", session_id_string()).parse().unwrap(),
        ],
    )
    .unwrap()
}

fn append(step_id: &str, text: &str) -> ContextAppendData {
    ContextAppendData {
        session_id: share::ids::SessionId::new("session"),
        expected_revision: SessionRevision::new(1),
        run_id: RunId::new("run-new"),
        step_id: RunStepId::new(step_id),
        source_request_id: InteractionRequestId::new("request"),
        finalize_cause: FinalizeCause::Completed,
        duration_ms: None,
        messages: vec![Message::user(text)],
        receipts: vec![],
        api_input_tokens: None,
    }
}

fn repository(
    writer: Arc<DatasetCanonicalSessionWriter>,
    session: CanonicalSession,
) -> (
    CanonicalSessionRepository,
    Arc<RwLock<Arc<CanonicalSession>>>,
) {
    let holder = Arc::new(RwLock::new(Arc::new(session)));
    let repository = CanonicalSessionRepository::new(
        holder.clone(),
        task::wire_task().persist(),
        Arc::new(testkit::project::FixedWorkspaceWriter(workspace())),
        writer,
        Arc::default(),
    );
    (repository, holder)
}

async fn seed_session(
    root: &tempfile::TempDir,
    session: &CanonicalSession,
) -> (
    Arc<FaultInjectingDataset>,
    Arc<dyn AtomicDatasetPort>,
    Arc<DatasetCanonicalSessionWriter>,
) {
    let real = storage::wire_file_system_dataset(root.path()).unwrap();
    let dataset = Arc::new(FaultInjectingDataset::new(real));
    let writer = Arc::new(DatasetCanonicalSessionWriter::new(dataset.clone()));
    writer.save_initial(session).await.unwrap();
    dataset.counters.reset();
    let inner: Arc<dyn AtomicDatasetPort> = dataset.clone();
    (dataset, inner, writer)
}

#[tokio::test]
async fn disk_full_write_failure_does_not_probe_rebuild_or_publish_memory() {
    let root = tempfile::tempdir().unwrap();
    let session = session_with_steps(1);
    let (dataset, inner, writer) = seed_session(&root, &session).await;
    let disk_revision = inner
        .read_manifest(&dataset_key())
        .await
        .unwrap()
        .revision()
        .clone();
    dataset.counters.reset();
    dataset.fail_writes(DomainError::storage(
        "storage",
        "存储空间不足，无法完成写入：No space left on device",
    ));
    let (repository, holder) = repository(writer, session);

    let outcome = repository
        .append_finalized(&append("step-new", "payload"))
        .await;

    assert!(matches!(outcome, Err(ContextAppendError::Storage(_))));
    assert_eq!(
        holder.read().unwrap().revision,
        1,
        "failed write must not publish memory"
    );
    assert_eq!(
        dataset.counters.read_manifest.load(Ordering::SeqCst),
        2,
        "disk failure must not trigger a second empty-dataset rebuild probe"
    );
    assert_eq!(dataset.counters.write_attempts(), 1);
    assert_eq!(
        inner
            .read_manifest(&dataset_key())
            .await
            .unwrap()
            .revision(),
        &disk_revision
    );

    dataset.clear_fault();
    let first = repository
        .append_finalized(&append("step-new", "payload"))
        .await
        .expect("retry after disk recovery must commit");
    assert_eq!(first.committed_revision, SessionRevision::new(2));
    let writes_after_commit = dataset.counters.write_attempts();
    let repeated = repository
        .append_finalized(&append("step-new", "payload"))
        .await
        .expect("same finalized append must be idempotent");
    assert_eq!(repeated.committed_revision, first.committed_revision);
    assert_eq!(
        dataset.counters.write_attempts(),
        writes_after_commit,
        "already committed receipt must not write or repeat tool work"
    );
    assert_eq!(holder.read().unwrap().revision, 2);
}

#[tokio::test]
async fn version_conflict_does_not_probe_rebuild_or_publish_memory() {
    let root = tempfile::tempdir().unwrap();
    let mut session = session_with_steps(1);
    session.run_slices = vec![CommittedRunSlice::new(
        "run-new",
        vec![CommittedRunStep::accepted_only(
            "step-conflict",
            AcceptedInputRecord::new(vec![Message::user("prior")], "prior", 1),
        )],
    )]
    .into();
    let (dataset, inner, writer) = seed_session(&root, &session).await;

    let mut concurrent = session.clone();
    concurrent.revision = 2;
    concurrent.metadata.title = Some("concurrent writer".to_string());
    let concurrent_writer = DatasetCanonicalSessionWriter::new(inner.clone());
    concurrent_writer
        .save_incremental(&session, &concurrent)
        .await
        .expect("concurrent generation must commit");
    let disk_revision = inner
        .read_manifest(&dataset_key())
        .await
        .unwrap()
        .revision()
        .clone();
    dataset.counters.reset();
    let (repository, holder) = repository(writer, session);

    let outcome = repository
        .append_finalized(&append("step-conflict", "payload"))
        .await;

    assert!(matches!(outcome, Err(ContextAppendError::Storage(_))));
    assert_eq!(
        dataset.counters.read_manifest.load(Ordering::SeqCst),
        1,
        "version conflict must fail closed without rebuild probe"
    );
    assert_eq!(dataset.counters.write_attempts(), 0);
    assert_eq!(holder.read().unwrap().revision, 1);
    assert_eq!(
        inner
            .read_manifest(&dataset_key())
            .await
            .unwrap()
            .revision(),
        &disk_revision
    );
}

#[tokio::test]
async fn clear_write_failure_does_not_probe_rebuild_or_clear_memory() {
    let root = tempfile::tempdir().unwrap();
    let session = session_with_steps(1);
    let (dataset, inner, writer) = seed_session(&root, &session).await;
    let disk_revision = inner
        .read_manifest(&dataset_key())
        .await
        .unwrap()
        .revision()
        .clone();
    dataset.counters.reset();
    dataset.fail_writes(DomainError::storage(
        "storage",
        "存储设备故障或不可用：device disconnected",
    ));
    let (repository, holder) = repository(writer, session);

    let outcome = repository
        .clear(&share::ids::SessionId::new("session"))
        .await;

    assert!(matches!(
        outcome,
        Err(ContextPortError::SessionRepository(_))
    ));
    assert_eq!(
        dataset.counters.read_manifest.load(Ordering::SeqCst),
        2,
        "clear failure must not trigger another rebuild probe"
    );
    assert_eq!(dataset.counters.write_attempts(), 1);
    assert_eq!(holder.read().unwrap().revision, 1);
    assert_eq!(
        inner
            .read_manifest(&dataset_key())
            .await
            .unwrap()
            .revision(),
        &disk_revision
    );
}

#[tokio::test]
async fn externally_wiped_dataset_still_rebuilds_once_on_next_persist() {
    let root = tempfile::tempdir().unwrap();
    let session = session_with_steps(1);
    let (dataset, inner, writer) = seed_session(&root, &session).await;
    inner
        .delete_all_generations(&dataset_key(), DeleteOptionsData::default())
        .await
        .expect("external deletion");
    dataset.counters.reset();
    let (repository, holder) = repository(writer, session);

    let receipt = repository
        .append_finalized(&append("step-after-wipe", "payload"))
        .await
        .expect("explicitly emptied dataset must rebuild safely");

    assert_eq!(receipt.committed_revision, SessionRevision::new(2));
    assert_eq!(holder.read().unwrap().revision, 2);
    assert_eq!(
        dataset.counters.write_attempts(),
        1,
        "external deletion must rebuild exactly once, not retry writes"
    );
    assert!(!inner
        .read_manifest(&dataset_key())
        .await
        .unwrap()
        .members()
        .is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn permission_denied_write_reports_actionable_hint_without_rebuild_retry() {
    use std::os::unix::fs::PermissionsExt;
    use tools::published::skill::{SkillLoadMutation, SkillLoadScope, SkillLoadStateError};

    let root = tempfile::tempdir().unwrap();
    let real = storage::wire_file_system_dataset(root.path()).unwrap();
    let dataset = Arc::new(FaultInjectingDataset::new(real));
    let writer = Arc::new(DatasetCanonicalSessionWriter::new(dataset.clone()));
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
    let (repository, holder) = repository(writer, session_with_steps(1));
    let mutation =
        SkillLoadMutation::new(session_id_string(), SkillLoadScope::main(), "review", "r1")
            .unwrap();

    let outcome = repository.compare_and_record_skill_load(mutation).await;
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

    let Err(SkillLoadStateError::Storage(error)) = outcome else {
        panic!("read-only root must reject the write: {outcome:?}");
    };
    assert!(
        error.contains("权限不足"),
        "permission failure must be stated explicitly: {error}"
    );
    assert_eq!(
        dataset.counters.read_manifest.load(Ordering::SeqCst),
        1,
        "permission failure must not trigger a second rebuild probe"
    );
    assert_eq!(dataset.counters.write_attempts(), 0);
    assert_eq!(holder.read().unwrap().revision, 1);
}
