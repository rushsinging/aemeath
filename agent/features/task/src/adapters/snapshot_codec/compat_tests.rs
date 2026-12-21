//! V3 phase/status projection, classic grouping after clear, and deterministic
//! per-batch sequence assignment for legacy snapshots.

use serde_json::{json, Value};

use crate::tracking::{Change::*, GoalId, GoalRef, Operation, Phase, Proposal, Source, SourceKind};
use crate::{
    BatchCreateSpecData, TaskAccess, TaskCreateSpecData, TaskPersist, TaskPriorityData,
    TaskRevisionData, TaskSnapshotData, TaskStore,
};

fn batch_spec(summary: &str) -> BatchCreateSpecData {
    BatchCreateSpecData::try_new(summary.into()).unwrap()
}

fn task_spec(subject: &str) -> TaskCreateSpecData {
    TaskCreateSpecData::try_new(
        subject.into(),
        String::new(),
        None,
        TaskPriorityData::Normal,
    )
    .unwrap()
}

fn source(event: &str, kind: SourceKind) -> Source {
    Source {
        event: event.into(),
        kind,
        summary: "回执".into(),
    }
}

fn step_same(store: &TaskStore, key: &str, changes: Vec<crate::tracking::Change>) {
    let proposal = Proposal {
        base: TaskRevisionData::new(store.revision().get()),
        key: key.into(),
        changes: changes
            .into_iter()
            .map(|change| Operation {
                source: key.into(),
                change,
            })
            .collect(),
    };
    let catalog = [source(key, SourceKind::UserRequest)];
    store
        .prepare_tracking(&proposal, &catalog, 100)
        .expect("tracking proposal must prepare")
        .confirm()
        .expect("tracking proposal must confirm");
}

fn simple_v3_store() -> TaskStore {
    let store = TaskStore::new();
    step_same(
        &store,
        "req",
        vec![
            AddGoal {
                local: 1,
                description: "目标".into(),
                criteria: vec!["通过".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "任务".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
    );
    store
}

fn v3_value(snapshot: &TaskSnapshotData) -> Value {
    serde_json::from_slice(&snapshot.encode().expect("snapshot must encode"))
        .expect("encoded snapshot must be JSON")
}

fn encode_value(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

fn v2_task_value(id: u64, batch: u64, status: &str, seq: Option<u64>, timestamp: u64) -> Value {
    let mut task = json!({
        "id": id.to_string(),
        "batch": batch.to_string(),
        "subject": "旧任务",
        "description": "",
        "active_form": null,
        "session_id": null,
        "tags": [],
        "blocked_by": [],
        "status": status,
        "priority": "normal",
        "created_at": timestamp,
        "updated_at": timestamp,
        "started_at": null,
        "completed_at": null,
    });
    if let Some(seq) = seq {
        task["seq"] = json!(seq);
    }
    task
}

fn v2_batch_value(id: u64, summary: &str, status: &str) -> Value {
    json!({
        "id": id.to_string(),
        "summary": summary,
        "status": status,
        "created_at": 1,
        "last_active_turn": 0,
        "silence_turns": 0,
    })
}

fn v2_snapshot(tasks: Vec<Value>, batches: Vec<Value>) -> Vec<u8> {
    encode_value(&json!({
        "schema_version": 2,
        "revision": "1",
        "tasks": tasks,
        "next_task_id": "9",
        "next_batch_id": "2",
        "current_batch": "1",
        "batches": batches,
    }))
}

#[test]
fn v3_requires_phase_and_rejects_projection_mismatch() {
    let snapshot = simple_v3_store().capture_snapshot();

    let mut valid_cancelled = v3_value(&snapshot);
    valid_cancelled["tasks"][0]["phase"] = json!("cancelled");
    valid_cancelled["tasks"][0]["status"] = json!("pending");
    let decoded = TaskSnapshotData::decode(&encode_value(&valid_cancelled))
        .expect("cancelled phase projects to pending status and must decode");
    assert_eq!(decoded.tasks()[0].phase(), Phase::Cancelled);

    let mut missing_phase = valid_cancelled.clone();
    missing_phase["tasks"][0]
        .as_object_mut()
        .unwrap()
        .remove("phase");
    let missing_error =
        TaskSnapshotData::decode(&encode_value(&missing_phase)).expect_err("V3 must require phase");
    assert!(
        missing_error.to_string().contains("phase"),
        "unexpected missing phase error: {missing_error}"
    );

    let mut conflicting_status = v3_value(&snapshot);
    conflicting_status["tasks"][0]["status"] = json!("deleted");
    let conflict_error = TaskSnapshotData::decode(&encode_value(&conflicting_status))
        .expect_err("V3 must reject phase/status projection conflicts");
    assert!(
        conflict_error.to_string().contains("phase"),
        "unexpected conflict error: {conflict_error}"
    );
}

#[test]
fn v2_without_phase_still_falls_back_to_status_projection() {
    let bytes = v2_snapshot(
        vec![v2_task_value(1, 1, "pending", None, 1)],
        vec![v2_batch_value(1, "旧批次", "active")],
    );
    let snapshot = TaskSnapshotData::decode(&bytes).expect("legacy V2 must decode");
    assert_eq!(snapshot.tasks()[0].phase(), Phase::Pending);
}

#[test]
fn v3_rejects_missing_zero_and_duplicate_batch_sequences() {
    let snapshot = simple_v3_store().capture_snapshot();

    let mut missing_seq = v3_value(&snapshot);
    missing_seq["tasks"][0]
        .as_object_mut()
        .unwrap()
        .remove("seq");
    let missing_error = TaskSnapshotData::decode(&encode_value(&missing_seq))
        .expect_err("V3 must reject a missing sequence");
    assert!(
        missing_error.to_string().contains("seq"),
        "unexpected missing seq error: {missing_error}"
    );

    let mut zero_seq = v3_value(&snapshot);
    zero_seq["tasks"][0]["seq"] = json!(0);
    let zero_error = TaskSnapshotData::decode(&encode_value(&zero_seq))
        .expect_err("V3 must reject a zero sequence");
    assert!(
        zero_error.to_string().contains("seq"),
        "unexpected zero seq error: {zero_error}"
    );

    let two_task_store = TaskStore::new();
    step_same(
        &two_task_store,
        "req",
        vec![
            AddGoal {
                local: 1,
                description: "目标".into(),
                criteria: vec!["通过".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "任务一".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
            AddTask {
                local: 2,
                goal: GoalRef::Local(1),
                subject: "任务二".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
    );
    let two_tasks = two_task_store.capture_snapshot();
    let mut duplicate_seq = v3_value(&two_tasks);
    duplicate_seq["tasks"][1]["seq"] = json!(1);
    let duplicate_error = TaskSnapshotData::decode(&encode_value(&duplicate_seq))
        .expect_err("V3 must reject duplicate per-batch sequences");
    assert!(
        duplicate_error.to_string().contains("seq"),
        "unexpected duplicate seq error: {duplicate_error}"
    );
}

#[test]
fn v2_duplicate_sequences_survive_first_tracking_commit_and_cold_restore() {
    let bytes = v2_snapshot(
        vec![
            v2_task_value(4, 1, "pending", Some(2), 1),
            v2_task_value(3, 1, "pending", Some(1), 1),
            v2_task_value(2, 1, "pending", None, 1),
            v2_task_value(1, 1, "pending", Some(1), 1),
        ],
        vec![v2_batch_value(1, "旧批次", "active")],
    );
    let snapshot = TaskSnapshotData::decode(&bytes).unwrap();
    let store = TaskStore::new();
    store.commit_restore(store.prepare_restore(&snapshot).unwrap());
    step_same(
        &store,
        "new",
        vec![AddGoal {
            local: 1,
            description: "后续目标".into(),
            criteria: vec!["完成".into()],
        }],
    );
    let restored = assert_v3_snapshot_is_cold_restorable(&store.capture_snapshot());
    let sequences: Vec<_> = restored
        .tasks()
        .iter()
        .map(|t| (t.id().get(), t.seq()))
        .collect();
    assert_eq!(sequences, [(1, 1), (2, 3), (3, 4), (4, 2)]);
}

#[test]
fn v2_mixed_missing_and_existing_sequences_fill_without_collisions() {
    let bytes = v2_snapshot(
        vec![
            v2_task_value(1, 1, "pending", Some(1), 1),
            v2_task_value(2, 1, "pending", None, 1),
            v2_task_value(3, 1, "pending", None, 1),
        ],
        vec![v2_batch_value(1, "旧批次", "active")],
    );
    let snapshot = TaskSnapshotData::decode(&bytes).expect("mixed V2 must decode");
    let sequences: Vec<(u64, u64)> = snapshot
        .tasks()
        .iter()
        .map(|task| (task.id().get(), task.seq()))
        .collect();
    assert_eq!(sequences, vec![(1, 1), (2, 2), (3, 3)]);

    let bytes = v2_snapshot(
        vec![
            v2_task_value(1, 1, "pending", Some(2), 1),
            v2_task_value(2, 1, "pending", None, 1),
            v2_task_value(3, 1, "pending", Some(1), 1),
            v2_task_value(4, 1, "pending", None, 1),
        ],
        vec![v2_batch_value(1, "旧批次", "active")],
    );
    let snapshot = TaskSnapshotData::decode(&bytes).expect("non-contiguous V2 must decode");
    let sequences: Vec<(u64, u64)> = snapshot
        .tasks()
        .iter()
        .map(|task| (task.id().get(), task.seq()))
        .collect();
    assert_eq!(sequences, vec![(1, 2), (2, 3), (3, 1), (4, 4)]);
}

fn assert_v3_snapshot_is_cold_restorable(snapshot: &TaskSnapshotData) -> TaskSnapshotData {
    let encoded = snapshot.encode().expect("snapshot must encode");
    let wire: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(wire["schema_version"], 3);
    let decoded = TaskSnapshotData::decode(&encoded).expect("V3 must cold decode");
    decoded.clone().validate().expect("V3 must validate");
    decoded
}

#[test]
fn cleared_v3_without_tasks_stays_v3_and_cold_restorable() {
    let store = simple_v3_store();
    store.clear().unwrap();
    let snapshot = store.capture_snapshot();
    assert!(snapshot.tracking().explicit);
    assert_eq!(snapshot.tracking().last_goal, 1);

    let decoded = assert_v3_snapshot_is_cold_restorable(&snapshot);
    assert!(decoded.tracking().goals().next().is_none());
    assert_eq!(decoded.tracking().last_goal, 1);
}

#[test]
fn clear_then_classic_creation_keeps_compat_group_and_goal_allocator() {
    let store = simple_v3_store();
    assert_eq!(store.capture_snapshot().tracking().last_goal, 1);

    store.clear().unwrap();
    let batch = store
        .create_batch(batch_spec("经典批次"), 10)
        .unwrap()
        .value;
    let task = store.create_task(task_spec("经典任务"), 11).unwrap().value;
    let snapshot = store.capture_snapshot();

    let tracking = snapshot.tracking();
    let compat_goal = tracking
        .goal(GoalId(2))
        .expect("classic task after clear must receive a compatibility goal");
    assert_eq!(compat_goal.batch, batch.id());
    assert_eq!(tracking.last_goal, 2);
    let tracked = tracking
        .task(task.id())
        .expect("classic task must belong to the compatibility goal");
    assert_eq!(tracked.goal, GoalId(2));

    let decoded = assert_v3_snapshot_is_cold_restorable(&snapshot);
    let restored = TaskStore::new();
    let prepared = restored.prepare_restore(&decoded).unwrap();
    restored.commit_restore(prepared);

    let proposal = Proposal {
        base: TaskRevisionData::new(restored.revision().get()),
        key: "next".into(),
        changes: vec![Operation {
            source: "next".into(),
            change: AddGoal {
                local: 1,
                description: "后续目标".into(),
                criteria: vec!["完成".into()],
            },
        }],
    };
    let catalog = [source("next", SourceKind::UserRequest)];
    restored
        .prepare_tracking(&proposal, &catalog, 30)
        .expect("AddGoal must accept restored compatibility ownership")
        .confirm()
        .expect("AddGoal must confirm");

    let after = restored.capture_snapshot();
    let after_tracking = after.tracking();
    assert!(
        after_tracking.goal(GoalId(3)).is_some(),
        "new goal must allocate above the retained high-water mark"
    );
    assert!(
        after_tracking.goal(GoalId(1)).is_none(),
        "cleared goal ID must never be reused"
    );
    assert!(
        after_tracking.goal(GoalId(2)).is_some(),
        "compatibility goal must remain after tracking resumes"
    );
    assert_eq!(after_tracking.last_goal, 3);
    assert_v3_snapshot_is_cold_restorable(&after);
}

#[test]
fn proposal_after_clear_and_classic_creation_builds_compat_group() {
    let store = simple_v3_store();
    store.clear().unwrap();
    let batch = store
        .create_batch(batch_spec("经典批次"), 10)
        .unwrap()
        .value;
    let task = store.create_task(task_spec("经典任务"), 11).unwrap().value;

    step_same(
        &store,
        "next",
        vec![AddGoal {
            local: 1,
            description: "后续目标".into(),
            criteria: vec!["完成".into()],
        }],
    );
    let snapshot = store.capture_snapshot();
    let tracking = snapshot.tracking();
    let compat_goal = tracking
        .goal(GoalId(2))
        .expect("proposal must synthesize a compatibility goal for cleared classic tasks");
    assert_eq!(compat_goal.batch, batch.id());
    assert_eq!(
        tracking
            .task(task.id())
            .expect("classic task must be tracked")
            .goal,
        GoalId(2)
    );
    assert!(tracking.goal(GoalId(3)).is_some());
    assert_eq!(tracking.last_goal, 3);
    assert_v3_snapshot_is_cold_restorable(&snapshot);
}

#[test]
fn classic_only_store_keeps_v2_output_without_synthesizing_v3_tracking() {
    let store = TaskStore::new();
    let _batch = store.create_batch(batch_spec("经典批次"), 1).unwrap().value;
    let _task = store.create_task(task_spec("经典任务"), 2).unwrap().value;
    let snapshot = store.capture_snapshot();
    let wire = v3_value(&snapshot);
    assert_eq!(wire["schema_version"], 2);
    assert!(wire.get("tracking").is_none());
    assert!(
        snapshot.tracking().legacy,
        "classic-only snapshots must keep the read-only legacy projection"
    );
    assert!(
        !snapshot.tracking().requires_v3(),
        "classic-only snapshots must not retain a V3 allocator"
    );
}
