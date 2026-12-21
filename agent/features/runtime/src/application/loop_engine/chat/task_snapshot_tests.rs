use super::*;
use task::{BatchCreateSpecData, TaskAccess, TaskCreateSpecData, TaskPriorityData, TaskStatusData};

fn task_spec(subject: &str) -> TaskCreateSpecData {
    TaskCreateSpecData::try_new(
        subject.to_owned(),
        String::new(),
        None,
        TaskPriorityData::Normal,
    )
    .unwrap()
}

fn access_with_active_batch() -> task::TaskStore {
    let store = task::TaskStore::new();
    store
        .create_batch(BatchCreateSpecData::try_new("batch".into()).unwrap(), 1)
        .unwrap();
    store
}

#[test]
fn task_state_view_preserves_structured_fields() {
    let store = access_with_active_batch();
    let access: &dyn TaskAccess = &store;
    let created = access.create_task(task_spec("实现适配器"), 2).unwrap();

    let state = build_task_state_view(access, "session-a");

    assert_eq!(state.session_id, "session-a");
    assert_eq!(state.revision, access.revision().get());
    assert_eq!(
        state.current_batch.unwrap().summary.as_deref(),
        Some("batch")
    );
    assert_eq!(state.items[0].id, created.value.id().get());
    assert_eq!(state.items[0].sequence, 1);
    assert_eq!(state.items[0].subject, "实现适配器");
    assert_eq!(state.items[0].status, sdk::TaskItemStatusView::Pending);
    assert_eq!(state.items[0].priority, sdk::TaskPriorityView::Normal);
}

#[test]
fn task_state_view_empty_without_active_batch_keeps_revision() {
    let store = task::TaskStore::new();
    let access: &dyn TaskAccess = &store;
    let state = build_task_state_view(access, "session-b");

    assert_eq!(state.session_id, "session-b");
    assert_eq!(state.revision, access.revision().get());
    assert!(state.current_batch.is_none());
    assert!(state.items.is_empty());
}

/// typed compact snapshot 与 companion 使用同一份 TaskData 状态。
#[test]
fn compact_task_snapshot_renders_with_full_identifiers() {
    let store = access_with_active_batch();
    let access: &dyn TaskAccess = &store;
    let completed = access.create_task(task_spec("done"), 2).unwrap().value;
    let _pending = access.create_task(task_spec("todo"), 3).unwrap().value;
    access
        .transition_with_progress(completed.id(), TaskStatusData::Completed, 4)
        .unwrap();

    let snapshot = build_compact_task_snapshot(access).expect("typed snapshot built");
    let text = snapshot.render_companion();

    assert_eq!(snapshot.items().len(), 2);
    assert_eq!(snapshot.batch_summary(), "batch");

    // 不含 TUI 标签包装
    assert!(!text.contains("<system-reminder>"));
    // 携带 batch 标题
    assert!(text.contains("BatchData #"));
    assert!(text.contains("Tasks: 1/2"));
    // 携带完整标识：task id + seq
    assert!(text.contains("task:"));
    assert!(text.contains("seq:"));
    // 携带 subject
    assert!(text.contains("done"));
    assert!(text.contains("todo"));
    // ✓ 用于 Completed，□ 用于 Pending
    assert!(text.contains("✓"));
    assert!(text.contains("□"));
}

/// 显式取消仍显示在明细，但不增加进度分母。
#[test]
fn compact_and_sdk_preserve_non_pending_tracking_phases() {
    use task::tracking::{Change, Operation, Phase, Proposal, Source, SourceKind, TaskRef};
    use task::CompactTaskStatusData as Compact;
    let store = access_with_active_batch();
    for (phase, compact, sdk) in [
        (Phase::Paused, Compact::Paused, TaskItemStatusView::Paused),
        (
            Phase::Blocked,
            Compact::Blocked,
            TaskItemStatusView::Blocked,
        ),
        (
            Phase::Cancelled,
            Compact::Cancelled,
            TaskItemStatusView::Cancelled,
        ),
    ] {
        let id = store
            .create_task(task_spec(phase.as_str()), 2)
            .unwrap()
            .value
            .id();
        let event = phase.as_str().to_owned();
        let proposal = Proposal {
            base: store.revision(),
            key: event.clone(),
            changes: vec![Operation {
                source: event.clone(),
                change: Change::SetPhase(TaskRef::Existing(id), phase),
            }],
        };
        let source = Source {
            event,
            kind: SourceKind::UserRequest,
            summary: "调整状态".into(),
        };
        store
            .prepare_tracking(&proposal, &[source], 3)
            .unwrap()
            .confirm()
            .unwrap();
        let projected = build_compact_task_snapshot(&store).unwrap();
        assert_eq!(projected.items().last().unwrap().status(), &compact);
        assert!(projected
            .render_companion()
            .contains(&format!("{} [task:", phase.as_str())));
        let state = build_task_state_view(&store, "session");
        assert_eq!(state.items.last().unwrap().status, sdk);
        let stats = store
            .batch_snapshot(store.current_batch().unwrap())
            .unwrap()
            .stats();
        assert_eq!(state.total, stats.total);
        assert_eq!(state.completed, stats.completed);
        assert_eq!(state.in_progress, stats.in_progress);
        assert!(projected
            .render_companion()
            .contains(&format!("Tasks: {}/{}", stats.completed, stats.total)));
    }
}

#[test]
fn completed_prerequisites_stop_blocking_in_compact_and_sdk() {
    let store = access_with_active_batch();
    let done = store.create_task(task_spec("done"), 2).unwrap().value;
    let open = store.create_task(task_spec("open"), 3).unwrap().value;
    let next = store.create_task(task_spec("next"), 4).unwrap().value;
    store
        .replace_dependencies(next.id(), vec![done.id(), open.id()], 5)
        .unwrap();
    store
        .transition_with_progress(done.id(), TaskStatusData::Completed, 6)
        .unwrap();
    let state = build_task_state_view(&store, "session");
    let compact = build_compact_task_snapshot(&store).unwrap();
    let shown = state
        .items
        .iter()
        .find(|item| item.subject == "next")
        .unwrap();
    let saved = compact
        .items()
        .iter()
        .find(|item| item.subject() == "next")
        .unwrap();
    assert_eq!(shown.blocked_by_sequences, [open.seq()]);
    assert_eq!(saved.blocked_by_sequences(), &[open.seq()]);
    assert!(!compact.render_companion().contains("blocked by #1"));
    assert_eq!(
        store.get(next.id()).unwrap().blocked_by(),
        &[done.id(), open.id()]
    );
}

#[test]
fn completed_goal_does_not_reintroduce_pending_members_in_compact_or_sdk() {
    use task::tracking::{
        Change, GoalRef, GoalStatus, Operation, Proposal, Source, SourceKind, TaskRef,
    };
    let store = access_with_active_batch();
    let remaining = store.create_task(task_spec("remaining"), 2).unwrap().value;
    let source = Source {
        event: "done".into(),
        kind: SourceKind::UserRequest,
        summary: "直接确认目标完成".into(),
    };
    let changes = [
        Change::AddGoal {
            local: 1,
            description: "目标".into(),
            criteria: vec!["验收".into()],
        },
        Change::AddTask {
            local: 1,
            goal: GoalRef::Local(1),
            subject: "residual".into(),
            description: String::new(),
            criteria: Vec::new(),
        },
        Change::Depend(TaskRef::Existing(remaining.id()), TaskRef::Local(1)),
        Change::SetGoal(GoalRef::Local(1), GoalStatus::Completed),
    ]
    .into_iter()
    .map(|change| Operation {
        source: source.event.clone(),
        change,
    })
    .collect();
    let proposal = Proposal {
        base: store.revision(),
        key: source.event.clone(),
        changes,
    };
    store
        .prepare_correction(&proposal, &[source], 3)
        .unwrap()
        .confirm()
        .unwrap();
    let state = build_task_state_view(&store, "session");
    assert_eq!((state.completed, state.total, state.items.len()), (0, 1, 1));
    assert_eq!(state.items[0].subject, "remaining");
    let compact = build_compact_task_snapshot(&store).unwrap();
    assert_eq!(compact.revision(), state.revision);
    assert_eq!(compact.items().len(), 1);
    assert_eq!(compact.items()[0].subject(), "remaining");
    assert_eq!(store.list().len(), 2);
    assert!(store
        .transition_with_progress(remaining.id(), TaskStatusData::Completed, 4)
        .is_err());
    assert_eq!(state.items[0].blocked_by_sequences, vec![2]);
    assert_eq!(compact.items()[0].blocked_by_sequences(), &[2]);
    assert!(compact.render_companion().contains("blocked by #2"));
}

#[test]
fn compact_task_snapshot_none_without_tasks() {
    let store = access_with_active_batch();
    let access: &dyn TaskAccess = &store;
    assert!(build_compact_task_snapshot(access).is_none());
}

#[test]
fn task_state_view_from_snapshot_matches_single_access_read() {
    let store = access_with_active_batch();
    let access: &dyn TaskAccess = &store;
    access.create_task(task_spec("当前批次"), 2).unwrap();

    let snapshot = access.tracking_snapshot();
    let from_access = build_task_state_view(access, "session-a");
    let from_snapshot = build_task_state_view_from_snapshot(&snapshot, "session-a");

    assert_eq!(from_snapshot, from_access);
    assert_eq!(from_snapshot.revision, snapshot.revision().get());
}

#[test]
fn task_state_view_from_snapshot_projects_only_the_current_batch() {
    let store = access_with_active_batch();
    let access: &dyn TaskAccess = &store;
    access.create_task(task_spec("旧批次任务"), 2).unwrap();
    access
        .create_batch(BatchCreateSpecData::try_new("next".into()).unwrap(), 3)
        .unwrap();
    access.create_task(task_spec("当前批次任务"), 4).unwrap();

    let snapshot = access.tracking_snapshot();
    let state = build_task_state_view_from_snapshot(&snapshot, "session-c");

    assert_eq!(state.revision, snapshot.revision().get());
    assert_eq!(
        state.current_batch.as_ref().unwrap().summary.as_deref(),
        Some("next")
    );
    assert_eq!(state.total, 1);
    assert_eq!(state.items.len(), 1);
    assert_eq!(state.items[0].subject, "当前批次任务");
}
