//! 普通压缩应用用例：自动/手动控制、熔断策略与冻结-生成-提交编排。
//!
//! 仓储实现 [`CompactSessionBoundary`] 只提供同一修订的快照冻结与带前置条件的
//! 原子提交；生成在写锁外进行，模型协议由适配器 [`CompactModel`] 实现。

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use share::ids::SessionId;
use share::message::Message;

use super::compact_generation::{compact_frozen_window, CompactModel, CompactWindow};
use crate::domain::compact::{
    AutoCompactAttemptIdentity, AutoCompactState, CompactMetricsData, ToolHistory,
};
use crate::domain::session::RunStepCursor;
use crate::domain::{
    CompactLlmBinding, CompactOutcome, CompactProgressFn, CompactRequestData, CompactSkipReason,
    CompactSummaryQuality, CompactTrigger, ContextPortError, SessionRevision,
};
use crate::LOG_TARGET;

/// 冻结的压缩源：同一修订下可见步骤、压缩切分点与上一份摘要。
#[derive(Clone)]
pub(crate) struct CompactSource {
    pub(crate) revision: SessionRevision,
    pub(crate) messages: Vec<Message>,
    pub(crate) visible_steps: Vec<(RunStepCursor, Vec<Message>)>,
    /// 摘要、反思取材和最终 marker 共用一个稳定的切分点。
    pub(crate) cut: Option<FrozenCompactCut>,
    pub(crate) previous_summary: Option<String>,
}

impl CompactSource {
    fn freeze(current: &crate::domain::session::CanonicalSession, context_size: usize) -> Self {
        use super::compact_generation::{frozen_compact_cut, CompactTail};

        let visible_steps = current.flattened_steps_from_marker();
        let mut messages = Vec::new();
        let mut boundaries = Vec::with_capacity(visible_steps.len());
        for (_, step) in &visible_steps {
            boundaries.push(messages.len());
            messages.extend_from_slice(step);
        }
        let tail = CompactTail::from_context(&boundaries, context_size);
        let cut = frozen_compact_cut(&messages, tail).and_then(|window| {
            let first_kept = messages.len().checked_sub(window.keep_recent)?;
            let index = boundaries
                .iter()
                .rposition(|offset| *offset <= first_kept)?;
            let start_at = visible_steps[index].0.clone();
            let tool_history = ToolHistory::freeze(current, &start_at)?;
            Some(FrozenCompactCut {
                window,
                start_at,
                tool_history,
            })
        });
        Self {
            revision: SessionRevision::new(current.revision),
            messages,
            visible_steps,
            cut,
            previous_summary: current
                .compact
                .as_ref()
                .map(|marker| marker.summary.clone()),
        }
    }
}

#[derive(Clone)]
pub(crate) struct FrozenCompactCut {
    pub(crate) window: CompactWindow,
    pub(crate) start_at: RunStepCursor,
    pub(crate) tool_history: ToolHistory,
}

/// 一次生成得到的候选摘要及其质量与计数。
pub(crate) struct GeneratedCompact {
    pub(crate) summary: String,
    pub(crate) recent_messages: Vec<Message>,
    pub(crate) quality: CompactSummaryQuality,
    pub(crate) metrics: CompactMetricsData,
}

/// 仓储向应用层压缩用例提供的内部能力：同一修订的冻结快照与条件原子提交。
///
/// 锁内最终复核、持久化后发布由实现方保证；应用层不依赖仓储具体实现。
#[async_trait]
pub(crate) trait CompactSessionBoundary: Send + Sync {
    /// 只读取一个不可变版本，切分和生成均在释放写锁后进行。
    async fn compact_snapshot(
        &self,
        session_id: &SessionId,
    ) -> Result<Arc<crate::domain::session::CanonicalSession>, ContextPortError>;

    /// 锁内复核取消、来源修订、追加前缀与结构一致性，先落盘再发布候选。
    async fn commit_generated_compact(
        &self,
        session_id: &SessionId,
        source: &CompactSource,
        generated: GeneratedCompact,
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<CompactOutcome, ContextPortError>;
}

/// 每个会话共享同一熔断状态。模型协议由装配入口指定，独立于存储实现。
pub(crate) struct CompactSessionUseCase<Model> {
    boundary: Arc<dyn CompactSessionBoundary>,
    model: std::marker::PhantomData<fn() -> Model>,
    auto_compact_state: Arc<Mutex<AutoCompactState>>,
}

#[async_trait]
impl<Model: CompactModel> crate::ports::SessionCompaction for CompactSessionUseCase<Model> {
    /// 手动压缩不消耗自动熔断预算。任一路径成功提交都会重置熔断状态。
    async fn commit_compaction(
        &self,
        request: &CompactRequestData,
    ) -> Result<CompactOutcome, ContextPortError> {
        let started = std::time::Instant::now();
        // 手动压缩不消费自动熔断预算，所有路径只在这里发一次终态。
        let result = if matches!(request.trigger, CompactTrigger::Manual) {
            let outcome = self.generate_and_commit(request).await;
            if matches!(outcome, Ok(CompactOutcome::Committed(_))) {
                self.auto_compact_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .record_success();
            }
            outcome
        } else if let Some(attempt) = self
            .begin_auto_compact_attempt(request.source.config_snapshot.auto_compact_failure_limit())
        {
            let outcome = self.generate_and_commit(request).await;
            attempt.finish(&outcome);
            outcome
        } else {
            Ok(CompactOutcome::Skipped(
                CompactSkipReason::CircuitBreakerOpen,
            ))
        };
        let trigger = match request.trigger {
            CompactTrigger::Manual => "manual",
            CompactTrigger::Automatic => "automatic",
        };
        let (outcome, reason, quality) = compact_terminal(&result);
        let metrics = match &result {
            Ok(CompactOutcome::Committed(compact)) => serde_json::to_string(&compact.metrics).ok(),
            _ => None,
        };
        log::info!(target: LOG_TARGET,
            "[compact] terminal trigger={trigger} outcome={outcome} reason={reason} quality={quality} elapsed_ms={} metrics={}",
            started.elapsed().as_millis(), metrics.as_deref().unwrap_or("null"));
        result
    }
}

impl<Model: CompactModel> CompactSessionUseCase<Model> {
    pub(crate) fn new(boundary: Arc<dyn CompactSessionBoundary>) -> Self {
        Self {
            boundary,
            model: std::marker::PhantomData,
            auto_compact_state: Arc::default(),
        }
    }

    async fn generate_and_commit(
        &self,
        request: &CompactRequestData,
    ) -> Result<CompactOutcome, ContextPortError> {
        let cancellation = &request.cancellation;
        // 快照排队和生成均可中断。提交接纳后必须将真实终态交还给熔断器和提醒管线。
        let prepare = async {
            let snapshot = self
                .boundary
                .compact_snapshot(&request.source.session_id)
                .await?;
            let source = CompactSource::freeze(&snapshot, request.source.context_size);
            drop(snapshot);
            if matches!(request.trigger, CompactTrigger::Automatic)
                && source.revision != request.source_revision
            {
                log::debug!(target: LOG_TARGET,
                    "[compact] 决策修订号落后（expected={:?}, current={:?}），按当前快照继续",
                    request.source_revision, source.revision);
            }
            let generation = self
                .generate_compact(
                    &source,
                    request.source.context_size,
                    request.progress.clone(),
                    request.task_snapshot.as_ref(),
                    request.llm.as_ref(),
                    cancellation,
                )
                .await;
            Ok::<_, ContextPortError>((source, generation))
        };
        let (source, generation) = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Ok(CompactOutcome::Skipped(CompactSkipReason::Cancelled)),
            result = prepare => result?,
        };
        let generated = match generation {
            Ok(Some(generated)) => {
                if cancellation.is_cancelled() {
                    log::debug!(
                        target: LOG_TARGET,
                        "[compact] stage=generation outcome=skipped reason=cancelled action=abort_before_commit"
                    );
                    return Ok(CompactOutcome::Skipped(CompactSkipReason::Cancelled));
                }
                generated
            }
            Ok(None) => return Ok(CompactOutcome::Skipped(CompactSkipReason::ResumeProtection)),
            Err(reason) => return Ok(CompactOutcome::Skipped(reason)),
        };
        self.boundary
            .commit_generated_compact(&request.source.session_id, &source, generated, cancellation)
            .await
    }

    /// 在冻结输入上生成候选摘要；生成失败或取消不进入提交。
    async fn generate_compact(
        &self,
        source: &CompactSource,
        context_size: usize,
        progress: Option<Arc<dyn CompactProgressFn>>,
        task_snapshot: Option<&task::CompactTaskSnapshotData>,
        llm: Option<&CompactLlmBinding>,
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<Option<GeneratedCompact>, CompactSkipReason> {
        let Some(FrozenCompactCut {
            window,
            tool_history,
            ..
        }) = source.cut.as_ref()
        else {
            return Ok(None);
        };
        let compacted = compact_frozen_window::<Model>(
            &source.messages,
            source.previous_summary.as_deref(),
            context_size,
            llm,
            progress.as_deref(),
            task_snapshot,
            cancellation,
            window,
        )
        .await?;
        let reconciled_summary =
            crate::domain::compact::CanonicalCompactSummary::decode(&compacted.summary)
                .map(crate::domain::compact::CanonicalCompactSummary::into_checkpoint)
                .map_err(|error| {
                    log::warn!(
                        target: LOG_TARGET,
                        "[compact] stage=source_verification outcome=failed reason=summary_decode_failed action=skip_generation detail={}",
                        sanitized_compact_reason(&error)
                    );
                    compact_generation_skip_reason(&error)
                })
                .and_then(|checkpoint| {
                    crate::domain::compact::reconcile_checkpoint_with_task_snapshot(
                        checkpoint,
                        task_snapshot,
                    )
                    .map_err(|error| {
                        log::warn!(
                            target: LOG_TARGET,
                            "[compact] stage=constraint_conflict outcome=failed reason=constraint_or_goal_validation action=skip_generation detail={}",
                            sanitized_compact_reason(&error)
                        );
                        compact_generation_skip_reason(&error)
                    })
                })
                .map(|checkpoint| checkpoint.with_tool_history(tool_history).render())?;
        // 提交前也预留请求侧历史标识的开销，避免新快照刚提交就无法加载。
        let stored_tokens = crate::domain::token_budget::estimate_tokens(&reconciled_summary);
        let history_tokens = crate::domain::token_budget::estimate_tokens(
            &crate::domain::compact::historical_context(&reconciled_summary),
        );
        let budget = crate::domain::token_budget::summary_budget(context_size)
            .saturating_sub(history_tokens.saturating_sub(stored_tokens));
        let summary =
            Self::append_task_snapshot_companion(&reconciled_summary, task_snapshot, budget)
                .map_err(|error| {
                    let reason = compact_generation_skip_reason(&error);
                    log::warn!(
                        target: LOG_TARGET,
                        "[compact] stage=budget_convergence outcome=failed reason={} action=skip_generation detail={}",
                        reason.label(),
                        sanitized_compact_reason(&error)
                    );
                    reason
                })?;
        Ok(Some(GeneratedCompact {
            summary,
            recent_messages: compacted.recent_messages,
            quality: compacted.quality,
            metrics: compacted.metrics,
        }))
    }

    /// 将 typed TaskData snapshot 确定性渲染为非权威 companion，并将完整 summary
    /// 收敛到同一 Context-owned summary budget。
    fn append_task_snapshot_companion(
        summary: &str,
        task_snapshot: Option<&task::CompactTaskSnapshotData>,
        budget: usize,
    ) -> Result<String, crate::domain::compact::CheckpointError> {
        let checkpoint =
            crate::domain::compact::CanonicalCompactSummary::decode(summary)?.into_checkpoint();
        let Some(snapshot) = task_snapshot.filter(|snapshot| !snapshot.items().is_empty()) else {
            return checkpoint
                .degrade_to_budget(budget)
                .map(|checkpoint| checkpoint.render());
        };

        let mut item_limit = snapshot.items().len();
        loop {
            let companion = snapshot.render_companion_with_limit(item_limit);
            if let Some(rendered) = checkpoint
                .clone()
                .render_with_companion_within_budget(&companion, budget)
            {
                return Ok(rendered);
            }
            if item_limit == 0 {
                break;
            }
            item_limit -= 1;
        }

        checkpoint
            .degrade_to_budget(budget)
            .map(|checkpoint| checkpoint.render())
    }

    fn begin_auto_compact_attempt(&self, failure_limit: u8) -> Option<AutoCompactAttemptPermit> {
        let mut state = self
            .auto_compact_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let attempt = state.try_begin_attempt()?;
        drop(state);
        Some(AutoCompactAttemptPermit {
            state: Arc::clone(&self.auto_compact_state),
            failure_limit: failure_limit.max(1),
            attempt,
            finished: false,
        })
    }

    /// 测试与诊断用的断路器快照。
    #[cfg(test)]
    pub(crate) fn auto_compact_state_snapshot(
        &self,
    ) -> crate::domain::compact::AutoCompactStateSnapshot {
        self.auto_compact_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot()
    }
}

pub(crate) fn compact_terminal(
    result: &Result<CompactOutcome, ContextPortError>,
) -> (&'static str, &'static str, &'static str) {
    match result {
        Ok(CompactOutcome::Committed(result)) => ("committed", "none", result.quality.label()),
        Ok(CompactOutcome::Skipped(reason)) => (
            if reason.is_failure() {
                "failed"
            } else {
                "skipped"
            },
            reason.label(),
            "unknown",
        ),
        Err(error) => ("failed", error.compact_reason(), "unknown"),
    }
}

pub(crate) struct AutoCompactAttemptPermit {
    pub(crate) state: Arc<Mutex<AutoCompactState>>,
    pub(crate) failure_limit: u8,
    /// 准入时绑定的熔断周期与探测角色。
    pub(crate) attempt: AutoCompactAttemptIdentity,
    pub(crate) finished: bool,
}

impl AutoCompactAttemptPermit {
    pub(crate) fn finish(mut self, outcome: &Result<CompactOutcome, ContextPortError>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match outcome {
            Ok(CompactOutcome::Committed(_)) => {
                state.record_success_for(self.attempt);
                log::info!(
                    target: LOG_TARGET,
                    "[compact] stage=commit outcome=committed action=reset_breaker"
                );
            }
            Ok(CompactOutcome::Skipped(reason)) if reason.is_failure() => {
                log::warn!(
                    target: LOG_TARGET,
                    "[compact] stage=generation outcome=failed reason={} action=record_failure",
                    reason.label()
                );
                state.record_failure(self.failure_limit, std::time::Instant::now(), self.attempt);
            }
            Ok(CompactOutcome::Skipped(reason)) => {
                // 取消/结构冲突等中性结果不构成探测失败；身份不匹配的旧探测不会归还新周期预算。
                state.release_recovery_probe(self.attempt);
                log::debug!(
                    target: LOG_TARGET,
                    "[compact] stage=generation outcome=neutral reason={} half_open_probe={} action=keep_breaker_state",
                    reason.label(),
                    self.attempt.is_half_open_probe()
                );
            }
            Err(_) => {
                let (_, reason, _) = compact_terminal(outcome);
                log::warn!(
                    target: LOG_TARGET,
                    "[compact] stage=commit outcome=failed reason={reason} action=record_failure"
                );
                state.record_failure(self.failure_limit, std::time::Instant::now(), self.attempt);
            }
        }
        self.finished = true;
    }
}

impl Drop for AutoCompactAttemptPermit {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .record_failure(self.failure_limit, std::time::Instant::now(), self.attempt);
    }
}

/// 把 checkpoint 解码/预算收敛错误映射为真实分类，禁止伪报断路器打开。
pub(crate) fn compact_generation_skip_reason(
    error: &crate::domain::compact::CheckpointError,
) -> CompactSkipReason {
    match error {
        crate::domain::compact::CheckpointError::ProtectedSectionsExceedBudget { .. } => {
            CompactSkipReason::BudgetConvergenceFailed
        }
        crate::domain::compact::CheckpointError::ProtectedRefreshChanged => {
            CompactSkipReason::SemanticValidationFailed
        }
        _ => CompactSkipReason::SummaryDecodeFailed,
    }
}

/// 仅输出错误类型、静态分区名与数值。动态分区名和状态值可能包含原文。
pub(crate) fn sanitized_compact_reason(error: &crate::domain::compact::CheckpointError) -> String {
    use crate::domain::compact::CheckpointError;
    match error {
        CheckpointError::UnknownSection { .. } => "unknown_section".to_owned(),
        CheckpointError::InvalidStatus { .. } => "invalid_status".to_owned(),
        _ => error.to_string(),
    }
}
