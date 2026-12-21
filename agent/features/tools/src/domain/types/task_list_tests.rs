use super::{TaskListInput, TaskListMetadata, TaskListResult, TaskListStats};
use crate::domain::types::ToolSchema;
use task::{BatchCreateSpecData, TaskCreateSpecData, TaskPriorityData, TaskViewData};

fn task_view(subject: &str, description: &str, priority: TaskPriorityData) -> TaskViewData {
    let wiring = task::wire_task();
    let access = wiring.access();
    access
        .create_batch(BatchCreateSpecData::try_new("批次".into()).unwrap(), 10)
        .unwrap();
    let task = access
        .create_task(
            TaskCreateSpecData::try_new(subject.into(), description.into(), None, priority)
                .unwrap(),
            11,
        )
        .unwrap()
        .value;
    TaskViewData::from(&task)
}

#[test]
fn task_list_input_schema_does_not_publish_session_id() {
    let schema = TaskListInput::data_schema();
    let properties = schema["properties"]
        .as_object()
        .expect("task list schema properties");
    assert!(!properties.contains_key("session_id"));
    assert!(!properties.contains_key("sessionId"));
    assert!(properties.contains_key("status"));
    assert!(!properties.contains_key("priority"));
    assert!(properties.contains_key("task_list_id"));
}

#[test]
fn task_list_result_serializes_each_task_with_the_stable_task_view_wire() {
    let value = serde_json::to_value(TaskListResult {
        task_list: Some(TaskListMetadata {
            id: "1".into(),
            summary: "批次".into(),
            status: "active".into(),
            created_at: 10,
            last_active_turn: 0,
            silence_turns: 0,
            goals: Vec::new(),
        }),
        stats: TaskListStats {
            total: 1,
            pending: 1,
            in_progress: 0,
            completed: 0,
            progress_total: 1,
            record_total: 1,
            excluded_total: 0,
            ..TaskListStats::default()
        },
        matched_tasks: 1,
        tasks: vec![task_view(
            "核验列表",
            "保持既有 wire",
            TaskPriorityData::Urgent,
        )],
    })
    .expect("serialize task list result");

    assert_eq!(
        value,
        serde_json::json!({
            "task_list": {
                "id": "1",
                "summary": "批次",
                "status": "active",
                "created_at": 10,
                "last_active_turn": 0,
                "silence_turns": 0,
                "goals": []
            },
            "stats": {
                "total": 1,
                "pending": 1,
                "in_progress": 0,
                "completed": 0,
                "progress_total": 1,
                "record_total": 1,
                "excluded_total": 0
            },
            "matched_tasks": 1,
            "tasks": [{
                "id": 1,
                "task_id": "1",
                "subject": "核验列表",
                "description": "保持既有 wire",
                "status": "pending",
                "blocked_by": [],
                "priority": "urgent",
                "created_at": 11,
                "updated_at": 11,
                "session_id": null,
                "batch": 1,
                "goal_id": null,
                "goal_status": null,
                "counts_toward_progress": true
            }]
        })
    );
}

#[test]
fn task_list_result_schema_uses_the_task_owned_view_without_legacy_owner() {
    let schema = TaskListResult::data_schema();
    let task_properties = schema["properties"]["tasks"]["items"]["properties"]
        .as_object()
        .expect("task list result task properties");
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
}

#[test]
fn task_list_result_schema_publishes_progress_scope_and_goal_summaries() {
    let schema = TaskListResult::data_schema();
    let stats = schema["properties"]["stats"]["properties"]
        .as_object()
        .expect("stats properties");
    for field in ["progress_total", "record_total", "excluded_total"] {
        assert_eq!(stats[field]["type"], "integer", "{field}");
    }
    assert!(schema["properties"]["matched_tasks"]["type"] == "integer");
    let goals = schema["properties"]["task_list"]["properties"]["goals"]["items"]["properties"]
        .as_object()
        .expect("goal summary properties");
    for field in [
        "id",
        "status",
        "progress_total",
        "record_total",
        "excluded_total",
    ] {
        assert!(goals.contains_key(field), "{field}");
    }
}

#[test]
fn task_list_result_accepts_legacy_payload_without_scope_fields() {
    let legacy = serde_json::json!({
        "task_list": {
            "id": "1",
            "summary": "旧档列表",
            "status": "archived",
            "created_at": 1,
            "last_active_turn": 0,
            "silence_turns": 0
        },
        "stats": {
            "total": 1,
            "pending": 1,
            "in_progress": 0,
            "completed": 0
        },
        "tasks": []
    });
    let result: TaskListResult = serde_json::from_value(legacy).expect("legacy wire");
    assert_eq!(result.matched_tasks, 0);
    assert!(result.task_list.expect("metadata").goals.is_empty());
    assert_eq!(result.stats.progress_total, 0);
    assert_eq!(result.stats.record_total, 0);
    assert_eq!(result.stats.excluded_total, 0);
}
