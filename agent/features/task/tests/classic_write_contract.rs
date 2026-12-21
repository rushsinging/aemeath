//! 传统 TaskAccess 写入口与多目标 V3 追踪共存契约。
//!
//! 增强追踪启用时，未受保护且不改变追踪事实的经典写入必须成功并保持快照可
//! 冷恢复；受纠正保护、无依据完成或归属无法安全判定的写入必须拒绝且不改动
//! 权威状态与修订号。经典模式（追踪未启用）的语义保持不变。

use task::tracking::{
    Change::{self, *},
    GoalId, GoalRef, Operation, Proposal, Reject, Source, SourceKind, TaskRef,
};
use task::{
    BatchCreateSpecData, TaskAccess, TaskCreateSpecData, TaskIdData, TaskPersist, TaskPriorityData,
    TaskRevisionData, TaskSnapshotData, TaskStatusData, TaskStore,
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

fn batch_spec(summary: &str) -> BatchCreateSpecData {
    BatchCreateSpecData::try_new(summary.into()).unwrap()
}

/// 校验快照、编码为 V3、解码并在全新 store 上冷恢复。
fn cold_restore(snapshot: &TaskSnapshotData) -> TaskStore {
    snapshot
        .clone()
        .validate()
        .expect("snapshot must stay valid");
    let encoded = snapshot.encode().expect("V3 snapshot must encode");
    let decoded = TaskSnapshotData::decode(&encoded).expect("V3 snapshot must decode");
    let restored = TaskStore::new();
    let prepared = restored
        .prepare_restore(&decoded)
        .expect("V3 snapshot must cold restore");
    restored.commit_restore(prepared);
    restored
}

#[test]
fn enhanced_tracking_allows_safe_classic_writes_and_cold_restores_v3() {
    let store = new_goal_with_task();
    let id = TaskIdData::new(1);
    let before = store.revision();

    let edited = store
        .set_subject(id, "经典改名".into(), 2)
        .expect("unprotected classic subject edit must succeed");
    assert_eq!(
        edited.revision(),
        Some(TaskRevisionData::new(before.get() + 1))
    );
    store
        .set_description(id, "经典描述".into(), 3)
        .expect("unprotected classic description edit must succeed");
    store
        .set_priority(id, TaskPriorityData::High, 4)
        .expect("priority is outside tracked fields and must succeed");
    store
        .transition_with_progress(id, TaskStatusData::InProgress, 5)
        .expect("non-completing status progress must succeed");

    let snapshot = store.collect_snapshot();
    let encoded = snapshot.encode().expect("snapshot must encode");
    let wire = String::from_utf8(encoded).expect("snapshot must be UTF-8 JSON");
    assert!(
        wire.contains("\"schema_version\":3"),
        "tracking writes must keep V3 schema"
    );

    let restored = cold_restore(&snapshot);
    let task = restored.get(id).expect("task must survive cold restore");
    assert_eq!(task.subject(), "经典改名");
    assert_eq!(task.description(), "经典描述");
    assert_eq!(task.priority(), TaskPriorityData::High);
    assert_eq!(task.status(), TaskStatusData::InProgress);

    apply(
        &restored,
        "rename",
        vec![Change::Rename(task_ref(1), "提案改名".into())],
        false,
    )
    .expect("classic writes must not break later proposals");
    assert_eq!(restored.get(id).unwrap().subject(), "提案改名");
    cold_restore(&restored.collect_snapshot());
}

#[test]
fn enhanced_tracking_rejects_unsafe_classic_writes_without_side_effects() {
    let store = new_goal_with_task();
    apply(
        &store,
        "correct",
        vec![Change::Rename(task_ref(1), "受保护".into())],
        true,
    )
    .expect("user correction must protect subject");
    let id = TaskIdData::new(1);
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store.set_subject(id, "绕过保护".into(), 30).is_err(),
        "protected subject must reject classic write"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);

    assert!(
        store
            .transition_with_progress(id, TaskStatusData::Completed, 31)
            .is_err(),
        "completion without verified evidence must be rejected"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);

    assert!(
        store.create_task(task_spec("未归属任务"), 32).is_err(),
        "task creation without safe ownership must be rejected"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);

    assert!(
        store.delete_with_progress(id, 33).is_err(),
        "deleting a tracked task must be rejected"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);

    let restored = cold_restore(&baseline);
    apply(
        &restored,
        "describe",
        vec![Change::Describe(task_ref(1), "合法描述".into())],
        false,
    )
    .expect("rejected writes must leave later proposals usable");
    cold_restore(&restored.collect_snapshot());
}

#[test]
fn enhanced_tracking_rejects_classic_dependency_rewrite_of_protected_field() {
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
            AddTask {
                local: 2,
                goal: GoalRef::Local(1),
                subject: "回归".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        false,
    )
    .unwrap();
    apply(
        &store,
        "correct",
        vec![Change::Depend(task_ref(1), task_ref(2))],
        true,
    )
    .expect("user correction must protect dependencies");
    let baseline = store.collect_snapshot();
    let baseline_revision = store.revision();

    assert!(
        store
            .replace_dependencies(TaskIdData::new(1), Vec::new(), 40)
            .is_err(),
        "protected dependencies must reject classic rewrite"
    );
    assert_eq!(store.collect_snapshot(), baseline);
    assert_eq!(store.revision(), baseline_revision);
    cold_restore(&baseline);
}

#[test]
fn legacy_compatibility_goal_in_v3_supports_classic_lifecycle_after_cold_restore() {
    let store = new_goal_with_task();
    store.clear().unwrap();
    store
        .create_batch(batch_spec("经典批次"), 2)
        .expect("classic batch creation is metadata only");
    let first = store
        .create_task(task_spec("经典任务"), 3)
        .expect("classic task after clear must succeed");
    let snapshot = store.collect_snapshot();
    assert!(snapshot.tracking().goal(GoalId(2)).is_some());

    let restored = cold_restore(&snapshot);
    let first_id = first.value.id();
    let second = restored
        .create_task(task_spec("经典第二项"), 4)
        .expect("compat goal must accept classic task creation after cold restore");
    assert_eq!(
        restored
            .collect_snapshot()
            .tracking()
            .task(second.value.id())
            .expect("classic task must belong to compat goal")
            .goal,
        GoalId(2)
    );

    restored
        .set_subject(first_id, "经典改名".into(), 5)
        .expect("compat goal task edit must succeed");
    restored
        .transition_with_progress(first_id, TaskStatusData::Completed, 6)
        .expect("compat goal keeps classic completion semantics");
    restored
        .delete_with_progress(second.value.id(), 7)
        .expect("unreferenced compat task deletion must succeed");
    let after = restored.collect_snapshot();
    assert!(after.tracking().task(second.value.id()).is_none());

    let reloaded = cold_restore(&after);
    assert_eq!(reloaded.get(first_id).unwrap().subject(), "经典改名");
    assert_eq!(
        reloaded.get(first_id).unwrap().status(),
        TaskStatusData::Completed
    );
    apply(
        &reloaded,
        "next",
        vec![AddGoal {
            local: 1,
            description: "后续目标".into(),
            criteria: vec!["完成".into()],
        }],
        false,
    )
    .expect("compat lifecycle must keep later proposals usable");
    cold_restore(&reloaded.collect_snapshot());
}

#[test]
fn legacy_compat_task_referenced_by_receipt_rejects_classic_delete() {
    let store = new_goal_with_task();
    store.clear().unwrap();
    store
        .create_batch(batch_spec("经典批次"), 2)
        .expect("classic batch must exist");
    let created = store
        .create_task(task_spec("经典任务"), 3)
        .expect("classic task must exist");
    let restored = cold_restore(&store.collect_snapshot());
    let task_id = created.value.id();
    apply(
        &restored,
        "describe",
        vec![Change::Describe(
            TaskRef::Existing(task_id),
            "提案描述".into(),
        )],
        false,
    )
    .expect("proposal must reference the compatibility task");
    let baseline = restored.collect_snapshot();
    let baseline_revision = restored.revision();
    assert!(
        restored.delete_with_progress(task_id, 60).is_err(),
        "a compatibility task named by an applied receipt must not be deleted by classic tools"
    );
    assert_eq!(restored.collect_snapshot(), baseline);
    assert_eq!(restored.revision(), baseline_revision);
    cold_restore(&baseline);
}
