use super::*;

// Reserve the real Session mutation gate without installing the staged candidate.
async fn reserve_checkpoint(lane: Arc<Lane>) -> std::sync::mpsc::Sender<()> {
    let (entered, ready) = oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    tokio::task::spawn_blocking(move || {
        let snapshot = lane.task.tracking_snapshot();
        let install = lane
            .ports
            .checkpoint
            .stage(&TaskCommit {
                session: &lane.session,
                binding: lane.binding,
                task_epoch: lane
                    .analysis
                    .capture(&lane.session, false)
                    .unwrap()
                    .task_epoch(),
                through: 2,
                consumed: &["reserved".into()],
                snapshot: &snapshot,
                events: &[],
            })
            .unwrap();
        entered.send(()).unwrap();
        let _ = wait.recv_timeout(Duration::from_secs(5));
        drop(install);
    });
    ready.await.unwrap();
    release
}

async fn pending_session(root: &std::path::Path, source: &str) -> FileSession {
    let mut live = FileSession::open(root, None).await;
    let call = live.analyze(source).await;
    assert!(call.respond.send(propose(source)).is_ok());
    wait_for_idle(&live.lane()).await;
    assert_eq!(
        live.owner.committed_session().task_progress.pending.len(),
        1
    );
    live
}

#[tokio::test]
async fn resume_ahead_of_the_shutdown_watcher_retires_only_the_departing_queue() {
    let root = tempfile::tempdir().unwrap();
    let other = pending_session(root.path(), "other").await;
    let target = other.owner.committed_session();
    drop(other);
    let live = pending_session(root.path(), "original").await;
    let original = live.owner.committed_session();
    assert_ne!(target.id, original.id);
    let release = reserve_checkpoint(live.lane()).await;
    // Queue the switch before the config observer on the FIFO mutation gate.
    let resume = live.owner.resume_session(&target.id);
    tokio::pin!(resume);
    assert!(tokio::time::timeout(Duration::from_millis(50), &mut resume)
        .await
        .is_err());
    live.set_task_mode(TaskMode::Off).await;
    live.set_task_mode(TaskMode::Llm).await;
    release.send(()).unwrap();
    resume.await.unwrap();
    live.owner.sync_task_shutdown().await.unwrap();
    let current = live.owner.committed_session();
    assert_eq!(current.id, target.id);
    assert_eq!(
        current.task_progress, target.task_progress,
        "target lost its notice"
    );
    live.owner.resume_session(&original.id).await.unwrap();
    let returned = live.owner.committed_session();
    assert_eq!(returned.id, original.id);
    assert_eq!(
        returned.task_progress.acknowledged,
        original.task_progress.through
    );
    assert!(returned.task_progress.pending.is_empty());
}

#[tokio::test]
async fn config_refresh_waits_for_the_session_mutation_but_not_a_queued_switch() {
    let root = tempfile::tempdir().unwrap();
    let live = pending_session(root.path(), "original").await;
    let session = live.owner.committed_session();
    let reader = live.owner.gate_aware_config_reader();
    let run = live.owner.bind_run().await.unwrap();
    let resume = live.owner.resume_session(&session.id);
    tokio::pin!(resume);
    assert!(tokio::time::timeout(Duration::from_millis(50), &mut resume)
        .await
        .is_err());
    // Reserve the same mutation gate that protects the whole resume protocol.
    // Hot reload must not publish a shutdown until the session is stable.
    let release = reserve_checkpoint(live.lane()).await;
    write_task_mode(root.path(), TaskMode::Off);
    let refresh = reader.refresh_if_sources_changed();
    tokio::pin!(refresh);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut refresh)
            .await
            .is_err(),
        "hot reload crossed a session mutation"
    );
    assert_eq!(reader.committed_snapshot().task().mode, TaskMode::Llm);
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), refresh)
        .await
        .expect("a bound run must not queue another read permit behind resume")
        .unwrap();
    assert_eq!(reader.committed_snapshot().task().mode, TaskMode::Off);
    run.release();
    resume.await.unwrap();
    live.owner.sync_task_shutdown().await.unwrap();
    let restored = live.owner.committed_session();
    assert!(restored.task_progress.pending.is_empty());
    assert_eq!(
        restored.task_progress.acknowledged,
        session.task_progress.through
    );
}

#[tokio::test]
async fn late_publication_after_shutdown_and_reenable_does_not_revive_old_event() {
    let root = tempfile::tempdir().unwrap();
    let live = pending_session(root.path(), "old").await;
    let lane = live.lane();
    let saved = live.owner.committed_session();
    let task_epoch = live.owner.committed_config_snapshot().task_epoch();
    let (sender, mut receiver) = mpsc::unbounded_channel();
    live.binding.bind_chat_sender(&sender);
    live.set_task_mode(TaskMode::Off).await;
    live.set_task_mode(TaskMode::Llm).await;
    live.owner.sync_task_shutdown().await.unwrap();
    assert!(live
        .owner
        .committed_session()
        .task_progress
        .pending
        .is_empty());
    tokio::task::spawn_blocking(move || {
        let notice = &saved.task_progress.pending[0];
        lane.ports.checkpoint.published(&TaskCommit {
            session: &lane.session,
            binding: lane.binding,
            task_epoch,
            through: notice.through,
            consumed: &["old".into()],
            snapshot: saved.task_snapshot().unwrap(),
            events: &notice.events,
        });
    })
    .await
    .unwrap();
    assert!(
        receiver.try_recv().is_err(),
        "revoked event reached the TUI"
    );
}

#[tokio::test]
async fn publication_queued_behind_clear_cannot_send_a_pre_clear_event() {
    let root = tempfile::tempdir().unwrap();
    let live = pending_session(root.path(), "original").await;
    let lane = live.lane();
    let (sender, mut receiver) = mpsc::unbounded_channel();
    live.binding.bind_chat_sender(&sender);
    let release = reserve_checkpoint(lane.clone()).await;
    let context = live.owner.committed_context();
    let session = crate::ports::SessionId::new(&lane.session);
    let clear = context.append.clear_session(&session);
    tokio::pin!(clear);
    assert!(tokio::time::timeout(Duration::from_millis(50), &mut clear)
        .await
        .is_err());
    let saved = live.owner.committed_session();
    let task_epoch = live.owner.committed_config_snapshot().task_epoch();
    let notice = saved.task_progress.pending[0].clone();
    let (started, entered) = oneshot::channel();
    let mut publication = tokio::task::spawn_blocking(move || {
        let snapshot = saved.task_snapshot().unwrap();
        started.send(()).unwrap();
        lane.ports.checkpoint.published(&TaskCommit {
            session: &lane.session,
            binding: lane.binding,
            task_epoch,
            through: notice.through,
            consumed: &["original".into()],
            snapshot,
            events: &notice.events,
        });
    });
    entered.await.unwrap();
    let early = tokio::time::timeout(Duration::from_millis(100), &mut publication).await;
    release.send(()).unwrap();
    clear.await.unwrap();
    match early {
        Ok(result) => result.unwrap(),
        Err(_) => publication.await.unwrap(),
    }
    assert!(
        receiver.try_recv().is_err(),
        "late event from the old binding"
    );
    assert!(live
        .owner
        .committed_session()
        .task_progress
        .pending
        .is_empty());
}
