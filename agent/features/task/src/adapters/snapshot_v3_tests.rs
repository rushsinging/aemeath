use crate::adapters::TaskSnapshotCodecError;
use crate::tracking::{Change::*, GoalStatus::*, SourceKind::*, *};
use crate::{
    TaskAccess, TaskIdData, TaskPersist, TaskRevisionData, TaskSnapshotData, TaskStatusData,
    TaskStore,
};
use crate::{TaskCreateSpecData, TaskPriorityData};
use serde_json::{json, Value};

mod integrity;

fn task(id: u64) -> TaskRef {
    TaskRef::Existing(TaskIdData::new(id))
}
fn goal(id: u64) -> GoalRef {
    GoalRef::Existing(GoalId(id))
}
fn source(event: &str, kind: SourceKind) -> Source {
    Source {
        event: event.into(),
        kind,
        summary: "回执".into(),
    }
}
fn step_same(store: &TaskStore, key: &str, changes: Vec<Change>, source: Source, now: u64) {
    let base = store.revision().get();
    let proposal = Proposal {
        base: TaskRevisionData::new(base),
        key: key.into(),
        changes: changes
            .into_iter()
            .map(|change| Operation {
                source: source.event.clone(),
                change,
            })
            .collect(),
    };
    store
        .prepare_tracking(&proposal, std::slice::from_ref(&source), now)
        .expect("tracking proposal must prepare")
        .confirm()
        .expect("tracking proposal must confirm");
}
fn step_correction(store: &TaskStore, key: &str, change: Change, source: Source, now: u64) {
    let base = store.revision().get();
    let proposal = Proposal {
        base: TaskRevisionData::new(base),
        key: key.into(),
        changes: vec![Operation {
            source: source.event.clone(),
            change,
        }],
    };
    store
        .prepare_correction(&proposal, std::slice::from_ref(&source), now)
        .expect("correction proposal must prepare")
        .confirm()
        .expect("correction proposal must confirm");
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

fn v2_bytes(
    revision: &str,
    tasks: &[String],
    next_task_id: &str,
    next_batch_id: &str,
    current_batch: Option<&str>,
    batches: &[String],
) -> Vec<u8> {
    let current = current_batch.map_or_else(|| "null".into(), |id| format!("\"{id}\""));
    format!(
        r#"{{"schema_version":2,"revision":"{revision}","tasks":[{tasks}],"next_task_id":"{next_task_id}","next_batch_id":"{next_batch_id}","current_batch":{current},"batches":[{batches}]}}"#,
        tasks = tasks.join(","),
        batches = batches.join(","),
    )
    .into_bytes()
}

#[allow(clippy::too_many_arguments)]
fn v2_task(
    id: &str,
    batch: &str,
    severity: &str,
    subject: &str,
    status: &str,
    created: u64,
    updated: u64,
    started: Option<u64>,
    completed: Option<u64>,
    blocked_by: &[&str],
) -> String {
    let started = started.map_or_else(|| "null".into(), |v| v.to_string());
    let completed = completed.map_or_else(|| "null".into(), |v| v.to_string());
    let blocked = blocked_by
        .iter()
        .map(|id| format!("\"{id}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"id":"{id}","batch":"{batch}","subject":"{subject}","description":"{severity}","active_form":null,"session_id":null,"tags":[],"blocked_by":[{blocked}],"status":"{status}","priority":"normal","created_at":{created},"updated_at":{updated},"started_at":{started},"completed_at":{completed}}}"#,
    )
}

fn v2_batch(id: &str, summary: Option<&str>, status: &str, created: u64) -> String {
    let summary = summary.map_or_else(|| "null".into(), |s| format!("\"{s}\""));
    format!(
        r#"{{"id":"{id}","summary":{summary},"status":"{status}","created_at":{created},"last_active_turn":0,"silence_turns":0}}"#,
    )
}

fn encode_value(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

fn decoded(bytes: &[u8]) -> TaskSnapshotData {
    TaskSnapshotData::decode(bytes).expect("snapshot must decode")
}

fn v3_value(snapshot: &TaskSnapshotData) -> Value {
    serde_json::from_slice(&snapshot.encode().expect("tracking snapshot must encode"))
        .expect("encoded snapshot must be JSON")
}

fn simple_completed_store() -> TaskStore {
    let store = TaskStore::new();
    step_same(
        &store,
        "req",
        vec![
            AddGoal {
                local: 1,
                description: "登录".into(),
                criteria: vec!["通过".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "修复".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        source("req", UserRequest),
        1,
    );
    step_same(
        &store,
        "verified",
        vec![SetPhase(task(1), Phase::Completed)],
        source(
            "verified",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: TaskRevisionData::new(1),
                criteria: vec!["通过".into()],
            },
        ),
        2,
    );
    store
}

#[test]
fn legacy_v2_decodes_into_deterministic_batch_goals_without_fabricating_evidence() {
    let bytes = v2_bytes(
        "7",
        &[
            v2_task("1", "1", "", "依赖方", "pending", 1, 1, None, None, &["2"]),
            v2_task("2", "1", "", "被依赖", "pending", 1, 1, None, None, &[]),
            v2_task(
                "3",
                "3",
                "",
                "历史已完成",
                "completed",
                10,
                20,
                Some(10),
                Some(20),
                &[],
            ),
        ],
        "4",
        "4",
        Some("1"),
        &[
            v2_batch("1", Some("旧批次"), "active", 1),
            v2_batch("3", None, "archived", 5),
        ],
    );
    let snapshot = decoded(&bytes);

    assert_eq!(
        snapshot
            .tasks()
            .iter()
            .map(|t| t.id().get())
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(snapshot.tasks()[0].blocked_by(), [TaskIdData::new(2)]);
    assert_eq!(snapshot.tasks()[2].status(), TaskStatusData::Completed);

    let tracking = snapshot.tracking();
    let goals: Vec<_> = tracking.goals().collect();
    assert_eq!(goals.len(), 2);
    assert_eq!(goals[0].id, GoalId(1));
    assert_eq!(goals[0].batch.get(), 1);
    assert_eq!(goals[0].description, "旧批次");
    assert!(goals[0].origin.starts_with("legacy_batch:"));
    assert!(goals[0].evidence.is_empty());
    assert!(goals[0].eligible_proofs.is_empty());
    assert_eq!(goals[1].id, GoalId(2));
    assert_eq!(goals[1].batch.get(), 3);
    assert!(!goals[1].description.trim().is_empty());
    assert!(goals[1].description.contains('3'));
    assert!(goals[1].evidence.is_empty());
    assert!(goals[1].eligible_proofs.is_empty());

    assert_eq!(tracking.task(TaskIdData::new(1)).unwrap().goal, GoalId(1));
    assert_eq!(tracking.task(TaskIdData::new(2)).unwrap().goal, GoalId(1));
    let historical = tracking.task(TaskIdData::new(3)).unwrap();
    assert_eq!(historical.goal, GoalId(2));
    assert!(historical.evidence.is_empty());
    assert!(historical.corrections.is_empty());
    assert_eq!(historical.merged_into, None);
    assert_eq!(tracking.focus(), None);
    assert_eq!(tracking.last_goal, 2);
    assert!(tracking.applied.is_empty());
    assert_eq!(snapshot.revision(), TaskRevisionData::new(7));

    snapshot
        .clone()
        .validate()
        .expect("legacy projection must validate");

    // Re-encoding a legacy V2 snapshot stays canonical V2 with no tracking
    // field and deterministic bytes.
    let encoded = snapshot.encode().expect("legacy snapshot must encode");
    let wire: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(wire["schema_version"], 2);
    assert!(wire.get("tracking").is_none());
    assert_eq!(decoded(&encoded), snapshot);
    assert_eq!(decoded(&encoded).encode().unwrap(), encoded);
}

#[test]
fn legacy_v1_completed_task_gets_group_without_fabricated_proof() {
    let legacy = br#"{
      "tasks": [
        {"id":"2","batch":1,"subject":"done","status":"completed","created_at":100,"updated_at":170}
      ],
      "next_id": 3,
      "current_batch": 1,
      "batches": [{"id":1,"summary":"legacy","status":"active","created_at":50,"last_active_turn":1,"silence_turns":0}]
    }"#;
    let snapshot = decoded(legacy);
    let goal = snapshot.tracking().goals().next().expect("legacy group");
    assert_eq!(goal.batch.get(), 1);
    assert!(goal.evidence.is_empty());
    assert!(goal.eligible_proofs.is_empty());
    assert!(snapshot
        .tracking()
        .task(TaskIdData::new(2))
        .unwrap()
        .evidence
        .is_empty());
    assert!(snapshot.tracking().legacy, "legacy flag must stay set");
    assert!(
        !snapshot.tracking().requires_v3(),
        "legacy projection must not require V3"
    );
    snapshot
        .clone()
        .validate()
        .expect("V1 legacy projection must validate");
    assert_eq!(v3_value(&snapshot)["schema_version"], 2);
}

#[test]
fn legacy_restore_is_read_only_and_classic_operations_keep_v2_output() {
    let bytes = v2_bytes(
        "0",
        &[
            v2_task("1", "1", "", "旧待办", "pending", 1, 1, None, None, &[]),
            v2_task(
                "2",
                "1",
                "",
                "旧完成",
                "completed",
                1,
                2,
                Some(1),
                Some(2),
                &[],
            ),
        ],
        "3",
        "2",
        Some("1"),
        &[v2_batch("1", Some("旧批次"), "active", 1)],
    );
    let snapshot = decoded(&bytes);
    snapshot.clone().validate().unwrap();
    let store = TaskStore::new();
    let prepared = store.prepare_restore(&snapshot).unwrap();
    store.commit_restore(prepared);

    let restored = store.tracking_snapshot();
    assert_eq!(restored.tracking().goals().count(), 1);
    assert!(restored
        .tracking()
        .goal(GoalId(1))
        .unwrap()
        .evidence
        .is_empty());
    assert!(restored
        .tracking()
        .task(TaskIdData::new(2))
        .unwrap()
        .evidence
        .is_empty());
    assert_eq!(store.revision(), TaskRevisionData::new(0));

    store
        .set_subject(TaskIdData::new(1), "经典改名".into(), 10)
        .expect("classic command must remain available after legacy restore");
    let created = store.create_task(task_spec("经典新增"), 11).unwrap();
    assert_eq!(created.value.id(), TaskIdData::new(3));

    let captured = store.capture_snapshot();
    let encoded = captured.encode().expect("classic state must still encode");
    let wire: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(wire["schema_version"], 2);
    assert!(wire.get("tracking").is_none());
    let round_trip = decoded(&encoded);
    assert_eq!(round_trip.tracking().goals().count(), 1);
    assert_eq!(round_trip.tracking().goals().next().unwrap().batch.get(), 1);
    round_trip.validate().unwrap();
}

fn build_complex_store() -> TaskStore {
    let store = TaskStore::new();
    step_same(
        &store,
        "req-1",
        vec![
            AddGoal {
                local: 1,
                description: "登录".into(),
                criteria: vec!["通过".into(), "超时".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "修复".into(),
                description: String::new(),
                criteria: vec!["通过".into()],
            },
            AddTask {
                local: 2,
                goal: GoalRef::Local(1),
                subject: "回归".into(),
                description: String::new(),
                criteria: vec!["超时".into()],
            },
            AddTask {
                local: 3,
                goal: GoalRef::Local(1),
                subject: "合并保留".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
            AddTask {
                local: 4,
                goal: GoalRef::Local(1),
                subject: "合并删除".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        source("req-1", UserRequest),
        100,
    );
    step_same(
        &store,
        "req-2",
        vec![
            AddGoal {
                local: 1,
                description: "性能".into(),
                criteria: vec!["基准".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "基线".into(),
                description: String::new(),
                criteria: vec!["基准".into()],
            },
        ],
        source("req-2", UserRequest),
        101,
    );
    step_same(
        &store,
        "model-focus",
        vec![Focus(goal(1))],
        source("model-focus", ModelReport),
        102,
    );
    step_same(
        &store,
        "user-pause",
        vec![SetGoal(goal(2), Paused)],
        source("user-pause", UserRequest),
        103,
    );
    step_correction(
        &store,
        "corr-goal",
        ReviseGoal {
            goal: goal(2),
            description: "性能稳定".into(),
            criteria: vec!["基准".into(), "稳定".into()],
        },
        source("user-revise-goal", UserRequest),
        104,
    );
    step_same(
        &store,
        "edit-3",
        vec![Rename(task(3), "合并保留改".into())],
        source("edit-3", EditSucceeded),
        105,
    );
    step_same(
        &store,
        "agent-4",
        vec![Describe(task(4), "待合并".into())],
        source("agent-4", AgentExited),
        106,
    );
    step_same(
        &store,
        "user-resume",
        vec![SetGoal(goal(2), Active)],
        source("user-resume", UserRequest),
        107,
    );
    step_same(
        &store,
        "exec-5",
        vec![SetPhase(task(5), Phase::InProgress)],
        source(
            "exec-5",
            ExecutionStarted(EvidenceTarget {
                goal: GoalId(2),
                task: TaskIdData::new(5),
                requirement: TaskRevisionData::new(5),
            }),
        ),
        108,
    );
    step_same(
        &store,
        "block-5",
        vec![SetPhase(task(5), Phase::Blocked)],
        source(
            "block-5",
            Blocker(EvidenceTarget {
                goal: GoalId(2),
                task: TaskIdData::new(5),
                requirement: TaskRevisionData::new(5),
            }),
        ),
        109,
    );
    step_same(
        &store,
        "model-5",
        vec![SetPhase(task(5), Phase::Pending)],
        source("model-5", ModelReport),
        110,
    );
    step_correction(
        &store,
        "user-corr-task",
        Rename(task(1), "手动修复".into()),
        source("user-corr-task", UserRequest),
        111,
    );
    step_same(
        &store,
        "verified-5",
        vec![SetPhase(task(5), Phase::Completed)],
        source(
            "verified-5",
            Verified {
                goal: GoalId(2),
                task: TaskIdData::new(5),
                requirement: TaskRevisionData::new(5),
                criteria: vec!["基准".into(), "稳定".into()],
            },
        ),
        112,
    );
    step_same(
        &store,
        "counter-5",
        vec![SetPhase(task(5), Phase::Pending)],
        source(
            "counter-5",
            Counterexample {
                goal: GoalId(2),
                task: TaskIdData::new(5),
                requirement: TaskRevisionData::new(5),
            },
        ),
        113,
    );
    step_same(
        &store,
        "verified-2",
        vec![SetPhase(task(2), Phase::Completed)],
        source(
            "verified-2",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(2),
                requirement: TaskRevisionData::new(1),
                criteria: vec!["超时".into()],
            },
        ),
        114,
    );
    step_same(
        &store,
        "exec-1",
        vec![SetPhase(task(1), Phase::InProgress)],
        source(
            "exec-1",
            ExecutionStarted(EvidenceTarget {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: TaskRevisionData::new(1),
            }),
        ),
        115,
    );
    step_same(
        &store,
        "verified-1",
        vec![SetPhase(task(1), Phase::Completed)],
        source(
            "verified-1",
            Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: TaskRevisionData::new(1),
                criteria: vec!["通过".into()],
            },
        ),
        116,
    );
    step_same(
        &store,
        "samework-3",
        vec![Merge {
            keep: task(3),
            remove: task(4),
        }],
        source(
            "samework-3",
            SameWork {
                keep: TaskIdData::new(3),
                remove: TaskIdData::new(4),
            },
        ),
        117,
    );
    step_same(
        &store,
        "user-pause-2",
        vec![SetGoal(goal(2), Paused)],
        source("user-pause-2", UserRequest),
        118,
    );
    store
}

#[test]
fn v3_round_trips_complex_multi_goal_tracking_state() {
    let store = build_complex_store();
    let snapshot = store.capture_snapshot();
    assert_eq!(snapshot.revision(), TaskRevisionData::new(19));

    // Every source category, correction, eligible proof, merge, receipt and focus
    // is present before encoding.
    let original = snapshot.tracking();
    let goal1 = original.goal(GoalId(1)).unwrap();
    assert_eq!(goal1.eligible_proofs.len(), 2);
    assert_eq!(
        goal1
            .eligible_proofs
            .get(&TaskIdData::new(1))
            .map(String::as_str),
        Some("verified-1")
    );
    assert_eq!(
        goal1
            .eligible_proofs
            .get(&TaskIdData::new(2))
            .map(String::as_str),
        Some("verified-2")
    );
    assert_eq!(goal1.batch.get(), 1);
    assert_eq!(original.focus(), Some(GoalId(1)));
    assert_eq!(original.last_goal, 2);
    assert!(original
        .goal(GoalId(2))
        .unwrap()
        .corrections
        .contains_key(&Field::Requirements));
    let task1 = original.task(TaskIdData::new(1)).unwrap();
    assert!(task1.corrections.contains_key(&Field::Subject));
    assert_eq!(task1.revision.get(), 17);
    assert_eq!(
        original.task(TaskIdData::new(4)).unwrap().merged_into,
        Some(TaskIdData::new(3))
    );
    assert_eq!(original.applied.len(), 19);

    let bytes = snapshot
        .encode()
        .expect("tracking snapshot must encode as V3");
    let wire: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(wire["schema_version"], 3);
    assert!(wire.get("tracking").is_some());

    let decoded = decoded(&bytes);
    assert_eq!(decoded.tasks(), snapshot.tasks(), "tasks differ");
    assert_eq!(decoded.batches(), snapshot.batches(), "batches differ");
    assert_eq!(
        decoded.tracking().goals,
        snapshot.tracking().goals,
        "goals differ"
    );
    assert_eq!(
        decoded.tracking().tasks,
        snapshot.tracking().tasks,
        "tracked differ"
    );
    assert_eq!(
        decoded.tracking().focus,
        snapshot.tracking().focus,
        "focus differs"
    );
    assert_eq!(
        decoded.tracking().last_goal,
        snapshot.tracking().last_goal,
        "last_goal differs"
    );
    assert_eq!(
        decoded.tracking().applied,
        snapshot.tracking().applied,
        "applied differs"
    );
    assert_eq!(decoded, snapshot);
    assert_eq!(
        decoded.encode().unwrap(),
        bytes,
        "V3 encoding must be deterministic"
    );
    decoded
        .clone()
        .validate()
        .expect("V3 snapshot must validate");

    let decoded_tracking = decoded.tracking();
    assert_eq!(
        decoded_tracking.goal(GoalId(1)).unwrap().eligible_proofs,
        goal1.eligible_proofs
    );
    assert_eq!(
        decoded_tracking.task(TaskIdData::new(1)).unwrap().evidence,
        task1.evidence
    );
    assert_eq!(
        decoded_tracking.applied.get("samework-3").unwrap().sources[0].kind,
        SameWork {
            keep: TaskIdData::new(3),
            remove: TaskIdData::new(4),
        }
    );
    assert!(
        decoded_tracking
            .applied
            .get("user-corr-task")
            .unwrap()
            .correction
    );

    // Both goal evidence and task evidence keep all source variants.
    let mut kinds = std::collections::BTreeSet::new();
    for goal in decoded_tracking.goals() {
        for entry in &goal.evidence {
            kinds.insert(source_kind_name(&entry.kind));
        }
    }
    for entry in decoded_tracking.tasks.values() {
        for source in &entry.evidence {
            kinds.insert(source_kind_name(&source.kind));
        }
    }
    for receipt in decoded_tracking.applied.values() {
        for source in &receipt.sources {
            kinds.insert(source_kind_name(&source.kind));
        }
    }
    assert_eq!(
        kinds,
        [
            "agent_exited",
            "blocker",
            "counterexample",
            "edit_succeeded",
            "execution_started",
            "model_report",
            "same_work",
            "user_request",
            "verified",
        ]
        .into_iter()
        .collect()
    );

    // Restoring reconstructs the exact snapshot and preserves read models.
    let fresh = TaskStore::new();
    let prepared = fresh
        .prepare_restore(&decoded)
        .expect("V3 restore must prepare");
    fresh.commit_restore(prepared);
    assert_eq!(fresh.collect_snapshot(), snapshot);
    assert_eq!(fresh.tracking_snapshot(), snapshot);
}

#[test]
fn v3_round_trip_preserves_blocked_and_cancelled_task_phases() {
    let store = TaskStore::new();
    step_same(
        &store,
        "req",
        vec![
            AddGoal {
                local: 1,
                description: "登录".into(),
                criteria: vec!["通过".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "阻塞".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
            AddTask {
                local: 2,
                goal: GoalRef::Local(1),
                subject: "取消".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        source("req", UserRequest),
        10,
    );
    step_same(
        &store,
        "exec",
        vec![SetPhase(task(1), Phase::InProgress)],
        source(
            "exec",
            ExecutionStarted(EvidenceTarget {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: TaskRevisionData::new(1),
            }),
        ),
        11,
    );
    step_same(
        &store,
        "block",
        vec![SetPhase(task(1), Phase::Blocked)],
        source(
            "block",
            Blocker(EvidenceTarget {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: TaskRevisionData::new(1),
            }),
        ),
        12,
    );
    step_same(
        &store,
        "cancel",
        vec![SetPhase(task(2), Phase::Cancelled)],
        source("cancel", UserRequest),
        13,
    );
    let snapshot = store.capture_snapshot();
    let phase = |snapshot: &TaskSnapshotData, id: u64| {
        snapshot
            .tasks()
            .iter()
            .find(|task| task.id() == TaskIdData::new(id))
            .unwrap()
            .phase()
    };
    assert_eq!(phase(&snapshot, 1), Phase::Blocked);
    assert_eq!(phase(&snapshot, 2), Phase::Cancelled);

    let bytes = snapshot
        .encode()
        .expect("tracking phases must encode as V3");
    let decoded_snapshot = decoded(&bytes);
    assert_eq!(phase(&decoded_snapshot, 1), Phase::Blocked);
    assert_eq!(phase(&decoded_snapshot, 2), Phase::Cancelled);
    assert_eq!(decoded_snapshot, snapshot);
    decoded_snapshot
        .validate()
        .expect("blocked/cancelled V3 must validate");

    // Unordered V3 collections decode into the same canonical byte order.
    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
    value["tracking"]["applied"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let unordered = encode_value(&value);
    assert_eq!(decoded(&unordered).encode().unwrap(), bytes);
}

fn source_kind_name(kind: &SourceKind) -> &'static str {
    match kind {
        UserRequest => "user_request",
        ModelReport => "model_report",
        EditSucceeded => "edit_succeeded",
        AgentExited => "agent_exited",
        ExecutionStarted(_) => "execution_started",
        Blocker(_) => "blocker",
        Verified { .. } => "verified",
        Counterexample { .. } => "counterexample",
        SameWork { .. } => "same_work",
    }
}

#[test]
fn first_real_tracking_change_after_legacy_restore_writes_v3_and_keeps_historical_tasks_unproven() {
    let bytes = v2_bytes(
        "0",
        &[
            v2_task("1", "1", "", "依赖方", "pending", 1, 1, None, None, &["2"]),
            v2_task(
                "2",
                "1",
                "",
                "历史完成",
                "completed",
                1,
                2,
                Some(1),
                Some(2),
                &[],
            ),
        ],
        "3",
        "2",
        Some("1"),
        &[v2_batch("1", Some("旧批次"), "active", 1)],
    );
    let store = TaskStore::new();
    let snapshot = decoded(&bytes);
    snapshot.clone().validate().unwrap();
    let prepared = store.prepare_restore(&snapshot).unwrap();
    store.commit_restore(prepared);
    store
        .set_subject(TaskIdData::new(1), "经典改名".into(), 10)
        .unwrap();
    let classic_created = store.create_task(task_spec("经典新增"), 11).unwrap().value;
    let classic_bytes = store.capture_snapshot().encode().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&classic_bytes).unwrap()["schema_version"],
        2
    );

    step_same(
        &store,
        "new-goal",
        vec![
            AddGoal {
                local: 1,
                description: "新增目标".into(),
                criteria: vec!["验收".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "新工作".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        source("new-goal", UserRequest),
        40,
    );

    let next = store.capture_snapshot();
    let encoded = next.encode().expect("first real change must write V3");
    let wire: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(wire["schema_version"], 3);
    let decoded = decoded(&encoded);
    decoded
        .clone()
        .validate()
        .expect("V3 after legacy migration must validate");
    let tracking = decoded.tracking();
    assert_eq!(tracking.goals().count(), 2);
    let legacy_goal = tracking.goal(GoalId(1)).unwrap();
    assert!(legacy_goal.origin.starts_with("legacy_batch:"));
    assert!(legacy_goal.evidence.is_empty());
    assert!(legacy_goal.eligible_proofs.is_empty());
    assert_eq!(legacy_goal.description, "旧批次");
    assert_eq!(tracking.task(TaskIdData::new(1)).unwrap().goal, GoalId(1));
    assert_eq!(tracking.task(TaskIdData::new(2)).unwrap().goal, GoalId(1));
    assert_eq!(tracking.task(classic_created.id()).unwrap().goal, GoalId(1));
    assert!(tracking
        .task(TaskIdData::new(2))
        .unwrap()
        .evidence
        .is_empty());
    assert_eq!(
        decoded
            .tasks()
            .iter()
            .find(|t| t.id() == TaskIdData::new(2))
            .unwrap()
            .status(),
        TaskStatusData::Completed
    );
    assert_eq!(tracking.goal(GoalId(2)).unwrap().description, "新增目标");
    assert_eq!(tracking.task(TaskIdData::new(4)).unwrap().goal, GoalId(2));
    assert_eq!(tracking.focus(), Some(GoalId(2)));
    assert_eq!(tracking.last_goal, 2);
    assert!(tracking.applied.contains_key("new-goal"));
}

#[test]
fn v3_decode_rejects_future_versions_malformed_ids_and_unknown_fields() {
    let snapshot = simple_completed_store().capture_snapshot();
    let base = v3_value(&snapshot);

    let mut future = base.clone();
    future["schema_version"] = json!(4);
    assert!(matches!(
        TaskSnapshotData::decode(&encode_value(&future)),
        Err(TaskSnapshotCodecError::UnsupportedFutureVersion { version: 4 })
    ));

    let mut missing_tracking = base.clone();
    missing_tracking.as_object_mut().unwrap().remove("tracking");
    assert!(matches!(
        TaskSnapshotData::decode(&encode_value(&missing_tracking)),
        Err(TaskSnapshotCodecError::InvalidJson(_))
    ));

    let mut unknown = base.clone();
    unknown["tracking"]["unknown"] = json!(true);
    assert!(matches!(
        TaskSnapshotData::decode(&encode_value(&unknown)),
        Err(TaskSnapshotCodecError::InvalidJson(_))
    ));

    let mut nested_unknown = base.clone();
    nested_unknown["tracking"]["goals"][0]["future"] = json!(1);
    assert!(matches!(
        TaskSnapshotData::decode(&encode_value(&nested_unknown)),
        Err(TaskSnapshotCodecError::InvalidJson(_))
    ));

    let mut numeric_id = base.clone();
    numeric_id["tracking"]["goals"][0]["id"] = json!(1);
    assert!(matches!(
        TaskSnapshotData::decode(&encode_value(&numeric_id)),
        Err(TaskSnapshotCodecError::InvalidIdRepresentation { .. })
    ));

    let mut bad_revision = base.clone();
    bad_revision["tracking"]["goals"][0]["revision"] = json!("01");
    assert!(matches!(
        TaskSnapshotData::decode(&encode_value(&bad_revision)),
        Err(TaskSnapshotCodecError::InvalidIdRepresentation { .. })
    ));

    let mut duplicate_goal = base.clone();
    let goal = duplicate_goal["tracking"]["goals"][0].clone();
    duplicate_goal["tracking"]["goals"]
        .as_array_mut()
        .unwrap()
        .push(goal);
    let error = TaskSnapshotData::decode(&encode_value(&duplicate_goal)).unwrap_err();
    assert!(
        matches!(error, TaskSnapshotCodecError::InvalidTracking { .. }),
        "unexpected: {error:?}"
    );

    let mut duplicate_task = base.clone();
    let tracked = duplicate_task["tracking"]["tracked_tasks"][0].clone();
    duplicate_task["tracking"]["tracked_tasks"]
        .as_array_mut()
        .unwrap()
        .push(tracked);
    let error = TaskSnapshotData::decode(&encode_value(&duplicate_task)).unwrap_err();
    assert!(
        matches!(error, TaskSnapshotCodecError::InvalidTracking { .. }),
        "unexpected: {error:?}"
    );
}

fn assert_v3_invalid(base: &Value, mutate: impl FnOnce(&mut Value), expected: &str) {
    let mut value = base.clone();
    mutate(&mut value);
    let snapshot = decoded(&encode_value(&value));
    let error = snapshot.validate().expect_err(expected);
    assert!(
        error.message().contains(expected),
        "expected message containing {expected:?}, got {:?}",
        error.message()
    );
}

#[test]
fn v3_validation_fails_closed_on_damaged_tracking_associations_revisions_and_receipts() {
    let snapshot = simple_completed_store().capture_snapshot();
    let base = v3_value(&snapshot);
    snapshot
        .clone()
        .validate()
        .expect("baseline V3 must validate");

    assert_v3_invalid(
        &base,
        |v| v["tracking"]["goals"][0]["batch"] = json!("99"),
        "missing batch",
    );
    assert_v3_invalid(
        &base,
        |v| {
            v["tracking"]["goals"][0]["eligible_proofs"] = json!([]);
            v["tracking"]["tracked_tasks"][0]["goal"] = json!("99");
        },
        "missing goal",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["tracked_tasks"][0]["task_id"] = json!("77"),
        "no tracked task",
    );
    assert_v3_invalid(&base, |v| v["tracking"]["focus"] = json!("99"), "focus");
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["last_goal"] = json!("0"),
        "last_goal",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["tracked_tasks"][0]["merged_into"] = json!("1"),
        "merged",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["goals"][0]["eligible_proofs"][0]["event"] = json!("fabricated"),
        "eligible proof",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["goals"][0]["eligible_proofs"][0]["task_id"] = json!("77"),
        "eligible proof",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["goals"][0]["revision"] = json!("999"),
        "exceeds snapshot revision",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["goals"][0]["requirement"] = json!("999"),
        "requirement",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["goals"][0]["revision"] = json!("0"),
        "revision",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["tracked_tasks"][0]["revision"] = json!("999"),
        "exceeds snapshot revision",
    );
    assert_v3_invalid(
        &base,
        |v| {
            v["tracking"]["goals"][0]["evidence"][0]["kind"] = json!({
                "type": "execution_started",
                "goal": "1",
                "task": "99",
                "requirement": "1",
            });
        },
        "missing task",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["applied"][0]["key"] = json!("other"),
        "key",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["applied"][0]["proposal"]["base"] = json!("2"),
        "base",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["applied"][0]["sources"][0]["event"] = json!("different"),
        "source",
    );
    assert_v3_invalid(
        &base,
        |v| v["tracking"]["applied"][0]["sources"] = json!([]),
        "sources",
    );
    assert_v3_invalid(
        &base,
        |v| {
            let task = &mut v["tasks"][0];
            task["status"] = json!("pending");
            task["phase"] = json!("pending");
            task["started_at"] = json!(null);
            task["completed_at"] = json!(null);
        },
        "eligible proof",
    );
}
