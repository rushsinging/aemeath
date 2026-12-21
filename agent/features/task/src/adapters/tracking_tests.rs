use crate::tracking::{Change::*, GoalStatus::*, SourceKind::*, *};
use crate::{TaskAccess, TaskIdData, TaskPersist, TaskRevisionData, TaskStatusData, TaskStore};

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
fn proposal(base: u64, key: &str, changes: Vec<Change>) -> Proposal {
    Proposal {
        base: TaskRevisionData::new(base),
        key: key.into(),
        changes: changes
            .into_iter()
            .map(|change| Operation {
                source: key.into(),
                change,
            })
            .collect(),
    }
}
fn apply(
    store: &TaskStore,
    base: u64,
    key: &str,
    changes: Vec<Change>,
    kind: SourceKind,
) -> Result<Vec<TrackingEvent>, Reject> {
    let request = proposal(base, key, changes);
    let evidence = [source(key, kind)];
    let pending = store.prepare_tracking(&request, &evidence, base + 10)?;
    pending.confirm()
}
fn create(label: &str) -> Vec<Change> {
    vec![
        AddGoal {
            local: 1,
            description: label.into(),
            criteria: vec!["通过".into()],
        },
        AddTask {
            local: 1,
            goal: GoalRef::Local(1),
            subject: "运行测试".into(),
            description: label.into(),
            criteria: Vec::new(),
        },
    ]
}
fn setup() -> TaskStore {
    let store = TaskStore::new();
    apply(&store, 0, "a", create("登录"), UserRequest).unwrap();
    store
}
fn verified(id: u64, revision: u64) -> SourceKind {
    Verified {
        goal: GoalId(id),
        task: TaskIdData::new(id),
        requirement: TaskRevisionData::new(revision),
        criteria: vec!["通过".into()],
    }
}
fn complete(id: u64) -> Change {
    SetPhase(task(id), Phase::Completed)
}

#[test]
fn same_titles_insert_focus_pause_resume_reopen_and_cancel() {
    let store = setup();
    apply(&store, 1, "b", create("性能"), UserRequest).unwrap();
    let before = store.capture_snapshot();
    assert_eq!(before.tasks().len(), 2);
    assert_eq!(before.tasks()[0].subject(), before.tasks()[1].subject());
    assert_eq!(before.tasks()[0].batch(), before.tasks()[1].batch());
    assert_ne!(
        before.tracking().task(TaskIdData::new(1)).unwrap().goal,
        before.tracking().task(TaskIdData::new(2)).unwrap().goal
    );
    apply(
        &store,
        2,
        "focus",
        vec![Focus(goal(1)), SetGoal(goal(2), Paused)],
        UserRequest,
    )
    .unwrap();
    assert_eq!(store.capture_snapshot().tracking().focus(), Some(GoalId(1)));
    assert!(apply(&store, 3, "frozen", vec![complete(2)], verified(2, 2)).is_err());
    apply(
        &store,
        3,
        "pass",
        vec![complete(1), SetGoal(goal(1), Completed)],
        verified(1, 1),
    )
    .unwrap();
    let done = store.capture_snapshot();
    assert_eq!(done.revision().get(), 4);
    assert_eq!(done.tasks()[0].phase(), Phase::Completed);
    assert_eq!(done.tasks()[1].phase(), Phase::Pending);
    assert_eq!(done.tracking().goal(GoalId(2)).unwrap().status, Paused);
    apply(
        &store,
        4,
        "resume",
        vec![SetGoal(goal(2), Active)],
        UserRequest,
    )
    .unwrap();
    apply(
        &store,
        5,
        "new-failure",
        vec![SetPhase(task(1), Phase::Pending)],
        Counterexample {
            goal: GoalId(1),
            task: TaskIdData::new(1),
            requirement: TaskRevisionData::new(1),
        },
    )
    .unwrap();
    apply(
        &store,
        6,
        "cancel",
        vec![SetPhase(task(2), Phase::Cancelled)],
        UserRequest,
    )
    .unwrap();
    let reopened = store.capture_snapshot();
    assert_eq!(reopened.tracking().goal(GoalId(1)).unwrap().status, Active);
    assert_eq!(
        reopened.tasks()[0].started_at(),
        done.tasks()[0].started_at()
    );
    assert_eq!(reopened.tasks()[0].completed_at(), None);
    assert_eq!(reopened.tasks()[1].phase(), Phase::Cancelled);
    assert_eq!(reopened.tasks().len(), 2);
    assert_eq!(
        reopened
            .tracking()
            .task(TaskIdData::new(1))
            .unwrap()
            .revision
            .get(),
        6
    );
    assert_eq!(
        store
            .batch_snapshot(reopened.current_batch().unwrap())
            .unwrap()
            .stats()
            .total,
        1
    );
    assert_eq!(
        reopened.clone().prepare().unwrap().candidate(),
        &store.state_snapshot()
    );
}

#[test]
fn replay_is_silent_and_invalid_tail_rolls_back_the_whole_proposal() {
    let store = setup();
    apply(&store, 1, "b", create("性能"), UserRequest).unwrap();
    let before = store.state_snapshot();
    assert!(apply(&store, 0, "a", create("登录"), UserRequest)
        .unwrap()
        .is_empty());
    let cases = [
        (0, "a", create("别的内容"), UserRequest),
        (1, "stale", create("过期"), UserRequest),
        (2, "missing", vec![Focus(GoalRef::Local(5))], UserRequest),
        (
            2,
            "guess",
            vec![SetPhase(task(3), Phase::InProgress)],
            UserRequest,
        ),
        (
            2,
            "cross",
            vec![Merge {
                keep: task(1),
                remove: task(2),
            }],
            SameWork {
                keep: TaskIdData::new(1),
                remove: TaskIdData::new(2),
            },
        ),
        (
            2,
            "cycle",
            vec![Depend(task(1), task(2)), Depend(task(2), task(1))],
            UserRequest,
        ),
        (2, "edit", vec![complete(1)], EditSucceeded),
        (2, "model", vec![complete(1)], ModelReport),
        (2, "agent", vec![complete(1)], AgentExited),
        (2, "foreign", vec![complete(1)], verified(2, 2)),
        (2, "superseded", vec![complete(1)], verified(1, 2)),
    ];
    for (base, key, mut changes, kind) in cases {
        if base == 2 {
            changes.insert(
                0,
                AddTask {
                    local: 8,
                    goal: goal(1),
                    subject: "回滚".into(),
                    description: String::new(),
                    criteria: Vec::new(),
                },
            );
        }
        assert!(apply(&store, base, key, changes, kind).is_err(), "{key}");
        assert_eq!(store.state_snapshot(), before, "{key}");
    }
}

#[test]
fn indirect_merge_rewiring_cannot_backdate_a_newer_neighbour() {
    let store = setup();
    let add = |local| AddTask {
        local,
        goal: goal(1),
        subject: "测试".into(),
        description: String::new(),
        criteria: vec![],
    };
    apply(
        &store,
        1,
        "more",
        vec![add(2), add(3), Depend(TaskRef::Local(3), TaskRef::Local(2))],
        UserRequest,
    )
    .unwrap();
    store
        .prepare_tracking(
            &proposal(2, "later", vec![Rename(task(3), "更新".into())]),
            &[source("later", ModelReport)],
            50,
        )
        .unwrap()
        .confirm()
        .unwrap();
    let before = store.state_snapshot();
    assert_eq!(
        apply(
            &store,
            3,
            "merge",
            vec![Merge {
                keep: task(1),
                remove: task(2)
            }],
            SameWork {
                keep: TaskIdData::new(1),
                remove: TaskIdData::new(2)
            }
        ),
        Err(Reject::Content)
    );
    assert_eq!(store.state_snapshot(), before);
}

#[test]
fn equal_revision_restore_invalidates_candidate_and_clear_preserves_allocators() {
    let store = setup();
    let pending = store
        .prepare_tracking(
            &proposal(1, "auto", vec![Rename(task(1), "自动".into())]),
            &[source("auto", ModelReport)],
            11,
        )
        .unwrap();
    let other = TaskStore::new();
    apply(&other, 0, "other", create("换会话"), UserRequest).unwrap();
    let snapshot = other.collect_snapshot();
    let encoded = snapshot.encode().expect("V3 tracking snapshot must encode");
    let wire: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(wire["schema_version"], 3);
    crate::TaskSnapshotData::decode(&encoded)
        .expect("V3 tracking snapshot must decode")
        .validate()
        .expect("V3 tracking snapshot must validate");
    store.commit_restore(store.prepare_restore(&snapshot).unwrap());
    assert_eq!(pending.confirm(), Err(Reject::Stale));
    assert_eq!(store.collect_snapshot(), snapshot);
    store.clear().unwrap();
    apply(&store, 2, "other", create("重建"), UserRequest).unwrap();
    let next = store.collect_snapshot();
    assert_eq!(next.tracking().focus(), Some(GoalId(2)));
    assert_eq!(next.tasks()[0].id(), TaskIdData::new(2));
    assert_eq!(next.tracking().goals().count(), 1);
}

#[test]
fn corrections_can_only_be_released_by_user_and_missing_sources_reject_the_whole_draft() {
    let store = setup();
    let edit = proposal(1, "user", vec![Rename(task(1), "手动".into())]);
    store
        .prepare_correction(&edit, &[source("user", UserRequest)], 11)
        .unwrap()
        .confirm()
        .unwrap();
    let before = store.state_snapshot();
    let unlock = UnlockTask(task(1), Field::Subject);
    assert_eq!(
        apply(&store, 2, "auto", vec![unlock.clone()], UserRequest),
        Err(Reject::Protected)
    );
    let mut changes = proposal(2, "release", vec![unlock, Rename(task(1), "新名称".into())]);
    changes.changes[1].source = "absent".into();
    let catalog = [source("release", UserRequest)];
    assert!(matches!(
        store.prepare_correction(&changes, &catalog, 12),
        Err(Reject::Evidence)
    ));
    assert_eq!(store.state_snapshot(), before);
    changes.changes.pop();
    store
        .prepare_correction(&changes, &catalog, 12)
        .unwrap()
        .confirm()
        .unwrap();
    apply(
        &store,
        3,
        "auto",
        vec![Rename(task(1), "新名称".into())],
        ModelReport,
    )
    .unwrap();
    assert_eq!(store.get(TaskIdData::new(1)).unwrap().subject(), "新名称");
}

#[test]
fn correction_wins_against_prepared_and_rebased_results_and_noop_is_silent() {
    let store = setup();
    let pending = store
        .prepare_tracking(
            &proposal(1, "auto", vec![Rename(task(1), "自动".into())]),
            &[source("auto", ModelReport)],
            11,
        )
        .unwrap();
    let original = store.capture_snapshot();
    assert_eq!(original.tasks()[0].subject(), "运行测试");
    let edit = proposal(1, "manual", vec![Rename(task(1), "用户改名".into())]);
    store
        .prepare_correction(&edit, &[source("manual", UserRequest)], 12)
        .unwrap()
        .confirm()
        .unwrap();
    let corrected = store.capture_snapshot();
    assert_eq!(corrected.revision().get(), 2);
    assert_eq!(corrected.tasks()[0].subject(), "用户改名");
    assert!(pending.confirm().is_err());
    assert!(apply(
        &store,
        2,
        "overwrite",
        vec![Rename(task(1), "自动".into())],
        ModelReport
    )
    .is_err());
    assert!(apply(
        &store,
        2,
        "equal",
        vec![Rename(task(1), "用户改名".into())],
        ModelReport
    )
    .unwrap()
    .is_empty());
    assert!(apply(&store, 2, "none", vec![], ModelReport)
        .unwrap()
        .is_empty());
    assert_eq!(store.capture_snapshot(), corrected);
    assert!(store
        .transition_with_progress(TaskIdData::new(1), TaskStatusData::Completed, 13)
        .is_err());
}

#[test]
fn confirm_after_never_saves_a_stale_candidate() {
    let store = setup();
    let pending = store
        .prepare_tracking(
            &proposal(1, "raced", vec![Rename(task(1), "自动".into())]),
            &[source("raced", ModelReport)],
            11,
        )
        .unwrap();
    apply(
        &store,
        1,
        "raced-other",
        vec![Rename(task(1), "并发".into())],
        ModelReport,
    )
    .unwrap();
    let after_race = store.state_snapshot();
    let mut called = false;
    assert_eq!(
        pending.confirm_after(|_, _| {
            called = true;
            Ok(())
        }),
        Err(Reject::Stale)
    );
    assert!(!called);
    assert_eq!(store.state_snapshot(), after_race);

    // A restore installing different content at the same revision is stale too.
    let pending = store
        .prepare_tracking(
            &proposal(2, "restored", vec![Rename(task(1), "恢复前".into())]),
            &[source("restored", ModelReport)],
            13,
        )
        .unwrap();
    let other = TaskStore::new();
    apply(&other, 0, "other-a", create("换会话"), UserRequest).unwrap();
    apply(&other, 1, "other-b", create("再换"), UserRequest).unwrap();
    let snapshot = other.collect_snapshot();
    assert_eq!(snapshot.revision().get(), 2);
    store.commit_restore(store.prepare_restore(&snapshot).unwrap());
    let mut called = false;
    assert_eq!(
        pending.confirm_after(|_, _| {
            called = true;
            Ok(())
        }),
        Err(Reject::Stale)
    );
    assert!(!called);
    assert_eq!(store.collect_snapshot(), snapshot);
}

#[test]
fn confirm_after_maps_save_failure_to_persistence_without_publishing() {
    let store = setup();
    let access: &dyn TaskAccess = &store;
    let before = access.tracking_snapshot();
    assert_eq!(before.revision(), access.revision());
    assert_eq!(before.tracking().focus(), Some(GoalId(1)));
    let pending = store
        .prepare_tracking(
            &proposal(1, "save-fail", vec![Rename(task(1), "不会发布".into())]),
            &[source("save-fail", ModelReport)],
            11,
        )
        .unwrap();
    let mut called = 0;
    assert_eq!(
        pending.confirm_after(|_, _| {
            called += 1;
            Err(Reject::Stale)
        }),
        Err(Reject::Persistence)
    );
    assert_eq!(called, 1);
    assert_eq!(access.revision(), TaskRevisionData::new(1));
    assert_eq!(access.tracking_snapshot(), before);
    assert_eq!(store.get(TaskIdData::new(1)).unwrap().subject(), "运行测试");

    let pending = store
        .prepare_tracking(
            &proposal(1, "save-retry", vec![Rename(task(1), "恢复保存".into())]),
            &[source("save-retry", ModelReport)],
            12,
        )
        .unwrap();
    let mut saved = None;
    let events = pending
        .confirm_after(|snapshot, events| {
            saved = Some((snapshot.revision(), events.to_vec()));
            Ok(())
        })
        .unwrap();
    assert_eq!(saved.unwrap().0, TaskRevisionData::new(2));
    assert_eq!(access.revision(), TaskRevisionData::new(2));
    assert_eq!(access.tracking_snapshot().tasks()[0].subject(), "恢复保存");
    assert!(!events.is_empty());
}

#[test]
fn checkpoint_readers_see_the_committed_revision_while_writers_serialize() {
    use std::sync::mpsc;
    use std::time::Duration;
    let store = setup();
    let before = store.tracking_snapshot();
    let (entered, ready) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let (observed, read) = mpsc::channel();
    let (finished, written) = mpsc::channel();
    std::thread::scope(|scope| {
        let access = &store;
        scope.spawn(move || {
            let pending = access
                .prepare_tracking(
                    &proposal(1, "saving", vec![Rename(task(1), "保存中".into())]),
                    &[source("saving", ModelReport)],
                    11,
                )
                .unwrap();
            pending
                .confirm_after(|_, _| {
                    entered.send(()).unwrap();
                    blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(())
                })
                .unwrap();
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        scope.spawn(move || {
            let revision = access
                .set_subject(TaskIdData::new(1), "用户更正".into(), 12)
                .unwrap()
                .revision();
            finished.send(revision).unwrap();
        });
        scope.spawn(move || {
            let _ = observed.send(access.tracking_snapshot());
        });
        let snapshot = read.recv_timeout(Duration::from_secs(1));
        let early_write = written.try_recv();
        release.send(()).unwrap();
        assert_eq!(snapshot.expect("reader waited for disk"), before);
        assert_eq!(early_write, Err(mpsc::TryRecvError::Empty));
        assert_eq!(
            written.recv_timeout(Duration::from_secs(2)).unwrap(),
            Some(TaskRevisionData::new(3))
        );
    });
    assert_eq!(store.tracking_snapshot().tasks()[0].subject(), "用户更正");
}

#[test]
fn confirm_after_saves_then_publishes_the_same_revision() {
    let store = setup();
    let access: &dyn TaskAccess = &store;
    let pending = store
        .prepare_tracking(
            &proposal(1, "save-ok", vec![Rename(task(1), "保存后发布".into())]),
            &[source("save-ok", ModelReport)],
            11,
        )
        .unwrap();
    let mut saved = None;
    let events = pending
        .confirm_after(|snapshot, events| {
            saved = Some((snapshot.clone(), events.to_vec()));
            Ok(())
        })
        .unwrap();
    let (saved_snapshot, saved_events) = saved.expect("save runs once");
    assert_eq!(saved_events, events);
    assert_eq!(saved_snapshot.revision(), TaskRevisionData::new(2));
    assert_eq!(saved_snapshot.tasks()[0].subject(), "保存后发布");
    assert_eq!(access.revision(), saved_snapshot.revision());
    assert_eq!(access.tracking_snapshot(), saved_snapshot);
}

#[test]
fn confirm_after_saves_noop_position_without_advancing_revision() {
    let store = setup();
    let access: &dyn TaskAccess = &store;
    let before = access.tracking_snapshot();
    let pending = store
        .prepare_tracking(
            &proposal(1, "noop", Vec::new()),
            &[source("noop", ModelReport)],
            11,
        )
        .unwrap();
    let mut saved = None;
    let events = pending
        .confirm_after(|snapshot, events| {
            saved = Some((snapshot.revision(), events.to_vec()));
            Ok(())
        })
        .unwrap();
    assert!(events.is_empty());
    let (saved_revision, saved_events) = saved.expect("no-op still saves");
    assert!(saved_events.is_empty());
    assert_eq!(saved_revision, TaskRevisionData::new(1));
    assert_eq!(access.revision(), TaskRevisionData::new(1));
    assert_eq!(access.tracking_snapshot(), before);

    // Replaying an applied key is also a no-op that still reaches `save`.
    let pending = store
        .prepare_tracking(
            &proposal(0, "a", create("登录")),
            &[source("a", UserRequest)],
            10,
        )
        .unwrap();
    let mut replayed = false;
    let events = pending
        .confirm_after(|snapshot, events| {
            replayed = true;
            assert_eq!(snapshot.revision(), TaskRevisionData::new(1));
            assert!(events.is_empty());
            Ok(())
        })
        .unwrap();
    assert!(replayed);
    assert!(events.is_empty());
    assert_eq!(access.tracking_snapshot(), before);

    // A failed save on a no-op reports Persistence and publishes nothing.
    let pending = store
        .prepare_tracking(
            &proposal(1, "noop-fail", Vec::new()),
            &[source("noop-fail", ModelReport)],
            13,
        )
        .unwrap();
    assert_eq!(
        pending.confirm_after(|_, _| Err(Reject::Evidence)),
        Err(Reject::Persistence)
    );
    assert_eq!(access.tracking_snapshot(), before);
}
