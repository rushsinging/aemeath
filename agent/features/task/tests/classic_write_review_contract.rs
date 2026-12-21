//! 经典 TaskAccess 写入口在多目标 V3 追踪下的授权、依赖与验证完整性契约。

use task::tracking::{
    Change::{self, *},
    GoalId, GoalRef, GoalStatus, Operation, Phase, Proposal, Reject, Source, SourceKind, TaskRef,
};
use task::{
    TaskAccess, TaskCreateSpecData, TaskIdData, TaskPersist, TaskPriorityData, TaskSnapshotData,
    TaskStatusData, TaskStore,
};

fn task_ref(id: u64) -> TaskRef {
    TaskRef::Existing(TaskIdData::new(id))
}

fn source(event: &str, kind: SourceKind) -> Source {
    Source {
        event: event.into(),
        kind,
        summary: "提交事实".into(),
    }
}

fn apply(
    store: &TaskStore,
    event: &str,
    changes: Vec<Change>,
    correction: bool,
) -> Result<(), Reject> {
    let proposal = Proposal {
        base: store.revision(),
        key: event.into(),
        changes: changes
            .into_iter()
            .map(|change| Operation {
                source: event.into(),
                change,
            })
            .collect(),
    };
    let catalog = [source(event, SourceKind::UserRequest)];
    let now = proposal.base.get() + 1;
    let prepared = if correction {
        store.prepare_correction(&proposal, &catalog, now)?
    } else {
        store.prepare_tracking(&proposal, &catalog, now)?
    };
    prepared.confirm()?;
    Ok(())
}

fn new_goal_with_task() -> TaskStore {
    let store = TaskStore::new();
    apply(
        &store,
        "request",
        vec![
            AddGoal {
                local: 1,
                description: "登录".into(),
                criteria: vec!["运行通过".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "修复".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        false,
    )
    .unwrap();
    store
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

fn batch_spec(summary: &str) -> task::BatchCreateSpecData {
    task::BatchCreateSpecData::try_new(summary.into()).unwrap()
}

fn cold_restore(snapshot: &TaskSnapshotData) -> TaskStore {
    snapshot.clone().validate().expect("snapshot valid");
    let encoded = snapshot.encode().expect("encode");
    let decoded = TaskSnapshotData::decode(&encoded).expect("decode");
    let restored = TaskStore::new();
    let prepared = restored.prepare_restore(&decoded).expect("restore");
    restored.commit_restore(prepared);
    restored
}

fn finish_formal_goal(store: &TaskStore) {
    apply(
        store,
        "finish-goal",
        vec![SetGoal(GoalRef::Existing(GoalId(1)), GoalStatus::Completed)],
        true,
    )
    .expect("formal goal can be completed");
}

fn terminal_goal_with_new_batch() -> (TaskStore, TaskIdData, TaskIdData) {
    let store = new_goal_with_task();
    finish_formal_goal(&store);
    store
        .create_batch(batch_spec("下一列表"), 3)
        .expect("finished formal goal allows next batch");
    let first = store
        .create_task(task_spec("兼容任务一"), 4)
        .expect("compat task creation works");
    let second = store
        .create_task(task_spec("兼容任务二"), 5)
        .expect("compat task creation works");
    (store, first.value.id(), second.value.id())
}

#[test]
fn unfinished_formal_goal_blocks_batch_archive_and_switch() {
    let store = new_goal_with_task();
    let batch_id = store.current_batch().expect("active batch");
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store.archive_batch(batch_id).is_err(),
        "archive must not drop an unfinished formal goal"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);

    assert!(
        store.create_batch(batch_spec("下一列表"), 10).is_err(),
        "switching batches must not drop an unfinished formal goal"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);

    let restored = cold_restore(&baseline);
    apply(
        &restored,
        "rename",
        vec![Change::Rename(task_ref(1), "仍可操作".into())],
        false,
    )
    .expect("formal goal remains operable after rejected archive/switch");
    cold_restore(&restored.collect_snapshot());
}

#[test]
fn finished_formal_goal_allows_new_list_compat_task_and_cold_restore() {
    let (store, first, _) = terminal_goal_with_new_batch();
    let snapshot = store.collect_snapshot();
    let compat_goal = snapshot
        .tracking()
        .task(first)
        .expect("compat task must be tracked")
        .goal;
    assert_ne!(compat_goal, GoalId(1));
    assert_eq!(
        snapshot.tracking().goal(compat_goal).unwrap().status,
        GoalStatus::Active
    );
    assert!(snapshot
        .tracking()
        .goal(compat_goal)
        .unwrap()
        .origin
        .starts_with("legacy_batch:"));
    assert_eq!(
        snapshot.tracking().goal(GoalId(1)).unwrap().status,
        GoalStatus::Completed
    );

    let restored = cold_restore(&snapshot);
    let later = restored
        .create_task(task_spec("冷恢复后兼容任务"), 30)
        .expect("compat goal survives cold restore");
    assert_eq!(
        restored
            .collect_snapshot()
            .tracking()
            .task(later.value.id())
            .unwrap()
            .goal,
        compat_goal
    );
    cold_restore(&restored.collect_snapshot());
}

#[test]
fn classic_delete_rejects_task_bound_by_add_task_receipt_locals() {
    let (store, _, _) = terminal_goal_with_new_batch();
    let compat_goal = store
        .collect_snapshot()
        .tracking()
        .task(TaskIdData::new(2))
        .unwrap()
        .goal;
    apply(
        &store,
        "proposal-add",
        vec![AddTask {
            local: 1,
            goal: GoalRef::Existing(compat_goal),
            subject: "提案子任务".into(),
            description: String::new(),
            criteria: Vec::new(),
        }],
        false,
    )
    .expect("tracking proposal adds task to compat goal");
    let added = store
        .list()
        .into_iter()
        .find(|task| task.subject() == "提案子任务")
        .expect("added task exists")
        .id();
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store.delete_with_progress(added, 30).is_err(),
        "task_locals-bound task must not be deleted by classic stop"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);

    assert!(
        store.delete(added, 31).is_err(),
        "task_locals-bound task must not be deleted by classic delete"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);
    cold_restore(&baseline);
}

#[test]
fn classic_dependency_rewrite_cannot_block_in_progress_task() {
    let store = TaskStore::new();
    apply(
        &store,
        "request",
        vec![
            AddGoal {
                local: 1,
                description: "登录".into(),
                criteria: vec!["运行通过".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "A".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
            AddTask {
                local: 2,
                goal: GoalRef::Local(1),
                subject: "B".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        false,
    )
    .unwrap();
    apply(
        &store,
        "start",
        vec![SetPhase(task_ref(1), Phase::InProgress)],
        false,
    )
    .expect("A starts");
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store
            .replace_dependencies(TaskIdData::new(1), vec![TaskIdData::new(2)], 30)
            .is_err(),
        "in-progress task must not gain an incomplete blocker"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);
    cold_restore(&baseline);
}

#[test]
fn classic_dependency_rewrite_cannot_block_completed_task_with_evidence() {
    let store = TaskStore::new();
    apply(
        &store,
        "request",
        vec![
            AddGoal {
                local: 1,
                description: "登录".into(),
                criteria: vec!["运行通过".into()],
            },
            AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "A".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
            AddTask {
                local: 2,
                goal: GoalRef::Local(1),
                subject: "B".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        false,
    )
    .unwrap();
    apply(
        &store,
        "complete",
        vec![SetPhase(task_ref(1), Phase::Completed)],
        true,
    )
    .expect("A has completion evidence");
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store
            .replace_dependencies(TaskIdData::new(1), vec![TaskIdData::new(2)], 30)
            .is_err(),
        "completed task must not gain an incomplete blocker"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);
    cold_restore(&baseline);
}

#[test]
fn classic_completion_rejects_incomplete_blocker_in_compat_goal() {
    let (store, first, second) = terminal_goal_with_new_batch();
    store
        .replace_dependencies(first, vec![second], 30)
        .expect("pending compat tasks may link dependencies");
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store
            .transition_with_progress(first, TaskStatusData::Completed, 31)
            .is_err(),
        "classic completion must respect incomplete blockers"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);
    cold_restore(&baseline);
}

#[test]
fn classic_content_write_rejects_completed_task() {
    let store = new_goal_with_task();
    apply(
        &store,
        "complete",
        vec![SetPhase(task_ref(1), Phase::Completed)],
        true,
    )
    .expect("task completed");
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store
            .set_subject(TaskIdData::new(1), "改写标题".into(), 30)
            .is_err(),
        "completed task subject must be protected"
    );
    assert!(
        store
            .set_description(TaskIdData::new(1), "改写描述".into(), 31)
            .is_err(),
        "completed task description must be protected"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);
    cold_restore(&baseline);
}

#[test]
fn classic_write_rejects_members_of_inactive_goals() {
    for status in [GoalStatus::Paused, GoalStatus::Cancelled] {
        let store = new_goal_with_task();
        apply(
            &store,
            "deactivate",
            vec![SetGoal(GoalRef::Existing(GoalId(1)), status)],
            false,
        )
        .expect("user can pause/cancel goal");
        let baseline = store.collect_snapshot();
        let baseline_revision = store.revision();

        assert!(
            store
                .transition_with_progress(TaskIdData::new(1), TaskStatusData::InProgress, 30)
                .is_err(),
            "member of {status:?} goal must not transition by classic tool"
        );
        assert!(
            store
                .set_subject(TaskIdData::new(1), "改写".into(), 31)
                .is_err(),
            "member of {status:?} goal must not be edited by classic tool"
        );
        assert_eq!(store.collect_snapshot(), baseline);
        assert_eq!(store.revision(), baseline_revision);

        if status == GoalStatus::Paused {
            assert!(
                store.create_batch(batch_spec("下一列表"), 32).is_err(),
                "paused goal is still unfinished and blocks new batch"
            );
            assert_eq!(store.collect_snapshot(), baseline);
            assert_eq!(store.revision(), baseline_revision);
        }
        cold_restore(&baseline);
    }
}

#[test]
fn deleting_a_blocker_respects_the_dependent_goals_status() {
    for status in [GoalStatus::Paused, GoalStatus::Cancelled] {
        let (store, blocker, _) = terminal_goal_with_new_batch();
        apply(
            &store,
            "add-dependent",
            vec![
                AddGoal {
                    local: 1,
                    description: "下游目标".into(),
                    criteria: vec!["通过".into()],
                },
                AddTask {
                    local: 1,
                    goal: GoalRef::Local(1),
                    subject: "等待兼容任务".into(),
                    description: String::new(),
                    criteria: Vec::new(),
                },
            ],
            false,
        )
        .unwrap();
        let dependent = TaskIdData::new(4);
        store
            .replace_dependencies(dependent, vec![blocker], 7)
            .unwrap();
        let neighbour = TaskIdData::new(3);
        let active = cold_restore(&store.collect_snapshot());
        active
            .replace_dependencies(neighbour, vec![dependent], 8)
            .unwrap();
        active.replace_dependencies(neighbour, vec![], 9).unwrap();
        active
            .delete(blocker, 10)
            .expect("active goal permits removing the dependency");
        apply(
            &store,
            "pause-dependent",
            vec![SetGoal(GoalRef::Existing(GoalId(3)), status)],
            false,
        )
        .unwrap();
        let baseline = store.collect_snapshot();
        // Even the reverse side of an edge belongs to the inactive goal.
        assert!(store
            .replace_dependencies(blocker, vec![dependent], 10)
            .is_err());
        assert!(store
            .replace_dependencies(neighbour, vec![dependent], 10)
            .is_err());
        assert!(store.delete(blocker, 10).is_err(), "goal {status:?}");
        assert_eq!(store.collect_snapshot(), baseline);
    }
}

#[test]
fn revised_compatibility_goal_requires_evidence_after_restore() {
    let (store, first, _) = terminal_goal_with_new_batch();
    apply(
        &store,
        "user-requirement",
        vec![ReviseGoal {
            goal: GoalRef::Existing(GoalId(2)),
            description: "重新验收".into(),
            criteria: vec!["回归通过".into()],
        }],
        false,
    )
    .unwrap();
    let baseline = store.collect_snapshot();
    let store = cold_restore(&baseline);
    assert!(store
        .transition_with_progress(first, TaskStatusData::Completed, 30)
        .is_err());
    assert!(store.archive_batch(store.current_batch().unwrap()).is_err());
    assert!(store.create_batch(batch_spec("另一批"), 31).is_err());
    assert!(store.create_task(task_spec("新成员"), 32).is_err());
    assert_eq!(store.collect_snapshot(), baseline);
}

#[test]
fn user_deactivated_compatibility_goal_protects_its_members() {
    for status in [GoalStatus::Paused, GoalStatus::Cancelled] {
        let (store, first, _) = terminal_goal_with_new_batch();
        apply(
            &store,
            "user-deactivate",
            vec![SetGoal(GoalRef::Existing(GoalId(2)), status)],
            false,
        )
        .unwrap();
        let baseline = store.collect_snapshot();
        let store = cold_restore(&baseline);
        assert!(store
            .transition_with_progress(first, TaskStatusData::InProgress, 30)
            .is_err());
        assert!(store.set_subject(first, "改写".into(), 31).is_err());
        assert!(store.delete(first, 32).is_err());
        if status == GoalStatus::Paused {
            assert!(store.create_batch(batch_spec("另一批"), 32).is_err());
        }
        assert_eq!(store.collect_snapshot(), baseline);
    }
}

#[test]
fn classic_reopen_requires_proposal_for_legacy_compat_task() {
    let (store, first, _) = terminal_goal_with_new_batch();
    let completed_at = store.revision().get() + 1;
    store
        .transition_with_progress(first, TaskStatusData::Completed, completed_at)
        .expect("compat task keeps classic completion semantics");
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store
            .transition_with_progress(first, TaskStatusData::InProgress, completed_at + 1)
            .is_err(),
        "completed task must not be reopened without proposal evidence"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);

    let restored = cold_restore(&baseline);
    apply(
        &restored,
        "reopen",
        vec![SetPhase(task_ref(first.get()), Phase::InProgress)],
        true,
    )
    .expect("proposal correction can reopen completed task");
    cold_restore(&restored.collect_snapshot());
}

#[test]
fn classic_completion_does_not_auto_archive_batch_with_active_formal_goal() {
    let store = new_goal_with_task();
    store.clear().unwrap();
    store.create_batch(batch_spec("经典批次"), 20).unwrap();
    let created = store.create_task(task_spec("兼容任务"), 21).unwrap();
    let classic_task = created.value.id();
    let restored = cold_restore(&store.collect_snapshot());
    apply(
        &restored,
        "formal-goal",
        vec![AddGoal {
            local: 1,
            description: "正式目标".into(),
            criteria: vec!["完成".into()],
        }],
        false,
    )
    .expect("formal goal joins active batch");
    let batch_id = restored.current_batch().expect("batch remains active");
    restored
        .transition_with_progress(classic_task, TaskStatusData::Completed, 30)
        .expect("compat completion succeeds");
    assert_eq!(
        restored.current_batch(),
        Some(batch_id),
        "active formal goal keeps the batch operable"
    );
    cold_restore(&restored.collect_snapshot());
}

#[test]
fn archived_legacy_compat_goal_protects_its_members_from_classic_writes() {
    let store = TaskStore::new();
    store.create_batch(batch_spec("旧列表"), 1).unwrap();
    let legacy_task = store
        .create_task(task_spec("旧待办"), 2)
        .expect("classic task created")
        .value
        .id();
    store
        .create_batch(batch_spec("新列表"), 3)
        .expect("creating a new list archives the old one");
    apply(
        &store,
        "enable-multi-goal",
        vec![AddGoal {
            local: 1,
            description: "新目标".into(),
            criteria: vec!["完成".into()],
        }],
        false,
    )
    .expect("proposal enables multi-goal tracking");
    let snapshot = store.collect_snapshot();
    let compat_goal = snapshot
        .tracking()
        .task(legacy_task)
        .expect("legacy task is tracked")
        .goal;
    let goal = snapshot.tracking().goal(compat_goal).expect("compat goal");
    assert_eq!(goal.status, GoalStatus::Paused);
    assert!(goal.origin.starts_with("legacy_batch:"));
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store
            .set_subject(legacy_task, "改写标题".into(), 30)
            .is_err(),
        "paused legacy compatibility goal must reject title update"
    );
    assert!(
        store
            .set_description(legacy_task, "改写描述".into(), 31)
            .is_err(),
        "paused legacy compatibility goal must reject description update"
    );
    assert!(
        store
            .set_priority(legacy_task, TaskPriorityData::High, 32)
            .is_err(),
        "paused legacy compatibility goal must reject priority update"
    );
    assert!(
        store
            .transition_with_progress(legacy_task, TaskStatusData::InProgress, 33)
            .is_err(),
        "paused legacy compatibility goal must reject transitions"
    );
    assert!(
        store.delete(legacy_task, 34).is_err(),
        "paused legacy compatibility goal must reject deletion"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);
    cold_restore(&baseline);
}

#[test]
fn terminal_goal_unfinished_members_do_not_block_auto_archiving_after_completion_or_deletion() {
    for (status, delete) in [
        (GoalStatus::Cancelled, false),
        (GoalStatus::Cancelled, true),
        (GoalStatus::Completed, false),
        (GoalStatus::Completed, true),
    ] {
        let (store, first, last) = terminal_goal_with_new_batch();
        store
            .transition_with_progress(first, TaskStatusData::Completed, 6)
            .unwrap();
        apply(
            &store,
            "start-extra",
            vec![
                AddGoal {
                    local: 1,
                    description: "额外目标".into(),
                    criteria: vec!["验证".into()],
                },
                AddTask {
                    local: 1,
                    goal: GoalRef::Local(1),
                    subject: "保留未完成成员".into(),
                    description: String::new(),
                    criteria: Vec::new(),
                },
            ],
            false,
        )
        .unwrap();
        let extra = store
            .list()
            .into_iter()
            .find(|task| task.subject() == "保留未完成成员")
            .unwrap();
        let goal = store
            .collect_snapshot()
            .tracking()
            .task(extra.id())
            .unwrap()
            .goal;
        apply(
            &store,
            "finish-extra",
            vec![SetGoal(GoalRef::Existing(goal), status)],
            status == GoalStatus::Completed,
        )
        .unwrap();
        let restored = cold_restore(&store.collect_snapshot());
        let visible = restored.tracking_snapshot();
        let batch = restored.current_batch().unwrap();
        assert!(visible
            .progress_items(batch)
            .all(|task| task.id() != extra.id()));
        assert!(visible.progress_items(batch).any(|task| task.id() == last));
        let progress = if delete {
            restored.delete_with_progress(last, 10).unwrap()
        } else {
            restored
                .transition_with_progress(last, TaskStatusData::Completed, 10)
                .unwrap()
        };
        assert!(
            progress.value.auto_closed,
            "status={status:?}, delete={delete}"
        );
        let snapshot = restored
            .batch_snapshot(progress.value.task_list_id)
            .unwrap();
        let stats = snapshot.stats();
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.total, stats.completed);
        assert_eq!(stats.completed, if delete { 1 } else { 2 });
        assert_eq!(restored.current_batch(), None);
        assert_eq!(restored.get(extra.id()).unwrap().phase(), Phase::Pending);
        cold_restore(&restored.collect_snapshot());
    }
}

#[test]
fn paused_or_blocked_classic_member_requires_a_proposal_before_archival() {
    for phase in [Phase::Paused, Phase::Blocked] {
        let (store, first, second) = terminal_goal_with_new_batch();
        let batch = store.current_batch().unwrap();
        apply(
            &store,
            "suspend",
            vec![SetPhase(TaskRef::Existing(first), phase)],
            false,
        )
        .unwrap();
        assert!(store.archive_batch(batch).is_err());
        assert!(store.create_batch(batch_spec("another"), 8).is_err());
        let store = cold_restore(&store.collect_snapshot());
        apply(
            &store,
            "cancel",
            vec![SetPhase(TaskRef::Existing(first), Phase::Cancelled)],
            false,
        )
        .unwrap();
        store
            .transition_with_progress(second, TaskStatusData::Completed, 10)
            .unwrap();
        assert_eq!(
            store.current_batch(),
            None,
            "a cancelled task cannot keep a finished list open"
        );
        cold_restore(&store.collect_snapshot());
    }
}

#[test]
fn classic_completion_rejects_proposal_created_task_in_compat_goal() {
    let (store, classic_task, _) = terminal_goal_with_new_batch();
    let compat_goal = store
        .collect_snapshot()
        .tracking()
        .task(classic_task)
        .expect("classic task is tracked")
        .goal;
    apply(
        &store,
        "proposal-add",
        vec![AddTask {
            local: 1,
            goal: GoalRef::Existing(compat_goal),
            subject: "提案任务".into(),
            description: String::new(),
            criteria: Vec::new(),
        }],
        false,
    )
    .expect("tracking proposal adds task to compat goal");
    let proposal_task = store
        .list()
        .into_iter()
        .find(|task| task.subject() == "提案任务")
        .expect("proposal task exists")
        .id();
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store
            .transition_with_progress(proposal_task, TaskStatusData::Completed, 30)
            .is_err(),
        "proposal-created task must not complete by classic tool without evidence"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);
    let restored = cold_restore(&baseline);
    let batch = restored.current_batch().unwrap();
    apply(
        &restored,
        "pause-proposal-task",
        vec![SetPhase(TaskRef::Existing(proposal_task), Phase::Paused)],
        false,
    )
    .unwrap();
    let paused = restored.collect_snapshot();
    assert!(restored.archive_batch(batch).is_err());
    assert!(restored.create_batch(batch_spec("another"), 33).is_err());
    assert_eq!(restored.collect_snapshot(), paused);
    apply(
        &restored,
        "resume-proposal-task",
        vec![SetPhase(TaskRef::Existing(proposal_task), Phase::Pending)],
        false,
    )
    .unwrap();
    assert!(restored.archive_batch(batch).is_err());
    apply(
        &restored,
        "cancel-proposal-task",
        vec![SetPhase(TaskRef::Existing(proposal_task), Phase::Cancelled)],
        false,
    )
    .unwrap();
    restored
        .archive_batch(batch)
        .expect("cancelled tracked work no longer blocks classic archival");

    store
        .transition_with_progress(classic_task, TaskStatusData::Completed, 31)
        .expect("classic-created task keeps classic completion semantics");
    let completed = store.get(classic_task).expect("classic task exists");
    assert_eq!(completed.status(), TaskStatusData::Completed);
    cold_restore(&store.collect_snapshot());
}

#[test]
fn classic_dependency_rewrites_protect_changed_reverse_edges_and_keep_unchanged_edges() {
    for status in [GoalStatus::Paused, GoalStatus::Cancelled] {
        let (store, first, second) = terminal_goal_with_new_batch();
        apply(
            &store,
            "add-formal-dependent",
            vec![
                AddGoal {
                    local: 1,
                    description: "下游目标".into(),
                    criteria: vec!["通过".into()],
                },
                AddTask {
                    local: 1,
                    goal: GoalRef::Local(1),
                    subject: "下游任务".into(),
                    description: String::new(),
                    criteria: Vec::new(),
                },
            ],
            false,
        )
        .unwrap();
        let dependent = store
            .list()
            .into_iter()
            .find(|task| task.subject() == "下游任务")
            .expect("formal dependent exists")
            .id();

        // Active endpoints still support add, replace and remove.
        store
            .replace_dependencies(second, vec![first], 6)
            .expect("adding an edge between active tasks succeeds");
        store
            .replace_dependencies(second, vec![dependent], 7)
            .expect("replacing an edge between active tasks succeeds");
        store
            .replace_dependencies(second, vec![], 8)
            .expect("removing an edge between active tasks succeeds");
        store
            .replace_dependencies(first, vec![dependent], 9)
            .expect("active dependent dependency can be added");

        apply(
            &store,
            "deactivate-formal",
            vec![SetGoal(GoalRef::Existing(GoalId(3)), status)],
            false,
        )
        .unwrap();
        let baseline = store.collect_snapshot();
        let baseline_revision = store.revision();

        assert!(
            store
                .replace_dependencies(second, vec![dependent], 30)
                .is_err(),
            "adding an edge whose blocker is inactive must be rejected for {status:?}"
        );
        assert_eq!(store.collect_snapshot(), baseline);
        assert_eq!(store.revision(), baseline_revision);

        assert!(
            store.replace_dependencies(first, vec![], 31).is_err(),
            "removing an edge whose blocker is inactive must be rejected for {status:?}"
        );
        assert_eq!(store.collect_snapshot(), baseline);
        assert_eq!(store.revision(), baseline_revision);

        assert!(
            store.replace_dependencies(first, vec![second], 32).is_err(),
            "replacing away an edge whose blocker is inactive must be rejected for {status:?}"
        );
        assert_eq!(store.collect_snapshot(), baseline);
        assert_eq!(store.revision(), baseline_revision);

        assert!(
            store
                .replace_dependencies(dependent, vec![second], 33)
                .is_err(),
            "rewriting dependencies from an inactive goal must be rejected for {status:?}"
        );
        assert_eq!(store.collect_snapshot(), baseline);
        assert_eq!(store.revision(), baseline_revision);
        cold_restore(&baseline);

        store
            .replace_dependencies(first, vec![dependent, second], 40)
            .expect("unchanged edge to an inactive goal may be preserved");
        let rewritten = store.get(first).expect("rewritten task exists");
        assert!(rewritten.blocked_by().contains(&dependent));
        assert!(rewritten.blocked_by().contains(&second));
        assert!(store
            .get(dependent)
            .expect("inactive dependent exists")
            .blocks()
            .contains(&first));
        assert!(store
            .get(second)
            .expect("active blocker exists")
            .blocks()
            .contains(&first));
        cold_restore(&store.collect_snapshot());
    }
}
