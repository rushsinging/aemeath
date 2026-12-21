use super::*;

fn test_ctx() -> ToolExecutionContext {
    crate::domain::fakes::TestToolExecutionContextBuilder::new(std::path::PathBuf::from("."))
        .build()
}

fn submit_tracking(
    access: &dyn task::TaskAccess,
    key: &str,
    changes: Vec<task::tracking::Change>,
    now: u64,
) {
    let proposal = task::tracking::Proposal {
        base: access.revision(),
        key: key.into(),
        changes: changes
            .into_iter()
            .map(|change| task::tracking::Operation {
                source: "user".into(),
                change,
            })
            .collect(),
    };
    let source = task::tracking::Source {
        event: "user".into(),
        kind: task::tracking::SourceKind::UserRequest,
        summary: "调整任务".into(),
    };
    access
        .prepare_tracking(&proposal, &[source], now)
        .unwrap()
        .confirm()
        .unwrap();
}

fn active_and_cancelled_goal_access() -> Arc<dyn task::TaskAccess> {
    use task::tracking::{Change, GoalId, GoalRef, GoalStatus};
    let access: Arc<dyn task::TaskAccess> = Arc::new(task::TaskStore::new());
    submit_tracking(
        access.as_ref(),
        "seed",
        vec![
            Change::AddGoal {
                local: 1,
                description: "继续的目标".into(),
                criteria: vec!["确认完成".into()],
            },
            Change::AddTask {
                local: 1,
                goal: GoalRef::Local(1),
                subject: "仍待办".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
            Change::AddGoal {
                local: 2,
                description: "已取消目标".into(),
                criteria: vec!["确认完成".into()],
            },
            Change::AddTask {
                local: 2,
                goal: GoalRef::Local(2),
                subject: "历史遗留".into(),
                description: String::new(),
                criteria: Vec::new(),
            },
        ],
        1,
    );
    submit_tracking(
        access.as_ref(),
        "cancel",
        vec![Change::SetGoal(
            GoalRef::Existing(GoalId(2)),
            GoalStatus::Cancelled,
        )],
        2,
    );
    access
}

#[tokio::test]
async fn task_list_uses_current_batch_sequences_for_ids_and_dependencies() {
    let access: Arc<dyn task::TaskAccess> = Arc::new(task::TaskStore::new());
    access
        .create_batch(
            task::BatchCreateSpecData::try_new("旧请求".into()).unwrap(),
            1,
        )
        .unwrap();
    access
        .create_task(
            task::TaskCreateSpecData::try_new(
                "旧任务".into(),
                String::new(),
                None,
                task::TaskPriorityData::Normal,
            )
            .unwrap(),
            2,
        )
        .unwrap();
    access
        .create_batch(
            task::BatchCreateSpecData::try_new("当前请求".into()).unwrap(),
            3,
        )
        .unwrap();
    let first = access
        .create_task(
            task::TaskCreateSpecData::try_new(
                "前置".into(),
                String::new(),
                None,
                task::TaskPriorityData::Normal,
            )
            .unwrap(),
            4,
        )
        .unwrap()
        .value;
    let second = access
        .create_task(
            task::TaskCreateSpecData::try_new(
                "后续".into(),
                String::new(),
                None,
                task::TaskPriorityData::Normal,
            )
            .unwrap(),
            5,
        )
        .unwrap()
        .value;
    access
        .replace_dependencies(second.id(), vec![first.id()], 6)
        .unwrap();

    let list = TaskListTool {
        access: access.clone(),
    };
    let result = list.call(serde_json::json!({}), &test_ctx()).await;

    assert!(!result.is_error, "{}", result.text);
    let data = serde_json::to_value(result.data.unwrap()).unwrap();
    let tasks = data["tasks"].clone();
    assert_eq!(tasks.as_array().unwrap().len(), 2);
    assert_eq!(tasks[0]["id"], 2);
    assert_eq!(tasks[1]["id"], 3);
    assert_eq!(tasks[0]["task_id"], "1");
    assert_eq!(tasks[1]["task_id"], "2");
    assert_eq!(tasks[1]["blocked_by"], serde_json::json!(["1"]));
    assert_eq!(data["task_list"]["id"], "2");
    assert_eq!(data["stats"]["total"], 2);
    assert!(result.text.contains("Task list #2: 当前请求"));
    assert!(result
        .text
        .contains("2 tasks (2 pending, 0 in_progress, 0 completed)"));
    assert!(result.text.contains("1. pending — 前置"));
    assert!(result.text.contains("2. pending — 后续 (blocked by #1)"));

    access
        .transition_with_progress(first.id(), task::TaskStatusData::Completed, 7)
        .unwrap();
    let ready = list
        .call(serde_json::json!({"status":"pending"}), &test_ctx())
        .await;
    assert!(!ready.text.contains("blocked by"), "{}", ready.text);
    let rows = serde_json::to_value(ready.data.unwrap()).unwrap();
    assert_eq!(rows["tasks"][0]["task_id"], "2");
    assert_eq!(rows["tasks"][0]["blocked_by"], serde_json::json!([]));
    let get = crate::adapters::task_get::TaskGetTool {
        access: access.clone(),
    };
    let detail = get
        .call(serde_json::json!({"task_id":"2"}), &test_ctx())
        .await;
    assert_eq!(
        serde_json::to_value(detail.data.unwrap()).unwrap()["task"],
        rows["tasks"][0]
    );
    let update = crate::adapters::task_update::TaskUpdateTool {
        access: access.clone(),
    };
    for (key, value) in [("priority", "high"), ("status", "in_progress")] {
        let result = update
            .call(
                serde_json::json!({"task_id":"2", "key":key, "value":value}),
                &test_ctx(),
            )
            .await;
        assert!(!result.is_error, "{}", result.text);
        assert!(result.data.unwrap().blocked_by.is_empty());
    }
    assert_eq!(access.get(second.id()).unwrap().blocked_by(), &[first.id()]);
}

#[tokio::test]
async fn task_list_and_get_preserve_tracked_phases_and_filter_exactly() {
    use task::tracking::{Change, Operation, Phase, Proposal, Source, SourceKind, TaskRef};
    let access: Arc<dyn task::TaskAccess> = Arc::new(task::TaskStore::new());
    access
        .create_batch(
            task::BatchCreateSpecData::try_new("batch".into()).unwrap(),
            1,
        )
        .unwrap();
    let mut changes = Vec::new();
    for phase in [
        Phase::Paused,
        Phase::Blocked,
        Phase::Cancelled,
        Phase::Pending,
    ] {
        let spec = task::TaskCreateSpecData::try_new(
            phase.as_str().into(),
            String::new(),
            None,
            task::TaskPriorityData::Normal,
        )
        .unwrap();
        let id = access.create_task(spec, 2).unwrap().value.id();
        if phase != Phase::Pending {
            changes.push(Operation {
                source: "user".into(),
                change: Change::SetPhase(TaskRef::Existing(id), phase),
            });
        }
    }
    let request = Proposal {
        base: access.revision(),
        key: "update".into(),
        changes,
    };
    let source = Source {
        event: "user".into(),
        kind: SourceKind::UserRequest,
        summary: "调整任务".into(),
    };
    access
        .prepare_tracking(&request, &[source], 3)
        .unwrap()
        .confirm()
        .unwrap();
    let list = TaskListTool {
        access: access.clone(),
    };
    let get = crate::adapters::task_get::TaskGetTool { access };
    for status in ["paused", "blocked", "cancelled", "pending"] {
        let result = list
            .call(serde_json::json!({"status": status}), &test_ctx())
            .await;
        assert!(
            result
                .text
                .contains("1 pending, 0 in_progress, 0 completed, 1 paused, 1 blocked"),
            "{}",
            result.text
        );
        let data = serde_json::to_value(result.data.unwrap()).unwrap();
        assert_eq!(data["tasks"].as_array().unwrap().len(), 1);
        let item = &data["tasks"][0];
        assert_eq!(item["status"], status);
        let detail = get
            .call(serde_json::json!({"task_id": item["task_id"]}), &test_ctx())
            .await;
        assert!(detail.text.contains(&format!("({status})")));
        assert_eq!(
            serde_json::to_value(detail.data.unwrap()).unwrap()["task"],
            *item
        );
    }
}

#[tokio::test]
async fn task_list_queries_archived_batch_by_id() {
    let access: Arc<dyn task::TaskAccess> = Arc::new(task::TaskStore::new());
    access
        .create_batch(
            task::BatchCreateSpecData::try_new("历史请求".into()).unwrap(),
            1,
        )
        .unwrap();
    access
        .create_task(
            task::TaskCreateSpecData::try_new(
                "历史任务".into(),
                String::new(),
                None,
                task::TaskPriorityData::Normal,
            )
            .unwrap(),
            2,
        )
        .unwrap();
    access.archive_batch(task::BatchIdData::new(1)).unwrap();

    let result = TaskListTool { access }
        .call(serde_json::json!({"task_list_id": "1"}), &test_ctx())
        .await;

    assert!(!result.is_error, "{}", result.text);
    let data = serde_json::to_value(result.data.unwrap()).unwrap();
    assert_eq!(data["task_list"]["status"], "archived");
    assert_eq!(data["tasks"][0]["subject"], "历史任务");
}

#[tokio::test]
async fn task_list_separates_progress_from_historical_records_and_goal_scope() {
    let access = active_and_cancelled_goal_access();
    let result = TaskListTool {
        access: access.clone(),
    }
    .call(serde_json::json!({}), &test_ctx())
    .await;

    assert!(!result.is_error, "{}", result.text);
    assert!(
        result
            .text
            .contains("Progress: 1 tasks (1 pending, 0 in_progress, 0 completed)"),
        "{}",
        result.text
    );
    assert!(
        result.text.contains("Records: 2 total, 2 shown"),
        "{}",
        result.text
    );
    let lines = result.text.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 5, "{}", result.text);
    assert!(
        lines[3].contains("1. pending — 仍待办")
            && lines[3].contains("goal #1 active")
            && lines[3].contains("counted in progress"),
        "{}",
        lines[3]
    );
    assert!(
        lines[4].contains("2. pending — 历史遗留")
            && lines[4].contains("goal #2 cancelled")
            && lines[4].contains("not counted in progress")
            && lines[4].contains("historical record"),
        "{}",
        lines[4]
    );

    let data = serde_json::to_value(result.data.unwrap()).unwrap();
    assert_eq!(data["matched_tasks"], 2);
    assert_eq!(data["stats"]["progress_total"], 1);
    assert_eq!(data["stats"]["record_total"], 2);
    assert_eq!(data["stats"]["excluded_total"], 1);
    assert_eq!(data["tasks"][0]["status"], "pending");
    assert_eq!(data["tasks"][0]["goal_id"], 1);
    assert_eq!(data["tasks"][0]["goal_status"], "active");
    assert_eq!(data["tasks"][0]["counts_toward_progress"], true);
    assert_eq!(data["tasks"][1]["status"], "pending");
    assert_eq!(data["tasks"][1]["goal_id"], 2);
    assert_eq!(data["tasks"][1]["goal_status"], "cancelled");
    assert_eq!(data["tasks"][1]["counts_toward_progress"], false);
    assert_eq!(
        data["task_list"]["goals"],
        serde_json::json!([
            {
                "id": 1,
                "status": "active",
                "progress_total": 1,
                "record_total": 1,
                "excluded_total": 0
            },
            {
                "id": 2,
                "status": "cancelled",
                "progress_total": 0,
                "record_total": 1,
                "excluded_total": 1
            }
        ])
    );
}

#[tokio::test]
async fn task_list_reports_filtered_row_count_without_changing_progress_totals() {
    let access = active_and_cancelled_goal_access();
    let result = TaskListTool {
        access: access.clone(),
    }
    .call(serde_json::json!({"status": "pending"}), &test_ctx())
    .await;

    assert!(!result.is_error, "{}", result.text);
    assert!(
        result
            .text
            .contains("Records: 2 total, 2 shown (status=pending)"),
        "{}",
        result.text
    );
    let data = serde_json::to_value(result.data.unwrap()).unwrap();
    assert_eq!(data["matched_tasks"], 2);
    assert_eq!(data["stats"]["progress_total"], 1);
    assert_eq!(data["stats"]["record_total"], 2);

    let empty = TaskListTool { access }
        .call(serde_json::json!({"status": "completed"}), &test_ctx())
        .await;
    let empty_data = serde_json::to_value(empty.data.unwrap()).unwrap();
    assert_eq!(empty_data["matched_tasks"], 0);
    assert_eq!(empty_data["stats"]["record_total"], 2);
    assert!(empty.text.contains("Records: 2 total, 0 shown"));
}
