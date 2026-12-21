use super::task_list::{goals_summary_text, task_list_metadata};
use crate::domain::types::task_list::TaskListStats;
use crate::domain::types::task_lists::{TaskListSummary, TaskListsInput, TaskListsResult};
use crate::domain::{ToolExecutionContext, TypedTool, TypedToolResult};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use task::{BatchStatusData, TaskAccess};

pub struct TaskListsTool {
    pub access: Arc<dyn TaskAccess>,
}

#[async_trait]
impl TypedTool for TaskListsTool {
    type Output = TaskListsResult;

    fn name(&self) -> &str {
        "TaskLists"
    }

    fn description(&self) -> &str {
        share::i18n::tools::task::task_lists("en")
    }

    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::task::task_lists(lang))
    }

    fn input_schema(&self) -> Value {
        use crate::domain::types::ToolSchema;
        TaskListsInput::data_schema()
    }

    fn data_schema(&self) -> Value {
        use crate::domain::types::ToolSchema;
        TaskListsResult::data_schema()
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
    ) -> TypedToolResult<TaskListsResult> {
        let args: TaskListsInput = match serde_json::from_value(input) {
            Ok(args) => args,
            Err(error) => return TypedToolResult::error(format!("invalid input: {error}")),
        };
        let status = match args.status.as_deref() {
            None => None,
            Some("active") => Some(BatchStatusData::Active),
            Some("paused") => Some(BatchStatusData::Paused),
            Some("archived") => Some(BatchStatusData::Archived),
            Some(value) => {
                return TypedToolResult::error(format!("invalid task list status: {value}"))
            }
        };
        let task_lists = self
            .access
            .list_batch_snapshots()
            .into_iter()
            .filter(|snapshot| status.is_none_or(|status| snapshot.batch().status() == status))
            .map(|snapshot| {
                let stats = TaskListStats::from(&snapshot);
                TaskListSummary {
                    task_list: task_list_metadata(&snapshot),
                    stats,
                }
            })
            .collect::<Vec<_>>();
        let mut text = format!("{} task lists", task_lists.len());
        for list in &task_lists {
            text.push_str(&format!(
                "\n#{} | {} | {} | {} total, {} | records: {} total ({} excluded from progress) | goals: {}",
                list.task_list.id,
                list.task_list.status,
                list.task_list.summary,
                list.stats.total,
                list.stats,
                list.stats.record_total,
                list.stats.excluded_total,
                goals_summary_text(&list.task_list.goals),
            ));
        }
        TypedToolResult::success(text, TaskListsResult { task_lists })
    }
}

#[cfg(test)]
#[path = "task_lists_tests.rs"]
mod tests;
