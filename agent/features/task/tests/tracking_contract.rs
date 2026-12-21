//! Exercise T1 through the public proposal and snapshot boundary only.
use task::tracking::{Change::*, GoalStatus::*, SourceKind::*, *};
use task::{TaskAccess, TaskIdData, TaskPersist, TaskRevisionData, TaskStore};

fn goal(id: u64) -> GoalRef {
    GoalRef::Existing(GoalId(id))
}
fn task(id: u64) -> TaskRef {
    TaskRef::Existing(TaskIdData::new(id))
}
fn new_task(local: u32, owner: GoalRef) -> Change {
    AddTask {
        local,
        goal: owner,
        subject: "测试".into(),
        description: String::new(),
        criteria: Vec::new(),
    }
}
fn new_goal(label: &str) -> Vec<Change> {
    vec![
        AddGoal {
            local: 1,
            description: label.into(),
            criteria: vec!["运行通过".into()],
        },
        new_task(1, GoalRef::Local(1)),
    ]
}
fn setup() -> TaskStore {
    let store = TaskStore::new();
    submit(&store, "登录", new_goal("登录"), UserRequest, false).unwrap();
    store
}
fn submit(
    store: &TaskStore,
    event: &str,
    changes: Vec<Change>,
    kind: SourceKind,
    correction: bool,
) -> Result<Vec<TrackingEvent>, Reject> {
    let proposal = Proposal {
        key: event.into(),
        base: store.revision(),
        changes: changes
            .into_iter()
            .map(|change| Operation {
                source: event.into(),
                change,
            })
            .collect(),
    };
    let sources = [Source {
        event: event.into(),
        kind,
        summary: "提交事实".into(),
    }];
    let now = proposal.base.get() + 1;
    let pending = if correction {
        store.prepare_correction(&proposal, &sources, now)?
    } else {
        store.prepare_tracking(&proposal, &sources, now)?
    };
    let candidate = pending.snapshot();
    candidate.clone().validate().unwrap();
    let events = pending.confirm()?;
    assert_eq!(candidate, store.collect_snapshot());
    Ok(events)
}
fn verified(criteria: &[&str]) -> SourceKind {
    Verified {
        goal: GoalId(1),
        task: TaskIdData::new(1),
        requirement: TaskRevisionData::new(1),
        criteria: criteria.iter().map(|s| s.to_string()).collect(),
    }
}
#[test]
fn old_delivery_cannot_close_goal_again_after_counterexample() {
    let store = setup();
    submit(
        &store,
        "first",
        vec![
            SetPhase(task(1), Phase::Completed),
            SetGoal(goal(1), Completed),
        ],
        verified(&["运行通过"]),
        false,
    )
    .unwrap();
    submit(
        &store,
        "failure",
        vec![SetPhase(task(1), Phase::Pending)],
        Counterexample {
            goal: GoalId(1),
            task: TaskIdData::new(1),
            requirement: TaskRevisionData::new(1),
        },
        false,
    )
    .unwrap();
    submit(
        &store,
        "manual",
        vec![SetPhase(task(1), Phase::Completed)],
        UserRequest,
        true,
    )
    .unwrap();
    let before = store.collect_snapshot();
    let proposal = Proposal {
        base: store.revision(),
        key: "new-key".into(),
        changes: vec![Operation {
            source: "first".into(),
            change: SetGoal(goal(1), Completed),
        }],
    };
    let old = [Source {
        event: "first".into(),
        kind: verified(&["运行通过"]),
        summary: "提交事实".into(),
    }];
    assert!(matches!(
        store.prepare_tracking(&proposal, &old, 6),
        Err(Reject::Evidence)
    ));
    assert_eq!(store.collect_snapshot(), before);
    submit(
        &store,
        "new",
        vec![SetGoal(goal(1), Completed)],
        verified(&["运行通过"]),
        false,
    )
    .unwrap();
}

#[test]
fn reopening_a_sibling_invalidates_goal_proof_but_keeps_its_task_complete() {
    for close_first in [false, true] {
        let store = setup();
        submit(
            &store,
            "add",
            vec![new_task(2, goal(1))],
            UserRequest,
            false,
        )
        .unwrap();
        let first = verified(&["运行通过"]);
        submit(
            &store,
            "proof-a",
            vec![SetPhase(task(1), Phase::Completed)],
            first.clone(),
            false,
        )
        .unwrap();
        let after_a = store.collect_snapshot();
        let second = Verified {
            goal: GoalId(1),
            task: TaskIdData::new(2),
            requirement: TaskRevisionData::new(1),
            criteria: vec!["运行通过".into()],
        };
        let mut changes = vec![SetPhase(task(2), Phase::Completed)];
        if close_first {
            changes.push(SetGoal(goal(1), Completed));
        }
        submit(&store, "proof-b", changes, second, false).unwrap();
        submit(
            &store,
            "counterexample-b",
            vec![SetPhase(task(2), Phase::Pending)],
            Counterexample {
                goal: GoalId(1),
                task: TaskIdData::new(2),
                requirement: TaskRevisionData::new(1),
            },
            false,
        )
        .unwrap();
        submit(
            &store,
            "confirm-b",
            vec![SetPhase(task(2), Phase::Completed)],
            UserRequest,
            true,
        )
        .unwrap();
        let before = store.collect_snapshot();
        assert_eq!(before.tasks()[0].phase(), Phase::Completed);
        let retry = Proposal {
            base: store.revision(),
            key: "retry".into(),
            changes: vec![Operation {
                source: "proof-a".into(),
                change: SetGoal(goal(1), Completed),
            }],
        };
        let catalog = [Source {
            event: "proof-a".into(),
            kind: first.clone(),
            summary: "提交事实".into(),
        }];
        assert!(matches!(
            store.prepare_tracking(&retry, &catalog, 8),
            Err(Reject::Evidence)
        ));
        assert_eq!(store.collect_snapshot(), before);
        let sibling = TaskIdData::new(1);
        assert_eq!(
            before.tracking().task(sibling),
            after_a.tracking().task(sibling)
        );
        submit(
            &store,
            "fresh-proof",
            vec![SetGoal(goal(1), Completed)],
            first,
            false,
        )
        .unwrap();
    }
}

#[test]
fn wired_access_prepares_tracking_and_corrections_on_the_persisted_store() {
    let wiring = task::wire_task();
    let access = wiring.access();
    let persist = wiring.persist();
    for (event, changes, correction) in [
        ("request", new_goal("登录"), false),
        ("correction", vec![Rename(task(1), "补测超时".into())], true),
    ] {
        let before = persist.collect_snapshot();
        let proposal = Proposal {
            key: event.into(),
            base: before.revision(),
            changes: changes
                .into_iter()
                .map(|change| Operation {
                    source: event.into(),
                    change,
                })
                .collect(),
        };
        let sources = [Source {
            event: event.into(),
            kind: UserRequest,
            summary: "用户请求".into(),
        }];
        let now = before.revision().get() + 1;
        let prepared = if correction {
            access.prepare_correction(&proposal, &sources, now)
        } else {
            access.prepare_tracking(&proposal, &sources, now)
        }
        .unwrap();
        assert_eq!(persist.collect_snapshot(), before);
        let expected = prepared.snapshot();
        assert!(!prepared.confirm().unwrap().is_empty());
        assert_eq!(persist.collect_snapshot(), expected);
    }
    let snapshot = persist.collect_snapshot();
    assert_eq!(snapshot.tasks()[0].subject(), "补测超时");
    assert!(snapshot
        .tracking()
        .task(TaskIdData::new(1))
        .unwrap()
        .corrections
        .contains_key(&Field::Subject));
}

#[test]
fn reopening_another_goal_preserves_the_original_receipt() {
    let store = setup();
    let login = verified(&["运行通过"]);
    submit(
        &store,
        "login-ok",
        vec![SetPhase(task(1), Phase::Completed)],
        login.clone(),
        false,
    )
    .unwrap();
    submit(&store, "perf", new_goal("性能"), UserRequest, false).unwrap();
    let requirement = store.revision();
    let performance = TaskIdData::new(2);
    submit(
        &store,
        "perf-ok",
        vec![
            SetPhase(task(2), Phase::Completed),
            SetGoal(goal(2), Completed),
        ],
        Verified {
            goal: GoalId(2),
            task: performance,
            requirement,
            criteria: vec!["运行通过".into()],
        },
        false,
    )
    .unwrap();
    submit(
        &store,
        "perf-failure",
        vec![SetPhase(task(2), Phase::Pending)],
        Counterexample {
            goal: GoalId(2),
            task: performance,
            requirement,
        },
        false,
    )
    .unwrap();
    let proposal = Proposal {
        base: store.revision(),
        key: "accept-login".into(),
        changes: vec![Operation {
            source: "login-ok".into(),
            change: SetGoal(goal(1), Completed),
        }],
    };
    let catalog = [Source {
        event: "login-ok".into(),
        kind: login,
        summary: "提交事实".into(),
    }];
    store
        .prepare_tracking(&proposal, &catalog, 6)
        .unwrap()
        .confirm()
        .unwrap();
    let after = store.collect_snapshot();
    assert_eq!(after.tracking().goal(GoalId(1)).unwrap().status, Completed);
    assert_eq!(after.tracking().goal(GoalId(2)).unwrap().status, Active);
}

#[test]
fn verified_task_can_still_prove_goal_after_pause_and_resume() {
    let store = setup();
    let kind = verified(&["运行通过"]);
    submit(
        &store,
        "proof",
        vec![SetPhase(task(1), Phase::Completed)],
        kind.clone(),
        false,
    )
    .unwrap();
    submit(
        &store,
        "pause",
        vec![SetGoal(goal(1), Paused)],
        UserRequest,
        false,
    )
    .unwrap();
    submit(
        &store,
        "resume",
        vec![SetGoal(goal(1), Active)],
        UserRequest,
        false,
    )
    .unwrap();
    let proposal = Proposal {
        key: "accept".into(),
        base: store.revision(),
        changes: vec![Operation {
            source: "proof".into(),
            change: SetGoal(goal(1), Completed),
        }],
    };
    let catalog = [Source {
        event: "proof".into(),
        kind,
        summary: "提交事实".into(),
    }];
    let events = store
        .prepare_tracking(&proposal, &catalog, 5)
        .unwrap()
        .confirm()
        .unwrap();
    assert_eq!(
        events,
        [TrackingEvent::GoalStatusChanged(
            GoalId(1),
            Active,
            Completed
        )]
    );
}

#[test]
fn round_trip_requirements_do_not_invalidate_completed_work() {
    let store = setup();
    submit(
        &store,
        "ok",
        vec![
            SetPhase(task(1), Phase::Completed),
            SetGoal(goal(1), Completed),
        ],
        verified(&["运行通过"]),
        false,
    )
    .unwrap();
    let before = store.collect_snapshot();
    let revise = |text: &str| ReviseGoal {
        goal: goal(1),
        description: "登录".into(),
        criteria: vec![text.into()],
    };
    let events = submit(
        &store,
        "temporary",
        vec![revise("额外条件"), revise("运行通过")],
        UserRequest,
        false,
    )
    .unwrap();
    assert!(events.is_empty());
    assert_eq!(store.collect_snapshot(), before);
    assert!(submit(
        &store,
        "malformed",
        vec![revise(""), revise("运行通过")],
        UserRequest,
        false
    )
    .is_err());
    assert_eq!(store.collect_snapshot(), before);
}

#[test]
fn execution_and_blockage_are_bound_to_one_task_and_requirement() {
    let store = setup();
    submit(&store, "性能", new_goal("性能"), UserRequest, false).unwrap();
    let target = EvidenceTarget {
        goal: GoalId(1),
        task: TaskIdData::new(1),
        requirement: TaskRevisionData::new(1),
    };
    for (event, phase, kind) in [
        ("started", Phase::InProgress, ExecutionStarted(target)),
        ("blocked", Phase::Blocked, Blocker(target)),
    ] {
        let before = store.collect_snapshot();
        assert_eq!(
            submit(
                &store,
                event,
                vec![SetPhase(task(2), phase)],
                kind.clone(),
                false
            ),
            Err(Reject::Evidence)
        );
        assert_eq!(store.collect_snapshot(), before);
        submit(&store, event, vec![SetPhase(task(1), phase)], kind, false).unwrap();
    }
}
#[test]
fn revising_one_condition_preserves_the_unaffected_completion() {
    let store = TaskStore::new();
    let mut changes = vec![AddGoal {
        local: 1,
        description: "平台".into(),
        criteria: vec!["mac".into(), "linux".into()],
    }];
    for (local, platform) in [(1, "mac"), (2, "linux")] {
        changes.push(AddTask {
            local,
            goal: GoalRef::Local(1),
            subject: platform.into(),
            description: String::new(),
            criteria: vec![platform.into()],
        });
    }
    submit(&store, "both", changes, UserRequest, false).unwrap();
    submit(
        &store,
        "mac",
        vec![SetPhase(task(1), Phase::Completed)],
        verified(&["mac"]),
        false,
    )
    .unwrap();
    submit(
        &store,
        "linux",
        vec![SetPhase(task(2), Phase::Completed)],
        UserRequest,
        true,
    )
    .unwrap();
    let before = store.collect_snapshot();
    submit(
        &store,
        "update",
        vec![ReviseGoal {
            goal: goal(1),
            description: "平台".into(),
            criteria: vec!["mac-arm".into(), "linux".into()],
        }],
        UserRequest,
        false,
    )
    .unwrap();
    let after = store.collect_snapshot();
    assert_eq!(after.tasks()[0].phase(), Phase::Pending);
    assert_eq!(after.tasks()[1], before.tasks()[1]);
    assert_eq!(
        after.tracking().task(TaskIdData::new(2)),
        before.tracking().task(TaskIdData::new(2))
    );
    assert!(submit(
        &store,
        "stale",
        vec![SetPhase(task(1), Phase::Completed)],
        verified(&["mac-arm", "linux"]),
        false
    )
    .is_err());
}
#[test]
fn counterexample_can_reopen_prerequisite_after_dependent_started() {
    let store = setup();
    submit(
        &store,
        "edges",
        vec![new_task(2, goal(1)), Depend(TaskRef::Local(2), task(1))],
        UserRequest,
        false,
    )
    .unwrap();
    submit(
        &store,
        "ok",
        vec![SetPhase(task(1), Phase::Completed)],
        verified(&["运行通过"]),
        false,
    )
    .unwrap();
    submit(
        &store,
        "start",
        vec![SetPhase(task(2), Phase::InProgress)],
        UserRequest,
        false,
    )
    .unwrap();
    submit(
        &store,
        "fail",
        vec![SetPhase(task(1), Phase::Pending)],
        Counterexample {
            goal: GoalId(1),
            task: TaskIdData::new(1),
            requirement: TaskRevisionData::new(1),
        },
        false,
    )
    .unwrap();
    let snapshot = store.collect_snapshot();
    assert_eq!(snapshot.tasks()[0].phase(), Phase::Pending);
    assert_eq!(snapshot.tasks()[1].blocked_by(), &[TaskIdData::new(1)]);
    assert!(submit(
        &store,
        "close",
        vec![SetPhase(task(2), Phase::Completed)],
        UserRequest,
        true
    )
    .is_err());
}
#[test]
fn manual_task_completion_is_not_proof_of_goal_acceptance() {
    let store = setup();
    submit(
        &store,
        "manual",
        vec![SetPhase(task(1), Phase::Completed)],
        UserRequest,
        true,
    )
    .unwrap();
    let before = store.collect_snapshot();
    for (event, kind) in [
        ("empty", verified(&[])),
        ("wrong", verified(&["别的验收条件"])),
    ] {
        assert_eq!(
            submit(
                &store,
                event,
                vec![SetGoal(goal(1), Completed)],
                kind,
                false
            ),
            Err(Reject::Evidence)
        );
        assert_eq!(store.collect_snapshot(), before);
    }
    submit(
        &store,
        "user",
        vec![SetGoal(goal(1), Completed)],
        UserRequest,
        true,
    )
    .unwrap();
}
#[test]
fn a_round_trip_does_not_publish_transient_changes() {
    let store = setup();
    submit(&store, "性能", new_goal("性能"), UserRequest, false).unwrap();
    let before = store.collect_snapshot();
    for changes in [
        vec![Focus(goal(1)), Focus(goal(2))],
        vec![
            Rename(task(1), "临时".into()),
            Rename(task(1), "测试".into()),
        ],
        vec![Depend(task(1), task(2)), Unlink(task(1), task(2))],
        vec![SetGoal(goal(1), Paused), SetGoal(goal(1), Active)],
    ] {
        assert!(submit(&store, "unchanged", changes, UserRequest, false)
            .unwrap()
            .is_empty());
        assert_eq!(store.collect_snapshot(), before);
    }
}
#[test]
fn merge_redirects_both_directions_deduplicates_and_rejects_cycles() {
    let store = setup();
    let local = TaskRef::Local;
    let mut changes: Vec<_> = (2..=4).map(|id| new_task(id, goal(1))).collect();
    changes.extend([
        Depend(local(4), local(2)),
        Depend(local(2), local(3)),
        Depend(task(1), local(3)),
    ]);
    submit(&store, "graph", changes, UserRequest, false).unwrap();
    let before = store.collect_snapshot();
    let merge = |keep, remove| {
        submit(
            &store,
            "merge",
            vec![Merge {
                keep: task(keep),
                remove: task(remove),
            }],
            SameWork {
                keep: TaskIdData::new(keep),
                remove: TaskIdData::new(remove),
            },
            false,
        )
    };
    assert_eq!(merge(4, 3), Err(Reject::Dependency));
    assert_eq!(store.collect_snapshot(), before);
    assert!(matches!(
        merge(1, 2).unwrap().last(),
        Some(TrackingEvent::TaskMerged { .. })
    ));
    let snapshot = store.collect_snapshot();
    assert_eq!(
        snapshot
            .tracking()
            .task(TaskIdData::new(2))
            .unwrap()
            .merged_into,
        Some(TaskIdData::new(1))
    );
    assert_eq!(snapshot.tasks()[0].blocked_by(), &[TaskIdData::new(3)]);
    assert_eq!(snapshot.tasks()[3].blocked_by(), &[TaskIdData::new(1)]);
    assert_eq!(
        store.get(TaskIdData::new(1)).unwrap().blocks(),
        &[TaskIdData::new(4)]
    );
    assert_eq!(
        store
            .batch_snapshot(store.current_batch().unwrap())
            .unwrap()
            .stats()
            .total,
        3
    );
    assert!(submit(
        &store,
        "alias",
        vec![Rename(task(2), "绕过".into())],
        UserRequest,
        false
    )
    .is_err());
}

#[test]
fn batch_snapshot_explains_cancelled_goal_members_while_keeping_their_phase() {
    let store = setup();
    submit(
        &store,
        "cancel-goal",
        vec![SetGoal(goal(1), Cancelled)],
        UserRequest,
        false,
    )
    .unwrap();

    let snapshot = store
        .batch_snapshot(store.current_batch().unwrap())
        .expect("current batch snapshot");
    assert_eq!(snapshot.stats().total, 0);
    assert_eq!(snapshot.progress_total(), 0);
    assert_eq!(snapshot.record_total(), 1);
    assert_eq!(snapshot.excluded_total(), 1);
    assert_eq!(snapshot.goals(), vec![(GoalId(1), Cancelled)]);
    assert_eq!(snapshot.tasks()[0].phase(), Phase::Pending);

    let view = snapshot
        .task_view(TaskIdData::new(1))
        .expect("historical member view");
    assert_eq!(view.goal_id(), Some(1));
    assert_eq!(view.goal_status(), Some("cancelled"));
    assert!(!view.counts_toward_progress());
    assert_eq!(snapshot.task_views(), vec![view]);
}

#[test]
fn batch_snapshot_keeps_completed_goal_evidence_counted_and_pending_history_excluded() {
    let store = setup();
    submit(
        &store,
        "add-second",
        vec![new_task(2, goal(1))],
        UserRequest,
        false,
    )
    .unwrap();
    submit(
        &store,
        "one-done",
        vec![SetPhase(task(1), Phase::Completed)],
        verified(&["运行通过"]),
        false,
    )
    .unwrap();
    submit(
        &store,
        "close-goal",
        vec![SetGoal(goal(1), Completed)],
        UserRequest,
        true,
    )
    .unwrap();

    let snapshot = store
        .batch_snapshot(store.current_batch().unwrap())
        .expect("current batch snapshot");
    assert_eq!(snapshot.progress_total(), 1);
    assert_eq!(snapshot.record_total(), 2);
    assert_eq!(snapshot.excluded_total(), 1);
    let completed = snapshot
        .task_view(TaskIdData::new(1))
        .expect("completed view");
    assert_eq!(completed.goal_status(), Some("completed"));
    assert!(completed.counts_toward_progress());
    let pending = snapshot
        .task_view(TaskIdData::new(2))
        .expect("historical view");
    assert_eq!(pending.goal_status(), Some("completed"));
    assert!(!pending.counts_toward_progress());
}
