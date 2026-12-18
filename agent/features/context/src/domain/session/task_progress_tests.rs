use super::{TaskNotice, TaskProgress};
use crate::domain::session::{
    CanonicalSession, SessionCodec, SessionCommitPlan, SessionGenerationCodec,
    SessionGenerationManifest, SessionHistory, SessionMetadataMember, SessionStateMember,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use task::tracking::{Field, GoalId, GoalStatus, Phase, TrackingEvent};
use task::TaskIdData;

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
            },
            TaskNotice {
                through: 9,
                revision: 7,
                events: vec![TrackingEvent::GoalRevised(GoalId(19))],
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
            },
            TaskNotice {
                through: 4,
                revision: 2,
                events: vec![TrackingEvent::GoalCreated(GoalId(2))],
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
