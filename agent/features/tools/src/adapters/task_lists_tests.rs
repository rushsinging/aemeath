use super::*;

fn test_ctx() -> ToolExecutionContext {
    crate::domain::fakes::TestToolExecutionContextBuilder::new(std::path::PathBuf::from("."))
        .build()
}

#[tokio::test]
async fn task_lists_discovers_historical_and_current_batches() {
    let access: Arc<dyn task::TaskAccess> = Arc::new(task::TaskStore::new());
    access
        .create_batch(
            task::BatchCreateSpecData::try_new("历史".into()).unwrap(),
            1,
        )
        .unwrap();
    access.archive_batch(task::BatchIdData::new(1)).unwrap();
    access
        .create_batch(
            task::BatchCreateSpecData::try_new("当前".into()).unwrap(),
            2,
        )
        .unwrap();

    let result = TaskListsTool { access }
        .call(serde_json::json!({}), &test_ctx())
        .await;

    assert!(!result.is_error, "{}", result.text);
    assert!(result.text.contains("2 task lists"));
    assert!(result
        .text
        .contains("#1 | archived | 历史 | 0 total, 0 pending, 0 in_progress, 0 completed"));
    assert!(result
        .text
        .contains("#2 | active | 当前 | 0 total, 0 pending, 0 in_progress, 0 completed"));
    let value = serde_json::to_value(result.data.unwrap()).unwrap();
    assert_eq!(value["task_lists"].as_array().unwrap().len(), 2);
    assert_eq!(value["task_lists"][0]["task_list"]["id"], "1");
    assert_eq!(value["task_lists"][0]["task_list"]["status"], "archived");
    assert_eq!(value["task_lists"][1]["task_list"]["status"], "active");
}

#[tokio::test]
async fn task_lists_filters_status_and_rejects_unknown_status() {
    let access: Arc<dyn task::TaskAccess> = Arc::new(task::TaskStore::new());
    access
        .create_batch(
            task::BatchCreateSpecData::try_new("当前".into()).unwrap(),
            1,
        )
        .unwrap();
    let tool = TaskListsTool { access };

    let active = tool
        .call(serde_json::json!({"status": "active"}), &test_ctx())
        .await;
    assert_eq!(active.data.unwrap().task_lists.len(), 1);

    let invalid = tool
        .call(serde_json::json!({"status": "unknown"}), &test_ctx())
        .await;
    assert!(invalid.is_error);
}

fn cancelled_goal_access() -> Arc<dyn task::TaskAccess> {
    use task::tracking::{
        Change, GoalId, GoalRef, GoalStatus, Operation, Proposal, Source, SourceKind,
    };
    let access: Arc<dyn task::TaskAccess> = Arc::new(task::TaskStore::new());
    let source = Source {
        event: "user".into(),
        kind: SourceKind::UserRequest,
        summary: "创建目标".into(),
    };
    let seed = Proposal {
        base: access.revision(),
        key: "seed".into(),
        changes: vec![
            Operation {
                source: "user".into(),
                change: Change::AddGoal {
                    local: 1,
                    description: "已取消目标".into(),
                    criteria: vec!["确认完成".into()],
                },
            },
            Operation {
                source: "user".into(),
                change: Change::AddTask {
                    local: 1,
                    goal: GoalRef::Local(1),
                    subject: "历史遗留".into(),
                    description: String::new(),
                    criteria: Vec::new(),
                },
            },
        ],
    };
    access
        .prepare_tracking(&seed, std::slice::from_ref(&source), 1)
        .unwrap()
        .confirm()
        .unwrap();
    let cancel = Proposal {
        base: access.revision(),
        key: "cancel".into(),
        changes: vec![Operation {
            source: "user".into(),
            change: Change::SetGoal(GoalRef::Existing(GoalId(1)), GoalStatus::Cancelled),
        }],
    };
    access
        .prepare_tracking(&cancel, &[source], 2)
        .unwrap()
        .confirm()
        .unwrap();
    access
}

#[tokio::test]
async fn task_lists_explains_goals_and_progress_scope_for_historical_members() {
    let tool = TaskListsTool {
        access: cancelled_goal_access(),
    };

    let result = tool.call(serde_json::json!({}), &test_ctx()).await;

    assert!(!result.is_error, "{}", result.text);
    assert!(
        result
            .text
            .contains("0 total, 0 pending, 0 in_progress, 0 completed"),
        "{}",
        result.text
    );
    assert!(
        result
            .text
            .contains("records: 1 total (1 excluded from progress)"),
        "{}",
        result.text
    );
    assert!(
        result
            .text
            .contains("goals: #1 cancelled (0 of 1 count toward progress)"),
        "{}",
        result.text
    );
    let value = serde_json::to_value(result.data.unwrap()).unwrap();
    let summary = &value["task_lists"][0];
    assert_eq!(summary["stats"]["progress_total"], 0);
    assert_eq!(summary["stats"]["record_total"], 1);
    assert_eq!(summary["stats"]["excluded_total"], 1);
    assert_eq!(
        summary["task_list"]["goals"],
        serde_json::json!([{
            "id": 1,
            "status": "cancelled",
            "progress_total": 0,
            "record_total": 1,
            "excluded_total": 1
        }])
    );
}
