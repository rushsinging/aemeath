use super::*;
use crate::application::client::session_metadata_commit_test_support::{
    build_coordinator, existing_session, DiskSessionManagement,
};
use std::sync::Arc;

fn resolved(source: &str, id: &str) -> ResolvedModel {
    ResolvedModel {
        source_key: source.to_owned(),
        source_config: Default::default(),
        model: share::config::models::ModelEntryConfig {
            id: id.to_owned(),
            name: "Display name".to_owned(),
            ..Default::default()
        },
        driver: "openai".to_owned(),
    }
}

#[test]
fn session_model_key_joins_source_and_model_id() {
    assert_eq!(
        session_model_key(&resolved("Zhipu Coding Plan", "glm-5.3")),
        "Zhipu Coding Plan/glm-5.3"
    );
}

#[tokio::test]
async fn persist_session_model_writes_metadata_model() {
    let port = DiskSessionManagement::new();
    let session = existing_session("session-1", 7);
    port.insert(session.clone());
    let coordinator = build_coordinator(Arc::new(port.clone()), session);
    let model = resolved("Zhipu Coding Plan", "glm-5.3");
    persist_resolved_model_for_session(&coordinator, "session-1", &model)
        .await
        .unwrap();
    let updates = port.updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].0, "session-1");
    assert_eq!(
        updates[0].1.model.as_deref(),
        Some("Zhipu Coding Plan/glm-5.3")
    );
    assert_eq!(coordinator.committed_session().revision, 8);
}

#[tokio::test]
async fn persist_session_model_skips_blank_model() {
    let port = DiskSessionManagement::new();
    let coordinator = build_coordinator(Arc::new(port.clone()), existing_session("session-1", 7));
    SessionMetadataField::Model
        .commit(&coordinator, "session-1", "  ")
        .await
        .unwrap();
    assert!(port.updates().is_empty());
    assert_eq!(coordinator.committed_session().revision, 7);
}

#[tokio::test]
async fn persist_session_model_skips_when_metadata_model_unchanged() {
    let port = DiskSessionManagement::new();
    let mut session = existing_session("session-1", 7);
    session.metadata.model = Some("OmniRoute/cursor-auto".into());
    port.insert(session.clone());
    let coordinator = build_coordinator(Arc::new(port.clone()), session);
    persist_resolved_model_for_session(
        &coordinator,
        "session-1",
        &resolved("OmniRoute", "cursor-auto"),
    )
    .await
    .unwrap();
    assert!(port.updates().is_empty());
    assert_eq!(coordinator.committed_session().revision, 7);
}

#[tokio::test]
async fn persist_session_model_writes_when_metadata_model_differs() {
    let port = DiskSessionManagement::new();
    let mut session = existing_session("session-1", 7);
    session.metadata.model = Some("OmniRoute/old".into());
    port.insert(session.clone());
    let coordinator = build_coordinator(Arc::new(port.clone()), session);
    persist_resolved_model_for_session(
        &coordinator,
        "session-1",
        &resolved("OmniRoute", "cursor-auto"),
    )
    .await
    .unwrap();
    assert_eq!(port.updates().len(), 1);
    assert_eq!(
        port.stored("session-1").unwrap().metadata.model.as_deref(),
        Some("OmniRoute/cursor-auto")
    );
}

#[tokio::test]
async fn persist_model_on_wiring_merges_new_active_session_in_memory() {
    let port = DiskSessionManagement::new();
    let coordinator = build_coordinator(
        Arc::new(port.clone()),
        context::session::CanonicalSession::empty("new-session"),
    );
    persist_resolved_model_for_session(&coordinator, "new-session", &resolved("source", "model-b"))
        .await
        .unwrap();
    let committed = coordinator.committed_session();
    assert_eq!(committed.revision, 0);
    assert_eq!(committed.metadata.model.as_deref(), Some("source/model-b"));
    assert!(port.updates().is_empty());
    assert!(port.loads().is_empty());
}

#[tokio::test]
async fn startup_override_does_not_write_before_workspace_validation() {
    let port = DiskSessionManagement::new();
    let mut target = existing_session("resume-target", 2);
    target.metadata.model = Some("source/original".into());
    port.insert(target);
    let coordinator = build_coordinator(
        Arc::new(port.clone()),
        context::session::CanonicalSession::empty("active-new"),
    );
    for id in ["resume-target", "historical-missing"] {
        let result = coordinator
            .resume_with_model(id, |_, _| Ok(((), Some("source/model-b".to_owned()))))
            .await;
        assert!(result.is_err());
        assert_eq!(coordinator.committed_session().id, "active-new");
    }
    assert!(port.updates().is_empty());
    assert!(port.stored("historical-missing").is_none());
    let stored = port.stored("resume-target").unwrap();
    assert_eq!(stored.revision, 2);
    assert_eq!(stored.metadata.model.as_deref(), Some("source/original"));
}
