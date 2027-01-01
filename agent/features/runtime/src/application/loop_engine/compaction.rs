use crate::application::loop_engine::chat::ChatEventSink;
use async_trait::async_trait;

use crate::application::context::coordination::{
    apply_automatic_compact_outcome, ContextCoordinator,
};
use crate::application::loop_engine::{CompactProgressView, LoopEngineError};
use crate::application::run::context::{RunUsageTracker, RuntimeContext};
use crate::application::run::execution_state::RunExecutionState;
use crate::ports::CompactOutcome;

#[cfg(test)]
#[path = "compaction_tests.rs"]
mod compaction_tests;

/// 压缩提交后的用户可见文案（手动 `/compact` 与自动压缩降级回执同源）。
///
/// 仅使用稳定的质量分类与降级分块计数；不携带摘要正文，也不透出
/// `LocalFallback` / `PartialMapFallback` 内部的 provider 原始错误。
pub(crate) fn compact_committed_notice(
    quality: &context::compact::CompactSummaryQuality,
) -> String {
    use context::compact::CompactSummaryQuality;
    match quality {
        CompactSummaryQuality::Llm => "✓ 上下文压缩完成".to_string(),
        CompactSummaryQuality::LocalOnly => "✓ 上下文压缩完成（本地摘要）".to_string(),
        CompactSummaryQuality::LocalFallback(_) => "上下文压缩已回退到本地摘要".to_string(),
        CompactSummaryQuality::PartialMapFallback {
            degraded_chunks, ..
        } => format!("上下文压缩完成，{degraded_chunks} 个分块回退到本地摘要"),
        CompactSummaryQuality::LlmWithLocalBudgetDegradation => {
            "上下文压缩完成，摘要已按预算在本地精简".to_string()
        }
    }
}

/// 压缩未提交的用户可见文案（手动 `/compact` 与自动压缩异常回执同源）。
///
/// 仅使用稳定的 `CompactSkipReason::label()`，不携带 provider 原始错误。
pub(crate) fn compact_skipped_notice(reason: context::compact::CompactSkipReason) -> String {
    use context::compact::CompactSkipReason;
    match reason {
        CompactSkipReason::ResumeProtection => "Not enough messages to compact.".to_string(),
        _ => format!("上下文压缩未提交（{}），保留原会话。", reason.label()),
    }
}

/// 自动压缩终态返回用户可见回执（`None` = 不刷屏）。
///
/// 正常成功（LLM 摘要）与预期中性跳过（恢复保护、Hook 阻止、结构版本冲突）
/// 不回执；真实失败、真实熔断、取消、部分/全量回退或本地精简才回执，
/// 文案与手动路径同源且已脱敏。
pub(crate) fn automatic_compact_receipt(outcome: &CompactOutcome) -> Option<String> {
    use context::compact::CompactSkipReason;
    match outcome {
        CompactOutcome::Committed(result) => {
            if result.quality.is_model_success() {
                None
            } else {
                Some(compact_committed_notice(&result.quality))
            }
        }
        CompactOutcome::Skipped(reason) => {
            let notify = reason.is_failure()
                || reason.is_circuit_breaker()
                || matches!(reason, CompactSkipReason::Cancelled);
            notify.then(|| compact_skipped_notice(*reason))
        }
    }
}

#[async_trait]
pub(crate) trait CompactionObserver: Send {
    /// 压缩终态回调。取材只消费 `CompactOutcome::Committed` 携带的冻结快照
    /// 切分结果（#2240 AC-10）：Runtime 侧的 ContextWindow 可能已包含压缩期间
    /// 新追加的消息，NEVER 用它重算 PreCompact 反思 / 记忆的丢弃段。
    async fn on_compacted(&mut self, _outcome: &CompactOutcome) -> Result<(), LoopEngineError> {
        Ok(())
    }
}

pub(crate) struct NoopCompactionObserver;

#[async_trait]
impl CompactionObserver for NoopCompactionObserver {}

/// 分发 `PreCompact` Hook；收到 `Block` directive 时返回 `true`，
/// 由调用方短路本次压缩并产出 `CompactOutcome::Skipped(CompactSkipReason::HookBlocked)`。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn is_blocked_by_pre_compact_hook(
    hook_port: &std::sync::Arc<dyn hook::HookDispatcher>,
    activities: &crate::application::activity::ActivityCoordinator,
    run_step_id: &sdk::RunStepId,
    workspace_root: &std::path::Path,
    main_session_id: &str,
    run_steps: usize,
    messages_count: usize,
    cancellation: &tokio_util::sync::CancellationToken,
) -> bool {
    let dispatch = crate::application::loop_engine::chat::hook_ui::dispatch_hook(
        hook_port,
        activities,
        run_step_id,
        hook::HookInvocationData::PreCompact {
            run_steps,
            messages_count,
        },
        workspace_root,
        main_session_id,
        cancellation,
    )
    .await;
    if crate::application::loop_engine::chat::hook_ui::dispatch_is_blocking(&dispatch) {
        log::info!(
            target: crate::LOG_TARGET,
            "[compact] PreCompact hook blocked compaction run_steps={run_steps} messages_count={messages_count}"
        );
        return true;
    }
    false
}

/// 将压缩 LLM 调用的汇总 token 用量写入共享 `UsageSink`（`/usage` 事实源）。
///
/// 本地压缩或上游未上报用量时静默跳过；`metrics.model` 形如 `"provider/model"`，
/// 未携带 provider 前缀时回退到会话模型元信息。
pub(crate) fn record_compact_usage(
    sink: &dyn crate::ports::UsageSink,
    session_id: &str,
    run_id: &sdk::RunId,
    run_step_id: &sdk::RunStepId,
    fallback_model: &crate::ports::ModelInfo,
    metrics: &context::compact::CompactMetricsData,
) {
    if metrics.provider.usage_calls == 0 {
        return;
    }
    let to_u32 = |value: Option<u64>| value.map(|count| u32::try_from(count).unwrap_or(u32::MAX));
    let usage = crate::ports::TokenUsageData {
        input_tokens: to_u32(metrics.provider.usage_input_tokens),
        output_tokens: to_u32(metrics.provider.usage_output_tokens),
        cache_write_tokens: to_u32(metrics.provider.usage_cache_write_tokens),
        cache_read_tokens: to_u32(metrics.provider.usage_cache_read_tokens),
        reasoning_tokens: to_u32(metrics.provider.usage_reasoning_tokens),
    };
    let mut model = fallback_model.clone();
    if let Some((provider, model_name)) = metrics
        .model
        .as_deref()
        .and_then(|label| label.split_once('/'))
    {
        model.provider = provider.to_owned();
        model.model = model_name.to_owned();
    }
    let context = crate::application::model::usage::UsageRecordContext {
        session_id: sdk::SessionId::new(session_id),
        run_id: run_id.clone(),
        run_step_id: run_step_id.clone(),
        model_invocation_id: sdk::ModelInvocationId::new_v7(),
        model,
    };
    crate::application::model::invocation::record_successful_usage(
        sink,
        context,
        usage,
        crate::application::model::invocation::unix_timestamp_millis,
    );
}

pub(crate) struct CompactionCoordinator {
    context: ContextCoordinator,
    usage: RunUsageTracker,
    published_state: crate::application::published_state::PublishedStateRegistry,
    event_sink: crate::application::loop_engine::chat::ChatEventSinkHandle,
    hooks: std::sync::Arc<dyn hook::HookDispatcher>,
    activities: std::sync::Arc<crate::application::activity::ActivityCoordinator>,
    usage_sink: std::sync::Arc<dyn crate::ports::UsageSink>,
    fallback_model: crate::ports::ModelInfo,
    session_id: String,
}

impl CompactionCoordinator {
    pub(crate) fn from_context(runtime_context: &RuntimeContext) -> Self {
        Self {
            context: ContextCoordinator::new(runtime_context.context().clone())
                .with_compact_resolver(runtime_context.compact_model_resolver()),
            usage: runtime_context.usage(),
            published_state: runtime_context.published_state(),
            event_sink: runtime_context.event_sink(),
            hooks: runtime_context.hooks(),
            activities: runtime_context.activities().clone(),
            usage_sink: runtime_context.usage_sink(),
            fallback_model: runtime_context.provider_ref().model.clone(),
            session_id: runtime_context.main_session_id().to_string(),
        }
    }

    pub(crate) async fn needs_compaction(
        &self,
        execution: &mut RunExecutionState,
    ) -> Result<bool, LoopEngineError> {
        let request = execution
            .context_request()
            .ok_or_else(|| LoopEngineError::Adapter("ContextRequestData 尚未冻结".to_string()))?;
        let window = self
            .context
            .build_window(request)
            .await
            .map_err(|error| LoopEngineError::Adapter(error.to_string()))?;
        let decision = window.compaction_decision.clone();
        if decision.needed {
            log::warn!(
                target: crate::LOG_TARGET,
                "[compact] over_threshold tokens={} threshold={} effective_window={} reason={:?}",
                decision.decision_token_count,
                decision.threshold,
                decision.effective_window,
                decision.reason
            );
        }
        let status = self
            .published_state
            .update_context_budget(self.session_id.clone(), &decision);
        self.event_sink
            .send_event(
                crate::application::loop_engine::chat::RuntimeStreamEvent::RuntimeStatusChanged {
                    status: Box::new(status),
                },
            )
            .await;
        *execution.context_window_mut() = Some(window);
        Ok(decision.needed)
    }

    pub(crate) async fn compact<O>(
        &self,
        execution: &mut RunExecutionState,
        observer: &mut O,
        progress: std::sync::Arc<dyn CompactProgressView>,
        task_snapshot: Option<task::CompactTaskSnapshotData>,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> Result<(), LoopEngineError>
    where
        O: CompactionObserver,
    {
        let (source_revision, messages_count) = execution
            .context_window()
            .map(|window| (window.backing_revision, window.messages.len()))
            .ok_or_else(|| LoopEngineError::Adapter("ContextWindowData 尚未构建".to_string()))?;
        let request = execution
            .context_request()
            .cloned()
            .ok_or_else(|| LoopEngineError::Adapter("ContextRequestData 尚未冻结".to_string()))?;
        let outcome = if is_blocked_by_pre_compact_hook(
            &self.hooks,
            self.activities.as_ref(),
            &request.step_id,
            &request.workspace_root,
            &self.session_id,
            execution.step_ordinal(),
            messages_count,
            &cancellation,
        )
        .await
        {
            CompactOutcome::Skipped(context::compact::CompactSkipReason::HookBlocked)
        } else {
            self.context
                .compact(
                    &request,
                    source_revision,
                    progress,
                    task_snapshot,
                    cancellation,
                )
                .await
                .map_err(|error| {
                    LoopEngineError::Adapter(format!(
                        "上下文压缩失败（{}）",
                        error.compact_reason()
                    ))
                })?
        };
        match &outcome {
            CompactOutcome::Skipped(reason) => {
                let (tokens, threshold) = execution
                    .context_window()
                    .map(|window| {
                        (
                            window.compaction_decision.decision_token_count,
                            window.compaction_decision.threshold,
                        )
                    })
                    .unwrap_or_default();
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[compact] skipped_while_needed reason={reason:?} tokens={tokens} threshold={threshold}"
                );
            }
            CompactOutcome::Committed(result) => {
                record_compact_usage(
                    self.usage_sink.as_ref(),
                    &self.session_id,
                    &request.run_id,
                    &request.step_id,
                    &self.fallback_model,
                    &result.metrics,
                );
                log::info!(
                    target: crate::LOG_TARGET,
                    "[compact] committed summary_chars={} recent_messages={} quality={:?}",
                    result.summary.chars().count(),
                    result.recent_messages.len(),
                    result.quality
                );
            }
        }
        apply_automatic_compact_outcome(&outcome, &self.usage, execution.context_window_mut());
        observer.on_compacted(&outcome).await?;
        // 自动压缩终态回执走既有可见通道（SystemMessage）；不发送会改变手动
        // `/compact` 状态的 `CompactOperationCompleted` / `RolledBack`。
        if let Some(notice) = automatic_compact_receipt(&outcome) {
            self.event_sink
                .send_event(
                    crate::application::loop_engine::chat::RuntimeStreamEvent::SystemMessage(
                        notice,
                    ),
                )
                .await;
        }
        Ok(())
    }
}

/// 把 Runtime 的 [`CompactProgressView`]（SDK 视图 stage）适配为 Context 的
/// `CompactProgressFn` 闭包。
pub(crate) fn compact_progress_adapter(
    view: std::sync::Arc<dyn CompactProgressView>,
) -> std::sync::Arc<dyn context::compact::CompactProgressFn> {
    std::sync::Arc::new(
        move |stage: context::compact::CompactStageData,
              work: context::compact::CompactWorkData| {
            let view_stage = match stage {
                context::compact::CompactStageData::Preparing => sdk::CompactStageView::Preparing,
                context::compact::CompactStageData::Generating => sdk::CompactStageView::Generating,
                context::compact::CompactStageData::Mapping => sdk::CompactStageView::Mapping,
                context::compact::CompactStageData::Reducing => sdk::CompactStageView::Reducing,
                context::compact::CompactStageData::Refreshing => sdk::CompactStageView::Refreshing,
                context::compact::CompactStageData::Finalizing => sdk::CompactStageView::Finalizing,
            };
            let view_work = match work {
                context::compact::CompactWorkData::Indeterminate => {
                    sdk::CompactWorkView::Indeterminate
                }
                context::compact::CompactWorkData::Determinate { completed, total } => {
                    let (Ok(completed), Ok(total)) =
                        (u32::try_from(completed), u32::try_from(total))
                    else {
                        return;
                    };
                    sdk::CompactWorkView::Determinate { completed, total }
                }
            };
            view.emit(view_stage, view_work);
        },
    )
}
