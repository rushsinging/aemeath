use super::*;
use crate::MainContextFactory;

mod delivery;

#[tokio::test]
async fn task_checkpoint_is_private_until_install_and_does_not_publish_on_failure() {
    let writer = Arc::new(RecordingWriter::default());
    let (_, holder) = repository(writer.clone());
    let before = holder.read().unwrap().clone();
    let factory = MainContextFactory::new(writer.clone());
    let mut progress = before.task_progress.clone();
    progress.through = 1;
    progress.consumed.insert("first".into());
    let snapshot = TaskSnapshotData::empty();
    let stage = || {
        factory
            .stage_task_checkpoint(&before, Some(&snapshot), progress.clone())
            .unwrap()
    };
    drop(stage());
    assert!(writer.saved.lock().unwrap().is_empty());
    let committed = stage().await.unwrap();
    assert_eq!(committed.revision, 1);
    assert_eq!(committed.task_snapshot(), Some(&snapshot));
    assert_eq!(committed.task_progress, progress);
    assert_eq!(writer.saved.lock().unwrap().len(), 1);
    let failing = MainContextFactory::new(Arc::new(RecordingWriter {
        fail: true,
        ..Default::default()
    }));
    let failed = failing
        .stage_task_checkpoint(&before, Some(&snapshot), progress)
        .unwrap()
        .await;
    assert!(failed.is_err());
    assert_eq!(before.revision, 0);
    assert_eq!(before.task_progress.through, 0);
    assert!(before.task_snapshot().is_none());
}

#[tokio::test]
async fn empty_continuation_can_finalize_across_only_task_writes() {
    let writer = Arc::new(RecordingWriter::default());
    let (repo, holder) = repository(writer.clone());
    let factory = MainContextFactory::new(writer);
    let mut step = append();
    step.messages[0].role = share::message::Role::Assistant;
    for position in 1..=2 {
        let before = holder.read().unwrap().clone();
        let mut progress = before.task_progress.clone();
        progress
            .record(position, &[format!("fact-{position}")], 0, &[])
            .unwrap();
        let committed = factory
            .stage_task_checkpoint(&before, None, progress)
            .unwrap()
            .await
            .unwrap();
        *holder.write().unwrap() = Arc::new(committed);
    }
    let mut future = step.clone();
    future.expected_revision = SessionRevision::new(3);
    assert!(matches!(
        repo.append_finalized(&future).await,
        Err(ContextAppendError::RevisionConflict { .. })
    ));
    repo.append_finalized(&step)
        .await
        .expect("only task checkpoints since window");
    let saved = holder.read().unwrap().clone();
    assert_eq!(saved.revision, 3);
    assert_eq!(saved.task_progress.through, 2);
    let mut next = step;
    next.step_id = RunStepId::new("different-step");
    let mut progress = saved.task_progress.clone();
    progress.record(3, &["last".into()], 0, &[]).unwrap();
    let committed = factory
        .stage_task_checkpoint(&saved, None, progress)
        .unwrap()
        .await
        .unwrap();
    *holder.write().unwrap() = Arc::new(committed);
    assert!(matches!(
        repo.append_finalized(&next).await,
        Err(ContextAppendError::RevisionConflict { .. })
    ));
    next.expected_revision = SessionRevision::new(3);
    repo.append_finalized(&next).await.unwrap();
}

#[tokio::test]
async fn checkpoint_and_metadata_after_clear_preserve_unloaded_steps() {
    let root = tempfile::tempdir().unwrap();
    let dataset = storage::wire_file_system_dataset(root.path()).unwrap();
    let writer = Arc::new(crate::DatasetCanonicalSessionWriter::new(dataset.clone()));
    let session_id = SessionId::new("checkpoint-clear");
    let session = ten_step_session(&session_id, vec![], 1);
    writer.save_initial(&session).await.unwrap();
    let (repo, holder) = repository_with_session(writer.clone(), session);
    repo.clear(&session_id).await.unwrap();
    let before = holder.read().unwrap().clone();
    assert!(before.run_slices.is_empty());
    let factory = MainContextFactory::new(writer);
    let mut progress = before.task_progress.clone();
    progress.record(1, &["new".into()], 0, &[]).unwrap();
    let committed = factory
        .stage_task_checkpoint(&before, None, progress)
        .unwrap()
        .await
        .unwrap();
    let mut metadata = committed.metadata.clone();
    metadata.title = Some("renamed after clear".into());
    let renamed = factory
        .commit_active_metadata(&committed, &workspace().project_identity, metadata)
        .await
        .unwrap();
    assert_eq!(renamed.revision, before.revision + 2);
    assert_eq!(renamed.cleared_after, before.cleared_after);
    let key = storage::DatasetKeyData::new(
        storage::StorageNamespaceData::Session,
        vec![
            crate::project_dir_segment(&workspace().project_identity),
            format!("{}.dataset", session_id.as_str()).parse().unwrap(),
        ],
    )
    .unwrap();
    let manifest = dataset.read_manifest(&key).await.unwrap();
    let project_dir = crate::project_dir_segment(&workspace().project_identity);
    let restored = crate::DatasetSessionReader::new(dataset, None)
        .load(Some(&project_dir), session_id.as_str())
        .await
        .unwrap();
    assert_eq!(restored.revision, renamed.revision);
    assert_eq!(restored.metadata, renamed.metadata);
    assert_eq!(restored.task_progress, renamed.task_progress);
    assert_eq!(restored.cleared_after, renamed.cleared_after);
    assert!(restored.run_slices.is_empty());
    assert_eq!(
        manifest
            .members()
            .iter()
            .filter(|name| name.as_str().starts_with("step-"))
            .count(),
        10
    );
}

#[tokio::test]
async fn clear_removes_task_checkpoint_and_failed_clear_keeps_it() {
    for fail in [true, false] {
        let writer = Arc::new(RecordingWriter {
            fail,
            ..Default::default()
        });
        let session_id = SessionId::new("session");
        let mut session = CanonicalSession::empty(session_id.to_string());
        session.capture_tasks(TaskSnapshotData::empty());
        session.task_progress.through = 1;
        session.task_progress.consumed.insert("first".into());
        let (repo, holder) = repository_with_session(writer, session.clone());
        let result = repo.clear(&session_id).await;
        let current = holder.read().unwrap();
        if fail {
            assert!(result.is_err());
            assert_eq!(**current, session);
        } else {
            result.unwrap();
            assert_eq!(current.task_progress, Default::default());
        }
    }
}
