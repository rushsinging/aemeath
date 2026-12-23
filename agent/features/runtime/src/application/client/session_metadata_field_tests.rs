use super::SessionMetadataField::{Model, ReasoningEffort};
use crate::application::client::session_metadata_commit_test_support::{
    build_coordinator, existing_session, record_first_input, DiskSessionManagement, InjectedFailure,
};
use context::session::{CanonicalSession, SessionMetadata};
use context::SessionManagementError;
use std::sync::Arc;

fn active_session() -> (DiskSessionManagement, Arc<crate::SessionSwitchCoordinator>) {
    let port = DiskSessionManagement::new();
    let session = existing_session("active", 2);
    port.insert(session.clone());
    let coordinator = build_coordinator(Arc::new(port.clone()), session);
    (port, coordinator)
}

fn rename() -> SessionMetadata {
    SessionMetadata {
        title: Some("Renamed".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn persist_metadata_field_writes_reasoning_effort() {
    let (port, coordinator) = active_session();
    ReasoningEffort
        .commit(&coordinator, "active", " high ")
        .await
        .unwrap();
    let updates = port.updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].1.reasoning_effort.as_deref(), Some("high"));
}

#[tokio::test]
async fn same_value_and_blank_updates_skip_without_revision_bump() {
    let (port, coordinator) = active_session();
    for value in ["high", " high ", "   "] {
        ReasoningEffort
            .commit(&coordinator, "active", value)
            .await
            .unwrap();
    }
    assert_eq!(port.updates().len(), 1);
    let committed = coordinator.committed_session();
    assert_eq!(committed.revision, 3);
    assert_eq!(committed.metadata.reasoning_effort.as_deref(), Some("high"));
}

#[tokio::test]
async fn new_active_session_metadata_updates_memory_then_first_input_persists() {
    let port = DiskSessionManagement::new();
    let session_id = uuid::Uuid::now_v7().to_string();
    let coordinator = build_coordinator(
        Arc::new(port.clone()),
        CanonicalSession::empty(session_id.clone()),
    );
    Model
        .commit(&coordinator, &session_id, "source/model-b")
        .await
        .unwrap();
    ReasoningEffort
        .commit(&coordinator, &session_id, "high")
        .await
        .unwrap();
    let before = coordinator.committed_session();
    assert_eq!(before.revision, 0);
    assert_eq!(before.metadata.model.as_deref(), Some("source/model-b"));
    assert_eq!(before.metadata.reasoning_effort.as_deref(), Some("high"));
    assert!(port.updates().is_empty());
    assert!(port.loads().is_empty());
    assert!(port.stored(&session_id).is_none());
    let receipt = record_first_input(&coordinator, &session_id).await.unwrap();
    assert_eq!(receipt.committed_revision.get(), 1);
    let after = coordinator.committed_session();
    assert_eq!(after.revision, 1);
    assert_eq!(after.metadata.model, before.metadata.model);
    assert_eq!(
        after.metadata.reasoning_effort,
        before.metadata.reasoning_effort
    );
}

#[tokio::test]
async fn concurrent_updates_merge_with_the_latest_model_inside_the_gate() {
    for change_title in [false, true] {
        let (port, coordinator) = active_session();
        let block = port.block_next_update();
        let writer = Arc::clone(&coordinator);
        let model_task =
            tokio::spawn(async move { Model.commit(&writer, "active", "source/model-b").await });
        block.wait_entered().await;
        let second = async {
            if change_title {
                coordinator.update_active_session_metadata(rename()).await
            } else {
                ReasoningEffort.commit(&coordinator, "active", "high").await
            }
        };
        tokio::pin!(second);
        tokio::select! {
            biased;
            result = &mut second => panic!("second writer bypassed the mutation gate: {result:?}"),
            () = std::future::ready(()) => block.release(),
        }
        model_task.await.unwrap().unwrap();
        second.await.unwrap();
        let committed = coordinator.committed_session();
        assert_eq!(committed.revision, 4);
        assert_eq!(committed.metadata.model.as_deref(), Some("source/model-b"));
        if change_title {
            assert_eq!(committed.metadata.title.as_deref(), Some("Renamed"));
        } else {
            assert_eq!(committed.metadata.reasoning_effort.as_deref(), Some("high"));
        }
        assert_eq!(port.stored("active").unwrap().metadata, committed.metadata);
    }
}

#[tokio::test]
async fn rename_with_stale_snapshot_preserves_model_and_reasoning() {
    let (port, coordinator) = active_session();
    let stale = rename();
    Model
        .commit(&coordinator, "active", "source/model-b")
        .await
        .unwrap();
    ReasoningEffort
        .commit(&coordinator, "active", "high")
        .await
        .unwrap();
    coordinator
        .update_active_session_metadata(stale)
        .await
        .unwrap();
    let stored = port.stored("active").unwrap();
    assert_eq!(stored.metadata.title.as_deref(), Some("Renamed"));
    assert_eq!(stored.metadata.model.as_deref(), Some("source/model-b"));
    assert_eq!(stored.metadata.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(coordinator.committed_session().metadata, stored.metadata);
}

#[tokio::test]
async fn aborted_caller_after_acceptance_still_commits_metadata() {
    let (port, coordinator) = active_session();
    let block = port.block_next_update();
    let writer = Arc::clone(&coordinator);
    let handle =
        tokio::spawn(async move { Model.commit(&writer, "active", "source/model-b").await });
    block.wait_entered().await;
    handle.abort();
    assert!(handle.await.unwrap_err().is_cancelled());
    block.release();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ReasoningEffort.commit(&coordinator, "active", "high"),
    )
    .await
    .unwrap()
    .unwrap();
    let committed = coordinator.committed_session();
    assert_eq!(committed.metadata.model.as_deref(), Some("source/model-b"));
    assert_eq!(committed.metadata.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(committed.revision, 4);
    assert_eq!(port.stored("active").unwrap().metadata, committed.metadata);
}

#[tokio::test]
async fn active_update_uses_commit_receipt_even_if_next_read_would_fail() {
    let (port, coordinator) = active_session();
    port.fail_next_load(InjectedFailure::Storage("reload failed".into()));
    Model
        .commit(&coordinator, "active", "source/model-b")
        .await
        .unwrap();
    let committed = coordinator.committed_session();
    assert_eq!(committed.revision, 3);
    assert_eq!(
        committed.updated_at,
        port.stored("active").unwrap().updated_at
    );
    assert_eq!(committed.metadata.model.as_deref(), Some("source/model-b"));
    ReasoningEffort
        .commit(&coordinator, "active", "high")
        .await
        .unwrap();
    assert!(port.loads().is_empty());
    assert_eq!(coordinator.committed_session().revision, 4);
    assert_eq!(
        port.stored("active").unwrap().metadata,
        coordinator.committed_session().metadata
    );
}

#[tokio::test]
async fn failed_commit_keeps_original_session_and_propagates_error() {
    for failure in [
        InjectedFailure::NotFound,
        InjectedFailure::ProjectMismatch,
        InjectedFailure::Storage("disk full".into()),
    ] {
        let (port, coordinator) = active_session();
        let before = coordinator.committed_session();
        port.fail_next_update(failure.clone());
        let error = Model
            .commit(&coordinator, "active", "source/model-b")
            .await
            .unwrap_err();
        match failure {
            InjectedFailure::NotFound => {
                assert!(matches!(error, SessionManagementError::NotFound(id) if id == "active"))
            }
            InjectedFailure::ProjectMismatch => assert!(
                matches!(error, SessionManagementError::ProjectMismatch(id) if id == "active")
            ),
            InjectedFailure::Storage(message) => assert!(
                matches!(error, SessionManagementError::Storage(reason) if reason == message)
            ),
        }
        assert!(port.updates().is_empty());
        assert_eq!(coordinator.committed_session(), before);
        assert_eq!(port.stored("active").unwrap().metadata, before.metadata);
    }
}

#[tokio::test]
async fn existing_active_session_not_found_does_not_rebuild() {
    let port = DiskSessionManagement::new();
    let coordinator = build_coordinator(Arc::new(port.clone()), existing_session("active", 2));
    let error = Model
        .commit(&coordinator, "active", "source/model-b")
        .await
        .unwrap_err();
    assert!(matches!(error, SessionManagementError::NotFound(id) if id == "active"));
    assert_eq!(coordinator.committed_session().revision, 2);
    assert!(port.stored("active").is_none());
}

#[tokio::test]
async fn stale_revision_or_wrong_persisted_identity_blocks_update() {
    for stored in [
        existing_session("active", 3),
        existing_session("wrong-session", 2),
    ] {
        let (port, coordinator) = active_session();
        port.insert_raw("active", stored.clone());
        assert!(Model
            .commit(&coordinator, "active", "source/model-b")
            .await
            .is_err());
        assert!(port.updates().is_empty());
        assert_eq!(port.stored("active").unwrap(), stored);
        assert_eq!(coordinator.committed_session().revision, 2);
    }
}

#[tokio::test]
async fn active_field_update_rejects_cross_session_target_id() {
    let (port, coordinator) = active_session();
    port.insert(existing_session("other", 5));
    assert!(Model
        .commit(&coordinator, "other", "source/model-b")
        .await
        .is_err());
    assert_eq!(port.stored("other").unwrap().revision, 5);
    assert!(port.updates().is_empty());
    assert_eq!(coordinator.committed_session().revision, 2);
}

#[tokio::test]
async fn resume_rejects_missing_mismatched_or_unreadable_targets_before_any_write() {
    let (port, coordinator) = active_session();
    port.insert(existing_session("other", 5));
    port.override_next_load_id("wrong-session");
    assert!(matches!(
        coordinator.resume_session("other").await,
        Err(SessionManagementError::Resume(_))
    ));
    assert!(matches!(
        coordinator.resume_session("missing").await,
        Err(SessionManagementError::NotFound(_))
    ));
    port.fail_next_load(InjectedFailure::ProjectMismatch);
    assert!(matches!(
        coordinator.resume_session("other").await,
        Err(SessionManagementError::ProjectMismatch(_))
    ));
    assert_eq!(coordinator.committed_session().id, "active");
    assert!(port.updates().is_empty());
}

#[tokio::test]
async fn resume_only_publishes_the_target_after_saving_its_default_model() {
    let (port, coordinator) = active_session();
    let mut target = existing_session("other", 5);
    target.capture_workspace(
        coordinator
            .committed_session()
            .workspace_snapshot()
            .unwrap()
            .clone(),
    );
    port.insert(target);
    let prepare = |_: Option<&str>, _: &share::config::domain::snapshot::ConfigSnapshot| {
        Ok(((), Some("local/default".to_owned())))
    };
    port.fail_next_update(InjectedFailure::Storage("disk full".into()));
    assert!(coordinator
        .resume_with_model("other", prepare)
        .await
        .is_err());
    assert_eq!(coordinator.committed_session().id, "active");
    assert_eq!(port.stored("other").unwrap().revision, 5);
    let (view, ()) = coordinator
        .resume_with_model("other", prepare)
        .await
        .unwrap();
    assert_eq!(view.display_history.unwrap().generation_revision(), 6);
    assert_eq!(coordinator.committed_session().id, "other");
    assert_eq!(
        port.stored("other").unwrap().metadata.model.as_deref(),
        Some("local/default")
    );
}

#[tokio::test]
async fn resumed_history_follows_only_contiguous_metadata_commits() {
    let root = tempfile::tempdir().unwrap();
    let dataset = storage::wire_file_system_dataset(root.path()).unwrap();
    let writer = context::DatasetCanonicalSessionWriter::new(dataset.clone());
    let port = Arc::new(context::DatasetSessionManagement::new(
        dataset,
        storage::wire_file_system_blob(root.path()).unwrap(),
    ));
    let id = uuid::Uuid::now_v7().to_string();
    let coordinator = build_coordinator(port, CanonicalSession::empty(id.clone()));
    record_first_input(&coordinator, &id).await.unwrap();
    writer
        .save_initial(&coordinator.committed_session())
        .await
        .unwrap();
    let index = coordinator
        .resume_session(&id)
        .await
        .unwrap()
        .display_history
        .unwrap();
    let mut request = sdk::DisplayHistoryWindowRequest {
        session_id: id.clone(),
        generation_revision: index.generation_revision(),
        member_names: vec![index.steps()[0].member_name().to_owned()],
    };
    let initial = coordinator.load_display_history(&request).await.unwrap();
    assert_eq!(initial.steps().len(), 1);
    Model.commit(&coordinator, &id, "source/b").await.unwrap();
    ReasoningEffort
        .commit(&coordinator, &id, "high")
        .await
        .unwrap();
    let window = coordinator.load_display_history(&request).await.unwrap();
    assert_eq!(
        window.generation_revision(),
        request.generation_revision + 2
    );
    assert_eq!(window.steps().len(), 1);
    assert_eq!(window.steps()[0].cursor(), initial.steps()[0].cursor());
    assert_eq!(
        serde_json::to_value(window.steps()).unwrap(),
        serde_json::to_value(initial.steps()).unwrap()
    );
    request.generation_revision -= 1;
    assert!(coordinator.load_display_history(&request).await.is_err());
    request.generation_revision += 1;
    coordinator.resume_session(&id).await.unwrap();
    assert!(coordinator.load_display_history(&request).await.is_err());
}

#[tokio::test]
async fn imported_empty_revision_zero_session_is_already_persisted() {
    let port = DiskSessionManagement::new();
    let coordinator = build_coordinator(Arc::new(port.clone()), CanonicalSession::empty("fresh"));
    let mut imported = CanonicalSession::empty("imported");
    imported.capture_workspace(
        coordinator
            .committed_session()
            .workspace_snapshot()
            .unwrap()
            .clone(),
    );
    port.insert(imported);
    assert!(coordinator.resume_session("missing").await.is_err());
    Model
        .commit(&coordinator, "fresh", "source/local")
        .await
        .unwrap();
    assert!(port.updates().is_empty());
    coordinator.resume_session("imported").await.unwrap();
    port.fail_next_update(InjectedFailure::Storage("disk full".into()));
    assert!(Model
        .commit(&coordinator, "imported", "source/override")
        .await
        .is_err());
    assert_eq!(coordinator.committed_session().metadata.model, None);
    Model
        .commit(&coordinator, "imported", "source/override")
        .await
        .unwrap();
    let stored = port.stored("imported").unwrap();
    assert_eq!(stored.revision, 1);
    assert_eq!(stored.metadata.model.as_deref(), Some("source/override"));
    assert_eq!(coordinator.committed_session().revision, stored.revision);
}

#[tokio::test]
async fn new_active_session_generic_metadata_update_stays_in_memory() {
    let port = DiskSessionManagement::new();
    let coordinator = build_coordinator(
        Arc::new(port.clone()),
        CanonicalSession::empty("new-session"),
    );
    coordinator
        .update_active_session_metadata(rename())
        .await
        .unwrap();
    let committed = coordinator.committed_session();
    assert_eq!(committed.revision, 0);
    assert_eq!(committed.metadata.title.as_deref(), Some("Renamed"));
    assert!(port.updates().is_empty());
    assert!(port.loads().is_empty());
}
