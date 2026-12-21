use super::*;
use config::ports::ConfigReader;

mod switching;

fn write_task_mode(root: &std::path::Path, mode: TaskMode) {
    let mut config = config().to_config();
    config.task.mode = mode;
    std::fs::write(
        root.join("settings.json"),
        serde_json::to_string(&config).unwrap(),
    )
    .unwrap();
}

struct FileSession {
    owner: Arc<crate::SessionSwitchCoordinator>,
    binding: Arc<Binding>,
    calls: mpsc::UnboundedReceiver<Call>,
    root: std::path::PathBuf,
    service: Arc<config::ConfigAppService>,
}

impl FileSession {
    async fn open(root: &std::path::Path, resume: Option<&str>) -> Self {
        let workspace = project::wire_production_workspace(root.to_path_buf(), None).unwrap();
        let tasks = task::wire_task();
        if !root.join("settings.json").exists() {
            write_task_mode(root, TaskMode::Llm);
        }
        let service = Arc::new(config::ConfigAppService::with_global_path(
            Some(root),
            root.join("settings.json"),
        ));
        let dataset = storage::wire_file_system_dataset(root.join("state")).unwrap();
        let legacy = storage::wire_file_system_blob(root.join("legacy")).unwrap();
        let owner = crate::wire_test_session_switch(
            &workspace,
            Arc::new(task::TaskRestoreAccessAdapter::new(tasks.persist())),
            service.clone(),
            service.clone(),
            Arc::new(context::DatasetSessionManagement::new(
                dataset.clone(),
                legacy,
            )),
            Arc::new(
                context::MainContextFactory::new(Arc::new(
                    context::DatasetCanonicalSessionWriter::new(dataset),
                ))
                .with_persistence(tasks.persist(), workspace.persist()),
            ),
        )
        .await;
        if let Some(session) = resume {
            owner.resume_session(session).await.unwrap();
        }
        let config = owner.committed_config_snapshot();
        let (send, calls) = mpsc::unbounded_channel();
        let analysis = TaskAnalysis::new(
            service.subscribe_committed(),
            config.scoring().clone(),
            None,
        )
        .with_analyzer(Arc::new(Analyzer(send)));
        let binding = Binding::new(
            Arc::new(owner.bind_task_checkpoint(analysis)),
            tasks.access(),
            &owner.committed_session().id,
        );
        assert!(owner.tracking.set(binding.clone()).is_ok());
        Self {
            owner,
            binding,
            calls,
            root: root.to_path_buf(),
            service,
        }
    }

    async fn set_task_mode(&self, mode: TaskMode) {
        write_task_mode(&self.root, mode);
        self.service.refresh_if_sources_changed().await.unwrap();
    }

    fn lane(&self) -> Arc<Lane> {
        self.binding
            .current(&self.owner.committed_session().id)
            .unwrap()
    }

    async fn analyze(&mut self, id: &str) -> Call {
        self.lane().collect(|| vec![fact(id, true)]);
        tokio::time::timeout(Duration::from_secs(5), self.calls.recv())
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn file_checkpoint_survives_cold_resume_and_fences_a_competing_writer() {
    let temp = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(temp.path(), None).await;
    let id = live.owner.committed_session().id.clone();
    let first = live.analyze("first").await;
    assert!(first.respond.send(propose("first")).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let saved = live.owner.committed_session();
    assert_eq!(saved.task_progress.pending.len(), 1);
    assert_eq!(saved.task_progress.pending[0].revision, 1);
    assert_eq!(saved.task_snapshot().unwrap().tracking().goals().count(), 1);
    let interrupted = live.analyze("second").await;
    drop(live);
    drop(interrupted);

    let dataset = storage::wire_file_system_dataset(temp.path().join("state")).unwrap();
    let keys = dataset
        .list_datasets(storage::StorageNamespaceData::Session)
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    let manifest = dataset.read_manifest(&keys[0]).await.unwrap();
    let original = dataset
        .read_consistent(&keys[0], manifest.members())
        .await
        .unwrap();
    let mut restored = FileSession::open(temp.path(), Some(&id)).await;
    let stale = FileSession::open(temp.path(), Some(&id)).await;
    assert_eq!(dataset.read_manifest(&keys[0]).await.unwrap(), manifest);
    assert_eq!(
        dataset
            .read_consistent(&keys[0], manifest.members())
            .await
            .unwrap(),
        original
    );
    assert_eq!(restored.owner.committed_session().revision, saved.revision);
    assert_eq!(
        restored.owner.committed_session().task_progress,
        saved.task_progress
    );
    assert_eq!(
        restored.binding.task.tracking_snapshot(),
        *saved.task_snapshot().unwrap()
    );
    assert!(restored.calls.try_recv().is_err());
    restored.lane().collect(|| vec![fact("first", true)]);
    let next = restored.analyze("second").await;
    assert_eq!(next.batch.facts, [fact("second", true)]);
    assert_eq!(next.batch.first, 2);
    assert!(next.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&restored.lane(), 2).await;
    let delivered = restored.owner.committed_session();
    let stale_generation = stale.owner.committed_session();
    assert!(stale
        .owner
        .acknowledge_task_notices(&stale_generation, 1)
        .await
        .is_err());
    assert_eq!(
        stale.owner.committed_session().task_progress,
        saved.task_progress
    );
    let stale_lane = stale.lane();
    assert!(stale
        .owner
        .committed_context()
        .append
        .clear_session(&crate::ports::SessionId::new(&id))
        .await
        .is_err());
    assert!(Arc::ptr_eq(&stale_lane, &stale.lane()));
    assert_eq!(
        stale.binding.task.tracking_snapshot(),
        *saved.task_snapshot().unwrap()
    );
    assert!(restored
        .owner
        .acknowledge_task_notices(&delivered, 1)
        .await
        .unwrap());
    drop(restored);
    let resumed = FileSession::open(temp.path(), Some(&id)).await;
    let current = resumed.owner.committed_session();
    assert!(current.task_progress.pending.is_empty());
    assert_eq!(current.task_progress.acknowledged, 1);
    assert_eq!(current.task_progress.through, 2);
    assert_eq!(current.task_snapshot(), saved.task_snapshot());
    assert!(!resumed
        .owner
        .acknowledge_task_notices(&current, 1)
        .await
        .unwrap());
    assert_eq!(resumed.owner.committed_session().revision, current.revision);
}

#[tokio::test]
async fn first_active_metadata_write_can_be_cold_restored_without_chat() {
    let root = tempfile::tempdir().unwrap();
    let live = FileSession::open(root.path(), None).await;
    let before = live.owner.committed_session();
    assert_eq!(before.revision, 0);
    let mut update = before.metadata.clone();
    update.model = Some("first-model".into());
    live.owner
        .update_active_session_metadata(update)
        .await
        .unwrap();
    let disk = FileSession::open(root.path(), Some(&before.id)).await;
    assert_eq!(
        *disk.owner.committed_session(),
        *live.owner.committed_session()
    );
}

#[tokio::test]
async fn stale_rename_cannot_adopt_another_writers_task_revision() {
    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let id = live.owner.committed_session().id.clone();
    let first = live.analyze("first").await;
    assert!(first.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let stale = FileSession::open(root.path(), Some(&id)).await;
    let before = stale.owner.committed_session();
    let proposal = live.analyze("new").await;
    assert!(proposal.respond.send(propose("new")).is_ok());
    wait_for_commit(&live.lane(), 2).await;
    let saved = live.owner.committed_session();
    let mut update = before.metadata.clone();
    update.title = Some("stale".into());
    assert!(stale
        .owner
        .update_active_session_metadata(update.clone())
        .await
        .is_err());
    assert!(Arc::ptr_eq(&before, &stale.owner.committed_session()));
    let disk = FileSession::open(root.path(), Some(&id)).await;
    assert_eq!(*disk.owner.committed_session(), *saved);
    update.title = Some("current".into());
    live.owner
        .update_active_session_metadata(update.clone())
        .await
        .unwrap();
    let current = live.owner.committed_session();
    assert_eq!(current.metadata, update);
    assert_eq!(current.revision, saved.revision + 1);
    assert_eq!(current.task_progress, saved.task_progress);
    assert_eq!(current.task_snapshot(), saved.task_snapshot());
    let disk = FileSession::open(root.path(), Some(&id)).await;
    assert_eq!(*disk.owner.committed_session(), *current);
}

#[tokio::test]
async fn resume_observes_changes_committed_while_waiting_for_a_bound_run() {
    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let call = live.analyze("first").await;
    assert!(call.respond.send(propose("first")).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let owner = live.owner.clone();
    let id = owner.committed_session().id.clone();
    let run = owner.bind_run().await.unwrap();
    let resume = owner.resume_session(&id);
    tokio::pin!(resume);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut resume)
            .await
            .is_err()
    );
    let next = live.analyze("second").await;
    assert!(next.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&live.lane(), 2).await;
    let saved = owner.committed_session();
    run.release();
    resume.await.unwrap();
    let restored = owner.committed_session();
    assert_eq!(restored.revision, saved.revision);
    assert_eq!(restored.task_progress, saved.task_progress);
    assert_eq!(live.lane().state.lock().through, 2);
    assert!(owner.acknowledge_task_notices(&saved, 1).await.is_err());
    assert_eq!(owner.committed_session().task_progress.pending.len(), 1);
}

#[tokio::test]
async fn durable_clear_alone_fences_the_old_worker_even_with_an_empty_store() {
    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let id = live.owner.committed_session().id.clone();
    let old = live.lane();
    let late = live.analyze("old").await;
    let append = &live.owner.committed_context().append;
    append
        .clear_session(&crate::ports::SessionId::new(&id))
        .await
        .unwrap();
    assert!(old.closed.is_cancelled());
    assert!(!Arc::ptr_eq(&old, &live.lane()));
    let _ = late.respond.send(propose("old"));
    let fresh = live.analyze("fresh").await;
    assert_eq!(fresh.batch.first, 1);
    assert!(fresh.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let restored = FileSession::open(root.path(), Some(&id)).await;
    let current = restored.owner.committed_session();
    assert!(current.task_progress.pending.is_empty());
    assert!(current.task_snapshot().unwrap().tasks().is_empty());
    assert_eq!(current.task_progress.consumed.len(), 1);
}

#[tokio::test]
async fn rebind_restores_only_committed_positions_without_replaying_history() {
    let mut harness = setup();
    harness.lane.collect(|| vec![fact("applied", true)]);
    let first = harness.calls.recv().await.unwrap();
    assert!(first.respond.send(propose("applied")).is_ok());
    wait_for_commit(&harness.lane, 1).await;
    assert_eq!(harness.checkpoint.saved.lock().len(), 1);
    harness.lane.collect(|| vec![fact("interrupted", true)]);
    let interrupted = harness.calls.recv().await.unwrap();
    harness.binding.rebind("one");
    drop(interrupted);
    let resumed = harness.binding.current("one").unwrap();
    settle().await;
    assert!(harness.calls.try_recv().is_err());
    resumed.collect(|| vec![fact("applied", true), fact("interrupted", true)]);
    let second = harness.calls.recv().await.unwrap();
    assert_eq!(second.batch.first, 2);
    assert_eq!(second.batch.through, 2);
    assert_eq!(second.batch.facts, vec![fact("interrupted", true)]);
    assert!(second.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&resumed, 2).await;
    harness.binding.rebind("one");
    let again = harness.binding.current("one").unwrap();
    again.collect(|| vec![fact("interrupted", true), fact("next", true)]);
    let next = harness.calls.recv().await.unwrap();
    assert_eq!(next.batch.first, 3);
    assert_eq!(next.batch.facts, vec![fact("next", true)]);
    assert_eq!(harness.checkpoint.notified.lock().len(), 1);
    harness.binding.rebind("other");
    let other = harness.binding.current("other").unwrap();
    other.collect(|| vec![fact("applied", true)]);
    let other_call = harness.calls.recv().await.unwrap();
    assert_eq!(other_call.batch.first, 1);
}

#[tokio::test]
async fn checkpoint_lifetime_staged_install_does_not_keep_a_closed_session_alive() {
    let root = tempfile::tempdir().unwrap();
    let live = FileSession::open(root.path(), None).await;
    // Let the shutdown observer finish its initial read before reserving the session.
    settle().await;
    let lane = live.lane();
    let owner = Arc::downgrade(&live.owner);
    tokio::task::spawn_blocking(move || {
        let snapshot = lane.task.tracking_snapshot();
        let install = lane
            .ports
            .checkpoint
            .stage(&TaskCommit {
                session: &lane.session,
                binding: lane.binding,
                task_epoch: live.owner.committed_config_snapshot().task_epoch(),
                through: 1,
                consumed: &["first".into()],
                snapshot: &snapshot,
                events: &[],
            })
            .unwrap();
        drop(live);
        // If the install owns the last coordinator, invoking it under the
        // commit gate would re-enter Lane::close on this very thread.
        assert!(
            owner.upgrade().is_none(),
            "staged install retained the session"
        );
        assert!(lane.closed.is_cancelled());
        drop(install);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn published_emits_exact_committed_snapshot_once_to_the_bound_chat() {
    use task::{BatchCreateSpecData, TaskCreateSpecData, TaskPriorityData};

    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let (sender, mut receiver) = mpsc::unbounded_channel::<sdk::ChatEvent>();
    live.binding.bind_chat_sender(&sender);
    live.binding
        .task
        .create_batch(BatchCreateSpecData::try_new("batch".into()).unwrap(), 1)
        .unwrap();
    live.binding
        .task
        .create_task(
            TaskCreateSpecData::try_new(
                "subject".into(),
                String::new(),
                None,
                TaskPriorityData::Normal,
            )
            .unwrap(),
            2,
        )
        .unwrap();
    let call = live.analyze("first").await;
    assert!(call.respond.send(propose("first")).is_ok());
    wait_for_commit(&live.lane(), 1).await;

    let event = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .unwrap()
        .expect("published task state event");
    let state = match event {
        sdk::ChatEvent::TaskStateChanged { state } => *state,
        other => panic!("expected TaskStateChanged, got {other:?}"),
    };
    let committed = live.owner.committed_session();
    let snapshot = committed.task_snapshot().unwrap();
    assert_eq!(state.session_id, committed.id);
    assert_eq!(state.revision, snapshot.revision().get());
    assert_eq!(
        state.current_batch.as_ref().unwrap().summary.as_deref(),
        Some("batch")
    );
    assert_eq!(state.total, 1);
    assert_eq!(state.items.len(), 1);
    assert_eq!(state.items[0].subject, "subject");
    assert!(
        receiver.try_recv().is_err(),
        "each real commit must notify exactly once"
    );
}

#[tokio::test]
async fn published_ignores_foreign_binding_and_released_chat_channel() {
    let root = tempfile::tempdir().unwrap();
    let live = FileSession::open(root.path(), None).await;
    let (sender, mut receiver) = mpsc::unbounded_channel::<sdk::ChatEvent>();
    live.binding.bind_chat_sender(&sender);
    let snapshot = live.binding.task.tracking_snapshot();
    let committed = live.owner.committed_session();

    let stale_binding = TaskCommit {
        session: committed.id.as_str(),
        binding: uuid::Uuid::now_v7(),
        task_epoch: live.owner.committed_config_snapshot().task_epoch(),
        through: 1,
        consumed: &[],
        snapshot: &snapshot,
        events: &[],
    };
    live.binding.publish_task_state(&stale_binding);
    assert!(receiver.try_recv().is_err());

    let foreign_session = TaskCommit {
        session: "another-session",
        binding: live.lane().binding,
        task_epoch: live.owner.committed_config_snapshot().task_epoch(),
        through: 1,
        consumed: &[],
        snapshot: &snapshot,
        events: &[],
    };
    live.binding.publish_task_state(&foreign_session);
    assert!(receiver.try_recv().is_err());

    let matching = TaskCommit {
        session: committed.id.as_str(),
        binding: live.lane().binding,
        task_epoch: live.owner.committed_config_snapshot().task_epoch(),
        through: 1,
        consumed: &[],
        snapshot: &snapshot,
        events: &[],
    };
    live.binding.publish_task_state(&matching);
    let event = receiver.try_recv().expect("matching commit publishes once");
    match event {
        sdk::ChatEvent::TaskStateChanged { state } => {
            assert_eq!(state.session_id, committed.id);
            assert_eq!(state.revision, snapshot.revision().get());
        }
        other => panic!("expected TaskStateChanged, got {other:?}"),
    }
    assert!(receiver.try_recv().is_err());

    drop(sender);
    live.binding.publish_task_state(&matching);
    assert!(
        receiver.try_recv().is_err(),
        "closed chat channel must not block or receive late state"
    );
}

async fn wait_for_pending_drain(owner: &crate::SessionSwitchCoordinator) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !owner.committed_session().task_progress.pending.is_empty() {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn context_request(
    session_id: &str,
    config: ConfigSnapshot,
    run: &str,
    step: &str,
    request: &str,
) -> crate::ports::ContextRequestData {
    crate::ports::ContextRequestData {
        session_id: crate::ports::SessionId::new(session_id),
        request_id: share::ids::InteractionRequestId::new(request),
        run_id: sdk::RunId::new(run),
        step_id: sdk::RunStepId::new(step),
        pending_messages: vec![Message::user("hello")],
        workspace_root: std::path::PathBuf::from("/tmp/workspace"),
        workspace_is_git: false,
        model_id: "fake/model".to_string(),
        effective_reasoning: share::reasoning::ReasoningLevel::Off,
        language: crate::ports::Language::Zh,
        agent_roles: std::collections::HashMap::new(),
        config_snapshot: config,
        context_size: 128_000,
        max_output_tokens: 8_192,
        last_api_total_tokens: None,
        heuristic_calibration: None,
        tool_schemas: vec![],
        tool_schema_tokens: 0,
        sub_agent: None,
    }
}

async fn reminder_tail(
    session: &FileSession,
    request: &crate::ports::ContextRequestData,
) -> String {
    let ports = session.owner.committed_context();
    ports.reminders.create_reminder_pipeline(
        request.run_id.clone(),
        vec![context::ReminderKind::task_progress()],
    );
    let window = ports.window.build_window(request).await.unwrap();
    window
        .messages
        .last()
        .map(|message| message.text_content())
        .unwrap_or_default()
}

#[tokio::test]
async fn cold_resume_with_task_off_revokes_pending_notice_and_preserves_progress() {
    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let id = live.owner.committed_session().id.clone();
    let first = live.analyze("first").await;
    assert!(first.respond.send(propose("first")).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let saved = live.owner.committed_session();
    assert_eq!(saved.task_progress.pending.len(), 1);
    assert_eq!(saved.task_progress.through, 1);
    let snapshot = saved.task_snapshot().cloned();
    drop(live);

    write_task_mode(root.path(), TaskMode::Off);
    let mut resumed = FileSession::open(root.path(), Some(&id)).await;
    wait_for_pending_drain(&resumed.owner).await;
    let revoked = resumed.owner.committed_session();
    assert!(
        revoked.task_progress.pending.is_empty(),
        "cold resume with task.mode=off must revoke undelivered notices"
    );
    assert_eq!(revoked.task_progress.acknowledged, 1);
    assert_eq!(revoked.task_progress.through, saved.task_progress.through);
    assert_eq!(revoked.task_progress.consumed, saved.task_progress.consumed);
    assert_eq!(revoked.task_snapshot().cloned(), snapshot);
    assert!(resumed.calls.try_recv().is_err());

    let mut reopened = FileSession::open(root.path(), Some(&id)).await;
    wait_for_pending_drain(&reopened.owner).await;
    assert_eq!(
        reopened.owner.committed_session().task_progress,
        revoked.task_progress
    );
    assert_eq!(
        reopened.owner.committed_session().task_snapshot().cloned(),
        snapshot
    );
    assert!(reopened.calls.try_recv().is_err());

    reopened.set_task_mode(TaskMode::Llm).await;
    let request = context_request(
        &id,
        reopened.owner.committed_config_snapshot(),
        "run-reopen",
        "step-reopen",
        "req-reopen",
    );
    let tail = reminder_tail(&reopened, &request).await;
    assert!(
        !tail.contains("task-progress"),
        "revoked change A must not be delivered after re-enable: {tail}"
    );
    assert!(reopened
        .owner
        .committed_session()
        .task_progress
        .pending
        .is_empty());

    reopened.lane().collect(|| vec![fact("second", true)]);
    let call = tokio::time::timeout(Duration::from_secs(5), reopened.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.batch.facts, [fact("second", true)]);
    assert!(call.respond.send(propose("second")).is_ok());
    wait_for_commit(&reopened.lane(), 2).await;
    let after = reopened.owner.committed_session();
    assert_eq!(after.task_progress.pending.len(), 1);
    assert_eq!(after.task_progress.pending[0].through, 2);
    assert_eq!(after.task_progress.pending[0].revision, 2);
}

#[tokio::test]
async fn runtime_task_off_revokes_pending_without_delivery_loss_or_extra_analysis() {
    use task::{BatchCreateSpecData, TaskCreateSpecData, TaskPriorityData};
    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let id = live.owner.committed_session().id.clone();

    // Turning tracking off without pending work must not write the session.
    let untouched = live.owner.committed_session();
    live.set_task_mode(TaskMode::Off).await;
    settle().await;
    assert_eq!(
        live.owner.committed_session().revision,
        untouched.revision,
        "disabled config without pending notices must not write the session"
    );
    // Explicit task tools still work while automatic tracking is off.
    live.binding
        .task
        .create_batch(BatchCreateSpecData::try_new("off-batch".into()).unwrap(), 1)
        .unwrap();
    live.binding
        .task
        .create_task(
            TaskCreateSpecData::try_new(
                "off-subject".into(),
                String::new(),
                None,
                TaskPriorityData::Normal,
            )
            .unwrap(),
            2,
        )
        .unwrap();
    assert!(live.calls.try_recv().is_err());
    live.set_task_mode(TaskMode::Llm).await;

    let first = live.analyze("first").await;
    assert!(first.respond.send(propose("first")).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let saved = live.owner.committed_session();
    let snapshot = saved.task_snapshot().cloned();
    let first_revision = saved.task_progress.pending[0].revision;
    assert_eq!(saved.task_progress.pending.len(), 1);

    let request = context_request(
        &id,
        live.owner.committed_config_snapshot(),
        "run-old",
        "step-old",
        "req-old",
    );
    let tail = reminder_tail(&live, &request).await;
    assert!(tail.contains("task-progress"), "{tail}");

    live.set_task_mode(TaskMode::Off).await;
    wait_for_pending_drain(&live.owner).await;
    let revoked = live.owner.committed_session();
    assert!(
        revoked.task_progress.pending.is_empty(),
        "runtime task.mode=off must revoke staged notices"
    );
    assert_eq!(revoked.task_progress.acknowledged, 1);
    assert_eq!(revoked.task_progress.through, saved.task_progress.through);
    assert_eq!(revoked.task_progress.consumed, saved.task_progress.consumed);
    assert_eq!(revoked.task_snapshot().cloned(), snapshot);
    assert!(
        live.calls.try_recv().is_err(),
        "revocation must not wake the model or start analysis"
    );

    let ports = live.owner.committed_context();
    let append = completed_append(&request, saved.revision);
    let receipt = ports.append.append_and_persist(&append).await;
    assert!(
        receipt.is_ok(),
        "an old delivered receipt must still commit after revocation: {receipt:?}"
    );
    let after_receipt = live.owner.committed_session();
    assert!(after_receipt.task_progress.pending.is_empty());
    assert_eq!(after_receipt.task_progress.acknowledged, 1);
    assert_eq!(
        after_receipt.task_progress.through,
        saved.task_progress.through
    );
    assert_eq!(after_receipt.task_snapshot().cloned(), snapshot);

    live.set_task_mode(TaskMode::Llm).await;
    let next = context_request(
        &id,
        live.owner.committed_config_snapshot(),
        "run-next",
        "step-next",
        "req-next",
    );
    let tail = reminder_tail(&live, &next).await;
    assert!(
        !tail.contains("task-progress"),
        "revoked change must not be replayed after re-enable: {tail}"
    );

    live.lane().collect(|| vec![fact("second", true)]);
    let call = tokio::time::timeout(Duration::from_secs(5), live.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.batch.facts, [fact("second", true)]);
    assert!(call.respond.send(propose("second")).is_ok());
    wait_for_commit(&live.lane(), 2).await;
    let after = live.owner.committed_session();
    assert_eq!(after.task_progress.pending.len(), 1);
    assert_eq!(after.task_progress.pending[0].through, 2);
    assert!(after.task_progress.pending[0].revision > first_revision);
}

fn completed_append(
    request: &crate::ports::ContextRequestData,
    revision: u64,
) -> crate::ports::ContextAppendData {
    crate::ports::ContextAppendData {
        session_id: request.session_id.clone(),
        expected_revision: crate::ports::SessionRevision::new(revision),
        run_id: request.run_id.clone(),
        step_id: request.step_id.clone(),
        source_request_id: request.request_id.clone(),
        finalize_cause: crate::ports::FinalizeCause::Completed,
        duration_ms: Some(10),
        messages: vec![Message {
            role: share::message::Role::Assistant,
            content: vec![share::message::ContentBlock::Text {
                text: "done".to_string(),
            }],
            metadata: None,
        }],
        receipts: vec![],
        api_input_tokens: None,
    }
}

#[tokio::test]
async fn partial_delivery_then_revocation_and_late_receipt_preserve_new_notices() {
    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let first = live.analyze("many").await;
    let changes = (1..=8)
        .map(|local| Operation {
            source: "many".into(),
            change: Change::AddGoal {
                local,
                description: format!("目标{local}{}", "长描述".repeat(28)),
                criteria: vec!["验收通过".repeat(16)],
            },
        })
        .collect();
    assert!(first.respond.send(Decision::Changes(changes)).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let observed = live.owner.committed_session();
    let request = |name: &str| {
        context_request(
            &observed.id,
            live.owner.committed_config_snapshot(),
            name,
            name,
            name,
        )
    };
    let initial = request("initial");
    assert!(reminder_tail(&live, &initial)
        .await
        .contains("task-progress"));
    live.owner
        .committed_context()
        .append
        .append_and_persist(&completed_append(&initial, observed.revision))
        .await
        .unwrap();
    let partial = live.owner.committed_session();
    assert_eq!(partial.task_progress.pending.len(), 1);
    assert_ne!(
        partial.task_progress.pending,
        observed.task_progress.pending
    );
    let late = request("late");
    assert!(reminder_tail(&live, &late).await.contains("task-progress"));
    assert!(live
        .owner
        .revoke_observed_task_notices(observed.clone())
        .await
        .unwrap());
    let next = live.analyze("new").await;
    assert!(next.respond.send(propose("new")).is_ok());
    wait_for_commit(&live.lane(), 2).await;
    let before = live.owner.committed_session();
    assert_eq!(before.task_progress.acknowledged, 1);
    assert_eq!(before.task_progress.pending.len(), 1);
    assert_eq!(before.task_progress.pending[0].through, 2);
    live.owner
        .committed_context()
        .append
        .append_and_persist(&completed_append(&late, partial.revision))
        .await
        .unwrap();
    assert_eq!(
        live.owner.committed_session().task_progress,
        before.task_progress
    );
    drop(live);
    let restored = FileSession::open(root.path(), Some(&observed.id)).await;
    assert_eq!(
        restored.owner.committed_session().task_progress,
        before.task_progress
    );
}

#[tokio::test]
async fn rapid_reenable_preserves_only_new_notices_even_after_late_shutdown_sync() {
    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let first = live.analyze("old").await;
    assert!(first.respond.send(propose("old")).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    live.set_task_mode(TaskMode::Off).await;
    live.set_task_mode(TaskMode::Llm).await;
    let next = live.analyze("new").await;
    assert!(next.respond.send(propose("new")).is_ok());
    wait_for_commit(&live.lane(), 2).await;
    let revision = live.owner.committed_session().revision;
    live.owner.sync_task_shutdown().await.unwrap();
    let after = live.owner.committed_session();
    assert_eq!(after.revision, revision);
    assert_eq!(after.task_progress.acknowledged, 1);
    assert_eq!(after.task_progress.pending.len(), 1);
    assert_eq!(after.task_progress.pending[0].through, 2);
    let restored = FileSession::open(root.path(), Some(&after.id)).await;
    assert_eq!(
        restored.owner.committed_session().task_progress,
        after.task_progress
    );
}

#[tokio::test]
async fn revocation_preserves_notices_appended_after_shutdown_observation() {
    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let first = live.analyze("first").await;
    assert!(first.respond.send(propose("first")).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let observed = live.owner.committed_session();
    assert_eq!(observed.task_progress.pending.len(), 1);

    let second = live.analyze("second").await;
    assert!(second.respond.send(propose("second")).is_ok());
    wait_for_commit(&live.lane(), 2).await;
    let with_newer = live.owner.committed_session();
    assert_eq!(with_newer.task_progress.pending.len(), 2);
    let newer = with_newer.task_progress.pending[1].clone();
    let snapshot = with_newer.task_snapshot().cloned();

    assert!(live
        .owner
        .revoke_observed_task_notices(observed)
        .await
        .unwrap());
    let revoked = live.owner.committed_session();
    assert_eq!(revoked.task_progress.pending, vec![newer]);
    assert_eq!(revoked.task_progress.acknowledged, 1);
    assert_eq!(revoked.task_progress.through, 2);
    assert_eq!(
        revoked.task_progress.consumed,
        with_newer.task_progress.consumed
    );
    assert_eq!(revoked.task_snapshot().cloned(), snapshot);

    assert!(!live
        .owner
        .acknowledge_task_notices(&revoked, 1)
        .await
        .unwrap());
    assert!(live
        .owner
        .acknowledge_task_notices(&revoked, 2)
        .await
        .unwrap());
    assert!(live
        .owner
        .committed_session()
        .task_progress
        .pending
        .is_empty());
    assert_eq!(live.owner.committed_session().task_progress.acknowledged, 2);
}

#[tokio::test]
async fn revocation_does_not_touch_notices_from_a_reset_generation() {
    let root = tempfile::tempdir().unwrap();
    let mut live = FileSession::open(root.path(), None).await;
    let id = live.owner.committed_session().id.clone();
    let first = live.analyze("first").await;
    assert!(first.respond.send(propose("first")).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let observed = live.owner.committed_session();
    assert_eq!(observed.task_progress.pending.len(), 1);

    live.owner
        .committed_context()
        .append
        .clear_session(&crate::ports::SessionId::new(&id))
        .await
        .unwrap();
    let fresh = live.analyze("fresh").await;
    assert!(fresh.respond.send(propose("fresh")).is_ok());
    wait_for_commit(&live.lane(), 1).await;
    let reset = live.owner.committed_session();
    assert_eq!(reset.task_progress.pending.len(), 1);
    assert_eq!(reset.task_progress.acknowledged, 0);
    assert_eq!(reset.task_progress.through, 1);

    assert!(!live
        .owner
        .revoke_observed_task_notices(observed)
        .await
        .unwrap());
    let after = live.owner.committed_session();
    assert_eq!(after.task_progress, reset.task_progress);
    assert_eq!(after.revision, reset.revision);
    assert_eq!(after.task_snapshot(), reset.task_snapshot());
}
