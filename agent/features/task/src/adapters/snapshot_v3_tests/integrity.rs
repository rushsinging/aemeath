use super::{
    assert_v3_invalid, decoded, goal, simple_completed_store, source, step_correction, step_same,
    task, task_spec, v3_value,
};
use crate::tracking::{
    Change::*, Field, GoalId, GoalRef, GoalStatus::*, Operation, Phase, Proposal, Reject,
    SourceKind::*, TaskRef,
};
use crate::{
    BatchCreateSpecData, TaskAccess, TaskIdData, TaskPersist, TaskRevisionData, TaskSnapshotData,
    TaskStore,
};
use serde_json::{json, Value};

fn applied_receipt_mut<'a>(value: &'a mut Value, key: &str) -> &'a mut Value {
    value["tracking"]["applied"]
        .as_array_mut()
        .expect("applied receipts must be an array")
        .iter_mut()
        .find(|receipt| receipt["key"] == json!(key))
        .expect("applied receipt must exist")
}

fn verify_cold_restore(store: &TaskStore) -> TaskSnapshotData {
    let snapshot = store.capture_snapshot();
    let encoded = snapshot.encode().expect("snapshot must encode");
    let decoded_snapshot = decoded(&encoded);
    decoded_snapshot
        .clone()
        .validate()
        .expect("snapshot must validate");
    let restored = TaskStore::new();
    let prepared = restored
        .prepare_restore(&decoded_snapshot)
        .expect("snapshot must prepare restore");
    restored.commit_restore(prepared);
    assert_eq!(restored.collect_snapshot(), snapshot);
    snapshot
}

fn setup_single_task(subject: &str) -> TaskStore {
    let store = TaskStore::new();
    step_same(
        &store,
        "request",
        vec![
            AddGoal {
                local: 1,
                description: "目标".into(),
                criteria: vec!["验收".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: subject.into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        source("request", UserRequest),
        1,
    );
    store
}

#[test]
fn merged_history_accepts_goal_revision_and_cold_restores() {
    let store = TaskStore::new();
    step_same(
        &store,
        "request",
        vec![
            AddGoal {
                local: 1,
                description: "合并".into(),
                criteria: vec!["旧条件".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "保留".into(),
                description: String::new(),
                criteria: vec!["旧条件".into()],
            },
            AddTask {
                local: 2,
                goal: GoalRef::Local(1),
                subject: "移除".into(),
                description: String::new(),
                criteria: vec!["旧条件".into()],
            },
        ],
        source("request", UserRequest),
        1,
    );
    step_same(
        &store,
        "merge",
        vec![Merge {
            keep: task(1),
            remove: task(2),
        }],
        source(
            "merge",
            SameWork {
                keep: TaskIdData::new(1),
                remove: TaskIdData::new(2),
            },
        ),
        2,
    );
    step_same(
        &store,
        "revise",
        vec![ReviseGoal {
            goal: goal(1),
            description: "合并".into(),
            criteria: vec!["新条件".into()],
        }],
        source("revise", UserRequest),
        3,
    );

    let snapshot = verify_cold_restore(&store);
    let merged = snapshot
        .tracking()
        .task(TaskIdData::new(2))
        .expect("merged task must remain tracked");
    assert_eq!(merged.merged_into, Some(TaskIdData::new(1)));
    assert_eq!(merged.criteria, vec!["旧条件".to_string()]);
    assert!(snapshot
        .tracking()
        .task(TaskIdData::new(1))
        .expect("retained task must remain tracked")
        .criteria
        .is_empty());
}

#[test]
fn verified_completion_reuses_restore_rules_for_tasks_and_goals() {
    let store = setup_single_task("修复");
    let before = store.capture_snapshot();
    let requirement = store.revision();
    for criteria in [
        vec!["验收".to_string(), "验收".to_string()],
        vec!["验收".to_string(), "  ".to_string()],
    ] {
        let proposal = Proposal {
            base: store.revision(),
            key: "bad-task".into(),
            changes: vec![Operation {
                source: "bad-task".into(),
                change: SetPhase(task(1), Phase::Completed),
            }],
        };
        let catalog = [source(
            "bad-task",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement,
                criteria,
            },
        )];
        assert_eq!(
            store.prepare_tracking(&proposal, &catalog, 5).err(),
            Some(Reject::Evidence)
        );
        assert_eq!(store.capture_snapshot(), before);
    }

    step_same(
        &store,
        "task-done",
        vec![SetPhase(task(1), Phase::Completed)],
        source(
            "task-done",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement,
                criteria: vec!["验收".into()],
            },
        ),
        5,
    );
    let before_goal = store.capture_snapshot();
    let goal_requirement = TaskRevisionData::new(1);
    for criteria in [
        vec!["验收".to_string(), "验收".to_string()],
        vec!["验收".to_string(), "  ".to_string()],
    ] {
        let proposal = Proposal {
            base: store.revision(),
            key: "bad-goal".into(),
            changes: vec![Operation {
                source: "bad-goal".into(),
                change: SetGoal(goal(1), Completed),
            }],
        };
        let catalog = [source(
            "bad-goal",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: goal_requirement,
                criteria,
            },
        )];
        assert_eq!(
            store.prepare_tracking(&proposal, &catalog, 6).err(),
            Some(Reject::Evidence)
        );
        assert_eq!(store.capture_snapshot(), before_goal);
    }

    let valid = store.capture_snapshot();
    let wire = v3_value(&valid);
    assert_v3_invalid(
        &wire,
        |value| {
            let evidence = value["tracking"]["tracked_tasks"][0]["evidence"]
                .as_array_mut()
                .expect("task evidence must be an array");
            let verified = evidence
                .iter_mut()
                .find(|entry| entry["kind"]["type"] == json!("verified"))
                .expect("task must carry verified evidence");
            verified["kind"]["criteria"] = json!(["验收", "验收"]);
        },
        "duplicate criterion",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            let evidence = value["tracking"]["tracked_tasks"][0]["evidence"]
                .as_array_mut()
                .expect("task evidence must be an array");
            let verified = evidence
                .iter_mut()
                .find(|entry| entry["kind"]["type"] == json!("verified"))
                .expect("task must carry verified evidence");
            verified["kind"]["criteria"] = json!(["验收", "  "]);
        },
        "empty criterion",
    );

    step_same(
        &store,
        "goal-done",
        vec![SetGoal(goal(1), Completed)],
        source(
            "goal-done",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: goal_requirement,
                criteria: vec!["验收".into()],
            },
        ),
        6,
    );
    verify_cold_restore(&store);
}

#[test]
fn completed_goals_and_tasks_require_legal_sources_with_historical_and_correction_support() {
    let pending = setup_single_task("待办");
    let pending_wire = v3_value(&pending.capture_snapshot());
    assert_v3_invalid(
        &pending_wire,
        |value| value["tracking"]["goals"][0]["status"] = json!("completed"),
        "completion source",
    );

    let completed = simple_completed_store();
    let completed_wire = v3_value(&completed.capture_snapshot());
    assert_v3_invalid(
        &completed_wire,
        |value| {
            value["tracking"]["goals"][0]["eligible_proofs"] = json!([]);
            let evidence = value["tracking"]["tracked_tasks"][0]["evidence"]
                .as_array_mut()
                .expect("task evidence must be an array");
            evidence.retain(|entry| entry["kind"]["type"] != json!("verified"));
        },
        "source is not recorded on task",
    );

    let historical = TaskStore::new();
    step_same(
        &historical,
        "request",
        vec![
            AddGoal {
                local: 1,
                description: "平台".into(),
                criteria: vec!["基础".into(), "扩展".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "基础工作".into(),
                description: String::new(),
                criteria: vec!["基础".into()],
            },
        ],
        source("request", UserRequest),
        1,
    );
    step_same(
        &historical,
        "proof",
        vec![SetPhase(task(1), Phase::Completed)],
        source(
            "proof",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: TaskRevisionData::new(1),
                criteria: vec!["基础".into()],
            },
        ),
        2,
    );
    step_same(
        &historical,
        "revise",
        vec![ReviseGoal {
            goal: goal(1),
            description: "平台".into(),
            criteria: vec!["基础".into(), "替换".into()],
        }],
        source("revise", UserRequest),
        3,
    );
    let revised = verify_cold_restore(&historical);
    assert_eq!(revised.tasks()[0].phase(), Phase::Completed);
    assert!(
        revised
            .tracking()
            .goal(GoalId(1))
            .expect("goal must exist")
            .requirement
            .get()
            > 1
    );

    let goal_store = setup_single_task("待办");
    step_correction(
        &goal_store,
        "manual-goal",
        SetGoal(goal(1), Completed),
        source("manual-goal", UserRequest),
        2,
    );
    assert_eq!(
        goal_store
            .capture_snapshot()
            .tracking()
            .goal(GoalId(1))
            .expect("goal must exist")
            .status,
        Completed
    );
    verify_cold_restore(&goal_store);
    step_correction(
        &goal_store,
        "unlock-goal",
        UnlockGoal(goal(1), Field::Status),
        source("unlock-goal", UserRequest),
        3,
    );
    let unlocked_goal = goal_store.capture_snapshot();
    assert!(unlocked_goal
        .tracking()
        .goal(GoalId(1))
        .expect("goal must exist")
        .corrections
        .is_empty());
    assert_eq!(
        unlocked_goal
            .tracking()
            .goal(GoalId(1))
            .expect("goal must exist")
            .status,
        Completed
    );
    verify_cold_restore(&goal_store);

    let task_store = setup_single_task("待办");
    step_correction(
        &task_store,
        "manual-task",
        SetPhase(task(1), Phase::Completed),
        source("manual-task", UserRequest),
        2,
    );
    let task_done = task_store.capture_snapshot();
    assert_eq!(task_done.tasks()[0].phase(), Phase::Completed);
    assert!(task_done
        .tracking()
        .task(TaskIdData::new(1))
        .expect("task must be tracked")
        .corrections
        .contains_key(&Field::Status));
    verify_cold_restore(&task_store);
    step_correction(
        &task_store,
        "unlock-task",
        UnlockTask(task(1), Field::Status),
        source("unlock-task", UserRequest),
        3,
    );
    let unlocked_task = task_store.capture_snapshot();
    assert_eq!(unlocked_task.tasks()[0].phase(), Phase::Completed);
    assert!(unlocked_task
        .tracking()
        .task(TaskIdData::new(1))
        .expect("task must be tracked")
        .corrections
        .is_empty());
    verify_cold_restore(&task_store);
}

#[test]
fn correction_protection_is_bound_to_fields_entities_events_revisions_and_final_unlocks() {
    let store = TaskStore::new();
    step_same(
        &store,
        "request",
        vec![
            AddGoal {
                local: 1,
                description: "目标".into(),
                criteria: vec!["验收".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "原任务".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
            AddTask {
                local: 2,
                goal: GoalRef::Local(1),
                subject: "另一任务".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        source("request", UserRequest),
        1,
    );
    step_correction(
        &store,
        "manual",
        Rename(task(1), "手动任务".into()),
        source("manual", UserRequest),
        2,
    );
    let locked = store.capture_snapshot();
    let wire = v3_value(&locked);
    assert_v3_invalid(
        &wire,
        |value| {
            value["tracking"]["tracked_tasks"][0]["corrections"][0]["field"] =
                json!("requirements");
        },
        "unsupported field",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            value["tracking"]["tracked_tasks"][0]["corrections"][0]["event"] = json!("fabricated");
        },
        "correction",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            let correction = value["tracking"]["tracked_tasks"][0]["corrections"][0].clone();
            value["tracking"]["tracked_tasks"][1]["corrections"] = json!([correction]);
        },
        "correction",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            value["tracking"]["tracked_tasks"][0]["corrections"][0]["revision"] = json!("1");
        },
        "correction revision",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            value["tracking"]["tracked_tasks"][0]["corrections"] = json!([]);
        },
        "protection",
    );

    let goal_store = setup_single_task("任务");
    step_correction(
        &goal_store,
        "goal-revise",
        ReviseGoal {
            goal: goal(1),
            description: "目标".into(),
            criteria: vec!["新验收".into()],
        },
        source("goal-revise", UserRequest),
        2,
    );
    let goal_wire = v3_value(&goal_store.capture_snapshot());
    assert_v3_invalid(
        &goal_wire,
        |value| {
            value["tracking"]["goals"][0]["corrections"][0]["field"] = json!("subject");
        },
        "unsupported field",
    );

    step_correction(
        &store,
        "release",
        UnlockTask(task(1), Field::Subject),
        source("release", UserRequest),
        3,
    );
    let unlocked = store.capture_snapshot();
    assert!(unlocked
        .tracking()
        .task(TaskIdData::new(1))
        .expect("task must be tracked")
        .corrections
        .is_empty());
    verify_cold_restore(&store);
    let unlocked_wire = v3_value(&unlocked);
    assert_v3_invalid(
        &unlocked_wire,
        |value| {
            value["tracking"]["tracked_tasks"][0]["corrections"] =
                json!([{"field": "subject", "revision": "2", "event": "manual"}]);
        },
        "protection",
    );

    let invalid_unlock = Proposal {
        base: store.revision(),
        key: "bad-unlock".into(),
        changes: vec![Operation {
            source: "bad-unlock".into(),
            change: UnlockTask(task(1), Field::Requirements),
        }],
    };
    assert_eq!(
        store
            .prepare_correction(&invalid_unlock, &[source("bad-unlock", UserRequest)], 4)
            .err(),
        Some(Reject::Content)
    );
}

#[test]
fn tracking_integrity_checks_task_ownership_receipt_locals_bases_and_entity_revisions() {
    let store = TaskStore::new();
    step_same(
        &store,
        "request",
        vec![
            AddGoal {
                local: 1,
                description: "目标".into(),
                criteria: vec!["验收".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "第一".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
            AddTask {
                local: 2,
                goal: GoalRef::Local(1),
                subject: "第二".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        source("request", UserRequest),
        1,
    );
    step_same(
        &store,
        "proof",
        vec![SetPhase(task(1), Phase::Completed)],
        source(
            "proof",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: TaskRevisionData::new(1),
                criteria: vec!["验收".into()],
            },
        ),
        2,
    );
    let snapshot = store.capture_snapshot();
    let wire = v3_value(&snapshot);

    assert_v3_invalid(
        &wire,
        |value| {
            value["tracking"]["tracked_tasks"]
                .as_array_mut()
                .expect("tracked tasks must be an array")
                .retain(|entry| entry["task_id"] != json!("2"));
        },
        "missing task",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            let changes = applied_receipt_mut(value, "request")["proposal"]["changes"]
                .as_array_mut()
                .expect("changes must be an array");
            let goal_operation = changes.remove(0);
            changes.insert(1, goal_operation);
        },
        "local reference",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            let changes = applied_receipt_mut(value, "request")["proposal"]["changes"]
                .as_array_mut()
                .expect("changes must be an array");
            changes[1]["change"]["goal"] = json!({"kind": "local", "id": 7});
        },
        "local reference",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            let changes = applied_receipt_mut(value, "request")["proposal"]["changes"]
                .as_array_mut()
                .expect("changes must be an array");
            changes[2]["change"]["local"] = json!(1);
        },
        "duplicate local",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            applied_receipt_mut(value, "proof")["proposal"]["base"] = json!("0");
        },
        "base revision",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            value["tracking"]["goals"][0]["revision"] = json!("2");
        },
        "applied receipt",
    );

    let gap_store = TaskStore::new();
    gap_store
        .create_batch(BatchCreateSpecData::try_new("旧批次".into()).unwrap(), 1)
        .expect("classic batch must be created");
    gap_store
        .create_task(task_spec("经典任务"), 2)
        .expect("classic task must be created");
    gap_store
        .create_batch(BatchCreateSpecData::try_new("新批次".into()).unwrap(), 3)
        .expect("replacement batch must be created");
    step_same(
        &gap_store,
        "tracked",
        vec![
            AddGoal {
                local: 1,
                description: "追踪目标".into(),
                criteria: vec!["验收".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "追踪任务".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        source("tracked", UserRequest),
        4,
    );
    let gap_snapshot = verify_cold_restore(&gap_store);
    let gap_wire = v3_value(&gap_snapshot);
    assert_v3_invalid(
        &gap_wire,
        |value| {
            let tracked = value["tracking"]["tracked_tasks"]
                .as_array_mut()
                .expect("tracked tasks must be an array")
                .iter_mut()
                .find(|entry| entry["task_id"] == json!("2"))
                .expect("tracked task must exist");
            tracked["revision"] = json!("3");
        },
        "applied receipt",
    );
    assert_v3_invalid(
        &gap_wire,
        |value| {
            applied_receipt_mut(value, "tracked")["proposal"]["base"] = json!("2");
        },
        "applied receipt",
    );
}

#[test]
fn linked_correction_protection_round_trips_through_v3_restore() {
    let store = setup_single_task("任务");
    let requirement = store.revision();
    step_same(
        &store,
        "verified",
        vec![SetPhase(task(1), Phase::Completed)],
        source(
            "verified",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement,
                criteria: vec!["验收".into()],
            },
        ),
        2,
    );
    step_correction(
        &store,
        "revise",
        ReviseGoal {
            goal: goal(1),
            description: "目标".into(),
            criteria: vec!["新验收".into()],
        },
        source("revise", UserRequest),
        3,
    );
    let snapshot = verify_cold_restore(&store);
    assert_eq!(
        snapshot
            .tasks()
            .iter()
            .find(|task| task.id() == TaskIdData::new(1))
            .expect("task must exist")
            .phase(),
        Phase::Pending
    );
    let tracked = snapshot
        .tracking()
        .task(TaskIdData::new(1))
        .expect("task must be tracked");
    assert!(tracked.corrections.contains_key(&Field::Status));
    assert!(snapshot
        .tracking()
        .goal(GoalId(1))
        .expect("goal must exist")
        .corrections
        .contains_key(&Field::Requirements));
    let wire = v3_value(&snapshot);
    let receipt = wire["tracking"]["applied"]
        .as_array()
        .expect("applied receipts must be an array")
        .iter()
        .find(|receipt| receipt["key"] == json!("revise"))
        .expect("revision receipt must exist");
    assert_eq!(
        receipt["effects"],
        json!([
            {
                "operation": 0,
                "action": "protect",
                "target": {"kind": "goal", "id": "1"},
                "field": "requirements"
            },
            {
                "operation": 0,
                "action": "protect",
                "target": {"kind": "task", "id": "1"},
                "field": "status"
            },
            {
                "operation": 0,
                "action": "invalidate",
                "target": {"kind": "task", "id": "1"},
                "field": "status"
            }
        ])
    );

    let completed_goal = setup_single_task("任务二");
    let requirement = completed_goal.revision();
    step_same(
        &completed_goal,
        "task-done",
        vec![SetPhase(task(1), Phase::Completed)],
        source(
            "task-done",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement,
                criteria: vec!["验收".into()],
            },
        ),
        2,
    );
    step_same(
        &completed_goal,
        "goal-done",
        vec![SetGoal(goal(1), Completed)],
        source(
            "goal-done",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: TaskRevisionData::new(1),
                criteria: vec!["验收".into()],
            },
        ),
        3,
    );
    step_correction(
        &completed_goal,
        "reopen-task",
        SetPhase(task(1), Phase::Pending),
        source("reopen-task", UserRequest),
        4,
    );
    let reopened = verify_cold_restore(&completed_goal);
    assert_eq!(
        reopened
            .tracking()
            .goal(GoalId(1))
            .expect("goal must exist")
            .status,
        Active
    );
    assert!(reopened
        .tracking()
        .goal(GoalId(1))
        .expect("goal must exist")
        .corrections
        .contains_key(&Field::Status));
    let reopened_wire = v3_value(&reopened);
    let receipt = reopened_wire["tracking"]["applied"]
        .as_array()
        .expect("applied receipts must be an array")
        .iter()
        .find(|receipt| receipt["key"] == json!("reopen-task"))
        .expect("reopen receipt must exist");
    assert_eq!(
        receipt["effects"],
        json!([
            {
                "operation": 0,
                "action": "protect",
                "target": {"kind": "goal", "id": "1"},
                "field": "status"
            },
            {
                "operation": 0,
                "action": "invalidate",
                "target": {"kind": "goal", "id": "1"},
                "field": "status"
            },
            {
                "operation": 0,
                "action": "protect",
                "target": {"kind": "task", "id": "1"},
                "field": "status"
            },
            {
                "operation": 0,
                "action": "invalidate",
                "target": {"kind": "task", "id": "1"},
                "field": "status"
            }
        ])
    );
}

#[test]
fn mixed_noop_and_effective_correction_operations_restore_without_guessing_protection() {
    let store = setup_single_task("A");
    let proposal = Proposal {
        base: store.revision(),
        key: "mixed".into(),
        changes: vec![
            Operation {
                source: "same".into(),
                change: Rename(task(1), "A".into()),
            },
            Operation {
                source: "same".into(),
                change: Describe(task(1), "新描述".into()),
            },
        ],
    };
    let source = source("same", UserRequest);
    store
        .prepare_correction(&proposal, std::slice::from_ref(&source), 2)
        .expect("mixed correction proposal must prepare")
        .confirm()
        .expect("mixed correction proposal must confirm");
    let snapshot = verify_cold_restore(&store);
    let tracked = snapshot
        .tracking()
        .task(TaskIdData::new(1))
        .expect("task must be tracked");
    assert!(!tracked.corrections.contains_key(&Field::Subject));
    assert!(tracked.corrections.contains_key(&Field::Description));
    let wire = v3_value(&snapshot);
    let receipt = wire["tracking"]["applied"]
        .as_array()
        .expect("applied receipts must be an array")
        .iter()
        .find(|receipt| receipt["key"] == json!("mixed"))
        .expect("mixed receipt must exist");
    assert_eq!(
        receipt["effects"],
        json!([{
            "operation": 1,
            "action": "protect",
            "target": {"kind": "task", "id": "1"},
            "field": "description"
        }])
    );
}

#[test]
fn local_reference_corrections_still_validate_the_entire_protection_table() {
    let store = setup_single_task("A");
    step_correction(
        &store,
        "rename-a",
        Rename(task(1), "已纠正A".into()),
        source("rename-a", UserRequest),
        2,
    );
    let add_source = source("add-b", UserRequest);
    let proposal = Proposal {
        base: store.revision(),
        key: "add-b".into(),
        changes: vec![
            Operation {
                source: "add-b".into(),
                change: AddTask {
                    local: 1,
                    goal: goal(1),
                    subject: "B".into(),
                    description: String::new(),
                    criteria: Vec::new(),
                },
            },
            Operation {
                source: "add-b".into(),
                change: Rename(TaskRef::Local(1), "已纠正B".into()),
            },
        ],
    };
    store
        .prepare_correction(&proposal, std::slice::from_ref(&add_source), 3)
        .expect("local correction proposal must prepare")
        .confirm()
        .expect("local correction proposal must confirm");
    let snapshot = verify_cold_restore(&store);
    assert_eq!(
        snapshot
            .tracking()
            .task(TaskIdData::new(2))
            .expect("new task must be tracked")
            .corrections
            .len(),
        1
    );
    let wire = v3_value(&snapshot);
    let local_receipt = wire["tracking"]["applied"]
        .as_array()
        .expect("applied receipts must be an array")
        .iter()
        .find(|receipt| receipt["key"] == json!("add-b"))
        .expect("local correction receipt must exist");
    assert_eq!(
        local_receipt["effects"],
        json!([{
            "operation": 1,
            "action": "protect",
            "target": {"kind": "task", "id": "2"},
            "field": "subject"
        }])
    );
    assert_v3_invalid(
        &wire,
        |value| {
            applied_receipt_mut(value, "add-b")["effects"] = json!([]);
        },
        "correction receipt",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            applied_receipt_mut(value, "add-b")["effects"][0]["target"] =
                json!({"kind": "task", "id": "99"});
        },
        "missing task",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            applied_receipt_mut(value, "add-b")["effects"][0]["operation"] = json!(0);
        },
        "does not match operation",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            applied_receipt_mut(value, "request")["effects"] = json!([{
                "operation": 0,
                "action": "protect",
                "target": {"kind": "goal", "id": "1"},
                "field": "requirements"
            }]);
        },
        "non-correction receipt",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            let tracked = value["tracking"]["tracked_tasks"]
                .as_array_mut()
                .expect("tracked tasks must be an array")
                .iter_mut()
                .find(|entry| entry["task_id"] == json!("1"))
                .expect("first task must be tracked");
            tracked["corrections"] = json!([]);
        },
        "protection",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            let tracked = value["tracking"]["tracked_tasks"]
                .as_array_mut()
                .expect("tracked tasks must be an array")
                .iter_mut()
                .find(|entry| entry["task_id"] == json!("2"))
                .expect("second task must be tracked");
            tracked["corrections"] = json!([]);
        },
        "protection",
    );
}

#[test]
fn same_source_local_completion_does_not_cover_a_sibling_task() {
    let store = setup_single_task("已有");
    let event = "same-local";
    let proposal = Proposal {
        base: store.revision(),
        key: event.into(),
        changes: vec![
            Operation {
                source: event.into(),
                change: AddTask {
                    local: 1,
                    goal: goal(1),
                    subject: "A".into(),
                    description: String::new(),
                    criteria: Vec::new(),
                },
            },
            Operation {
                source: event.into(),
                change: AddTask {
                    local: 2,
                    goal: goal(1),
                    subject: "B".into(),
                    description: String::new(),
                    criteria: Vec::new(),
                },
            },
            Operation {
                source: event.into(),
                change: SetPhase(TaskRef::Local(1), Phase::Completed),
            },
            Operation {
                source: event.into(),
                change: SetPhase(TaskRef::Local(2), Phase::InProgress),
            },
        ],
    };
    let user = source(event, UserRequest);
    store
        .prepare_correction(&proposal, std::slice::from_ref(&user), 2)
        .expect("same-source local correction must prepare")
        .confirm()
        .expect("same-source local correction must confirm");
    let snapshot = verify_cold_restore(&store);
    assert_eq!(
        snapshot
            .tasks()
            .iter()
            .find(|task| task.id() == TaskIdData::new(2))
            .expect("first new task must exist")
            .phase(),
        Phase::Completed
    );
    assert_eq!(
        snapshot
            .tasks()
            .iter()
            .find(|task| task.id() == TaskIdData::new(3))
            .expect("second new task must exist")
            .phase(),
        Phase::InProgress
    );
    let wire = v3_value(&snapshot);
    let receipt = wire["tracking"]["applied"]
        .as_array()
        .expect("applied receipts must be an array")
        .iter()
        .find(|receipt| receipt["key"] == json!(event))
        .expect("local correction receipt must exist");
    assert_eq!(
        receipt["task_locals"],
        json!([
            {"local": 1, "id": "2"},
            {"local": 2, "id": "3"}
        ])
    );
    assert_v3_invalid(
        &wire,
        |value| {
            let locals = applied_receipt_mut(value, event)["task_locals"]
                .as_array_mut()
                .expect("task locals must be an array");
            locals[0]["id"] = json!("3");
            locals[1]["id"] = json!("2");
        },
        "does not match operation",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            applied_receipt_mut(value, event)["task_locals"][0]["id"] = json!("99");
        },
        "missing task",
    );
    assert_v3_invalid(
        &wire,
        |value| {
            applied_receipt_mut(value, event)["task_locals"] = json!([]);
        },
        "do not match its added tasks",
    );
}

#[test]
fn same_source_unchanged_revision_keeps_completed_task() {
    let store = setup_single_task("任务");
    let event = "same-revise";
    let proposal = Proposal {
        base: store.revision(),
        key: event.into(),
        changes: vec![
            Operation {
                source: event.into(),
                change: SetPhase(task(1), Phase::Completed),
            },
            Operation {
                source: event.into(),
                change: ReviseGoal {
                    goal: goal(1),
                    description: "目标".into(),
                    criteria: vec!["验收".into()],
                },
            },
        ],
    };
    let user = source(event, UserRequest);
    store
        .prepare_correction(&proposal, std::slice::from_ref(&user), 2)
        .expect("same-source unchanged revision must prepare")
        .confirm()
        .expect("same-source unchanged revision must confirm");
    let snapshot = verify_cold_restore(&store);
    assert_eq!(
        snapshot
            .tasks()
            .iter()
            .find(|task| task.id() == TaskIdData::new(1))
            .expect("task must exist")
            .phase(),
        Phase::Completed
    );
}

#[test]
fn same_source_changed_revision_still_invalidates_completed_task() {
    let store = setup_single_task("任务");
    let event = "same-revise-changed";
    let proposal = Proposal {
        base: store.revision(),
        key: event.into(),
        changes: vec![
            Operation {
                source: event.into(),
                change: SetPhase(task(1), Phase::Completed),
            },
            Operation {
                source: event.into(),
                change: ReviseGoal {
                    goal: goal(1),
                    description: "新目标".into(),
                    criteria: vec!["新验收".into()],
                },
            },
        ],
    };
    let user = source(event, UserRequest);
    store
        .prepare_correction(&proposal, std::slice::from_ref(&user), 2)
        .expect("same-source changed revision must prepare")
        .confirm()
        .expect("same-source changed revision must confirm");
    let snapshot = verify_cold_restore(&store);
    assert_eq!(
        snapshot
            .tasks()
            .iter()
            .find(|task| task.id() == TaskIdData::new(1))
            .expect("task must exist")
            .phase(),
        Phase::Pending
    );
}

#[test]
fn same_source_revision_of_another_goal_keeps_local_completion() {
    let store = setup_single_task("任务");
    let event = "same-goals";
    let proposal = Proposal {
        base: store.revision(),
        key: event.into(),
        changes: vec![
            Operation {
                source: event.into(),
                change: AddGoal {
                    local: 1,
                    description: "甲".into(),
                    criteria: vec!["甲验收".into()],
                },
            },
            Operation {
                source: event.into(),
                change: AddGoal {
                    local: 2,
                    description: "乙".into(),
                    criteria: vec!["乙验收".into()],
                },
            },
            Operation {
                source: event.into(),
                change: SetGoal(GoalRef::Local(1), Completed),
            },
            Operation {
                source: event.into(),
                change: ReviseGoal {
                    goal: GoalRef::Local(2),
                    description: "乙改".into(),
                    criteria: vec!["乙验收".into()],
                },
            },
        ],
    };
    let user = source(event, UserRequest);
    store
        .prepare_correction(&proposal, std::slice::from_ref(&user), 2)
        .expect("same-source multi-goal correction must prepare")
        .confirm()
        .expect("same-source multi-goal correction must confirm");
    let snapshot = verify_cold_restore(&store);
    assert_eq!(
        snapshot
            .tracking()
            .goal(GoalId(2))
            .expect("first new goal must exist")
            .status,
        Completed
    );
    assert_eq!(
        snapshot
            .tracking()
            .goal(GoalId(3))
            .expect("second new goal must exist")
            .status,
        Active
    );
}
