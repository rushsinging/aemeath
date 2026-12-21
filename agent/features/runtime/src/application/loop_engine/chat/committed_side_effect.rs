use async_trait::async_trait;

use crate::application::activity::ActivityCoordinator;
use crate::application::loop_engine::chat::{ChatEventSink, RuntimeStreamEvent};
use crate::application::tool::agent::{ToolCall, ToolExecution};
use hook::{HookDispatcher, HookInvocationData};
use std::path::Path;
use std::sync::Arc;

#[async_trait]
pub(crate) trait CommittedSideEffectHandler: Send + Sync {
    fn accepts(&self, execution: &ToolExecution) -> bool;

    async fn observe(
        &self,
        call: &ToolCall,
        execution: &ToolExecution,
        step_id: &sdk::RunStepId,
        cancel: &tokio_util::sync::CancellationToken,
    );
}

#[derive(Clone, Default)]
pub(crate) struct CommittedSideEffectDispatcher {
    handlers: Vec<Arc<dyn CommittedSideEffectHandler>>,
}

impl CommittedSideEffectDispatcher {
    pub(crate) fn new(handlers: Vec<Arc<dyn CommittedSideEffectHandler>>) -> Self {
        Self { handlers }
    }

    pub(crate) async fn observe(
        &self,
        call: &ToolCall,
        execution: &ToolExecution,
        step_id: &sdk::RunStepId,
        cancel: &tokio_util::sync::CancellationToken,
    ) {
        for handler in &self.handlers {
            if handler.accepts(execution) {
                handler.observe(call, execution, step_id, cancel).await;
            }
        }
    }
}

pub(crate) struct TaskCommittedSideEffectHandler {
    access: Arc<dyn task::TaskAccess>,
    sink: crate::application::loop_engine::chat::ChatEventSinkHandle,
    session_id: String,
    hooks: Arc<dyn HookDispatcher>,
    activities: Arc<ActivityCoordinator>,
    workspace_root: std::path::PathBuf,
}

impl TaskCommittedSideEffectHandler {
    pub(crate) fn new(
        access: Arc<dyn task::TaskAccess>,
        sink: crate::application::loop_engine::chat::ChatEventSinkHandle,
        session_id: String,
        hooks: Arc<dyn HookDispatcher>,
        activities: Arc<ActivityCoordinator>,
        workspace_root: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            access,
            sink,
            session_id,
            hooks,
            activities,
            workspace_root: workspace_root.into(),
        }
    }
}

#[async_trait]
impl CommittedSideEffectHandler for TaskCommittedSideEffectHandler {
    fn accepts(&self, execution: &ToolExecution) -> bool {
        execution.outcome.task_change.is_some()
    }

    async fn observe(
        &self,
        call: &ToolCall,
        execution: &ToolExecution,
        step_id: &sdk::RunStepId,
        cancel: &tokio_util::sync::CancellationToken,
    ) {
        let Some(change) = execution.outcome.task_change.as_ref() else {
            return;
        };
        // 一次一致快照既避免跨版本拼接，也只发布仍等于本次提交修订的视图。
        // Hook 依据不可变工具事实执行，不能被后续异步提交推进的修订丢弃。
        let snapshot = self.access.tracking_snapshot();
        if snapshot.revision().get() == change.revision().get() {
            let completed = change.facts().iter().find_map(|fact| match fact {
                tools::TaskChangeFact::Completed { task_id } => Some(*task_id),
                tools::TaskChangeFact::Created { .. } => None,
            });
            let state = super::task_snapshot::build_task_event_view(
                &snapshot,
                self.session_id.clone(),
                completed,
            );
            self.sink
                .send_event(RuntimeStreamEvent::TaskStateChanged {
                    state: Box::new(state),
                })
                .await;
        } else {
            log::warn!(
                target: crate::LOG_TARGET,
                "跳过过期的 Task committed 视图: committed={} observed={}",
                change.revision().get(),
                snapshot.revision().get(),
            );
        }
        for fact in change.facts() {
            let invocation = match fact {
                tools::TaskChangeFact::Created { .. } => HookInvocationData::TaskCreated {
                    tool_input: call.input.clone(),
                    tool_output: execution.outcome.text.clone(),
                },
                tools::TaskChangeFact::Completed { .. } => HookInvocationData::TaskCompleted {
                    tool_input: call.input.clone(),
                    tool_output: execution.outcome.text.clone(),
                },
            };
            let _ = super::hook_ui::dispatch_hook(
                &self.hooks,
                self.activities.as_ref(),
                step_id,
                invocation,
                Path::new(&self.workspace_root),
                &self.session_id,
                cancel,
            )
            .await;
        }
    }
}

pub(crate) fn task_dispatcher(
    runtime_context: &crate::application::run::context::RuntimeContext,
    session_id: impl Into<String>,
    workspace_root: impl Into<std::path::PathBuf>,
) -> CommittedSideEffectDispatcher {
    CommittedSideEffectDispatcher::new(vec![Arc::new(TaskCommittedSideEffectHandler::new(
        runtime_context.task(),
        runtime_context.event_sink(),
        session_id.into(),
        runtime_context.hooks(),
        runtime_context.activities().clone(),
        workspace_root,
    ))])
}

#[cfg(test)]
#[path = "committed_side_effect_tests.rs"]
mod tests;
