use super::*;
use share::reasoning::ReasoningLevel;
use std::sync::Arc;

use crate::application::client::session_metadata_commit_test_support::{
    build_coordinator, existing_session, DiskSessionManagement,
};

#[tokio::test]
async fn persist_reasoning_on_wiring_merges_new_active_session_in_memory() {
    let port = DiskSessionManagement::new();
    let coordinator = build_coordinator(
        Arc::new(port.clone()),
        context::session::CanonicalSession::empty("new-session"),
    );
    persist_session_reasoning_on_wiring(coordinator.as_ref(), "new-session", ReasoningLevel::High)
        .await
        .expect("persist reasoning on new active session");
    let committed = coordinator.committed_session();
    assert_eq!(committed.revision, 0);
    assert_eq!(committed.metadata.reasoning_effort.as_deref(), Some("high"));
    assert!(port.updates().is_empty());
    assert!(port.loads().is_empty());
}

#[tokio::test]
async fn persist_reasoning_on_wiring_existing_active_session_commits_to_disk() {
    let port = DiskSessionManagement::new();
    port.insert(existing_session("s-active", 2));
    let coordinator = build_coordinator(Arc::new(port.clone()), existing_session("s-active", 2));
    persist_session_reasoning_on_wiring(coordinator.as_ref(), "s-active", ReasoningLevel::Max)
        .await
        .expect("persist reasoning on existing active session");
    let stored = port.stored("s-active").expect("stored session");
    assert_eq!(stored.metadata.reasoning_effort.as_deref(), Some("max"));
    assert_eq!(stored.revision, 3);
    let committed = coordinator.committed_session();
    assert_eq!(committed.metadata.reasoning_effort.as_deref(), Some("max"));
    assert_eq!(committed.revision, 3);
}
