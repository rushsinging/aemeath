use crate::application::loop_engine::chat::ChatEventSink;
use async_trait::async_trait;

use crate::application::context::coordination::{
    apply_automatic_compact_outcome, ContextCoordinator,
};
use crate::application::loop_engine::{CompactProgressView, LoopEngineError};
use crate::application::run::context::{RunUsageTracker, RuntimeContext};
use crate::application::run::execution_state::RunExecutionState;
use crate::ports::CompactOutcome;

#[async_trait]
pub(crate) trait CompactionObserver: Send {
    async fn on_compacted(
        &mut self,
        _outcome: &CompactOutcome,
        _discarded_messages: &[share::message::Message],
    ) -> Result<(), LoopEngineError> {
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
        let (source_revision, discarded_messages) = execution
            .context_window()
            .map(|window| {
                (
                    window.backing_revision,
                    context::compact::messages_selected_for_precompact_memory(
                        &window.messages.to_vec(),
                    ),
                )
            })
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
            .map_err(|error| LoopEngineError::Adapter(error.to_string()))?;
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
        observer.on_compacted(&outcome, &discarded_messages).await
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
