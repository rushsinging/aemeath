use super::super::{TaskNoticeField, TaskProgress};
use task::tracking::{
    Change, GoalId, GoalRef, Operation, Proposal, Reference, Source, SourceKind, TaskRef,
    TrackingEvent,
};
use task::{TaskAccess, TaskIdData, TaskSnapshotData, TaskStore};

fn task_ref(id: u64) -> TaskRef {
    TaskRef::Existing(TaskIdData::new(id))
}

fn apply_changes(
    store: &TaskStore,
    key: &str,
    changes: Vec<Change>,
    kind: SourceKind,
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
    let catalog = [Source {
        event: key.into(),
        kind,
        summary: "证据原文 SECRET".into(),
    }];
    let prepared = store
        .prepare_tracking(&proposal, &catalog, now)
        .expect("prepare tracking proposal");
    let events = prepared.confirm().expect("confirm tracking proposal");
    let after = store.tracking_snapshot();
    (before, after, events)
}

fn seeded_store(goal_description: &str) -> TaskStore {
    let store = TaskStore::new();
    apply_changes(
        &store,
        "seed",
        vec![
            Change::AddGoal {
                local: 1,
                description: goal_description.into(),
                criteria: vec![
                    "总体通过".into(),
                    "验收甲".into(),
                    "验收乙".into(),
                    "验收".repeat(15),
                    "通过".repeat(15),
                    "复核".repeat(15),
                ],
            },
            Change::AddTask {
                local: 1,
                goal: Reference::Local(1),
                subject: "前置任务".into(),
                description: "前置描述".into(),
                criteria: Vec::new(),
            },
        ],
        SourceKind::UserRequest,
    );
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

fn pending_fields(progress: &TaskProgress) -> Vec<TaskNoticeField> {
    progress
        .pending
        .iter()
        .flat_map(|notice| notice.changes.iter().flatten().map(|change| change.field))
        .collect()
}

#[test]
fn created_task_renders_description_criteria_and_dependencies_in_budget() {
    let store = seeded_store("原始目标");
    let batch = apply_changes(
        &store,
        "create-task-with-fields",
        vec![
            Change::AddTask {
                local: 1,
                goal: GoalRef::Existing(GoalId(1)),
                subject: "新建任务".into(),
                description: "新建任务描述".into(),
                criteria: vec!["验收甲".into(), "验收乙".into()],
            },
            Change::Depend(Reference::Local(1), task_ref(1)),
        ],
        SourceKind::UserRequest,
    );
    let current = store.tracking_snapshot();
    let mut progress = TaskProgress::default();
    record_capture(&mut progress, 1, &batch);

    for (language, needles) in [
        (
            "zh",
            vec![
                "新增任务",
                "「新建任务」",
                "状态：待办",
                "描述「新建任务描述」",
                "任务要求：验收甲、验收乙",
                "依赖 新增 任务 #1",
            ],
        ),
        (
            "en",
            vec![
                "New task",
                "\"新建任务\"",
                "status: pending",
                "description \"新建任务描述\"",
                "task requirements: 验收甲, 验收乙",
                "dependencies added task #1",
            ],
        ),
    ] {
        let mut cloned = progress.clone();
        let (cursor, body) = cloned.delivery(&current, language).expect("delivery");
        let body = body.expect("created task body");
        for needle in needles {
            assert!(
                body.contains(needle),
                "{language}: missing {needle}: {body}"
            );
        }
        let created_marker = if language == "zh" {
            "新增任务"
        } else {
            "New task"
        };
        assert_eq!(
            body.matches(created_marker).count(),
            1,
            "{language}: {body}"
        );
        cloned.confirm_delivery(&cursor).expect("confirm");
        assert!(cloned.pending.is_empty(), "{language}: {body}");
    }
}

#[test]
fn created_task_defers_unshown_fields_without_repeating_heading_or_shown_fields() {
    let long_goal = "目标".repeat(40);
    let store = seeded_store(&long_goal);
    apply_changes(
        &store,
        "seed-blockers",
        (2..=5)
            .map(|local| Change::AddTask {
                local,
                goal: GoalRef::Existing(GoalId(1)),
                subject: format!("前置任务{local}"),
                description: "前置描述".into(),
                criteria: Vec::new(),
            })
            .collect(),
        SourceKind::UserRequest,
    );
    let title = "标题".repeat(40);
    let description = "描述字段".repeat(20);
    let criteria = vec!["验收".repeat(15), "通过".repeat(15), "复核".repeat(15)];
    let mut changes = vec![Change::AddTask {
        local: 1,
        goal: GoalRef::Existing(GoalId(1)),
        subject: title.clone(),
        description: description.clone(),
        criteria,
    }];
    for blocker in 1..=5 {
        changes.push(Change::Depend(Reference::Local(1), task_ref(blocker)));
    }
    let batch = apply_changes(&store, "create-long-task", changes, SourceKind::UserRequest);
    let current = store.tracking_snapshot();
    let mut progress = TaskProgress::default();
    record_capture(&mut progress, 1, &batch);

    for (language, shown, deferred, supplement) in [
        (
            "zh",
            vec!["新增任务", "状态：待办", "描述「"],
            vec!["任务要求", "依赖 新增 任务 #1"],
            vec!["（列表 #", "任务要求：", "依赖 新增 任务 #1"],
        ),
        (
            "en",
            vec!["New task", "status: pending", "description \""],
            vec!["task requirements", "dependencies added task #1"],
            vec![
                "(list #",
                "task requirements:",
                "dependencies added task #1",
            ],
        ),
    ] {
        let mut cloned = progress.clone();
        let (cursor, body) = cloned.delivery(&current, language).expect("delivery");
        let first = body.expect("first created batch");
        assert!(first.contains(&title), "{language}: {first}");
        for needle in &shown {
            assert!(
                first.contains(needle),
                "{language}: missing {needle}: {first}"
            );
        }
        for needle in &deferred {
            assert!(
                !first.contains(needle),
                "{language}: unexpectedly shown {needle}: {first}"
            );
        }
        cloned.confirm_delivery(&cursor).expect("confirm first");

        let remaining = pending_fields(&cloned);
        assert!(
            remaining.contains(&TaskNoticeField::TaskCriteria),
            "{language}: {remaining:?}"
        );
        assert!(
            remaining.contains(&TaskNoticeField::TaskBlockedBy),
            "{language}: {remaining:?}"
        );
        for field in [
            TaskNoticeField::TaskTitle,
            TaskNoticeField::TaskDescription,
            TaskNoticeField::TaskStatus,
            TaskNoticeField::TaskGoal,
        ] {
            assert!(
                !remaining.contains(&field),
                "{language}: shown field confirmed: {field:?} in {remaining:?}"
            );
        }

        let (cursor, body) = cloned.delivery(&current, language).expect("redelivery");
        let second = body.expect("supplement batch");
        for needle in &supplement {
            assert!(
                second.contains(needle),
                "{language}: missing {needle}: {second}"
            );
        }
        let created_marker = if language == "zh" {
            "新增任务"
        } else {
            "New task"
        };
        assert!(
            !second.contains(created_marker),
            "{language}: repeated creation heading: {second}"
        );
        for needle in &shown[1..] {
            assert!(
                !second.contains(needle),
                "{language}: repeated shown field {needle}: {second}"
            );
        }
        assert!(
            !second.contains(&title),
            "{language}: repeated title: {second}"
        );
        cloned.confirm_delivery(&cursor).expect("confirm second");
        assert!(cloned.pending.is_empty(), "{language}: {second}");
    }
}

#[test]
fn escaped_long_title_keeps_advancing_and_does_not_repeat_heading() {
    let long_goal = "目标".repeat(40);
    let store = seeded_store(&long_goal);
    let title = "&".repeat(60);
    let criteria = vec!["验收".repeat(15), "通过".repeat(15), "复核".repeat(15)];
    let batch = apply_changes(
        &store,
        "create-escaped-title",
        vec![
            Change::AddTask {
                local: 1,
                goal: GoalRef::Existing(GoalId(1)),
                subject: title.clone(),
                description: "描述字段".repeat(20),
                criteria,
            },
            Change::Depend(Reference::Local(1), task_ref(1)),
        ],
        SourceKind::UserRequest,
    );
    let current = store.tracking_snapshot();
    let mut progress = TaskProgress::default();
    record_capture(&mut progress, 1, &batch);

    for language in ["zh", "en"] {
        let mut cloned = progress.clone();
        let mut batches = 0usize;
        let mut seen_created_heading = 0usize;
        while !cloned.pending.is_empty() {
            let (cursor, body) = cloned.delivery(&current, language).expect("delivery");
            let body = body.expect("delivered batch");
            assert!(
                body.lines().all(|line| line.chars().count() <= 300),
                "{language}: line over entity budget: {body}"
            );
            let created_marker = if language == "zh" {
                "新增任务"
            } else {
                "New task"
            };
            if body.contains(created_marker) {
                seen_created_heading += 1;
                assert!(body.contains("&amp;"), "{language}: escaped title: {body}");
                assert!(
                    !body.contains("&amp…"),
                    "{language}: broken entity escape: {body}"
                );
            } else {
                assert!(
                    !body.contains("&amp;"),
                    "{language}: repeated title in supplement: {body}"
                );
            }
            assert!(
                body.matches(created_marker).count() <= 1,
                "{language}: duplicate creation headings: {body}"
            );
            cloned.confirm_delivery(&cursor).expect("confirm batch");
            batches += 1;
            assert!(batches < 10, "{language}: deferred delivery stalled");
        }
        assert_eq!(seen_created_heading, 1, "{language}: creation heading lost");
        assert!(batches >= 2, "{language}: expected deferred batches");
    }
}

#[test]
fn created_goal_and_task_render_criteria_and_description_in_both_languages() {
    let store = TaskStore::new();
    let batch = apply_changes(
        &store,
        "create-all",
        vec![
            Change::AddGoal {
                local: 1,
                description: "初始目标".into(),
                criteria: vec!["通过".into(), "任务验收".into()],
            },
            Change::AddTask {
                local: 1,
                goal: Reference::Local(1),
                subject: "初始任务".into(),
                description: "初始描述".into(),
                criteria: vec!["任务验收".into()],
            },
        ],
        SourceKind::UserRequest,
    );
    let current = store.tracking_snapshot();
    let mut progress = TaskProgress::default();
    progress
        .record(1, &["first".into()], batch.1.revision().get(), &batch.2)
        .expect("record");
    progress.capture_changes(None, &batch.1);

    for (language, needles) in [
        (
            "zh",
            vec![
                "新增目标 #1「初始目标」",
                "目标要求：通过",
                "新增任务",
                "「初始任务」",
                "描述「初始描述」",
                "任务要求：任务验收",
            ],
        ),
        (
            "en",
            vec![
                "New goal #1 \"初始目标\"",
                "requirements: 通过",
                "New task",
                "\"初始任务\"",
                "description \"初始描述\"",
                "task requirements: 任务验收",
            ],
        ),
    ] {
        let mut cloned = progress.clone();
        let (cursor, body) = cloned.delivery(&current, language).expect("delivery");
        let body = body.expect("created entities body");
        for needle in needles {
            assert!(
                body.contains(needle),
                "{language}: missing {needle}: {body}"
            );
        }
        cloned.confirm_delivery(&cursor).expect("confirm");
        assert!(cloned.pending.is_empty(), "{language}: {body}");
    }
}
