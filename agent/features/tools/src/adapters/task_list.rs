use crate::domain::types::task_list::{
    TaskListGoalSummary, TaskListInput, TaskListMetadata, TaskListResult, TaskListStats,
};
use crate::domain::{ToolExecutionContext, TypedTool, TypedToolResult};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use task::{BatchIdData, TaskAccess, TaskViewData};

pub struct TaskListTool {
    pub access: Arc<dyn TaskAccess>,
}

#[cfg(test)]
#[path = "task_list_tests.rs"]
mod tests;

pub(super) fn status_name(status: task::BatchStatusData) -> String {
    format!("{status:?}").to_ascii_lowercase()
}

/// Explains goal ownership, goal state and progress scope for one task row.
pub(super) fn membership_note(view: &TaskViewData) -> String {
    let scope = if view.counts_toward_progress() {
        "counted in progress".to_owned()
    } else {
        "not counted in progress, historical record".to_owned()
    };
    match (view.goal_id(), view.goal_status()) {
        (Some(id), Some(status)) => format!("goal #{id} {status} ({scope})"),
        (Some(id), None) => format!("goal #{id} (unknown status; {scope})"),
        (None, _) => format!("no goal ({scope})"),
    }
}

fn format_task_line(task: &task::TaskData, view: &TaskViewData) -> String {
    let blocked_by = view
        .blocking_sequences()
        .iter()
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>();
    let blocked = if blocked_by.is_empty() {
        String::new()
    } else {
        format!(" (blocked by {})", blocked_by.join(", "))
    };
    format!(
        "{}. {} — {}{} [{}]",
        task.seq(),
        task.phase().as_str(),
        task.subject(),
        blocked,
        membership_note(view)
    )
}

/// Builds list metadata from the same domain read model used by task rows.
pub(super) fn task_list_metadata(snapshot: &task::TaskBatchSnapshotData) -> TaskListMetadata {
    let batch = snapshot.batch();
    let views = snapshot.task_views();
    let goals = snapshot
        .goals()
        .into_iter()
        .map(|(goal_id, status)| {
            let id = goal_id.0;
            let record_total = views
                .iter()
                .filter(|view| view.goal_id() == Some(id))
                .count();
            let progress_total = views
                .iter()
                .filter(|view| view.goal_id() == Some(id) && view.counts_toward_progress())
                .count();
            TaskListGoalSummary {
                id,
                status: status.as_str().to_owned(),
                progress_total,
                record_total,
                excluded_total: record_total.saturating_sub(progress_total),
            }
        })
        .collect();
    TaskListMetadata {
        id: batch.id().to_string(),
        summary: batch.summary().unwrap_or_default().to_owned(),
        status: status_name(batch.status()),
        created_at: batch.created_at(),
        last_active_turn: batch.last_active_turn(),
        silence_turns: batch.silence_turns(),
        goals,
    }
}

pub(super) fn goals_summary_text(goals: &[TaskListGoalSummary]) -> String {
    if goals.is_empty() {
        return "none".to_owned();
    }
    goals
        .iter()
        .map(|goal| {
            format!(
                "#{} {} ({} of {} count toward progress)",
                goal.id, goal.status, goal.progress_total, goal.record_total
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[async_trait]
impl TypedTool for TaskListTool {
    type Output = TaskListResult;
    fn name(&self) -> &str {
        "TaskListGet"
    }
    fn description(&self) -> &str {
        share::i18n::tools::task::task_list("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::task::task_list(lang))
    }
    fn input_schema(&self) -> Value {
        use crate::domain::types::ToolSchema;
        TaskListInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        use crate::domain::types::ToolSchema;
        TaskListResult::data_schema()
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn call(
        &self,
        input: Value,
        _ctx: &ToolExecutionContext,
    ) -> TypedToolResult<TaskListResult> {
        let args: TaskListInput = match serde_json::from_value(input) {
            Ok(args) => args,
            Err(error) => return TypedToolResult::error(format!("invalid input: {error}")),
        };
        let status = args.status.as_deref().filter(|value| {
            matches!(
                *value,
                "pending"
                    | "in_progress"
                    | "completed"
                    | "deleted"
                    | "paused"
                    | "blocked"
                    | "cancelled"
            )
        });
        let target_batch = match args.task_list_id.as_deref() {
            Some(value) => match value.parse::<u64>() {
                Ok(id) if id > 0 => BatchIdData::new(id),
                _ => return TypedToolResult::error(format!("invalid task list id: {value}")),
            },
            None => match self.access.current_batch() {
                Some(id) => id,
                None => {
                    return TypedToolResult::success(
                        "No current task list",
                        TaskListResult {
                            task_list: None,
                            stats: TaskListStats::default(),
                            matched_tasks: 0,
                            tasks: Vec::new(),
                        },
                    )
                }
            },
        };
        let snapshot = match self.access.batch_snapshot(target_batch) {
            Some(snapshot) => snapshot,
            None => return TypedToolResult::error(format!("task list {target_batch} not found")),
        };
        let all_tasks = snapshot.tasks();
        let mut rows = all_tasks
            .iter()
            .zip(snapshot.task_views())
            .collect::<Vec<_>>();
        if let Some(status) = status {
            rows.retain(|(task, _)| task.phase().as_str() == status);
        }
        let stats = TaskListStats::from(&snapshot);
        let matched_tasks = rows.len();
        let filter_suffix = status
            .map(|status| format!(" (status={status})"))
            .unwrap_or_default();
        let batch = snapshot.batch();
        let mut message = format!(
            "Task list #{}: {}\nProgress: {} tasks ({stats})\nRecords: {} total, {matched_tasks} shown{filter_suffix}",
            batch.id(),
            batch.summary().unwrap_or_default(),
            stats.progress_total,
            stats.record_total,
        );
        for (task, view) in &rows {
            message.push('\n');
            message.push_str(&format_task_line(task, view));
        }
        TypedToolResult::success(
            message,
            TaskListResult {
                task_list: Some(task_list_metadata(&snapshot)),
                stats,
                matched_tasks,
                tasks: rows.iter().map(|(_, view)| (*view).clone()).collect(),
            },
        )
    }
}
