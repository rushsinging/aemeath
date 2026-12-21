use super::{TaskNotice, TaskProgress};
use crate::domain::session::{
    CanonicalSession, SessionCodec, SessionCommitPlan, SessionGenerationCodec,
    SessionGenerationManifest, SessionHistory, SessionMetadataMember, SessionStateMember,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use task::tracking::{
    Change, Field, GoalId, GoalRef, GoalStatus, Operation, Phase, Proposal, Reference, Source,
    SourceKind, TaskRef, TrackingEvent,
};
use task::{
    BatchCreateSpecData, TaskAccess, TaskCreateSpecData, TaskIdData, TaskPriorityData,
    TaskRevisionData, TaskSnapshotData, TaskStore,
};

fn all_event_variants() -> Vec<TrackingEvent> {
    vec![
        TrackingEvent::GoalCreated(GoalId(1)),
        TrackingEvent::GoalRevised(GoalId(2)),
        TrackingEvent::GoalStatusChanged(GoalId(3), GoalStatus::Active, GoalStatus::Completed),
        TrackingEvent::FocusChanged(GoalId(4)),
        TrackingEvent::TaskCreated(TaskIdData::new(5), GoalId(6)),
        TrackingEvent::TaskChanged(TaskIdData::new(7), Field::Subject),
        TrackingEvent::TaskStatusChanged(TaskIdData::new(8), Phase::Pending, Phase::InProgress),
        TrackingEvent::TaskReassigned(TaskIdData::new(9), GoalId(10)),
        TrackingEvent::TaskMerged {
            keep: TaskIdData::new(11),
            remove: TaskIdData::new(12),
        },
        TrackingEvent::DependencyAdded(TaskIdData::new(13), TaskIdData::new(14)),
        TrackingEvent::DependencyRemoved(TaskIdData::new(15), TaskIdData::new(16)),
        TrackingEvent::TaskUnlocked(TaskIdData::new(17), Field::Dependencies),
        TrackingEvent::GoalUnlocked(GoalId(18), Field::Requirements),
    ]
}

fn sample_progress() -> TaskProgress {
    TaskProgress {
        through: 9,
        consumed: ["fact-a", "fact-b"]
            .into_iter()
            .map(str::to_string)
            .collect::<BTreeSet<_>>(),
        acknowledged: 3,
        pending: vec![
            TaskNotice {
                through: 5,
                revision: 4,
                events: all_event_variants(),
                changes: None,
            },
            TaskNotice {
                through: 9,
                revision: 7,
                events: vec![TrackingEvent::GoalRevised(GoalId(19))],
                changes: None,
            },
        ],
    }
}

fn valid_progress_value() -> Value {
    json!({
        "through": 5,
        "consumed": ["fact-a"],
        "acknowledged": 1,
        "pending": [{
            "through": 2,
            "revision": 1,
            "events": [{"kind": "goal_created", "goal": 7}],
        }],
    })
}

#[test]
fn recording_an_input_is_atomic_and_only_business_changes_create_notices() {
    let mut progress = TaskProgress::default();
    let event = TrackingEvent::GoalCreated(GoalId(1));
    progress
        .record(1, &["a".into()], 1, std::slice::from_ref(&event))
        .unwrap();
    let saved = progress.clone();
    assert!(progress
        .record(3, &["b".into(), "a".into()], 2, &[event])
        .is_err());
    assert_eq!(progress, saved);
    progress.record(2, &["b".into()], 1, &[]).unwrap();
    assert_eq!(progress.pending, saved.pending);
    assert_eq!(progress.through, 2);
}

#[test]
fn task_progress_round_trips_every_tracking_event_variant() {
    let progress = sample_progress();

    let wire = serde_json::to_value(&progress).expect("serialize task progress");
    let decoded: TaskProgress = serde_json::from_value(wire).expect("deserialize task progress");

    assert_eq!(decoded, progress);
    assert_eq!(decoded.pending[0].events.len(), all_event_variants().len());
}

#[test]
fn task_progress_round_trips_every_status_phase_and_field_variant() {
    let mut events = Vec::new();
    for status in [
        GoalStatus::Active,
        GoalStatus::Paused,
        GoalStatus::Completed,
        GoalStatus::Cancelled,
    ] {
        events.push(TrackingEvent::GoalStatusChanged(GoalId(1), status, status));
    }
    for phase in [
        Phase::Pending,
        Phase::InProgress,
        Phase::Blocked,
        Phase::Paused,
        Phase::Completed,
        Phase::Cancelled,
        Phase::Deleted,
    ] {
        events.push(TrackingEvent::TaskStatusChanged(
            TaskIdData::new(1),
            phase,
            phase,
        ));
    }
    for field in [
        Field::Subject,
        Field::Description,
        Field::Status,
        Field::Owner,
        Field::Dependencies,
        Field::Requirements,
    ] {
        events.push(TrackingEvent::TaskChanged(TaskIdData::new(1), field));
    }
    let progress = TaskProgress {
        through: 1,
        consumed: BTreeSet::new(),
        acknowledged: 0,
        pending: vec![TaskNotice {
            through: 1,
            revision: 1,
            events,
            changes: None,
        }],
    };

    let decoded: TaskProgress =
        serde_json::from_value(serde_json::to_value(&progress).expect("serialize task progress"))
            .expect("deserialize task progress");

    assert_eq!(decoded, progress);
}

#[test]
fn task_progress_wire_uses_declared_field_names() {
    let wire = serde_json::to_value(sample_progress()).expect("serialize task progress");

    assert_eq!(wire["through"], json!(9));
    assert_eq!(wire["acknowledged"], json!(3));
    assert_eq!(wire["consumed"], json!(["fact-a", "fact-b"]));
    assert_eq!(wire["pending"][0]["through"], json!(5));
    assert_eq!(wire["pending"][0]["revision"], json!(4));
    assert_eq!(
        wire["pending"][0]["events"][8],
        json!({"kind": "task_merged", "keep": 11, "remove": 12})
    );
}

#[test]
fn task_progress_acknowledge_only_accepts_exact_pending_prefix() {
    let mut progress = TaskProgress {
        through: 5,
        consumed: BTreeSet::new(),
        acknowledged: 0,
        pending: vec![
            TaskNotice {
                through: 2,
                revision: 1,
                events: vec![TrackingEvent::GoalCreated(GoalId(1))],
                changes: None,
            },
            TaskNotice {
                through: 4,
                revision: 2,
                events: vec![TrackingEvent::GoalCreated(GoalId(2))],
                changes: None,
            },
        ],
    };

    assert!(progress.acknowledge(3).is_err());
    assert!(progress.acknowledge(6).is_err());
    assert_eq!(progress.acknowledge(0), Ok(false));
    assert_eq!(progress.acknowledge(2), Ok(true));
    assert_eq!(progress.acknowledged, 2);
    assert_eq!(progress.pending.len(), 1);
    assert_eq!(progress.pending[0].through, 4);

    assert_eq!(progress.acknowledge(2), Ok(false));
    assert!(progress.acknowledge(1).is_err());
    assert!(progress.acknowledge(3).is_err());
    assert_eq!(progress.acknowledge(4), Ok(true));
    assert_eq!(progress.acknowledged, 4);
    assert!(progress.pending.is_empty());

    assert_eq!(progress.acknowledge(4), Ok(false));
    assert!(progress.acknowledge(5).is_err());
    assert!(TaskProgress::default().acknowledge(1).is_err());
    assert_eq!(TaskProgress::default().acknowledge(0), Ok(false));
}

#[test]
fn task_progress_rejects_invalid_wire_data() {
    let valid: TaskProgress =
        serde_json::from_value(valid_progress_value()).expect("valid baseline");
    assert_eq!(valid.through, 5);

    let mut bad_cases = Vec::new();

    let mut value = valid_progress_value();
    value["acknowledged"] = json!(6);
    bad_cases.push(("acknowledged greater than through", value));

    let mut value = valid_progress_value();
    value["pending"] = json!([
        {"through": 4, "revision": 1, "events": [{"kind": "goal_created", "goal": 1}]},
        {"through": 2, "revision": 2, "events": [{"kind": "goal_created", "goal": 2}]},
    ]);
    bad_cases.push(("pending notices out of order", value));

    let mut value = valid_progress_value();
    value["pending"] = json!([
        {"through": 2, "revision": 1, "events": [{"kind": "goal_created", "goal": 1}]},
        {"through": 2, "revision": 2, "events": [{"kind": "goal_created", "goal": 2}]},
    ]);
    bad_cases.push(("duplicate pending notice through", value));

    let mut value = valid_progress_value();
    value["pending"] = json!([
        {"through": 6, "revision": 1, "events": [{"kind": "goal_created", "goal": 1}]},
    ]);
    bad_cases.push(("pending notice through past consumed", value));

    let mut value = valid_progress_value();
    value["acknowledged"] = json!(2);
    bad_cases.push(("pending notice already acknowledged", value));

    let mut value = valid_progress_value();
    value["pending"] = json!([
        {"through": 2, "revision": 1, "events": []},
    ]);
    bad_cases.push(("empty pending notice events", value));

    for key in ["", "   ", "bad\nkey", "bad\tkey"] {
        let mut value = valid_progress_value();
        value["consumed"] = json!([key]);
        bad_cases.push(("invalid consumed key", value));
    }

    let mut value = valid_progress_value();
    value["consumed"] = json!(["duplicate", "duplicate"]);
    bad_cases.push(("duplicate consumed key", value));

    let mut value = valid_progress_value();
    value["pending"][0]["revision"] = json!(0);
    bad_cases.push(("zero task revision", value));
    for next in [1, 2] {
        let mut value = serde_json::to_value(sample_progress()).unwrap();
        value["pending"][0]["revision"] = json!(2);
        value["pending"][1]["revision"] = json!(next);
        bad_cases.push(("task revision did not advance", value));
    }
    for through in [0, 1] {
        let mut value = serde_json::to_value(TaskProgress::default()).unwrap();
        value["through"] = json!(through);
        value["consumed"] = json!(["first", "second"]);
        bad_cases.push(("more consumed keys than positions", value));
    }

    let mut value = valid_progress_value();
    value["pending"][0]["events"] = json!([{"kind": "unknown_event"}]);
    bad_cases.push(("unknown event kind", value));

    let mut value = valid_progress_value();
    value["pending"][0]["events"] =
        json!([{"kind": "goal_created", "goal": 1, "unexpected": true}]);
    bad_cases.push(("unknown event field", value));

    let mut value = valid_progress_value();
    value["pending"][0]["events"] = json!([{"kind": "task_changed", "task": 1, "field": "bogus"}]);
    bad_cases.push(("unknown task field enum", value));

    let mut value = valid_progress_value();
    value["unexpected"] = json!(true);
    bad_cases.push(("unknown progress field", value));

    let mut value = valid_progress_value();
    value.as_object_mut().expect("object").remove("pending");
    bad_cases.push(("missing pending field", value));

    for (label, value) in bad_cases {
        let decoded = serde_json::from_value::<TaskProgress>(value);
        assert!(decoded.is_err(), "expected rejection for {label}");
    }

    let mut invalid = valid;
    invalid.acknowledged = 9;
    assert!(invalid.validate().is_err());
    assert!(serde_json::to_value(invalid).is_err());
}

fn session_with_progress(id: &str) -> CanonicalSession {
    let mut session = CanonicalSession::fixture(id);
    let tasks = task::wire_task();
    tasks
        .access()
        .create_batch(
            task::BatchCreateSpecData::try_new("batch".into()).unwrap(),
            1,
        )
        .unwrap();
    let snapshot = tasks.persist().collect_snapshot();
    let revision = snapshot.revision().get();
    session.capture_tasks(snapshot);
    session
        .task_progress
        .record(
            1,
            &["first".into()],
            revision,
            &[TrackingEvent::GoalCreated(GoalId(1))],
        )
        .unwrap();
    session
}

#[test]
fn checkpoint_rejects_notice_newer_than_tasks() {
    let session = session_with_progress("newer-notice");
    let generation =
        SessionGenerationCodec::encode_state(&SessionStateMember::from_session(&session)).unwrap();
    let envelope = SessionCodec::encode(&session).unwrap();
    for (bytes, is_generation) in [(generation, true), (envelope, false)] {
        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        value["task_progress"]["pending"][0]["revision"] =
            json!(session.task_snapshot().unwrap().revision().get() + 1);
        let damaged = serde_json::to_vec(&value).unwrap();
        if is_generation {
            assert!(SessionGenerationCodec::decode_state(&damaged).is_err());
        } else {
            assert!(crate::decode_session(&damaged).is_err());
        }
    }
}

#[test]
fn envelope_round_trips_task_progress_and_defaults_missing_field_to_empty() {
    let session = session_with_progress("task-progress-envelope");

    let bytes = SessionCodec::encode(&session).expect("encode envelope");
    let decoded = crate::decode_session(&bytes).expect("decode envelope");

    assert_eq!(decoded.session.task_progress, session.task_progress);
    assert!(!decoded.upgraded_from_legacy);

    let mut legacy_value: Value = serde_json::from_slice(&bytes).expect("parse envelope");
    legacy_value
        .as_object_mut()
        .expect("envelope object")
        .remove("task_progress");
    let legacy_bytes = serde_json::to_vec(&legacy_value).expect("encode legacy envelope");
    let legacy = crate::decode_session(&legacy_bytes).expect("decode legacy envelope");

    assert_eq!(legacy.session.task_progress, TaskProgress::default());

    let reencoded = SessionCodec::encode(&legacy.session).expect("re-encode legacy session");
    let reencoded_value: Value = serde_json::from_slice(&reencoded).expect("parse re-encoded");
    assert_eq!(reencoded_value, legacy_value);

    let mut bad_value: Value = serde_json::from_slice(&bytes).expect("parse progressed envelope");
    bad_value["task_progress"]["acknowledged"] = json!(99);
    assert!(crate::decode_session(&serde_json::to_vec(&bad_value).expect("encode bad")).is_err());

    let mut invalid = CanonicalSession::fixture("invalid-progress");
    invalid.task_progress.acknowledged = 1;
    assert!(SessionCodec::encode(&invalid).is_err());
}

#[test]
fn generation_state_round_trips_task_progress_and_defaults_legacy_state() {
    let session = session_with_progress("task-progress-state");

    let state = SessionStateMember::from_session(&session);
    let bytes = SessionGenerationCodec::encode_state(&state).expect("encode state");
    let decoded_state = SessionGenerationCodec::decode_state(&bytes).expect("decode state");
    let restored = decoded_state.into_session(
        SessionMetadataMember::from_session(&session),
        session.run_slices.clone(),
    );
    assert_eq!(restored.task_progress, session.task_progress);

    let mut legacy_value: Value = serde_json::from_slice(&bytes).expect("parse state");
    legacy_value
        .as_object_mut()
        .expect("state object")
        .remove("task_progress");
    let legacy_bytes = serde_json::to_vec(&legacy_value).expect("encode legacy state");
    let legacy_state =
        SessionGenerationCodec::decode_state(&legacy_bytes).expect("decode legacy state");
    let restored_legacy = legacy_state.clone().into_session(
        SessionMetadataMember::from_session(&session),
        SessionHistory::default(),
    );
    assert_eq!(restored_legacy.task_progress, TaskProgress::default());

    let reencoded = SessionGenerationCodec::encode_state(&legacy_state).expect("re-encode state");
    let reencoded_value: Value = serde_json::from_slice(&reencoded).expect("parse re-encoded");
    assert_eq!(reencoded_value, legacy_value);

    let mut bad_value: Value = serde_json::from_slice(&bytes).expect("parse state");
    bad_value["task_progress"]["pending"] = json!([
        {"through": 2, "revision": 1, "events": []},
    ]);
    let bad_bytes = serde_json::to_vec(&bad_value).expect("encode bad state");
    assert!(SessionGenerationCodec::decode_state(&bad_bytes).is_err());
}

#[test]
fn generation_plan_commits_task_progress_changes_in_full_and_incremental_paths() {
    let mut after = CanonicalSession::fixture("task-progress-plan");
    after.revision = 1;

    let initial = SessionCommitPlan::initial(&after).expect("initial plan");
    let state_member = initial
        .changed_members()
        .iter()
        .find(|member| member.name() == "session-state.json")
        .expect("initial state member");
    let initial_state =
        SessionGenerationCodec::decode_state(state_member.bytes()).expect("decode state");
    let restored = initial_state.into_session(
        SessionMetadataMember::from_session(&after),
        SessionHistory::default(),
    );
    assert_eq!(restored.task_progress, TaskProgress::default());

    let mut progressed = session_with_progress("task-progress-plan");
    progressed.revision = 2;
    let progressed_json = serde_json::to_value(&progressed).expect("serialize progressed session");
    assert!(progressed_json.get("task_progress").is_some());

    let changes = SessionCommitPlan::between(&after, &progressed).expect("incremental plan");
    let state_member = changes
        .changed_members()
        .iter()
        .find(|member| member.name() == "session-state.json")
        .expect("progress change rewrites state member");
    let state = SessionGenerationCodec::decode_state(state_member.bytes()).expect("decode state");
    let restored = state.into_session(
        SessionMetadataMember::from_session(&progressed),
        SessionHistory::default(),
    );
    assert_eq!(restored.task_progress, progressed.task_progress);

    let persisted_manifest =
        SessionGenerationManifest::new(after.id.clone(), after.revision, Vec::new())
            .expect("persisted manifest");
    let preserving = SessionCommitPlan::between_preserving_unloaded_steps(
        &after,
        &progressed,
        &persisted_manifest,
    )
    .expect("preserving incremental plan");
    let state_member = preserving
        .changed_members()
        .iter()
        .find(|member| member.name() == "session-state.json")
        .expect("progress change rewrites state member while preserving unloaded steps");
    let state = SessionGenerationCodec::decode_state(state_member.bytes()).expect("decode state");
    let restored = state.into_session(
        SessionMetadataMember::from_session(&progressed),
        SessionHistory::default(),
    );
    assert_eq!(restored.task_progress, progressed.task_progress);

    let mut metadata_only = progressed.clone();
    metadata_only.revision = 3;
    metadata_only.metadata.title = Some("metadata update".to_string());
    let changes = SessionCommitPlan::between(&progressed, &metadata_only).expect("metadata plan");
    assert!(changes
        .reused_members()
        .iter()
        .any(|name| name == "session-state.json"));
}

fn task_ref(id: u64) -> TaskRef {
    TaskRef::Existing(TaskIdData::new(id))
}

fn goal_ref(id: u64) -> GoalRef {
    GoalRef::Existing(GoalId(id))
}

fn tracking_source(key: &str, kind: SourceKind) -> Source {
    Source {
        event: key.into(),
        kind,
        summary: "证据原文 SECRET".into(),
    }
}

fn apply_with_authority(
    store: &TaskStore,
    key: &str,
    changes: Vec<Change>,
    kind: SourceKind,
    correction: bool,
) -> (TaskSnapshotData, TaskSnapshotData, Vec<TrackingEvent>) {
    let before = store.tracking_snapshot();
    let base = store.revision();
    let now = 100 + base.get() * 10;
    let proposal = Proposal {
        base,
        key: key.into(),
        changes: changes
            .into_iter()
            .map(|change| Operation {
                source: key.into(),
                change,
            })
            .collect(),
    };
    let catalog = [tracking_source(key, kind)];
    let prepared = if correction {
        store.prepare_correction(&proposal, &catalog, now)
    } else {
        store.prepare_tracking(&proposal, &catalog, now)
    }
    .expect("prepare tracking proposal");
    let events = prepared.confirm().expect("confirm tracking proposal");
    let after = store.tracking_snapshot();
    (before, after, events)
}

fn apply_changes(
    store: &TaskStore,
    key: &str,
    changes: Vec<Change>,
    kind: SourceKind,
) -> (TaskSnapshotData, TaskSnapshotData, Vec<TrackingEvent>) {
    apply_with_authority(store, key, changes, kind, false)
}

fn apply_correction(
    store: &TaskStore,
    key: &str,
    changes: Vec<Change>,
) -> (TaskSnapshotData, TaskSnapshotData, Vec<TrackingEvent>) {
    apply_with_authority(store, key, changes, SourceKind::UserRequest, true)
}

fn create_store_with_tasks(subjects: &[&str]) -> TaskStore {
    let store = TaskStore::new();
    let mut changes = vec![Change::AddGoal {
        local: 1,
        description: "目标一".into(),
        criteria: vec!["通过".into()],
    }];
    for (index, subject) in subjects.iter().enumerate() {
        changes.push(Change::AddTask {
            local: index as u32 + 1,
            goal: Reference::Local(1),
            subject: (*subject).into(),
            description: "任务描述".into(),
            criteria: Vec::new(),
        });
    }
    apply_changes(&store, "create", changes, SourceKind::UserRequest);
    store
}

fn record_capture(
    progress: &mut TaskProgress,
    through: u64,
    batch: &(TaskSnapshotData, TaskSnapshotData, Vec<TrackingEvent>),
) {
    assert!(!batch.2.is_empty(), "proposal must emit tracking events");
    let revision = batch.1.revision().get();
    progress
        .record(through, &[format!("input-{through}")], revision, &batch.2)
        .expect("record task progress");
    progress.capture_changes(Some(&batch.0), &batch.1);
}

#[test]
fn pending_net_diffs_collapse_back_to_original_and_merge_across_notices() {
    let store = create_store_with_tasks(&["运行测试"]);
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "rename-a",
        vec![Change::Rename(task_ref(1), "标题甲".into())],
        SourceKind::ModelReport,
    );
    record_capture(&mut progress, 1, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("title change");
    assert!(zh.contains("运行测试") && zh.contains("标题甲"), "{zh}");

    let batch = apply_changes(
        &store,
        "rename-b",
        vec![Change::Rename(task_ref(1), "标题乙".into())],
        SourceKind::ModelReport,
    );
    record_capture(&mut progress, 2, &batch);
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("net title change");
    assert!(
        en.contains("运行测试") && en.contains("标题乙") && !en.contains("标题甲"),
        "{en}"
    );

    let batch = apply_changes(
        &store,
        "rename-back",
        vec![Change::Rename(task_ref(1), "运行测试".into())],
        SourceKind::ModelReport,
    );
    record_capture(&mut progress, 3, &batch);
    assert_eq!(progress.pending.len(), 3);
    assert_eq!(
        progress.reminder_body(&store.tracking_snapshot(), "zh"),
        None
    );
    assert_eq!(
        progress.reminder_body(&store.tracking_snapshot(), "en"),
        None
    );

    let batch = apply_changes(
        &store,
        "rename-c",
        vec![Change::Rename(task_ref(1), "标题丙".into())],
        SourceKind::ModelReport,
    );
    record_capture(&mut progress, 4, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("collapsed net title change");
    assert!(
        zh.contains("运行测试")
            && zh.contains("标题丙")
            && !zh.contains("标题甲")
            && !zh.contains("标题乙"),
        "{zh}"
    );
}

#[test]
fn later_direct_tool_edits_drop_only_the_overwritten_field() {
    let store = create_store_with_tasks(&["运行测试"]);
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "rename-and-start",
        vec![
            Change::Rename(task_ref(1), "跟踪标题".into()),
            Change::SetPhase(task_ref(1), Phase::InProgress),
        ],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 1, &batch);

    store
        .set_subject(TaskIdData::new(1), "工具标题".into(), 500)
        .expect("traditional tool edit");
    let current = store.tracking_snapshot();
    let zh = progress
        .reminder_body(&current, "zh")
        .expect("status change must survive an overwritten title");
    assert!(!zh.contains("跟踪标题"), "{zh}");
    assert!(!zh.contains("工具标题"), "{zh}");
    assert!(zh.contains("状态") && zh.contains("进行中"), "{zh}");

    let en = progress
        .reminder_body(&current, "en")
        .expect("english status change");
    assert!(!en.contains("跟踪标题"), "{en}");
    assert!(
        en.contains("in progress") || en.contains("InProgress"),
        "{en}"
    );
}

#[test]
fn direct_tool_changes_never_enter_pending_net_diff() {
    let store = create_store_with_tasks(&["运行测试"]);
    let before = store.tracking_snapshot();
    store
        .set_description(TaskIdData::new(1), "工具直接改的描述".into(), 500)
        .expect("traditional tool edit");
    let after = store.tracking_snapshot();
    let mut progress = TaskProgress::default();
    let events = vec![TrackingEvent::TaskStatusChanged(
        TaskIdData::new(1),
        Phase::Pending,
        Phase::InProgress,
    )];
    progress
        .record(1, &["input-1".into()], after.revision().get(), &events)
        .expect("record");
    progress.capture_changes(Some(&before), &after);
    assert!(progress.pending[0]
        .changes
        .as_ref()
        .is_some_and(Vec::is_empty));
    assert_eq!(progress.reminder_body(&after, "zh"), None);
    assert_eq!(progress.reminder_body(&after, "en"), None);
}

#[test]
fn dependency_net_changes_and_removal_are_reported() {
    let store = create_store_with_tasks(&["阻塞者", "被阻塞"]);
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "depend",
        vec![Change::Depend(task_ref(1), task_ref(2))],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 1, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("dependency added");
    assert!(
        zh.contains("依赖") && zh.contains("新增") && zh.contains("#2"),
        "{zh}"
    );
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("dependency added en");
    assert!(
        en.contains("#2") && (en.contains("depend") || en.contains("block")),
        "{en}"
    );

    let batch = apply_changes(
        &store,
        "unlink",
        vec![Change::Unlink(task_ref(1), task_ref(2))],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 2, &batch);
    assert_eq!(
        progress.reminder_body(&store.tracking_snapshot(), "zh"),
        None
    );

    let store = create_store_with_tasks(&["阻塞者", "被阻塞"]);
    apply_changes(
        &store,
        "depend-setup",
        vec![Change::Depend(task_ref(1), task_ref(2))],
        SourceKind::UserRequest,
    );
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "unlink",
        vec![Change::Unlink(task_ref(1), task_ref(2))],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 1, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("dependency removed");
    assert!(zh.contains("移除") && zh.contains("#2"), "{zh}");
}

#[test]
fn goal_requirement_and_task_ownership_changes_are_reported() {
    let store = create_store_with_tasks(&["任务一"]);
    apply_changes(
        &store,
        "goal-two",
        vec![Change::AddGoal {
            local: 2,
            description: "目标二".into(),
            criteria: vec!["通过".into()],
        }],
        SourceKind::UserRequest,
    );
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "move",
        vec![Change::Reassign(task_ref(1), goal_ref(2))],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 1, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("reassignment");
    assert!(zh.contains("归属") && zh.contains("目标二"), "{zh}");

    let batch = apply_changes(
        &store,
        "revise",
        vec![Change::ReviseGoal {
            goal: goal_ref(1),
            description: "目标一更新".into(),
            criteria: vec!["通过".into(), "覆盖".into()],
        }],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 2, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("goal revision");
    assert!(zh.contains("目标要求") && zh.contains("目标一更新"), "{zh}");
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("goal revision en");
    assert!(
        en.to_lowercase().contains("goal") && en.contains("requirement"),
        "{en}"
    );
    assert!(en.contains("目标一更新"), "{en}");
}

#[test]
fn protection_unlocks_are_reported_for_task_and_goal() {
    let store = create_store_with_tasks(&["任务一"]);
    let protect = apply_correction(
        &store,
        "protect-task",
        vec![Change::Rename(task_ref(1), "用户标题".into())],
    );
    assert!(!protect.2.is_empty());
    let unlock = apply_correction(
        &store,
        "unlock-task",
        vec![Change::UnlockTask(task_ref(1), Field::Subject)],
    );
    let mut progress = TaskProgress::default();
    record_capture(&mut progress, 1, &unlock);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("task protection unlock");
    assert!(
        zh.contains("保护") || zh.contains("解锁") || zh.contains("解除"),
        "{zh}"
    );
    assert!(zh.contains("标题"), "{zh}");
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("task protection unlock en");
    assert!(en.contains("protect") || en.contains("unlock"), "{en}");

    let protect_goal = apply_correction(
        &store,
        "protect-goal",
        vec![Change::ReviseGoal {
            goal: goal_ref(1),
            description: "目标一修订".into(),
            criteria: vec!["通过".into(), "新增".into()],
        }],
    );
    assert!(!protect_goal.2.is_empty());
    let unlock_goal = apply_correction(
        &store,
        "unlock-goal",
        vec![Change::UnlockGoal(goal_ref(1), Field::Requirements)],
    );
    record_capture(&mut progress, 2, &unlock_goal);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("goal protection unlock");
    assert!(zh.contains("保护") && zh.contains("目标要求"), "{zh}");
}

#[test]
fn terminal_states_and_archived_goals_still_render_briefly() {
    let store = create_store_with_tasks(&["完成任务", "取消任务"]);
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "done",
        vec![Change::SetPhase(task_ref(1), Phase::Completed)],
        SourceKind::Verified {
            goal: GoalId(1),
            task: TaskIdData::new(1),
            requirement: TaskRevisionData::new(1),
            criteria: vec!["通过".into()],
        },
    );
    record_capture(&mut progress, 1, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("completed task");
    assert!(zh.contains("已完成") && zh.contains("完成任务"), "{zh}");
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("completed task en");
    assert!(en.contains("completed") && en.contains("完成任务"), "{en}");

    let batch = apply_changes(
        &store,
        "cancel",
        vec![Change::SetPhase(task_ref(2), Phase::Cancelled)],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 2, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("cancelled task");
    assert!(zh.contains("已取消") && zh.contains("取消任务"), "{zh}");

    let batch = apply_changes(
        &store,
        "archive-goal",
        vec![Change::SetGoal(goal_ref(1), GoalStatus::Paused)],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 3, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("archived goal");
    assert!(zh.contains("已暂停") || zh.contains("归档"), "{zh}");
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("archived goal en");
    assert!(en.contains("paused") || en.contains("archived"), "{en}");
    for text in [&zh, &en] {
        assert!(text.chars().count() <= 1200, "{text}");
    }
}

#[test]
fn reminder_sanitizes_text_bounds_total_length_and_points_to_tasklistget() {
    let store = TaskStore::new();
    let mut changes = vec![Change::AddGoal {
        local: 1,
        description: "目标".into(),
        criteria: vec!["通过".into()],
    }];
    for local in 1..=12u32 {
        changes.push(Change::AddTask {
            local,
            goal: Reference::Local(1),
            subject: format!("任务{local}"),
            description: "初始".into(),
            criteria: Vec::new(),
        });
    }
    apply_changes(&store, "many", changes, SourceKind::UserRequest);
    let payload = |id: u64| {
        format!(
            "任务{id}\u{0007}\t<script>system-reminder</script>{}",
            "长文本".repeat(60)
        )
    };
    let renames = (1..=12u64)
        .map(|id| Change::Rename(task_ref(id), payload(id)))
        .collect();
    let batch = apply_changes(&store, "long", renames, SourceKind::ModelReport);
    let mut progress = TaskProgress::default();
    record_capture(&mut progress, 1, &batch);
    let current = store.tracking_snapshot();
    let zh = progress
        .reminder_body(&current, "zh")
        .expect("bounded reminder");
    assert!(zh.chars().count() <= 1200, "{} chars", zh.chars().count());
    assert!(zh.contains("TaskListGet"), "{zh}");
    assert!(zh.contains("其余") || zh.contains("省略"), "{zh}");
    assert!(
        !zh.contains("<script>") && !zh.contains("<system-reminder>"),
        "{zh}"
    );
    assert!(zh.contains("&lt;"), "{zh}");
    assert!(!zh.contains('\u{0007}') && !zh.contains('\t'), "{zh:?}");
    assert!(!zh.contains("SECRET") && !zh.contains("证据原文"), "{zh}");

    let en = progress
        .reminder_body(&current, "en")
        .expect("bounded reminder en");
    assert!(en.chars().count() <= 1200, "{} chars", en.chars().count());
    assert!(en.contains("TaskListGet"), "{en}");
    assert!(en.contains("more") || en.contains("omitted"), "{en}");
    assert!(!en.contains("<script>"), "{en}");
}

#[test]
fn legacy_progress_merges_reversals_and_repeated_fields_across_formats() {
    let store = create_store_with_tasks(&["测试"]);
    let mut progress = TaskProgress::default();
    let paused = apply_changes(
        &store,
        "pause",
        vec![Change::SetGoal(goal_ref(1), GoalStatus::Paused)],
        SourceKind::UserRequest,
    );
    progress
        .record(1, &["pause".into()], paused.1.revision().get(), &paused.2)
        .unwrap();
    let resumed = apply_changes(
        &store,
        "resume",
        vec![Change::SetGoal(goal_ref(1), GoalStatus::Active)],
        SourceKind::UserRequest,
    );
    let mut mixed = progress.clone();
    record_capture(&mut mixed, 2, &resumed);
    progress
        .record(
            2,
            &["resume".into()],
            resumed.1.revision().get(),
            &resumed.2,
        )
        .unwrap();
    let current = store.tracking_snapshot();
    for p in [&progress, &mixed] {
        let restored: TaskProgress =
            serde_json::from_slice(&serde_json::to_vec(p).unwrap()).unwrap();
        assert_eq!(restored.reminder_body(&current, "zh"), None);
    }
    let mut old = TaskProgress::default();
    let id = TaskIdData::new(1);
    for (index, (from, to)) in [
        (Phase::Pending, Phase::InProgress),
        (Phase::InProgress, Phase::Pending),
    ]
    .into_iter()
    .enumerate()
    {
        let seq = index as u64 + 1;
        old.record(
            seq,
            &[seq.to_string()],
            seq,
            &[
                TrackingEvent::TaskChanged(id, Field::Subject),
                TrackingEvent::TaskStatusChanged(id, from, to),
            ],
        )
        .unwrap();
    }
    let (cursor, text) = old.delivery(&current, "en").unwrap();
    let text = text.unwrap();
    assert_eq!(text.matches("title updated").count(), 1, "{text}");
    assert!(!text.contains("pending"), "{text}");
    old.confirm_delivery(&cursor).unwrap();
    assert!(old.pending.is_empty());
}

#[test]
fn legacy_t5_notices_without_changes_recover_from_events_and_current_snapshot() {
    let store = create_store_with_tasks(&["运行测试"]);
    apply_changes(
        &store,
        "pause-goal",
        vec![Change::SetGoal(goal_ref(1), GoalStatus::Paused)],
        SourceKind::UserRequest,
    );
    let current = store.tracking_snapshot();
    let legacy: TaskProgress = serde_json::from_value(json!({
        "through": 2,
        "consumed": ["a", "b"],
        "acknowledged": 0,
        "pending": [{
            "through": 2,
            "revision": current.revision().get(),
            "events": [
                {"kind": "task_changed", "task": 1, "field": "subject"},
                {"kind": "goal_status_changed", "goal": 1, "from": "active", "to": "paused"}
            ]
        }]
    }))
    .expect("legacy notice must decode");
    assert!(legacy.pending[0].changes.is_none());
    let zh = legacy
        .reminder_body(&current, "zh")
        .expect("legacy zh fallback");
    assert!(zh.contains("运行测试"), "{zh}");
    assert!(zh.contains("已暂停") || zh.contains("归档"), "{zh}");
    let en = legacy
        .reminder_body(&current, "en")
        .expect("legacy en fallback");
    assert!(en.contains("运行测试"), "{en}");
    assert!(
        en.contains("paused") || en.contains("archived") || en.contains("active"),
        "{en}"
    );

    let missing: TaskProgress = serde_json::from_value(json!({
        "through": 1,
        "consumed": ["a"],
        "acknowledged": 0,
        "pending": [{
            "through": 1,
            "revision": current.revision().get(),
            "events": [{"kind": "task_changed", "task": 99, "field": "subject"}]
        }]
    }))
    .expect("legacy notice with missing entity");
    assert_eq!(missing.reminder_body(&current, "zh"), None);
    assert_eq!(missing.reminder_body(&current, "en"), None);
}

#[test]
fn notice_changes_round_trip_and_legacy_wire_defaults_are_validated() {
    let store = create_store_with_tasks(&["运行测试"]);
    let batch = apply_changes(
        &store,
        "rename",
        vec![Change::Rename(task_ref(1), "新标题".into())],
        SourceKind::ModelReport,
    );
    let mut progress = TaskProgress::default();
    record_capture(&mut progress, 1, &batch);
    assert!(progress.pending[0]
        .changes
        .as_ref()
        .is_some_and(|changes| !changes.is_empty()));

    let wire = serde_json::to_value(&progress).expect("serialize task progress");
    assert_eq!(wire["pending"][0]["changes"][0]["entity"], json!("task"));
    assert_eq!(wire["pending"][0]["changes"][0]["id"], json!(1));
    assert_eq!(
        wire["pending"][0]["changes"][0]["field"],
        json!("task_title")
    );
    assert_eq!(
        wire["pending"][0]["changes"][0]["before"],
        json!("运行测试")
    );
    assert_eq!(wire["pending"][0]["changes"][0]["after"], json!("新标题"));
    let decoded: TaskProgress =
        serde_json::from_value(wire).expect("deserialize task progress with changes");
    assert_eq!(decoded, progress);

    let mut legacy_value = serde_json::to_value(&progress).expect("serialize task progress");
    legacy_value["pending"][0]
        .as_object_mut()
        .expect("notice object")
        .remove("changes");
    let legacy: TaskProgress =
        serde_json::from_value(legacy_value).expect("legacy notice decodes without changes");
    assert!(legacy.pending[0].changes.is_none());

    let mut bad_field = serde_json::to_value(&progress).expect("serialize task progress");
    bad_field["pending"][0]["changes"][0]["field"] = json!("bogus_field");
    assert!(serde_json::from_value::<TaskProgress>(bad_field).is_err());

    let mut bad_entity = serde_json::to_value(&progress).expect("serialize task progress");
    bad_entity["pending"][0]["changes"][0]["entity"] = json!("goal");
    assert!(serde_json::from_value::<TaskProgress>(bad_entity).is_err());

    let mut unknown = serde_json::to_value(&progress).expect("serialize task progress");
    unknown["pending"][0]["changes"][0]["unexpected"] = json!(true);
    assert!(serde_json::from_value::<TaskProgress>(unknown).is_err());
}

#[test]
fn capture_without_previous_snapshot_treats_initial_snapshot_as_empty() {
    let store = TaskStore::new();
    let batch = apply_changes(
        &store,
        "first",
        vec![
            Change::AddGoal {
                local: 1,
                description: "初始目标".into(),
                criteria: vec!["通过".into()],
            },
            Change::AddTask {
                local: 1,
                goal: Reference::Local(1),
                subject: "初始任务".into(),
                description: "初始描述".into(),
                criteria: Vec::new(),
            },
        ],
        SourceKind::UserRequest,
    );
    let mut progress = TaskProgress::default();
    progress
        .record(1, &["first".into()], batch.1.revision().get(), &batch.2)
        .expect("record");
    progress.capture_changes(None, &batch.1);
    let zh = progress
        .reminder_body(&batch.1, "zh")
        .expect("created entities reminder");
    assert!(zh.contains("新增目标") && zh.contains("初始目标"), "{zh}");
    assert!(zh.contains("新增任务") && zh.contains("初始任务"), "{zh}");
    let en = progress
        .reminder_body(&batch.1, "en")
        .expect("created entities reminder en");
    assert!(en.contains("New goal") && en.contains("初始目标"), "{en}");
    assert!(en.contains("New task") && en.contains("初始任务"), "{en}");
}

fn create_multi_batch_store() -> TaskStore {
    let store = TaskStore::new();
    store
        .create_batch(
            BatchCreateSpecData::try_new("第一批".into()).expect("first batch spec"),
            1,
        )
        .expect("create first batch");
    store
        .create_task(
            TaskCreateSpecData::try_new(
                "任务一".into(),
                "描述".into(),
                None,
                TaskPriorityData::Normal,
            )
            .expect("first task spec"),
            2,
        )
        .expect("create first task");
    store
        .create_batch(
            BatchCreateSpecData::try_new("第二批".into()).expect("second batch spec"),
            3,
        )
        .expect("create second batch");
    for (index, subject) in ["任务二", "任务三"].into_iter().enumerate() {
        store
            .create_task(
                TaskCreateSpecData::try_new(
                    subject.into(),
                    "描述".into(),
                    None,
                    TaskPriorityData::Normal,
                )
                .expect("second task spec"),
                4 + index as u64,
            )
            .expect("create second-batch task");
    }
    let tasks = store.list();
    assert_eq!(
        tasks
            .iter()
            .map(|task| (task.id().get(), task.batch().get(), task.seq()))
            .collect::<Vec<_>>(),
        vec![(1, 1, 1), (2, 2, 1), (3, 2, 2)]
    );
    store
}

#[test]
fn multi_batch_created_and_updated_tasks_display_list_id_and_seq() {
    let store = create_multi_batch_store();
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "add-in-second-list",
        vec![
            Change::AddGoal {
                local: 1,
                description: "新增目标".into(),
                criteria: vec!["通过".into()],
            },
            Change::AddTask {
                local: 1,
                goal: Reference::Local(1),
                subject: "新增项".into(),
                description: "描述".into(),
                criteria: Vec::new(),
            },
        ],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 1, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("created multi-batch task");
    assert!(zh.contains("新增任务 #3（列表 #2）「新增项」"), "{zh}");
    assert!(!zh.contains("任务 #4"), "{zh}");
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("created multi-batch task en");
    assert!(en.contains("New task #3 (list #2) \"新增项\""), "{en}");
    assert!(!en.contains("Task #4"), "{en}");

    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "rename-second-list-first",
        vec![Change::Rename(task_ref(2), "首项改名".into())],
        SourceKind::ModelReport,
    );
    record_capture(&mut progress, 1, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("renamed multi-batch task");
    assert!(zh.contains("任务 #1（列表 #2）"), "{zh}");
    assert!(zh.contains("首项改名"), "{zh}");
    assert!(!zh.contains("任务 #2"), "{zh}");
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("renamed multi-batch task en");
    assert!(en.contains("Task #1 (list #2)"), "{en}");
    assert!(en.contains("首项改名"), "{en}");
    assert!(!en.contains("Task #2"), "{en}");
}

#[test]
fn multi_batch_dependencies_and_merges_resolve_list_id_and_seq() {
    let store = create_multi_batch_store();
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "depend-inside-active-list",
        vec![Change::Depend(task_ref(3), task_ref(2))],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 1, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("multi-batch dependency");
    assert!(zh.contains("任务 #2（列表 #2）"), "{zh}");
    assert!(zh.contains("依赖 新增 任务 #1（列表 #2）"), "{zh}");
    assert!(!zh.contains("任务 #3"), "{zh}");
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("multi-batch dependency en");
    assert!(en.contains("Task #2 (list #2)"), "{en}");
    assert!(en.contains("dependencies added task #1 (list #2)"), "{en}");
    assert!(!en.contains("Task #3"), "{en}");

    let store = create_multi_batch_store();
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "merge-second-list-tasks",
        vec![Change::Merge {
            keep: task_ref(2),
            remove: task_ref(3),
        }],
        SourceKind::SameWork {
            keep: TaskIdData::new(2),
            remove: TaskIdData::new(3),
        },
    );
    record_capture(&mut progress, 1, &batch);
    let zh = progress
        .reminder_body(&store.tracking_snapshot(), "zh")
        .expect("multi-batch merge");
    assert!(zh.contains("任务 #2（列表 #2）"), "{zh}");
    assert!(zh.contains("已合并至任务 #1（列表 #2）「任务二」"), "{zh}");
    assert!(!zh.contains("已合并至任务 #2"), "{zh}");
    assert!(!zh.contains("任务 #3"), "{zh}");
    let en = progress
        .reminder_body(&store.tracking_snapshot(), "en")
        .expect("multi-batch merge en");
    assert!(
        en.contains("merged into task #1 (list #2) \"任务二\""),
        "{en}"
    );
    assert!(!en.contains("Task #3"), "{en}");
}

#[test]
fn legacy_multi_batch_notices_display_list_id_and_hide_missing_entities() {
    let store = create_multi_batch_store();
    let current = store.tracking_snapshot();
    let legacy: TaskProgress = serde_json::from_value(json!({
        "through": 2,
        "consumed": ["a", "b"],
        "acknowledged": 0,
        "pending": [{
            "through": 2,
            "revision": current.revision().get(),
            "events": [
                {"kind": "task_created", "task": 2, "goal": 1},
                {"kind": "task_changed", "task": 2, "field": "subject"},
                {"kind": "dependency_added", "task": 3, "dependency": 1},
                {"kind": "task_merged", "keep": 2, "remove": 3}
            ]
        }]
    }))
    .expect("legacy multi-batch notice");
    assert!(legacy.pending[0].changes.is_none());
    let zh = legacy
        .reminder_body(&current, "zh")
        .expect("legacy multi-batch zh");
    assert!(zh.contains("新增任务 #1（列表 #2）「任务二」"), "{zh}");
    assert!(
        zh.contains("任务 #1（列表 #2）「任务二」标题已更新"),
        "{zh}"
    );
    assert!(
        zh.contains("任务 #2（列表 #2） 依赖新增 任务 #1（列表 #1）"),
        "{zh}"
    );
    assert!(
        zh.contains("任务 #2（列表 #2） 已合并至任务 #1（列表 #2）「任务二」"),
        "{zh}"
    );
    assert!(!zh.contains("#3"), "{zh}");
    let en = legacy
        .reminder_body(&current, "en")
        .expect("legacy multi-batch en");
    assert!(en.contains("New task #1 (list #2) \"任务二\""), "{en}");
    assert!(
        en.contains("Task #1 (list #2) \"任务二\" title updated"),
        "{en}"
    );
    assert!(
        en.contains("Task #2 (list #2) dependency added task #1 (list #1)"),
        "{en}"
    );
    assert!(
        en.contains("Task #2 (list #2) merged into task #1 (list #2) \"任务二\""),
        "{en}"
    );
    assert!(!en.contains("#3"), "{en}");

    let missing: TaskProgress = serde_json::from_value(json!({
        "through": 2,
        "consumed": ["a", "b"],
        "acknowledged": 0,
        "pending": [{
            "through": 2,
            "revision": current.revision().get(),
            "events": [
                {"kind": "dependency_added", "task": 2, "dependency": 99},
                {"kind": "task_merged", "keep": 99, "remove": 3}
            ]
        }]
    }))
    .expect("legacy notice with missing task references");
    let zh = missing
        .reminder_body(&current, "zh")
        .expect("legacy missing references zh");
    assert!(zh.contains("任务 #1（列表 #2） 依赖新增 未知任务"), "{zh}");
    assert!(zh.contains("任务 #2（列表 #2） 已合并至未知任务"), "{zh}");
    assert!(!zh.contains("#99"), "{zh}");
    let en = missing
        .reminder_body(&current, "en")
        .expect("legacy missing references en");
    assert!(
        en.contains("Task #1 (list #2) dependency added unknown task"),
        "{en}"
    );
    assert!(
        en.contains("Task #2 (list #2) merged into unknown task"),
        "{en}"
    );
    assert!(!en.contains("#99"), "{en}");
}

#[test]
fn deferred_fields_survive_confirmation_and_round_trips_in_both_languages() {
    let store = create_store_with_tasks(&["初始任务"]);
    let old_title = "旧标题内容".repeat(16);
    let old_description = "旧描述内容".repeat(16);
    apply_changes(
        &store,
        "seed-long-values",
        vec![
            Change::Rename(task_ref(1), old_title),
            Change::Describe(task_ref(1), old_description),
        ],
        SourceKind::UserRequest,
    );
    let new_title = "新标题内容".repeat(16);
    let new_description = "新描述内容".repeat(16);
    let batch = apply_changes(
        &store,
        "update-title-and-description",
        vec![
            Change::Rename(task_ref(1), new_title.clone()),
            Change::Describe(task_ref(1), new_description.clone()),
        ],
        SourceKind::ModelReport,
    );
    let current = store.tracking_snapshot();
    let mut initial = TaskProgress::default();
    record_capture(&mut initial, 1, &batch);
    for (language, title_label, description_label) in
        [("zh", "标题", "描述"), ("en", "title", "description")]
    {
        let mut progress = initial.clone();
        let (cursor, body) = progress.delivery(&current, language).expect("delivery");
        let body = body.expect("first batch body");
        assert!(body.contains(title_label), "{language}: {body}");
        assert!(body.contains(&new_title), "{language}: {body}");
        assert!(!body.contains(&new_description), "{language}: {body}");
        let restored: TaskProgress =
            serde_json::from_slice(&serde_json::to_vec(&progress).expect("serialize"))
                .expect("restore deferred cursor state");
        progress = restored;
        progress
            .confirm_delivery(&cursor)
            .expect("confirm first batch");
        assert!(
            !progress.pending.is_empty(),
            "{language}: deferred field kept"
        );
        let (cursor, body) = progress.delivery(&current, language).expect("redelivery");
        let body = body.expect("deferred field body");
        assert!(body.contains(description_label), "{language}: {body}");
        assert!(body.contains(&new_description), "{language}: {body}");
        progress
            .confirm_delivery(&cursor)
            .expect("confirm second batch");
        assert!(progress.pending.is_empty(), "{language}: all delivered");
    }
}

#[test]
fn escaped_long_title_still_delivers_terminal_cancellation_in_both_languages() {
    let title = "&".repeat(60);
    let store = create_store_with_tasks(&[title.as_str()]);
    let mut progress = TaskProgress::default();
    let batch = apply_changes(
        &store,
        "cancel-with-escaped-title",
        vec![Change::SetPhase(task_ref(1), Phase::Cancelled)],
        SourceKind::UserRequest,
    );
    record_capture(&mut progress, 1, &batch);
    let current = store.tracking_snapshot();
    for (language, expected) in [("zh", "已取消"), ("en", "cancelled")] {
        let mut cloned = progress.clone();
        let (cursor, delivered) = cloned.delivery(&current, language).expect("delivery");
        let body = delivered.expect("terminal cancellation body");
        assert!(body.contains(expected), "{language}: {body}");
        assert!(body.contains("&amp;"), "{language}: {body}");
        assert!(
            body.chars().count() <= 720,
            "{language}: {} chars",
            body.chars().count()
        );
        cloned
            .confirm_delivery(&cursor)
            .expect("confirm cancellation");
        assert!(cloned.pending.is_empty(), "{language}");
    }

    let store = create_store_with_tasks(&[title.as_str()]);
    let new_title = "标题内容".repeat(20);
    let new_description = "描述内容".repeat(20);
    let batch = apply_changes(
        &store,
        "cancel-and-edit",
        vec![
            Change::Rename(task_ref(1), new_title),
            Change::Describe(task_ref(1), new_description),
            Change::SetPhase(task_ref(1), Phase::Cancelled),
        ],
        SourceKind::UserRequest,
    );
    let current = store.tracking_snapshot();
    let mut initial = TaskProgress::default();
    record_capture(&mut initial, 1, &batch);
    for (language, expected) in [("zh", "已取消"), ("en", "cancelled")] {
        let mut progress = initial.clone();
        let (cursor, body) = progress.delivery(&current, language).expect("delivery");
        let body = body.expect("combined cancellation body");
        assert!(body.contains(expected), "{language}: {body}");
        assert!(
            body.chars().count() <= 720,
            "{language}: {} chars",
            body.chars().count()
        );
        progress
            .confirm_delivery(&cursor)
            .expect("confirm combined cancellation");
        let mut batches = 0usize;
        while !progress.pending.is_empty() {
            let (cursor, body) = progress.delivery(&current, language).expect("redelivery");
            body.expect("each deferred batch advances a field");
            progress
                .confirm_delivery(&cursor)
                .expect("confirm deferred batch");
            batches += 1;
            assert!(batches < 10, "{language}: deferred delivery stalled");
        }
    }
}

#[test]
fn whole_entity_deferral_keeps_every_field_and_each_batch_advances() {
    let store = create_store_with_tasks(&["任务一", "任务二", "任务三"]);
    let old = "旧".repeat(80);
    apply_changes(
        &store,
        "seed-long-values",
        vec![
            Change::Rename(task_ref(1), old.clone()),
            Change::Rename(task_ref(2), old.clone()),
            Change::Rename(task_ref(3), old.clone()),
            Change::Describe(task_ref(3), old),
        ],
        SourceKind::UserRequest,
    );
    let title_one = "甲".repeat(80);
    let title_two = "乙".repeat(80);
    let title_three = "丙".repeat(80);
    let description_three = "丁".repeat(80);
    let batch = apply_changes(
        &store,
        "defer-third-entity",
        vec![
            Change::Rename(task_ref(1), title_one.clone()),
            Change::Rename(task_ref(2), title_two.clone()),
            Change::Rename(task_ref(3), title_three.clone()),
            Change::Describe(task_ref(3), description_three.clone()),
        ],
        SourceKind::ModelReport,
    );
    let mut progress = TaskProgress::default();
    record_capture(&mut progress, 1, &batch);
    let current = store.tracking_snapshot();

    let (cursor, body) = progress.delivery(&current, "zh").expect("delivery");
    let body = body.expect("first batch body");
    assert!(
        body.contains(&title_one) && body.contains(&title_two),
        "{body}"
    );
    assert!(!body.contains(&title_three), "{body}");
    progress
        .confirm_delivery(&cursor)
        .expect("confirm first batch");
    let deferred_fields: Vec<_> = progress
        .pending
        .iter()
        .flat_map(|notice| notice.changes.iter().flatten().map(|change| change.field))
        .collect();
    assert!(
        deferred_fields.contains(&super::TaskNoticeField::TaskTitle),
        "{deferred_fields:?}"
    );
    assert!(
        deferred_fields.contains(&super::TaskNoticeField::TaskDescription),
        "{deferred_fields:?}"
    );

    let (cursor, body) = progress.delivery(&current, "zh").expect("redelivery");
    let body = body.expect("second batch body");
    assert!(body.contains(&title_three), "{body}");
    assert!(!body.contains(&description_three), "{body}");
    progress
        .confirm_delivery(&cursor)
        .expect("confirm second batch");

    let (cursor, body) = progress.delivery(&current, "zh").expect("redelivery");
    let body = body.expect("third batch body");
    assert!(body.contains(&description_three), "{body}");
    progress
        .confirm_delivery(&cursor)
        .expect("confirm third batch");
    assert!(progress.pending.is_empty());
}
