use super::task_list::membership_note;
use crate::domain::types::task_get::{TaskGetInput, TaskGetResult};
use crate::domain::{ToolExecutionContext, TypedTool, TypedToolResult};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use task::{TaskAccess, TaskIdData, TaskViewData};

pub struct TaskGetTool {
    pub access: Arc<dyn TaskAccess>,
}

#[cfg(test)]
#[path = "task_get_tests.rs"]
mod tests;

fn current_task(
    access: &dyn TaskAccess,
    value: &str,
) -> Result<(task::TaskData, TaskViewData), String> {
    let seq = TaskIdData::parse_tool_input(value)
        .map(TaskIdData::get)
        .map_err(|_| format!("Task ID must be a non-zero decimal number: {value}"))?;
    let not_found = || format!("Task not found: {value}");
    let batch = access.current_batch().ok_or_else(not_found)?;
    let snapshot = access.batch_snapshot(batch).ok_or_else(not_found)?;
    let task = snapshot
        .tasks()
        .iter()
        .find(|task| task.seq() == seq)
        .cloned()
        .ok_or_else(not_found)?;
    let view = snapshot.task_view(task.id()).ok_or_else(not_found)?;
    Ok((task, view))
}

#[async_trait]
impl TypedTool for TaskGetTool {
    type Output = TaskGetResult;
    fn name(&self) -> &str {
        "TaskGet"
    }
    fn description(&self) -> &str {
        share::i18n::tools::task::task_get("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::task::task_get(lang))
    }
    fn input_schema(&self) -> Value {
        use crate::domain::types::ToolSchema;
        TaskGetInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        use crate::domain::types::ToolSchema;
        TaskGetResult::data_schema()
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
    ) -> TypedToolResult<TaskGetResult> {
        let args: TaskGetInput = match serde_json::from_value(input) {
            Ok(args) => args,
            Err(error) => return TypedToolResult::error(format!("invalid input: {error}")),
        };
        let (task, view) = match current_task(self.access.as_ref(), &args.task_id) {
            Ok(found) => found,
            Err(error) => return TypedToolResult::error(error),
        };
        TypedToolResult::success(
            format!(
                "Task #{}: {} ({}) — {}",
                task.seq(),
                task.subject(),
                task.phase().as_str(),
                membership_note(&view)
            ),
            TaskGetResult { task: view },
        )
    }
}
