use super::*;

struct FileSession {
    owner: Arc<crate::SessionSwitchCoordinator>,
    binding: Arc<Binding>,
    calls: mpsc::UnboundedReceiver<Call>,
    _config: watch::Sender<ConfigSnapshot>,
}

impl FileSession {
    async fn open(root: &std::path::Path, resume: Option<&str>) -> Self {
        let workspace = project::wire_production_workspace(root.to_path_buf(), None).unwrap();
        let tasks = task::wire_task();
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
            service,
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
        let config = config();
        let (sender, receiver) = watch::channel(config.clone());
        let (send, calls) = mpsc::unbounded_channel();
        let analysis = TaskAnalysis::new(receiver, config.scoring().clone(), None)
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
            _config: sender,
        }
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

async fn wait_for_commit(lane: &Lane, expected: u64) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while lane.state.lock().through != expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("checkpoint was not published");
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
