use super::*;

fn test_ctx() -> ToolExecutionContext {
    crate::domain::fakes::TestToolExecutionContextBuilder::new(std::path::PathBuf::from("."))
        .build()
}

fn seeded_access() -> Arc<dyn task::TaskAccess> {
    let access: Arc<dyn task::TaskAccess> = Arc::new(task::TaskStore::new());
    access
        .create_batch(
            task::BatchCreateSpecData::try_new("batch".into()).unwrap(),
            1,
        )
        .unwrap();
    access
        .create_task(
            task::TaskCreateSpecData::try_new(
                "任务".into(),
                "描述".into(),
                None,
                task::TaskPriorityData::Normal,
            )
            .unwrap(),
            2,
        )
        .unwrap();
    access
}

#[tokio::test]
async fn task_get_returns_task_owned_view_for_live_task() {
    let tool = TaskGetTool {
        access: seeded_access(),
    };

    let result = tool
        .call(serde_json::json!({"task_id": "1"}), &test_ctx())
        .await;

    assert!(!result.is_error, "{}", result.text);
    let value = serde_json::to_value(result.data.unwrap()).expect("serialize task result");
    assert_eq!(value["task"]["id"], 1);
}

#[tokio::test]
async fn task_get_hides_deleted_task() {
    let access = seeded_access();
    access.delete(task::TaskIdData::new(1), 3).unwrap();
    let tool = TaskGetTool { access };

    let result = tool
        .call(serde_json::json!({"task_id": "1"}), &test_ctx())
        .await;

    assert!(result.is_error);
    assert!(result.text.contains("Task not found"));
}

#[tokio::test]
async fn task_get_rejects_zero_id_before_task_access() {
    let tool = TaskGetTool {
        access: seeded_access(),
    };

    let result = tool
        .call(serde_json::json!({"task_id": "0"}), &test_ctx())
        .await;

    assert!(result.is_error);
    assert!(result.text.contains("non-zero decimal number"));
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
                    description: "继续的目标".into(),
                    criteria: vec!["确认完成".into()],
                },
            },
            Operation {
                source: "user".into(),
                change: Change::AddTask {
                    local: 1,
                    goal: GoalRef::Local(1),
                    subject: "仍待办".into(),
                    description: String::new(),
                    criteria: Vec::new(),
                },
            },
            Operation {
                source: "user".into(),
                change: Change::AddGoal {
                    local: 2,
                    description: "已取消目标".into(),
                    criteria: vec!["确认完成".into()],
                },
            },
            Operation {
                source: "user".into(),
                change: Change::AddTask {
                    local: 2,
                    goal: GoalRef::Local(2),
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
            change: Change::SetGoal(GoalRef::Existing(GoalId(2)), GoalStatus::Cancelled),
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
async fn task_get_explains_historical_member_of_cancelled_goal() {
    let tool = TaskGetTool {
        access: cancelled_goal_access(),
    };

    let result = tool
        .call(serde_json::json!({"task_id": "2"}), &test_ctx())
        .await;

    assert!(!result.is_error, "{}", result.text);
    assert!(result.text.contains("(pending)"), "{}", result.text);
    assert!(result.text.contains("goal #2 cancelled"), "{}", result.text);
    assert!(
        result.text.contains("not counted in progress"),
        "{}",
        result.text
    );
    assert!(result.text.contains("historical record"), "{}", result.text);
    let value = serde_json::to_value(result.data.unwrap()).unwrap();
    assert_eq!(value["task"]["status"], "pending");
    assert_eq!(value["task"]["goal_id"], 2);
    assert_eq!(value["task"]["goal_status"], "cancelled");
    assert_eq!(value["task"]["counts_toward_progress"], false);
}

#[tokio::test]
async fn task_get_reports_active_goal_member_as_counted() {
    let tool = TaskGetTool {
        access: cancelled_goal_access(),
    };

    let result = tool
        .call(serde_json::json!({"task_id": "1"}), &test_ctx())
        .await;

    assert!(!result.is_error, "{}", result.text);
    assert!(result.text.contains("goal #1 active"), "{}", result.text);
    assert!(
        result.text.contains("counted in progress"),
        "{}",
        result.text
    );
    assert!(
        !result.text.contains("historical record"),
        "{}",
        result.text
    );
    let value = serde_json::to_value(result.data.unwrap()).unwrap();
    assert_eq!(value["task"]["goal_id"], 1);
    assert_eq!(value["task"]["goal_status"], "active");
    assert_eq!(value["task"]["counts_toward_progress"], true);
}
