//! model_invocation — 调 Provider、组装流、提取 tool_calls、记录 usage。
//!
//! 对应设计：`docs/design/02-modules/runtime/02-module-boundaries.md` §2。
//!
//! 职责：
//! - 调 `ProviderPort` 发起 LLM 调用
//! - 组装流式响应
//! - 提取 tool_calls
//! - 记录 `TokenUsageData` -> 构造 `UsageRecordData` 经 `RuntimeStreamEvent::Usage` 路径发出
//! - 退避重试：仅对 Retryable(超时/5xx/429 RateLimited/流中断) 指数退避重试（#1951）
//! - Fatal(4xx / !retryable) 直接失败；context 超限 -> compact
//! - 重试期 emit `ModelInvocationRetrying{attempt}`
//!
//! 状态：无（产出 `ModelInvocation` VO 交回 Run Step）
//! 消费：`ProviderPort`、`ReasoningPort`
//!
//! 实现由 #875 负责。

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use provider::{ProviderError, ProviderErrorKind, ProviderResponseChunk};
use tokio_util::sync::CancellationToken;

use crate::application::constants::{DEFAULT_MAX_ATTEMPTS, INITIAL_BACKOFF, MAX_BACKOFF};
use crate::application::context::coordination::ContextCoordinator;
use crate::application::loop_engine::chat::{
    thinking_observability::thinking_replay_stats, ChatEventSinkHandle, InvocationEventReducer,
    InvocationResponse,
};
use crate::application::loop_engine::llm_strategy::{
    build_step_token_usage, extract_invocation_context,
};
use crate::application::loop_engine::{LoopEngineError, ModelStep, StepTokenUsage};
use crate::application::run::context::RuntimeContext;
use crate::application::run::execution_state::RunExecutionState;
use crate::application::tool::agent::ToolCall;
use crate::ports::ProviderRequestData;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetryDecision {
    RetryAfter(Duration),
    Compact,
    Fail,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RetryPolicy {
    max_attempts: u32,
    max_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            max_backoff: MAX_BACKOFF,
        }
    }
}

impl RetryPolicy {
    pub(crate) fn decide(
        &self,
        attempt: u32,
        _visible_delta: bool,
        error: &ProviderError,
        jitter_millis: u64,
    ) -> RetryDecision {
        if error.kind == ProviderErrorKind::ContextTooLong {
            return RetryDecision::Compact;
        }
        // #1951: RateLimited 不再硬 Fail；是否重试仅看 retryable + attempt 上限
        //（与 03-loop §5「429 退避」对齐；#1343 的 429 冻结条款作废）。
        if !error.retryable || attempt >= self.max_attempts {
            return RetryDecision::Fail;
        }

        let exponential = INITIAL_BACKOFF.saturating_mul(
            1u32.checked_shl(attempt.saturating_sub(1))
                .unwrap_or(u32::MAX),
        );
        let base_delay = error.retry_after.unwrap_or(exponential);
        let delay = base_delay
            .saturating_add(Duration::from_millis(jitter_millis))
            .min(self.max_backoff);
        RetryDecision::RetryAfter(delay)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetryStep {
    Retry { attempt: u32, delay: Duration },
    Compact,
    Fail,
    Cancelled,
}

pub(crate) trait ModelInvocationSource: Send {
    fn runtime_context(&self) -> &RuntimeContext;
    fn role(&self) -> &str;
    fn request_log_context(&self, parent: &logging::LogContext) -> logging::LogContext;
    fn context_size(&self, execution: &RunExecutionState) -> usize;
    fn committed_delta(&self) -> bool;
    fn build_reducer(&self) -> InvocationEventReducer<ChatEventSinkHandle>;
    /// #1494：边流边执行句柄（默认无；Main observer 装配后提供）。
    fn streaming_tool(
        &self,
    ) -> Option<&Arc<crate::application::loop_engine::chat::streaming_tool::StreamingToolExecutor>>
    {
        None
    }
    fn extract_tool_calls(&self, response: &InvocationResponse) -> Vec<ToolCall>;
}

pub(crate) struct ModelInvocationContext<'a, O> {
    observer: &'a mut O,
}

impl<'a, O> ModelInvocationContext<'a, O>
where
    O: ModelInvocationObserver,
{
    pub(crate) fn new(observer: &'a mut O) -> Self {
        Self { observer }
    }

    pub(crate) async fn invoke(
        self,
        execution: &mut RunExecutionState,
        run_id: &sdk::RunId,
        step_id: &sdk::RunStepId,
        invocation_id: &sdk::ModelInvocationId,
        cancel: &CancellationToken,
    ) -> Result<(ModelStep, StepTokenUsage), LoopEngineError> {
        invoke_model_impl(
            self.observer,
            execution,
            run_id,
            step_id,
            invocation_id,
            cancel,
        )
        .await
    }
}

#[async_trait]
pub(crate) trait ModelInvocationObserver: ModelInvocationSource {
    async fn on_window(&mut self, _execution: &RunExecutionState) {}
    async fn pump_while_invoking<T: Send>(
        &mut self,
        invocation: impl std::future::Future<Output = T> + Send,
    ) -> T {
        invocation.await
    }
    async fn on_retry(&mut self, attempt: u32, delay: Duration);
    async fn on_retry_cancelled(&mut self) {}
    async fn on_response(
        &mut self,
        _execution: &mut RunExecutionState,
        _response: &InvocationResponse,
        _elapsed_secs: f64,
    ) {
    }
    async fn classify_terminal(
        &mut self,
        execution: &mut RunExecutionState,
        response: &InvocationResponse,
        calls: Vec<ToolCall>,
        usage: StepTokenUsage,
        cancel: &CancellationToken,
    ) -> Result<(ModelStep, StepTokenUsage), LoopEngineError>;
}

pub(crate) async fn orchestrate_model_invocation(
    observer: &mut impl ModelInvocationObserver,
    execution: &mut RunExecutionState,
    run_id: &sdk::RunId,
    step_id: &sdk::RunStepId,
    invocation_id: &sdk::ModelInvocationId,
    cancel: &CancellationToken,
) -> Result<(ModelStep, StepTokenUsage), LoopEngineError> {
    ModelInvocationContext::new(observer)
        .invoke(execution, run_id, step_id, invocation_id, cancel)
        .await
}

async fn invoke_model_impl(
    observer: &mut impl ModelInvocationObserver,
    execution: &mut RunExecutionState,
    run_id: &sdk::RunId,
    step_id: &sdk::RunStepId,
    invocation_id: &sdk::ModelInvocationId,
    cancel: &CancellationToken,
) -> Result<(ModelStep, StepTokenUsage), LoopEngineError> {
    if execution.context_window().is_none() {
        if let Some(request) = execution.context_request() {
            let coordinator = ContextCoordinator::new(observer.runtime_context().context().clone());
            let window = coordinator
                .build_window(request)
                .await
                .map_err(|error| LoopEngineError::Adapter(error.to_string()))?;
            *execution.context_window_mut() = Some(window);
        }
    }
    let window = execution
        .context_window()
        .cloned()
        .ok_or_else(|| LoopEngineError::Adapter("ContextWindowData 尚未构建".to_string()))?;
    observer.on_window(execution).await;
    let invocation_context = extract_invocation_context(&window);
    let mapping_summary =
        crate::application::loop_engine::llm_strategy::invocation_mapping_log_summary(
            &invocation_context,
        );
    log::debug!(
        target: crate::LOG_TARGET,
        "context_window_mapped_to_invocation messages={} system_len={} tool_schemas={} reminder_messages={}",
        mapping_summary.messages,
        mapping_summary.system_len,
        mapping_summary.tool_schemas,
        mapping_summary.reminder_messages,
    );
    crate::application::loop_engine::llm_log::log_llm_input(
        invocation_context.messages_for_api(),
        window.messages.len(),
        &invocation_context.system,
        &invocation_context.tool_schemas,
        observer.role(),
    );

    let binding = observer.runtime_context().provider();
    let reasoning = observer
        .runtime_context()
        .reasoning()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .requested();
    let started = Instant::now();
    let mut coordinator = ModelInvocationCoordinator::new();
    let response = loop {
        // #1494 / #1581：每次 provider 尝试（含同一次 invoke 内的 retry）前重置
        // 边流边执行缓冲——上一次尝试（流中断 / retry / compact / 新 invoke）
        // 残留的旁路结果丢弃：失败尝试的 step 结果不得混入成功尝试，否则产生
        // 无 tool_use 配对的孤儿 tool_result，被 Responses API 以 400 拒绝。
        if let Some(executor) = observer.streaming_tool() {
            executor.reset_for_invocation(step_id, cancel.clone()).await;
        }
        let request_context = observer.request_log_context(&logging::capture());
        let mut reducer = observer.build_reducer();
        let provider = binding.provider.clone();
        let model = binding.model.model.clone();
        let max_tokens = binding.max_tokens;
        let messages = invocation_context.messages_for_api().to_vec();
        let system = invocation_context.system.clone();
        let static_prefix_len = invocation_context.static_prefix_len;
        // provider 出口才序列化（内部全程 tools::ToolDefinition 稳定类型）。
        let tools: Vec<serde_json::Value> = window
            .tool_schemas
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .unwrap_or_default();
        let stream_cancel = cancel.clone();
        let committed_delta = observer.committed_delta();
        let invocation = async {
            let mut request = ProviderRequestData::new(model, messages, max_tokens, reasoning);
            request.system = system;
            request.static_prefix_len = static_prefix_len;
            request.tools = tools;
            request.cancellation = stream_cancel.clone();
            let replay = thinking_replay_stats(request.messages.as_ref());
            log::debug!(
                target: crate::LOG_TARGET,
                "provider_invocation_request_ready model={} messages={} system_len={} tool_schemas={} \
                 thinking_blocks={} thinking_chars={} text_chars={} thinking_share_pm={}",
                request.model,
                request.messages.len(),
                request.system.len(),
                request.tools.len(),
                replay.blocks,
                replay.thinking_chars,
                replay.text_chars,
                replay.share_pm(),
            );
            // 取消真相源单通道（#2146）：request.cancellation = stream_cancel。
            let stream = provider
                .invoke_stream(&binding.model, &request)
                .await
                .map_err(|error| (error, false))?;
            coordinator
                .pull_stream(stream, &stream_cancel, committed_delta, |event| {
                    reducer.apply(event)
                })
                .await
        };
        let result =
            logging::instrument(request_context, observer.pump_while_invoking(invocation)).await;
        match result {
            Ok((response, _)) => break response,
            Err((error, _)) if error.is_cancelled() || cancel.is_cancelled() => {
                return Err(LoopEngineError::Cancelled);
            }
            Err((error, visible_delta)) => {
                match coordinator
                    .handle_failure(&error, visible_delta, cancel)
                    .await
                {
                    RetryStep::Retry { attempt, delay } => {
                        observer.on_retry(attempt, delay).await;
                    }
                    RetryStep::Cancelled => {
                        observer.on_retry_cancelled().await;
                        return Err(LoopEngineError::Cancelled);
                    }
                    RetryStep::Compact => {
                        return Err(LoopEngineError::NeedsCompaction(error.to_string()));
                    }
                    RetryStep::Fail => return Err(LoopEngineError::Adapter(error.to_string())),
                }
            }
        }
    };
    let elapsed_secs = started.elapsed().as_secs_f64();
    let runtime_context = observer.runtime_context();
    record_successful_usage(
        runtime_context.usage_sink().as_ref(),
        crate::application::model::usage::UsageRecordContext {
            session_id: sdk::SessionId::new(runtime_context.skill_load_session_id()),
            run_id: run_id.clone(),
            run_step_id: step_id.clone(),
            model_invocation_id: invocation_id.clone(),
            model: binding.model.clone(),
        },
        response.usage.clone(),
        unix_timestamp_millis,
    );
    observer.runtime_context().usage().update_with_heuristic(
        crate::application::model::token_usage::normalized_total_tokens(&response.usage),
        window.token_estimation.total_tokens as u64,
    );
    let usage = build_step_token_usage(
        &response,
        observer.context_size(execution) as u64,
        window.token_estimation.system_tokens,
        window.token_estimation.tool_schema_tokens,
        window.token_estimation.message_tokens,
    );
    execution.append_message(response.assistant_message.clone());
    execution.record_step_message(response.assistant_message.clone());
    observer
        .on_response(execution, &response, elapsed_secs)
        .await;
    let calls = observer.extract_tool_calls(&response);
    crate::application::loop_engine::llm_log::log_llm_output_and_tool_calls(
        binding.model.provider.as_str(),
        &response,
        &calls,
        elapsed_secs,
        observer.role(),
    );
    observer
        .classify_terminal(execution, &response, calls, usage, cancel)
        .await
}

#[derive(Debug, Default)]
pub(crate) struct ModelInvocationCoordinator {
    policy: RetryPolicy,
    attempt: u32,
}

impl ModelInvocationCoordinator {
    pub(crate) fn new() -> Self {
        Self {
            policy: RetryPolicy::default(),
            attempt: 1,
        }
    }

    /// Pull and reduce one provider attempt.
    ///
    /// `delta_is_committed` is deliberately supplied by the caller: main-chat
    /// deltas are already projected to a user-visible sink, while sub-agent deltas
    /// go to a no-op sink. The resulting flag is diagnostic (and may inform future
    /// presentation policy), but does not determine retry eligibility.
    /// A stream ending without a reducer-produced terminal value is a protocol failure.
    pub(crate) async fn pull_stream<T, S, Apply>(
        &self,
        mut stream: S,
        cancel: &CancellationToken,
        delta_is_committed: bool,
        mut apply: Apply,
    ) -> Result<(T, bool), (ProviderError, bool)>
    where
        S: Stream<Item = ProviderResponseChunk> + Unpin,
        Apply: FnMut(ProviderResponseChunk) -> Result<Option<T>, ProviderError>,
    {
        let mut committed_delta = false;
        loop {
            let event = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    // Reducers own stream cleanup (for example closing an
                    // active text/thinking block), so cancellation must pass through
                    // the same terminal failure path before control returns.
                    let error = ProviderError::cancelled();
                    let _ = apply(ProviderResponseChunk::Error(error.clone()));
                    return Err((error, committed_delta));
                }
                event = stream.next() => event,
            };

            let Some(event) = event else {
                let error = missing_terminal_error();
                // A raw EOF has no provider terminal frame, so synthesize the
                // retryable failure through the reducer before returning to the
                // coordinator. This lets stream consumers close any active
                // text/thinking block before the next attempt starts.
                let _ = apply(ProviderResponseChunk::Error(error.clone()));
                return Err((error, committed_delta));
            };
            let terminal_event = event.is_terminal();
            if matches!(event, ProviderResponseChunk::Content(_)) && delta_is_committed {
                committed_delta = true;
            }
            match apply(event) {
                Ok(Some(value)) if terminal_event => return Ok((value, committed_delta)),
                Ok(Some(_)) => return Err((non_terminal_value_error(), committed_delta)),
                Err(error) => return Err((error, committed_delta)),
                Ok(None) if terminal_event => {
                    return Err((missing_terminal_error(), committed_delta));
                }
                Ok(None) => {}
            }
        }
    }

    pub(crate) async fn handle_failure(
        &mut self,
        error: &ProviderError,
        visible_delta: bool,
        cancel: &CancellationToken,
    ) -> RetryStep {
        let jitter_millis = deterministic_jitter_millis(self.attempt);
        match self
            .policy
            .decide(self.attempt, visible_delta, error, jitter_millis)
        {
            RetryDecision::Compact => RetryStep::Compact,
            RetryDecision::Fail => RetryStep::Fail,
            RetryDecision::RetryAfter(delay) => {
                self.attempt += 1;
                let attempt = self.attempt;
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => RetryStep::Cancelled,
                    _ = tokio::time::sleep(delay) => RetryStep::Retry { attempt, delay },
                }
            }
        }
    }
}

fn non_terminal_value_error() -> ProviderError {
    ProviderError::fatal(
        ProviderErrorKind::Protocol,
        "invocation reducer returned a terminal value for a non-terminal event",
    )
}

fn missing_terminal_error() -> ProviderError {
    ProviderError::retryable(
        ProviderErrorKind::StreamTruncated,
        "provider stream ended without terminal event",
    )
}

fn deterministic_jitter_millis(attempt: u32) -> u64 {
    if attempt <= 1 {
        0
    } else {
        u64::from(attempt.wrapping_mul(73) % 251)
    }
}

/// 共享 Usage 记账路径：模型调用成功与反思成功 terminal 都经此函数落一条
/// `UsageRecordData`；`usage` 未报告任何 token 时静默跳过。
pub(crate) fn record_successful_usage(
    sink: &dyn crate::ports::UsageSink,
    context: crate::application::model::usage::UsageRecordContext,
    usage: crate::ports::TokenUsageData,
    clock: impl Fn() -> u64,
) {
    let factory = crate::application::model::usage::UsageRecordFactory::new(clock);
    if let Some(record) = factory.build_from_raw_usage(context, usage) {
        let _ = sink.try_record(record);
    }
}

pub(crate) fn unix_timestamp_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "invocation_tests.rs"]
mod tests;
