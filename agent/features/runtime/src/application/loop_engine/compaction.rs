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

pub(crate) struct CompactionCoordinator {
    context: ContextCoordinator,
    usage: RunUsageTracker,
    published_state: crate::application::published_state::PublishedStateRegistry,
    event_sink: crate::application::loop_engine::chat::ChatEventSinkHandle,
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
            session_id: runtime_context.skill_load_session_id().to_string(),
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
        let decision = self
            .context
            .compaction_decision(request)
            .await
            .map_err(|error| LoopEngineError::Adapter(error.to_string()))?;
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
        let source_revision = execution
            .context_window()
            .map(|window| window.backing_revision)
            .ok_or_else(|| LoopEngineError::Adapter("ContextWindowData 尚未构建".to_string()))?;
        let request = execution
            .context_request()
            .cloned()
            .ok_or_else(|| LoopEngineError::Adapter("ContextRequestData 尚未冻结".to_string()))?;
        let outcome = self
            .context
            .compact(
                &request,
                source_revision,
                progress,
                task_snapshot,
                cancellation,
            )
            .await
            .map_err(|error| {
                LoopEngineError::Adapter(format!("上下文压缩失败（{}）", error.compact_reason()))
            })?;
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
