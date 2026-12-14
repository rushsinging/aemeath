//! S1：Attempt 一等领域模型测试（#2220）。

use crate::application::WorkflowAggregate;
use crate::domain::{AttemptExecutionState, AttemptTerminal};

fn aggregate() -> WorkflowAggregate {
    WorkflowAggregate::new(
        crate::domain::minimal_plan_spec(
            "s1",
            "objective",
            crate::domain::NodeId::new("plan"),
            crate::domain::NodeId::new("done"),
        ),
        "wf_s1",
        "t0",
    )
    .expect("valid minimal graph")
}

#[test]
fn reserved_is_not_consumed_until_begin_dispatch() {
    let mut agg = aggregate();
    let root = agg.root_node_id.to_string();
    assert!(
        agg.attempt_record(&root, 1).is_none(),
        "尚未启动前不得凭空创建执行记录"
    );
    agg.begin_dispatch_attempt(&root, 1).expect("begin");
    assert_eq!(
        agg.attempt_record(&root, 1).map(|record| record.state),
        Some(AttemptExecutionState::Running)
    );
}

#[test]
fn empty_result_is_distinct_from_running() {
    let mut agg = aggregate();
    let root = agg.root_node_id.to_string();
    agg.begin_dispatch_attempt(&root, 1).expect("begin");
    let running = agg.attempt_record(&root, 1).expect("running");
    assert_eq!(running.state, AttemptExecutionState::Running);
    assert_eq!(running.draft, None, "在途不等于空结果");

    agg.finish_dispatch_attempt(&root, 1, String::new(), &[], AttemptTerminal::Returned)
        .expect("empty result");
    let returned = agg.attempt_record(&root, 1).expect("returned");
    assert_eq!(returned.state, AttemptExecutionState::Returned);
    assert_eq!(returned.draft.as_deref(), Some(""), "空结果保留为空草稿");
}

#[test]
fn concurrent_begin_only_one_wins() {
    let mut agg = aggregate();
    let root = agg.root_node_id.to_string();
    agg.begin_dispatch_attempt(&root, 1).expect("first");
    let second = agg.begin_dispatch_attempt(&root, 1);
    assert!(second.is_err(), "同一 attempt 只能占用一次");
}

#[test]
fn redispatch_abandons_returned_attempt_and_rejects_running() {
    let mut agg = aggregate();
    let root = agg.root_node_id.to_string();
    agg.begin_dispatch_attempt(&root, 1).expect("begin");
    let error = agg
        .redispatch_node(&root)
        .expect_err("running cannot be replaced");
    assert!(error.to_string().contains("Running"), "{error}");

    agg.finish_dispatch_attempt(&root, 1, "ok".to_owned(), &[], AttemptTerminal::Returned)
        .expect("return");
    let next = agg.redispatch_node(&root).expect("redispatch");
    assert_eq!(next, 2);
    assert_eq!(
        agg.attempt_record(&root, 1).map(|record| record.state),
        Some(AttemptExecutionState::Abandoned)
    );
    assert_eq!(
        agg.attempt_record(&root, 1)
            .and_then(|record| record.draft.clone()),
        Some("ok".to_owned()),
        "旧 attempt 草稿随记录归档"
    );
}

#[test]
fn snapshot_roundtrip_preserves_attempt_records() {
    let mut agg = aggregate();
    let root = agg.root_node_id.to_string();
    agg.begin_dispatch_attempt(&root, 1).expect("begin");
    agg.finish_dispatch_attempt(&root, 1, "done".to_owned(), &[], AttemptTerminal::Returned)
        .expect("return");
    let snapshot = serde_json::to_string(&agg.to_snapshot()).expect("serde");
    let restored =
        WorkflowAggregate::from_snapshot(serde_json::from_str(&snapshot).expect("decode"))
            .expect("restore");
    assert_eq!(
        restored.attempt_record(&root, 1).map(|record| record.state),
        Some(AttemptExecutionState::Returned)
    );
}

#[test]
fn legacy_snapshot_without_attempts_is_synthesized() {
    let agg = aggregate();
    let root = agg.root_node_id.to_string();
    let mut snapshot = agg.to_snapshot();
    for entry in &mut snapshot.node_entries {
        entry.attempts.clear();
        if entry.node_id.to_string() == root {
            entry.draft = Some(String::new());
        }
    }
    let restored = WorkflowAggregate::from_snapshot(snapshot).expect("legacy restore");
    let record = restored.attempt_record(&root, 1).expect("synthesized");
    assert_eq!(
        record.state,
        AttemptExecutionState::Running,
        "旧空草稿按 Running 兼容"
    );
}

/// RR1：旧 attempt 尚未退出时，即使当前 attempt 已返回，节点完成仍能识别 Running。
#[test]
fn running_attempt_ids_include_older_attempts() {
    let agg = aggregate();
    let root = agg.root_node_id.to_string();
    let mut snapshot = agg.to_snapshot();
    let entry = snapshot
        .node_entries
        .iter_mut()
        .find(|entry| entry.node_id.as_str() == root.as_str())
        .expect("root entry");
    entry.attempt = 2;
    entry.attempts.insert(
        1,
        crate::domain::AttemptRecord {
            attempt: 1,
            state: AttemptExecutionState::Running,
            ..Default::default()
        },
    );
    entry.attempts.insert(
        2,
        crate::domain::AttemptRecord {
            attempt: 2,
            state: AttemptExecutionState::Returned,
            draft: Some("done".to_owned()),
            ..Default::default()
        },
    );
    let agg = WorkflowAggregate::from_snapshot(snapshot).expect("snapshot");
    assert_eq!(agg.running_attempt_ids(&root), vec![1]);
}
