//! 轨迹索引存储测试（#2160 §15.9）：append / 重放 / 反向索引 / 损坏行容忍。

use super::*;

fn store() -> (tempfile::TempDir, FileWorkflowTraceStore) {
    let dir = tempfile::tempdir().expect("temp root");
    let store = FileWorkflowTraceStore::new(dir.path());
    (dir, store)
}

fn opened(node: &NodeId, attempt: u32) -> TraceEvent {
    TraceEvent::SegmentOpened {
        workflow_id: "wfl_1".to_owned(),
        node_id: node.clone(),
        attempt,
        run_id: Some(format!("run_{attempt}")),
        at: "t0".to_owned(),
        project_dir: Some("proj".to_owned()),
    }
}

#[test]
fn record_then_replay_roundtrip() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    store.record(opened(&node, 1)).expect("open");
    store
        .record(span_added("wfl_1", &node, 1, "ses_t", "run_t", "stp_a"))
        .expect("span");
    store
        .record(TraceEvent::AttemptClosed {
            workflow_id: "wfl_1".to_owned(),
            node_id: node.clone(),
            attempt: 1,
            state: crate::domain::AttemptState::Completed,
            at: "t1".to_owned(),
            conclusion: Some("ok".to_owned()),
            artifact_paths: vec![],
        })
        .expect("close");

    let latest = store.latest("wfl_1", &node).expect("latest").expect("some");
    assert_eq!(latest.state, crate::domain::AttemptState::Completed);
    assert_eq!(latest.spans.len(), 1);
    assert_eq!(latest.spans[0].step_id, "stp_a");
    assert_eq!(latest.project_dir.as_deref(), Some("proj"));
}

#[test]
fn attempts_are_ordered_and_keep_history() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    store.record(opened(&node, 2)).expect("open2");
    store.record(opened(&node, 1)).expect("open1");
    let attempts = store.attempts("wfl_1", &node).expect("attempts");
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].attempt, 1);
    assert_eq!(attempts[1].attempt, 2);
}

#[test]
fn nodes_for_step_resolves_reverse_index() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    store.record(opened(&node, 1)).expect("open");
    store
        .record(span_added("wfl_1", &node, 1, "ses_t", "run_t", "stp_a"))
        .expect("span");
    let owners = store.nodes_for_step("stp_a").expect("reverse");
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0].node_id, node);
    assert_eq!(owners[0].attempt, 1);
    assert!(store
        .nodes_for_step("stp_missing")
        .expect("empty")
        .is_empty());
}

#[test]
fn missing_journal_reads_as_empty() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    assert!(store.attempts("wfl_none", &node).expect("ok").is_empty());
    assert!(store.latest("wfl_none", &node).expect("ok").is_none());
    assert!(store.all_attempts().expect("ok").is_empty());
}

#[test]
fn corrupt_line_is_skipped() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    store.record(opened(&node, 1)).expect("open");
    let path = store.journal_path("wfl_1");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open journal");
    use std::io::Write as _;
    writeln!(file, "{{not json").expect("write corrupt");
    store
        .record(TraceEvent::AttemptClosed {
            workflow_id: "wfl_1".to_owned(),
            node_id: node.clone(),
            attempt: 1,
            state: crate::domain::AttemptState::Failed,
            at: "t1".to_owned(),
            conclusion: None,
            artifact_paths: vec![],
        })
        .expect("close");
    let latest = store.latest("wfl_1", &node).expect("latest").expect("some");
    assert_eq!(latest.state, crate::domain::AttemptState::Failed);
}
