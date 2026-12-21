use super::{format_task_list_summary_line, format_task_view_line};

#[test]
fn historical_cancelled_goal_member_is_marked_in_view_line() {
    let line = format_task_view_line(&serde_json::json!({
        "id": 3,
        "task_id": "3",
        "status": "pending",
        "subject": "历史遗留",
        "goal_id": 2,
        "goal_status": "cancelled",
        "counts_toward_progress": false
    }));
    assert!(line.contains("pending"), "{line}");
    assert!(line.contains("goal #2 cancelled"), "{line}");
    assert!(line.contains("not counted in progress"), "{line}");
    assert!(line.contains("historical record"), "{line}");
}

#[test]
fn counted_goal_member_is_marked_in_view_line() {
    let line = format_task_view_line(&serde_json::json!({
        "id": 1,
        "task_id": "1",
        "status": "pending",
        "subject": "仍待办",
        "goal_id": 1,
        "goal_status": "active",
        "counts_toward_progress": true
    }));
    assert!(line.contains("goal #1 active"), "{line}");
    assert!(line.contains("counted in progress"), "{line}");
    assert!(!line.contains("historical record"), "{line}");
}

#[test]
fn view_line_keeps_legacy_payload_without_progress_scope() {
    let line = format_task_view_line(&serde_json::json!({
        "id": "task_1",
        "status": "pending",
        "subject": "旧载荷"
    }));
    assert_eq!(line, "task_1 · pending · 旧载荷");
}

#[test]
fn summary_line_separates_progress_records_shown_and_goals() {
    let line = format_task_list_summary_line(&serde_json::json!({
        "task_list": {
            "id": "2",
            "summary": "当前请求",
            "status": "active",
            "goals": [
                { "id": 1, "status": "active", "progress_total": 1, "record_total": 1, "excluded_total": 0 },
                { "id": 2, "status": "cancelled", "progress_total": 0, "record_total": 1, "excluded_total": 1 }
            ]
        },
        "stats": {
            "total": 1,
            "pending": 1,
            "in_progress": 0,
            "completed": 0,
            "progress_total": 1,
            "record_total": 2,
            "excluded_total": 1
        },
        "matched_tasks": 2
    }))
    .expect("summary line");
    assert!(
        line.contains("pending:1 doing:0 completed:0 total:1"),
        "{line}"
    );
    assert!(line.contains("progress:1 records:2 excluded:1"), "{line}");
    assert!(line.contains("shown:2"), "{line}");
    assert!(
        line.contains("goals: #1 active (1/1 counted), #2 cancelled (0/1 counted)"),
        "{line}"
    );
}

#[test]
fn summary_line_keeps_legacy_payload_without_scope_fields() {
    let line = format_task_list_summary_line(&serde_json::json!({
        "task_list": {
            "id": "tl_1",
            "summary": "旧列表",
            "status": "active"
        },
        "stats": { "total": 3, "pending": 1, "in_progress": 1, "completed": 1 }
    }))
    .expect("summary line");
    assert!(
        line.contains("pending:1 doing:1 completed:1 total:3"),
        "{line}"
    );
    assert!(!line.contains("progress:"), "{line}");
    assert!(!line.contains("goals:"), "{line}");
}
