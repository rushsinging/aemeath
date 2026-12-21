use super::TaskGetResult;
use crate::domain::types::ToolSchema;
use task::{BatchCreateSpecData, TaskCreateSpecData, TaskPriorityData};

#[test]
fn task_get_result_uses_task_owned_view_without_legacy_owner() {
    let wiring = task::wire_task();
    let access = wiring.access();
    let batch = access
        .create_batch(BatchCreateSpecData::try_new("批次".into()).unwrap(), 10)
        .unwrap()
        .value;
    let task = access
        .create_task(
            TaskCreateSpecData::try_new(
                "核验输出".into(),
                "保持既有 wire".into(),
                None,
                TaskPriorityData::High,
            )
            .unwrap(),
            11,
        )
        .unwrap()
        .value;

    let value = serde_json::to_value(TaskGetResult {
        task: task::TaskViewData::from(&task),
    })
    .expect("serialize task result");
    assert_eq!(
        value,
        serde_json::json!({
            "task": {
                "id": 1,
                "task_id": "1",
                "subject": "核验输出",
                "description": "保持既有 wire",
                "status": "pending",
                "blocked_by": [],
                "priority": "high",
                "created_at": 11,
                "updated_at": 11,
                "session_id": null,
                "batch": batch.id().get(),
                "goal_id": null,
                "goal_status": null,
                "counts_toward_progress": true
            }
        })
    );
}

#[test]
fn task_get_result_schema_uses_the_task_owned_view_without_legacy_owner() {
    let schema = TaskGetResult::data_schema();
    let task_properties = schema["properties"]["task"]["properties"]
        .as_object()
        .expect("task get result properties");
    assert_eq!(
        task_properties.keys().cloned().collect::<Vec<_>>(),
        vec![
            "batch",
            "blocked_by",
            "counts_toward_progress",
            "created_at",
            "description",
            "goal_id",
            "goal_status",
            "id",
            "priority",
            "session_id",
            "status",
            "subject",
            "task_id",
            "updated_at",
        ]
    );
    assert!(!task_properties.contains_key("owner"));
    assert_eq!(task_properties["counts_toward_progress"]["type"], "boolean");
}

#[test]
fn task_get_result_accepts_legacy_task_view_without_scope_fields() {
    let legacy = serde_json::json!({
        "task": {
            "id": 1,
            "task_id": "1",
            "subject": "旧档",
            "description": "",
            "status": "pending",
            "blocked_by": [],
            "priority": "normal",
            "created_at": 1,
            "updated_at": 1,
            "session_id": null,
            "batch": 1
        }
    });
    let result: TaskGetResult = serde_json::from_value(legacy).expect("legacy wire");
    assert_eq!(result.task.goal_id(), None);
    assert_eq!(result.task.goal_status(), None);
    assert!(result.task.counts_toward_progress());
}
