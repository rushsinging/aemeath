use context::ToolCallIdentityData;
use share::message::{ContentBlock, Message};
use std::sync::Arc;
use tools::published::execution::{
    ToolExecutionContext, ToolExecutionOutcome, ToolExecutionPort, ToolInvocation,
};
use tools::{ToolCatalogSnapshot, ToolOutcome};

use crate::application::context::coordination::ContextCoordinator;
use crate::application::tool::execution_supervisor::{SupervisedToolCall, ToolExecutionSupervisor};

#[derive(Debug, Clone)]
pub struct ToolExecution {
    pub call_id: sdk::ids::ToolCallId,
    pub provider_id: String,
    pub tool_name: String,
    pub outcome: ToolOutcome,
    pub typed_outcome: ToolExecutionOutcome,
    /// supervisor 测量的工具执行耗时（毫秒，#1666）；
    /// 非 supervisor 路径为 None。
    pub duration_ms: Option<u64>,
}

impl ToolExecution {
    pub fn new(call: &ToolCall, outcome: ToolOutcome) -> Self {
        Self {
            call_id: call.id.clone(),
            provider_id: call.provider_id.clone(),
            tool_name: call.name.clone(),
            typed_outcome: legacy_tool_execution_outcome(&outcome),
            outcome,
            duration_ms: None,
        }
    }

    pub fn new_typed(call: &ToolCall, typed_outcome: ToolExecutionOutcome) -> Self {
        Self {
            call_id: call.id.clone(),
            provider_id: call.provider_id.clone(),
            tool_name: call.name.clone(),
            outcome: legacy_outcome(typed_outcome.clone()),
            typed_outcome,
            duration_ms: None,
        }
    }

    pub fn from_parts(
        call_id: sdk::ids::ToolCallId,
        provider_id: String,
        tool_name: String,
        outcome: ToolOutcome,
    ) -> Self {
        Self {
            call_id,
            provider_id,
            tool_name,
            typed_outcome: legacy_tool_execution_outcome(&outcome),
            outcome,
            duration_ms: None,
        }
    }

    /// 附加 supervisor 测量的执行耗时（#1666）。
    pub fn with_duration(mut self, duration_ms: u64) -> Self {
        self.duration_ms = Some(duration_ms);
        self
    }

    /// 附加可选的 supervisor 测量耗时（#1666）：None 时保持原值。
    pub fn with_optional_duration(self, duration_ms: Option<u64>) -> Self {
        match duration_ms {
            Some(duration_ms) => self.with_duration(duration_ms),
            None => self,
        }
    }
}

#[derive(Clone)]
pub struct Agent {
    pub catalog: ToolCatalogSnapshot,
    pub execution: Arc<dyn ToolExecutionPort>,
    pub ctx: ToolExecutionContext,
    pub max_tool_concurrency: usize,
    pub agent_semaphore: Arc<tokio::sync::Semaphore>,
    pub workspace_persist: Arc<dyn project::WorkspaceWriter>,
    pub(crate) context: ContextCoordinator,
    pub(crate) session_id: share::ids::SessionId,
    pub(crate) tool_result_materializer:
        Arc<crate::application::tool::tool_result_materializer::ToolResultMaterializer>,
    pub(crate) committed_side_effects:
        crate::application::loop_engine::chat::committed_side_effect::CommittedSideEffectDispatcher,
    pub runtime_cancellation: tokio_util::sync::CancellationToken,
    /// tool call 前台等待阈值（Run scope 冻结；`None` 禁用后台化）。
    pub background_threshold: Option<std::time::Duration>,
    /// #252 PR2 通知链路：session 级后台进程运行时（Main Run 注入；
    /// Sub Run 禁用后台化故为 None）。
    pub background_processes: Option<
        std::sync::Arc<
            crate::application::background_process::session_runtime::BackgroundProcessRuntime,
        >,
    >,
    /// Sub Run 的 Workflow 归属；None 表示 main/非 workflow 调用，不做写准入。
    pub workflow_binding: Option<workflow::ServingNodeHint>,
    /// Workflow 状态探针；装配时在写工具执行前校验 attempt 仍有效。
    pub workflow_probe: Option<Arc<dyn workflow::WorkflowStateProbe>>,
}

pub use crate::domain::agent_run::ToolCall;

#[cfg(test)]
fn tool_call_cancelled_message(name: &str) -> String {
    format!("tool.call execution cancelled: tool={name}")
}

#[cfg(test)]
async fn call_tool_with_timeout(
    tool: Arc<dyn tools::Tool>,
    name: &str,
    mut input: serde_json::Value,
    ctx: &ToolExecutionContext,
) -> Result<tools::ToolResult, String> {
    if ctx.cancellation().is_cancelled() {
        return Err(tool_call_cancelled_message(name));
    }
    tools::published::schema_validation::strip_runtime_meta(&mut input);
    // 与生产 ExecutionAdapter 对齐：`timeout` 由框架消费，校验前摘除。
    tools::types::take_timeout_from_input(&mut input);
    if let Err(mismatch) =
        tools::published::schema_validation::validate_tool_input(name, &tool.input_schema(), &input)
    {
        let message = tools::published::schema_validation::format_tool_input_error(&mismatch);
        return Ok(tools::ToolResult {
            text: message.clone(),
            data: serde_json::json!({ "status": "error", "message": message }),
            is_error: true,
            error_kind: Some(tools::ToolErrorKind::InvalidInput),
            images: Vec::new(),
            task_change: None,
        });
    }
    let timeout = tool.get_timeout_secs(None, false);
    let cancellation = ctx.cancellation();
    tokio::select! {
        _ = cancellation.cancelled() => Err(tool_call_cancelled_message(name)),
        result = tokio::time::timeout(std::time::Duration::from_secs(timeout), tool.call(input, ctx)) => {
            result.map_err(|_| format!("tool.call execution timed out: tool={name}, timeout_secs={timeout}"))
        }
    }
}

impl Agent {
    #[cfg(test)]
    pub(crate) fn for_test(
        factory: &tools::composition::TestCatalogExecutionFactory,
        ctx: ToolExecutionContext,
        max_tool_concurrency: usize,
    ) -> Self {
        let ports = factory.build(ctx.clone());
        Self {
            catalog: ports.catalog(),
            execution: ports.execution(),
            workspace_persist: crate::application::run::workspace_test_support::workspace_persist(
                &ctx,
            ),
            context: ContextCoordinator::new(context::wire_isolated_context("test-session")),
            session_id: share::ids::SessionId::new("test-session"),
            tool_result_materializer:
                crate::application::tool::fakes::test_tool_result_materializer(),
            committed_side_effects: Default::default(),
            ctx,
            max_tool_concurrency,
            agent_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            runtime_cancellation: tokio_util::sync::CancellationToken::new(),
            background_threshold: None,
            background_processes: None,
            workflow_binding: None,
            workflow_probe: None,
        }
    }

    pub fn extract_tool_calls_with_ids<F>(message: &Message, mut id_for: F) -> Vec<ToolCall>
    where
        F: FnMut(&str) -> sdk::ids::ToolCallId,
    {
        message
            .content
            .iter()
            .enumerate()
            .filter_map(|(index, block)| match block {
                ContentBlock::ToolUse { id, name, input } => Some(ToolCall {
                    id: id_for(id),
                    provider_id: id.clone(),
                    name: name.clone(),
                    index,
                    input: input.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    pub fn extract_tool_calls(message: &Message) -> Vec<ToolCall> {
        Self::extract_tool_calls_with_ids(message, sdk::ids::ToolCallId::from_legacy_or_new)
    }

    #[cfg(test)]
    fn is_concurrent(&self, call: &ToolCall) -> bool {
        self.catalog
            .find(&share::tools_vocab::ToolName::new(&call.name))
            .is_some_and(|d| d.is_concurrency_safe())
    }

    #[cfg(test)]
    async fn execute_call(
        &self,
        call: &ToolCall,
        ctx: &ToolExecutionContext,
        authorization: share::tools_vocab::AuthorizationContext,
        step_id: &sdk::RunStepId,
    ) -> ToolExecution {
        let authorized_ctx = ctx.with_authorization(authorization);
        self.execute_one_with_ctx(call, &authorized_ctx, step_id)
            .await
    }

    #[cfg(test)]
    async fn execute_tools(&self, calls: &[ToolCall]) -> Vec<ToolExecution> {
        let prepared = calls
            .iter()
            .cloned()
            .map(
                |call| crate::application::tool::coordination::PreparedToolCall {
                    call,
                    authorization: share::tools_vocab::AuthorizationContext::STANDARD,
                },
            )
            .collect::<Vec<_>>();
        self.execute_prepared_tools(&prepared, &sdk::RunStepId::new_v7())
            .await
    }

    #[cfg(test)]
    async fn execute_prepared_tools(
        &self,
        calls: &[crate::application::tool::coordination::PreparedToolCall],
        step_id: &sdk::RunStepId,
    ) -> Vec<ToolExecution> {
        let semaphore = Arc::new(tokio::sync::Semaphore::new(self.max_tool_concurrency));
        let sequential = Arc::new(tokio::sync::Mutex::new(()));
        let futures = calls.iter().enumerate().map(|(position, prepared)| {
            let call = &prepared.call;
            let authorization = prepared.authorization;
            let semaphore = semaphore.clone();
            let sequential = sequential.clone();
            async move {
                if self.is_concurrent(call) {
                    let _permit = semaphore.acquire().await.expect("tool semaphore closed");
                    (
                        position,
                        self.execute_call(call, &self.ctx, authorization, step_id)
                            .await,
                    )
                } else {
                    let _serial = sequential.lock().await;
                    (
                        position,
                        self.execute_call(call, &self.ctx, authorization, step_id)
                            .await,
                    )
                }
            }
        });
        let mut results = futures::future::join_all(futures).await;
        results.sort_by_key(|(position, _)| *position);
        results.into_iter().map(|(_, result)| result).collect()
    }

    /// S4：失效 attempt 只允许继续只读；写/执行/工作区控制工具在执行前拒绝。
    fn stale_write_rejection(&self, call: &ToolCall) -> Option<ToolExecutionOutcome> {
        let binding = self.workflow_binding.as_ref()?;
        let probe = self.workflow_probe.as_ref()?;
        let descriptor = self
            .catalog
            .find(&tools::ToolName::new(call.name.as_str()))?;
        let capabilities = descriptor.required_capabilities;
        let write_like = capabilities.contains_cap(share::tools_vocab::ToolCapability::Write)
            || capabilities.contains_cap(share::tools_vocab::ToolCapability::Execute)
            || capabilities.contains_cap(share::tools_vocab::ToolCapability::WorkspaceControl)
            || capabilities.contains_cap(share::tools_vocab::ToolCapability::Dispatch)
            || capabilities.contains_cap(share::tools_vocab::ToolCapability::TaskWrite);
        if !write_like {
            return None;
        }
        let started = std::time::Instant::now();
        match probe.validate_attempt(binding) {
            Ok(()) => None,
            Err(error) => {
                let wait_ms = started.elapsed().as_millis() as u64;
                log::warn!(
                    target: crate::LOG_TARGET,
                    "workflow_stale_write_rejected workflow_id={} node_id={} attempt={} tool={} wait_ms={} outcome=blocked",
                    binding.workflow_id,
                    binding.node_id,
                    binding.attempt,
                    call.name,
                    wait_ms
                );
                Some(ToolExecutionOutcome::failure(
                    tools::ToolErrorKind::BlockedByState,
                    error.to_string(),
                ))
            }
        }
    }

    pub async fn execute_one_with_ctx(
        &self,
        call: &ToolCall,
        ctx: &ToolExecutionContext,
        step_id: &sdk::RunStepId,
    ) -> ToolExecution {
        let (outcome, duration_ms) = self.execute_one_outcome_with_ctx(call, ctx, step_id).await;
        ToolExecution::new_typed(call, outcome).with_optional_duration(duration_ms)
    }

    /// 执行单个工具并返回 outcome 与 supervisor 测量的耗时毫秒
    /// （#1666；supervisor 错误兜底路径为 None）。
    pub(crate) async fn execute_one_outcome_with_ctx(
        &self,
        call: &ToolCall,
        ctx: &ToolExecutionContext,
        step_id: &sdk::RunStepId,
    ) -> (ToolExecutionOutcome, Option<u64>) {
        if let Some(outcome) = self.stale_write_rejection(call) {
            return (outcome, Some(0));
        }
        let authorization = ctx.authorization();
        let mut input = call.input.clone();
        tools::published::schema_validation::strip_runtime_meta(&mut input);
        // per-call child cancellation：deadline 到期或用户取消时由 supervisor
        // 触发并经工具 ctx 传播；工具观察到的 cancellation 即 per-call scope，
        // 不再直接绑定 Run 级 token。
        let child_token = tokio_util::sync::CancellationToken::new();
        let child_scope =
            crate::application::run::context::RunCancellationScope::from_token(child_token.clone());
        let invocation = ToolInvocation::new(call.name.as_str(), input, ctx.scope().clone())
            .with_authorization(authorization);
        let supervisor = ToolExecutionSupervisor::new(
            Arc::clone(&self.execution),
            self.catalog.clone(),
            self.context.clone(),
        )
        .with_background_runtime(self.background_processes.clone());
        supervisor
            .execute(SupervisedToolCall {
                identity: ToolCallIdentityData {
                    session_id: self.session_id.clone(),
                    run_id: sdk::RunId::from_legacy_or_new(ctx.scope().run_id()),
                    step_id: step_id.clone(),
                    runtime_call_id: call.id.to_string(),
                    provider_call_id: Some(call.provider_id.clone()),
                    tool_name: call.name.clone(),
                    call_index: call.index,
                    agent: call.name == "Agent",
                },
                invocation,
                context: ctx.clone().with_cancellation(Arc::new(child_scope)),
                input_preview: safe_input_preview(&call.input),
                run_deadline: ctx.scope().deadline(),
                cancellation: ctx.cancellation(),
                child_cancellation: child_token,
                background_threshold: self.background_threshold,
            })
            .await
            .map(|(outcome, duration)| (outcome, Some(duration.as_millis() as u64)))
            .unwrap_or_else(|error| {
                (
                    ToolExecutionOutcome::failure(
                        tools::ToolErrorKind::Internal,
                        error.to_string(),
                    ),
                    None,
                )
            })
    }
}

fn safe_input_preview(input: &serde_json::Value) -> String {
    let rendered = serde_json::to_string(input).unwrap_or_else(|_| "<unserializable>".to_string());
    rendered.chars().take(500).collect()
}

fn legacy_tool_execution_outcome(outcome: &ToolOutcome) -> ToolExecutionOutcome {
    if outcome.is_error {
        ToolExecutionOutcome::failure(tools::ToolErrorKind::Internal, outcome.text.clone())
    } else {
        ToolExecutionOutcome::success_text(outcome.text.clone())
    }
}

pub(crate) fn legacy_outcome(outcome: ToolExecutionOutcome) -> ToolOutcome {
    match outcome {
        ToolExecutionOutcome::Success(success) => ToolOutcome::new(
            success
                .content
                .into_iter()
                .map(|block| block.text)
                .collect::<Vec<_>>()
                .join("\n"),
            success.data.unwrap_or(serde_json::Value::Null),
            Vec::new(),
        )
        .with_task_change(success.task_change),
        ToolExecutionOutcome::Failure(failure) => ToolOutcome {
            text: failure.safe_message,
            data: failure.data.unwrap_or(serde_json::Value::Null),
            is_error: true,
            images: Vec::new(),
            task_change: None,
        },
        ToolExecutionOutcome::Cancelled(cancelled) => ToolOutcome::error(cancelled.reason),
        ToolExecutionOutcome::TimedOut(details)
        | ToolExecutionOutcome::CancellationUnconfirmed(details) => {
            ToolOutcome::error(details.safe_reason)
        }
        ToolExecutionOutcome::Suspended(_) => {
            ToolOutcome::error("tool execution suspended at an unsupported ordinary-execution seam")
        }
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;

#[cfg(test)]
mod stale_tests;
