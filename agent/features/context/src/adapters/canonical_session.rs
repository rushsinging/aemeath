use share::ids::SessionId;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;

use crate::domain::session::{
    AcceptedInputRecord, ActiveCompactMarker, CanonicalSession, CommittedStep,
    FinalizedOutcomeRecord, SessionCommitPlan, SessionSnapshotState,
};
use crate::domain::{
    AcceptedInputAppendData, AcceptedInputError, CompactOutcome, CompactRequestData,
    CompactSkipReason, CompactTrigger, ContextAppendData, ContextAppendError, ContextPortError,
    SessionAppendReceiptData, SessionRevision, ToolReceiptMutationData, ToolReceiptMutationError,
    ToolReceiptMutationReceiptData,
};
use crate::ports::{ContextPorts, SessionItem, SessionRepository};

#[async_trait]
pub trait CanonicalSessionWriter: Send + Sync {
    async fn commit(
        &self,
        session_id: &str,
        expected_revision: u64,
        plan: SessionCommitPlan,
    ) -> Result<(), String>;

    /// `/clear` 逻辑断点提交：磁盘 step 成员全部保留，state 记录 clear
    /// 边界（clear 时刻磁盘 generation 的最后一个 step）。
    ///
    /// 返回写入 clear 边界后的 session 快照（与磁盘一致），调用方必须以
    /// 返回值发布内存 generation。默认实现面向无磁盘增量的 backing：
    /// 无未加载成员需要保留，边界保持 `after` 原样。
    async fn commit_clearing_history(
        &self,
        before: &CanonicalSession,
        after: CanonicalSession,
    ) -> Result<CanonicalSession, String> {
        let plan = SessionCommitPlan::between(before, &after).map_err(|error| error.to_string())?;
        self.commit(after.id.as_str(), before.revision, plan)
            .await?;
        Ok(after)
    }

    /// 数据集为空集时以内存全量快照重建持久化状态；数据集非空时必须
    /// fail-closed，防止覆盖并发写者。重建后磁盘修订号与内存对齐。
    async fn rebuild_empty_dataset(
        &self,
        _session_id: &str,
        _session: &crate::domain::session::CanonicalSession,
    ) -> Result<(), String> {
        Err("Session writer 不支持空数据集全量重建".to_string())
    }
}

pub struct NoOpCanonicalSessionWriter;

#[async_trait]
impl CanonicalSessionWriter for NoOpCanonicalSessionWriter {
    async fn commit(
        &self,
        _session_id: &str,
        _expected_revision: u64,
        _plan: SessionCommitPlan,
    ) -> Result<(), String> {
        Ok(())
    }
}

pub struct MainContextFactory {
    writer: Arc<dyn CanonicalSessionWriter>,
    task_persist: Option<Arc<dyn task::TaskPersist>>,
    workspace_persist: Option<Arc<dyn project::WorkspaceWriter>>,
    /// 可选注入的 Skill metadata catalog 与 Context-owned query factory。
    skill_catalog: Option<Arc<dyn tools::published::skill::SkillCatalogPort>>,
    query_factory: Option<Arc<dyn crate::ports::SkillQueryFactory>>,
    /// Hook BC 注入的指令加载通知端口：Context 组装系统提示时触发。
    instructions_loaded: Option<Arc<dyn share::instructions::InstructionsLoadedNotifier>>,
    /// #2208：会话级冻结的用户可定义 tool_guidance 段（composition 读取渲染后注入）。
    tool_guidance_body: String,
    /// #2208：会话级冻结的用户 guardrails 段（composition 读取渲染后注入）。
    guardrails_body: String,
}

impl MainContextFactory {
    pub fn new(writer: Arc<dyn CanonicalSessionWriter>) -> Self {
        Self {
            task_persist: None,
            workspace_persist: None,
            writer,
            skill_catalog: None,
            query_factory: None,
            instructions_loaded: None,
            tool_guidance_body: String::new(),
            guardrails_body: String::new(),
        }
    }

    /// 注入指令加载通知端口（hook 域定义，Runtime 装配实现）。
    pub fn with_instructions_loaded(
        mut self,
        notifier: Arc<dyn share::instructions::InstructionsLoadedNotifier>,
    ) -> Self {
        self.instructions_loaded = Some(notifier);
        self
    }

    /// 注入会话级冻结的用户组件段（#2208）。
    ///
    /// 二者由 composition 读取 `~/.aemeath` 下组件文件并渲染；Context **NEVER** 读组件文件。
    pub fn with_prompt_components(
        mut self,
        tool_guidance_body: String,
        guardrails_body: String,
    ) -> Self {
        self.tool_guidance_body = tool_guidance_body;
        self.guardrails_body = guardrails_body;
        self
    }

    pub fn with_skill_catalog(
        mut self,
        catalog: Arc<dyn tools::published::skill::SkillCatalogPort>,
        query_factory: Arc<dyn crate::ports::SkillQueryFactory>,
    ) -> Self {
        self.skill_catalog = Some(catalog);
        self.query_factory = Some(query_factory);
        self
    }

    /// 注入稳定持久化 port（task / workspace）；build 时不再重复传递。
    pub fn with_persistence(
        mut self,
        task_persist: Arc<dyn task::TaskPersist>,
        workspace_persist: Arc<dyn project::WorkspaceWriter>,
    ) -> Self {
        self.task_persist = Some(task_persist);
        self.workspace_persist = Some(workspace_persist);
        self
    }
}

impl MainContextFactory {
    /// Commit against the exact generation held by the active session. Loading
    /// a newer disk generation here would mix its revision with older tasks.
    pub async fn commit_active_metadata(
        &self,
        before: &CanonicalSession,
        project: &share::session_types::ProjectIdentityData,
        metadata: crate::domain::session::SessionMetadata,
    ) -> Result<CanonicalSession, crate::SessionManagementError> {
        use crate::SessionManagementError;
        if !crate::domain::session::session_matches_project(before, project) {
            return Err(SessionManagementError::ProjectMismatch(before.id.clone()));
        }
        let mut after = before.clone();
        after.metadata = metadata;
        after.updated_at = share::time::now_iso();
        after.revision = before
            .revision
            .checked_add(1)
            .ok_or_else(|| SessionManagementError::Storage("session revision exhausted".into()))?;
        let plan = CanonicalSessionRepository::build_commit_plan(before, &after)
            .map_err(SessionManagementError::Storage)?;
        self.writer
            .commit(&before.id, before.revision, plan)
            .await
            .map_err(SessionManagementError::Storage)?;
        Ok(after)
    }

    /// Prepare the same generation CAS used by append and compact. Dropping the
    /// unpolled future discards the candidate. A caller preparing outside the
    /// mutation gate must recheck the exact `before` snapshot under the gate
    /// and hold it from that check through publication.
    pub fn stage_task_checkpoint(
        &self,
        before: &CanonicalSession,
        snapshot: Option<&task::TaskSnapshotData>,
        progress: crate::domain::session::TaskProgress,
    ) -> Result<
        impl std::future::Future<Output = Result<CanonicalSession, String>> + Send + 'static,
        String,
    > {
        let mut candidate = before.clone();
        candidate.revision = before
            .revision
            .checked_add(1)
            .ok_or("session revision exhausted")?;
        candidate.updated_at = share::time::now_iso();
        let mut progress = progress;
        if let Some(snapshot) = snapshot {
            if progress.pending.len() > before.task_progress.pending.len() {
                progress.capture_changes(before.task_snapshot(), snapshot);
            }
            candidate.capture_tasks(snapshot.clone());
        }
        candidate.task_progress = progress;
        let baseline = before
            .task_only_revisions
            .as_ref()
            .filter(|range| *range.end() == before.revision)
            .map_or(before.revision, |range| *range.start());
        candidate.task_only_revisions = Some(baseline..=candidate.revision);
        let plan = CanonicalSessionRepository::build_commit_plan(before, &candidate)?;
        let writer = self.writer.clone();
        let expected = before.revision;
        Ok(async move {
            writer.commit(&candidate.id, expected, plan).await?;
            Ok(candidate)
        })
    }

    /// 构建 per-session 活状态的 ContextPorts 聚合。
    pub fn build(
        &self,
        session: Arc<RwLock<Arc<CanonicalSession>>>,
        memory: Arc<RwLock<Arc<dyn memory::api::MemoryPort>>>,
        mutation_gate: Arc<tokio::sync::Mutex<()>>,
    ) -> ContextPorts {
        self.build_with_task_reset(session, memory, mutation_gate, |_| {})
    }

    /// 任务快照和会话已清空后，在释放写锁之前同步重置追踪绑定。
    pub fn build_with_task_reset(
        &self,
        session: Arc<RwLock<Arc<CanonicalSession>>>,
        memory: Arc<RwLock<Arc<dyn memory::api::MemoryPort>>>,
        mutation_gate: Arc<tokio::sync::Mutex<()>>,
        reset: impl Fn(&str) + Send + Sync + 'static,
    ) -> ContextPorts {
        let task_persist = self
            .task_persist
            .clone()
            .expect("factory task persistence must be injected via with_persistence");
        let workspace_persist = self
            .workspace_persist
            .clone()
            .expect("factory workspace persistence must be injected via with_persistence");
        let assembly = Arc::new(crate::adapters::SystemPromptAssembly::with_components(
            self.instructions_loaded.clone(),
            self.tool_guidance_body.clone(),
            self.guardrails_body.clone(),
        ));
        let prompt: Arc<dyn crate::ports::ContextPromptSource> =
            match (&self.skill_catalog, &self.query_factory) {
                (Some(catalog), Some(factory)) => {
                    Arc::new(crate::adapters::SkillPromptSource::new(
                        Arc::clone(catalog),
                        Arc::clone(factory),
                        Arc::clone(&assembly),
                    ))
                }
                _ => Arc::new(crate::adapters::BaselinePromptSource::new(assembly)),
            };
        let mut repository = CanonicalSessionRepository::new(
            session,
            task_persist,
            workspace_persist,
            Arc::clone(&self.writer),
            mutation_gate,
        );
        repository.reset_tracking = Box::new(reset);
        ContextPorts::from_service(Arc::new(
            crate::application::ContextApplicationService::new(
                Arc::new(repository),
                prompt,
                Arc::new(crate::adapters::CommittedMemoryRetrieveAdapter::new(memory)),
            ),
        ))
    }
}

#[derive(Clone)]
struct CompactSource {
    revision: SessionRevision,
    messages: Vec<share::message::Message>,
    visible_steps: Vec<(
        crate::domain::session::RunStepCursor,
        Vec<share::message::Message>,
    )>,
    /// 摘要、反思取材和最终 marker 共用一个稳定的切分点。
    cut: Option<crate::adapters::compact_summary::CompactWindow>,
    previous_summary: Option<String>,
}

struct GeneratedCompact {
    summary: String,
    recent_messages: Vec<share::message::Message>,
    quality: crate::domain::CompactSummaryQuality,
    metrics: crate::domain::compact::CompactMetricsData,
}

fn compact_terminal(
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

struct AutoCompactAttemptPermit {
    state: Arc<std::sync::Mutex<crate::domain::compact::AutoCompactState>>,
    failure_limit: u8,
    /// 本次尝试是否消费了熔断后的有界半开探测预算。
    half_open_probe: bool,
    finished: bool,
}

impl AutoCompactAttemptPermit {
    fn finish(mut self, outcome: &Result<CompactOutcome, ContextPortError>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match outcome {
            Ok(CompactOutcome::Committed(_)) => {
                state.record_success();
                log::info!(
                    target: crate::LOG_TARGET,
                    "[compact] stage=commit outcome=committed action=reset_breaker"
                );
            }
            Ok(CompactOutcome::Skipped(reason)) if reason.is_failure() => {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[compact] stage=generation outcome=failed reason={} action=record_failure",
                    reason.label()
                );
                state.record_failure(self.failure_limit, std::time::Instant::now());
            }
            Ok(CompactOutcome::Skipped(reason)) => {
                if self.half_open_probe {
                    // 取消/结构冲突等中性结果不构成探测失败，归还探测预算，
                    // 避免一次用户取消把熔断探测永久消耗掉。
                    state.release_recovery_probe();
                }
                log::debug!(
                    target: crate::LOG_TARGET,
                    "[compact] stage=generation outcome=neutral reason={} half_open_probe={} action=keep_breaker_state",
                    reason.label(),
                    self.half_open_probe
                );
            }
            Err(_) => {
                let (_, reason, _) = compact_terminal(outcome);
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[compact] stage=commit outcome=failed reason={reason} action=record_failure"
                );
                state.record_failure(self.failure_limit, std::time::Instant::now());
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
            .record_failure(self.failure_limit, std::time::Instant::now());
    }
}

/// 把 checkpoint 解码/预算收敛错误映射为真实分类，禁止伪报断路器打开。
fn compact_generation_skip_reason(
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
fn sanitized_compact_reason(error: &crate::domain::compact::CheckpointError) -> String {
    use crate::domain::compact::CheckpointError;
    match error {
        CheckpointError::UnknownSection { .. } => "unknown_section".to_owned(),
        CheckpointError::InvalidStatus { .. } => "invalid_status".to_owned(),
        _ => error.to_string(),
    }
}

pub(crate) struct CanonicalSessionRepository {
    session: Arc<RwLock<Arc<CanonicalSession>>>,
    task_persist: Arc<dyn task::TaskPersist>,
    workspace_persist: Arc<dyn project::WorkspaceWriter>,
    writer: Arc<dyn CanonicalSessionWriter>,
    mutation_gate: Arc<tokio::sync::Mutex<()>>,
    reset_tracking: Box<dyn Fn(&str) + Send + Sync>,
    /// 可选注入的 LLM 摘要生成器（#1486）。Some 时 compact 走 LLM 语义压缩，
    /// 失败自动 fallback 本地；None 时直接走本地文本压缩。
    auto_compact_state: Arc<std::sync::Mutex<crate::domain::compact::AutoCompactState>>,
}

impl CanonicalSessionRepository {
    pub fn new(
        session: Arc<RwLock<Arc<CanonicalSession>>>,
        task_persist: Arc<dyn task::TaskPersist>,
        workspace_persist: Arc<dyn project::WorkspaceWriter>,
        writer: Arc<dyn CanonicalSessionWriter>,
        mutation_gate: Arc<tokio::sync::Mutex<()>>,
    ) -> Self {
        Self {
            session,
            task_persist,
            workspace_persist,
            writer,
            mutation_gate,
            reset_tracking: Box::new(|_| {}),
            auto_compact_state: Arc::new(std::sync::Mutex::new(
                crate::domain::compact::AutoCompactState::default(),
            )),
        }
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

    async fn generate_and_commit(
        &self,
        request: &CompactRequestData,
    ) -> Result<CompactOutcome, ContextPortError> {
        let automatic = matches!(request.trigger, CompactTrigger::Automatic);
        let source = self
            .freeze_compact_source(
                &request.source.session_id,
                automatic.then_some(request.source_revision),
                request.source.context_size,
            )
            .await?;
        let manual_cancel = tokio_util::sync::CancellationToken::new();
        let generated = match self
            .generate_compact(
                &source,
                request.source.context_size,
                request.progress.clone(),
                request.task_snapshot.as_ref(),
                request.llm.as_ref(),
                if automatic {
                    &request.cancellation
                } else {
                    &manual_cancel
                },
            )
            .await
        {
            Ok(Some(generated)) => generated,
            Ok(None) => {
                return Ok(CompactOutcome::Skipped(CompactSkipReason::ResumeProtection));
            }
            Err(reason) => return Ok(CompactOutcome::Skipped(reason)),
        };
        self.commit_generated_compact(&request.source.session_id, &source, generated)
            .await
    }

    fn begin_auto_compact_attempt(&self, failure_limit: u8) -> Option<AutoCompactAttemptPermit> {
        let mut state = self
            .auto_compact_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let half_open_probe = state.circuit_broken;
        if !state.try_begin_attempt() {
            return None;
        }
        drop(state);
        Some(AutoCompactAttemptPermit {
            state: Arc::clone(&self.auto_compact_state),
            failure_limit: failure_limit.max(1),
            half_open_probe,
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

    async fn freeze_compact_source(
        &self,
        session_id: &SessionId,
        expected_revision: Option<SessionRevision>,
        context_size: usize,
    ) -> Result<CompactSource, ContextPortError> {
        let _mutation = self.mutation_gate.lock().await;
        let current = self
            .session
            .read()
            .map_err(|error| ContextPortError::SessionRepository(error.to_string()))?
            .clone();
        if current.id != session_id.as_str() {
            return Err(ContextPortError::SessionNotFound(session_id.clone()));
        }
        let revision = SessionRevision::new(current.revision);
        if let Some(expected_revision) = expected_revision {
            if expected_revision != revision {
                // 决策到执行之间有并发提交（后台任务完成通知、tool 回执等）。
                // 压缩决策（上下文超限）对追加后的状态只会更成立，按当前快照
                // 继续；结构性冲突（clear / 二次 compact）由 commit 侧前缀
                // 验证兜底拒绝。
                log::debug!(target: crate::LOG_TARGET,
                    "[compact] 决策修订号落后（expected={expected_revision:?}, current={revision:?}），按当前快照继续");
            }
        }
        let visible_steps = current.flattened_steps_from_marker();
        let messages: Vec<_> = visible_steps
            .iter()
            .flat_map(|(_, messages)| messages.iter().cloned())
            .collect();
        let step_boundaries: Vec<usize> = visible_steps
            .iter()
            .scan(0usize, |offset, (_, step_messages)| {
                let boundary = *offset;
                *offset += step_messages.len();
                Some(boundary)
            })
            .collect();
        let tail = crate::adapters::compact_summary::CompactTail::from_context(
            &step_boundaries,
            context_size,
        );
        let cut = crate::adapters::compact_summary::frozen_compact_cut(&messages, tail);
        Ok(CompactSource {
            revision,
            messages,
            visible_steps,
            cut,
            previous_summary: current
                .compact
                .as_ref()
                .map(|marker| marker.summary.clone()),
        })
    }

    async fn generate_compact(
        &self,
        source: &CompactSource,
        context_size: usize,
        progress: Option<std::sync::Arc<dyn crate::domain::CompactProgressFn>>,
        task_snapshot: Option<&task::CompactTaskSnapshotData>,
        llm: Option<&crate::domain::CompactLlmBinding>,
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<Option<GeneratedCompact>, crate::domain::CompactSkipReason> {
        let Some(window) = source.cut.as_ref() else {
            return Ok(None);
        };
        let compacted = crate::adapters::compact_summary::compact_frozen_window(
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
                        target: crate::LOG_TARGET,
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
                            target: crate::LOG_TARGET,
                            "[compact] stage=constraint_conflict outcome=failed reason=constraint_or_goal_validation action=skip_generation detail={}",
                            sanitized_compact_reason(&error)
                        );
                        compact_generation_skip_reason(&error)
                    })
                })
                .map(|checkpoint| checkpoint.render())?;
        // 提交前也预留请求侧历史标识的开销，避免新快照刚提交就无法加载。
        let stored_tokens = crate::domain::token_budget::estimate_tokens(&reconciled_summary);
        let history_tokens = crate::domain::token_budget::estimate_tokens(
            &crate::domain::compact::historical_context(&reconciled_summary),
        );
        let budget = crate::domain::token_budget::summary_budget(context_size)
            .saturating_sub(history_tokens.saturating_sub(stored_tokens));
        let summary = Self::append_task_snapshot_companion(
            &reconciled_summary,
            task_snapshot,
            budget,
        )
        .map_err(|error| {
            let reason = compact_generation_skip_reason(&error);
            log::warn!(
                target: crate::LOG_TARGET,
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

    async fn commit_generated_compact(
        &self,
        session_id: &SessionId,
        source: &CompactSource,
        generated: GeneratedCompact,
    ) -> Result<CompactOutcome, ContextPortError> {
        let _mutation = self.mutation_gate.lock().await;
        let current = self
            .session
            .read()
            .map_err(|error| ContextPortError::SessionRepository(error.to_string()))?
            .clone();
        if current.id != session_id.as_str() {
            return Err(ContextPortError::SessionNotFound(session_id.clone()));
        }
        let actual_revision = SessionRevision::new(current.revision);
        if actual_revision != source.revision {
            // 压缩生成期间有并发提交。仅当新增内容是尾部追加（源快照仍是
            // 当前可见 steps 的逐项相等前缀）时 rebase 到最新状态提交：新
            // step 天然位于 marker 保留窗口之后、不会丢失；结构性变更
            // （clear / 二次 compact / marker 移动）破坏前缀关系，维持冲突
            // 拒绝，交由下一轮决策重试。
            let current_steps = current.flattened_steps_from_marker();
            if !Self::is_append_only_prefix(&source.visible_steps, &current_steps) {
                log::info!(target: crate::LOG_TARGET,
                    "[compact] stage=source_verification outcome=neutral reason=revision_conflict expected={} actual={}",
                    source.revision.get(), actual_revision.get());
                return Ok(CompactOutcome::Skipped(CompactSkipReason::RevisionConflict));
            }
            log::info!(target: crate::LOG_TARGET,
                "[compact] 写回时并发提交了 {} 个新增 step（revision {} → {}），rebase 到最新状态提交",
                current_steps.len() - source.visible_steps.len(),
                source.revision.get(),
                actual_revision.get(),
            );
        }
        let Some(cut) = &source.cut else {
            return Ok(CompactOutcome::Skipped(CompactSkipReason::ResumeProtection));
        };
        // 使用清理孤立工具消息前冻结的尾部长度，避免移动保留步骤的边界。
        let start_at = Self::marker_start_for_kept_messages(&source.visible_steps, cut.keep_recent);
        let mut candidate = (*current).clone();
        candidate.compact = Some(ActiveCompactMarker {
            summary: generated.summary.clone(),
            start_at,
            source_revision: source.revision.get(),
        });
        // compact 以 summary 替代窗口后，skill 注入内容不再可见，去重前提
        // （内容仍在窗口）失效：必须随窗口一起失效记录，否则同 revision 的
        // 再次加载会命中 AlreadyLoaded 拒绝重发，模型永远拿不回内容。
        candidate.skill_load_records.clear();
        candidate.revision += 1;
        candidate.updated_at = share::time::now_iso();
        self.persist_candidate(&current, &candidate)
            .await
            .map_err(ContextPortError::Compact)?;
        self.publish_generation(&current, candidate)
            .map_err(ContextPortError::SessionRepository)?;
        Ok(CompactOutcome::Committed(crate::domain::CompactResult {
            summary: generated.summary,
            recent_messages: generated.recent_messages,
            discarded_messages: source.messages[..cut.split_point].to_vec(), // allow unsafe_text_op: Vec slice
            source_positions: source
                .visible_steps
                .iter()
                .flat_map(|(cursor, messages)| {
                    cursor
                        .clone()
                        .positions(session_id.as_str(), messages.len())
                })
                .collect(),
            source_revision: source.revision,
            quality: generated.quality,
            metrics: Box::new(generated.metrics),
        }))
    }

    /// 从 source 的 Step 结构反推「保留最近 `keep_messages` 条」的首个完整
    /// Step cursor；对应冻结切分计划中的 marker 位置。
    fn marker_start_for_kept_messages(
        visible_steps: &[(
            crate::domain::session::RunStepCursor,
            Vec<share::message::Message>,
        )],
        keep_messages: usize,
    ) -> Option<crate::domain::session::RunStepCursor> {
        let mut retained = 0usize;
        let mut start_at = None;
        for (cursor, step_messages) in visible_steps.iter().rev() {
            retained += step_messages.len();
            start_at = Some(cursor.clone());
            if retained >= keep_messages {
                break;
            }
        }
        start_at
    }

    /// 压缩源快照是否仍是当前可见 steps 的逐项相等前缀（即期间只发生
    /// 尾部追加）。前缀成立时 compact 写回可安全 rebase 到最新状态；
    /// 不成立说明可见历史发生过结构性变更（clear / 二次 compact），必须
    /// 维持冲突拒绝。
    fn is_append_only_prefix(
        source_steps: &[(
            crate::domain::session::RunStepCursor,
            Vec<share::message::Message>,
        )],
        current_steps: &[(
            crate::domain::session::RunStepCursor,
            Vec<share::message::Message>,
        )],
    ) -> bool {
        source_steps.len() <= current_steps.len()
            && source_steps
                .iter()
                .zip(current_steps.iter())
                .all(|(source_step, current_step)| source_step == current_step)
    }

    fn receipt(append: &ContextAppendData, revision: SessionRevision) -> SessionAppendReceiptData {
        SessionAppendReceiptData {
            run_id: append.run_id.clone(),
            step_id: append.step_id.clone(),
            committed_revision: revision,
        }
    }

    fn accepted_receipt(
        append: &AcceptedInputAppendData,
        revision: SessionRevision,
    ) -> SessionAppendReceiptData {
        SessionAppendReceiptData {
            run_id: append.run_id.clone(),
            step_id: append.step_id.clone(),
            committed_revision: revision,
        }
    }

    fn build_commit_plan(
        before: &CanonicalSession,
        after: &CanonicalSession,
    ) -> Result<SessionCommitPlan, String> {
        let manifest = crate::domain::session::SessionGenerationManifest::new(
            before.id.clone(),
            before.revision,
            before
                .run_slices
                .iter()
                .flat_map(|slice| {
                    slice
                        .steps
                        .iter()
                        .map(|step| crate::domain::session::RunStepCursor {
                            run_id: slice.run_id.clone(),
                            step_id: step.step_id.clone(),
                        })
                })
                .collect(),
        )
        .map_err(|error| error.to_string())?;
        SessionCommitPlan::between_preserving_unloaded_steps(before, after, &manifest)
            .map_err(|error| error.to_string())
    }

    async fn persist_candidate(
        &self,
        before: &CanonicalSession,
        after: &CanonicalSession,
    ) -> Result<(), String> {
        let plan = Self::build_commit_plan(before, after)?;
        match self.writer.commit(&after.id, before.revision, plan).await {
            Ok(()) => Ok(()),
            Err(commit_error) => {
                // 数据集可能被外部清空（空集 + 内存修订号 N > 0）：磁盘是空集、
                // 内存是唯一真相源，尝试以全量快照重建一次。writer 对非空
                // 数据集 fail-closed，普通 IO 错误不会被此兜底掩盖。
                match self.writer.rebuild_empty_dataset(&after.id, after).await {
                    Ok(()) => Ok(()),
                    Err(_) => Err(commit_error),
                }
            }
        }
    }

    fn publish_generation(
        &self,
        current: &Arc<CanonicalSession>,
        candidate: CanonicalSession,
    ) -> Result<(), String> {
        let mut committed = self.session.write().map_err(|error| error.to_string())?;
        #[cfg(test)]
        crate::adapters::session_lifecycle::record_generation_transition(current, &candidate);
        #[cfg(not(test))]
        let _ = current;
        *committed = Arc::new(candidate);
        Ok(())
    }
}

#[async_trait]
impl SessionRepository for CanonicalSessionRepository {
    async fn snapshot(&self, session_id: &SessionId) -> Result<SessionItem, String> {
        let session = self.session.read().map_err(|error| error.to_string())?;
        if session.id != session_id.as_str() {
            return Err(format!("Session 不存在：{session_id}"));
        }
        let structured_history = session.visible_history();
        let messages = crate::domain::ContextMessages::from_committed_steps(
            structured_history
                .iter()
                .flat_map(|slice| slice.steps.iter())
                .flat_map(|step| {
                    step.accepted_input
                        .iter()
                        .map(|input| input.messages.as_arc())
                        .chain(step.outcome.iter().map(|outcome| outcome.messages.as_arc()))
                })
                .collect(),
            Vec::new(),
        );
        Ok(SessionItem {
            revision: SessionRevision::new(session.revision),
            messages,
            structured_history: Some(structured_history),
            active_summary: session.active_summary().map(str::to_string),
        })
    }

    async fn current_revision(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionRevision>, String> {
        let session = self.session.read().map_err(|error| error.to_string())?;
        if session.id != session_id.as_str() {
            return Ok(None);
        }
        Ok(Some(SessionRevision::new(session.revision)))
    }

    async fn append_accepted_input(
        &self,
        append: &AcceptedInputAppendData,
    ) -> Result<SessionAppendReceiptData, AcceptedInputError> {
        let _mutation = self.mutation_gate.lock().await;
        let current = self
            .session
            .read()
            .map_err(|error| AcceptedInputError::Storage(error.to_string()))?
            .clone();
        if current.id != append.session_id.as_str() {
            return Err(AcceptedInputError::SessionNotFound(
                append.session_id.clone(),
            ));
        }
        let fingerprint = append.fingerprint()?;
        if let Some(input) = current.accepted_input(append.run_id.as_ref(), append.step_id.as_str())
        {
            if input.fingerprint == fingerprint.as_str() {
                return Ok(Self::accepted_receipt(
                    append,
                    SessionRevision::new(input.committed_revision),
                ));
            }
            return Err(AcceptedInputError::ContentConflict {
                run_id: append.run_id.clone(),
                step_id: append.step_id.clone(),
            });
        }
        let mut candidate = (*current).clone();
        candidate.revision += 1;
        candidate.updated_at = share::time::now_iso();
        candidate.tasks = SessionSnapshotState::Captured(self.task_persist.collect_snapshot());
        candidate.workspace = SessionSnapshotState::Captured(self.workspace_persist.snapshot());
        candidate.append_accepted_input(
            append.run_id.as_ref(),
            append.step_id.as_str(),
            AcceptedInputRecord::new(
                append.messages.clone(),
                fingerprint.as_str(),
                candidate.revision,
            ),
        );
        // C 阶段：sidecar 退役——accepted input 随 Session member 一次原子提交。
        self.persist_candidate(&current, &candidate)
            .await
            .map_err(AcceptedInputError::Storage)?;
        let revision = SessionRevision::new(candidate.revision);
        self.publish_generation(&current, candidate)
            .map_err(AcceptedInputError::Storage)?;
        Ok(Self::accepted_receipt(append, revision))
    }

    async fn advance_tool_receipt(
        &self,
        mutation: ToolReceiptMutationData,
    ) -> Result<ToolReceiptMutationReceiptData, ToolReceiptMutationError> {
        let _mutation_guard = self.mutation_gate.lock().await;
        let current = self
            .session
            .read()
            .map_err(|error| ToolReceiptMutationError::Storage(error.to_string()))?
            .clone();
        if current.id != mutation.identity.session_id.as_str() {
            return Err(ToolReceiptMutationError::SessionNotFound(
                mutation.identity.session_id.clone(),
            ));
        }
        if let Some(receipt) = current.tool_receipt(&mutation) {
            let advanced = receipt.clone().advance(mutation.clone())?;
            if !advanced.changed {
                return Ok(advanced);
            }
        }
        let mut candidate = (*current).clone();
        let changed = candidate.advance_tool_receipt(mutation.clone())?;
        if !changed {
            let receipt = candidate
                .tool_receipt(&mutation)
                .expect("unchanged receipt must exist")
                .clone();
            return Ok(ToolReceiptMutationReceiptData {
                receipt,
                changed: false,
            });
        }
        candidate.revision += 1;
        candidate.updated_at = share::time::now_iso();
        candidate.tasks = SessionSnapshotState::Captured(self.task_persist.collect_snapshot());
        candidate.workspace = SessionSnapshotState::Captured(self.workspace_persist.snapshot());
        let receipt = candidate
            .tool_receipt(&mutation)
            .expect("advanced receipt must exist")
            .clone();
        // C 阶段：sidecar 退役——receipt 变更随 Session member 一次原子提交，
        // durable 语义与普通 Session 写入一致（提交失败不发布内存态并报错）。
        self.persist_candidate(&current, &candidate)
            .await
            .map_err(ToolReceiptMutationError::Storage)?;
        self.publish_generation(&current, candidate)
            .map_err(ToolReceiptMutationError::Storage)?;
        return Ok(ToolReceiptMutationReceiptData {
            receipt,
            changed: true,
        });
    }

    async fn step_receipts(
        &self,
        session_id: &SessionId,
        run_id: &sdk::RunId,
        step_id: &sdk::RunStepId,
    ) -> Result<Vec<crate::domain::RunStepReceiptData>, ToolReceiptMutationError> {
        let current = self
            .session
            .read()
            .map_err(|error| ToolReceiptMutationError::Storage(error.to_string()))?
            .clone();
        if current.id != session_id.as_str() {
            return Err(ToolReceiptMutationError::SessionNotFound(
                session_id.clone(),
            ));
        }
        Ok(current.step_receipts(run_id.as_ref(), step_id.as_str()))
    }

    async fn compare_and_record_skill_load(
        &self,
        mutation: tools::published::skill::SkillLoadMutation,
    ) -> Result<
        tools::published::skill::SkillLoadDecision,
        tools::published::skill::SkillLoadStateError,
    > {
        let _mutation_guard = self.mutation_gate.lock().await;
        let current = self
            .session
            .read()
            .map_err(|error| {
                tools::published::skill::SkillLoadStateError::Storage(error.to_string())
            })?
            .clone();
        if current.id != mutation.session_id() {
            return Err(
                tools::published::skill::SkillLoadStateError::SessionNotFound(
                    mutation.session_id().to_string(),
                ),
            );
        }
        let mut candidate = (*current).clone();
        let decision = candidate.compare_and_record_skill(
            mutation.scope(),
            mutation.skill_name(),
            mutation.revision(),
        );
        if decision == tools::published::skill::SkillLoadDecision::AlreadyLoaded {
            return Ok(decision);
        }
        candidate.revision += 1;
        candidate.updated_at = share::time::now_iso();
        candidate.tasks = SessionSnapshotState::Captured(self.task_persist.collect_snapshot());
        candidate.workspace = SessionSnapshotState::Captured(self.workspace_persist.snapshot());
        self.persist_candidate(&current, &candidate)
            .await
            .map_err(tools::published::skill::SkillLoadStateError::Storage)?;
        self.publish_generation(&current, candidate)
            .map_err(tools::published::skill::SkillLoadStateError::Storage)?;
        Ok(decision)
    }

    fn task_notice(
        &self,
        request: &crate::ContextRequestData,
        revision: SessionRevision,
    ) -> Option<crate::ports::TaskNoticeView> {
        let current = self.session.read().ok()?.clone();
        if current.id != request.session_id.as_str() || current.revision != revision.get() {
            return None;
        }
        let (cursor, body) = current
            .task_progress
            .delivery(current.task_snapshot()?, request.language.as_str())?;
        Some(crate::ports::TaskNoticeView { cursor, body })
    }

    async fn append_finalized(
        &self,
        append: &ContextAppendData,
    ) -> Result<SessionAppendReceiptData, ContextAppendError> {
        self.append_with_task_notice(append, None).await
    }

    async fn append_with_task_notice(
        &self,
        append: &ContextAppendData,
        cursor: Option<crate::ports::TaskNoticeCursor>,
    ) -> Result<SessionAppendReceiptData, ContextAppendError> {
        let _mutation = self.mutation_gate.lock().await;
        let current = self
            .session
            .read()
            .map_err(|error| ContextAppendError::Storage(error.to_string()))?
            .clone();
        if current.id != append.session_id.as_str() {
            return Err(ContextAppendError::SessionNotFound(
                append.session_id.clone(),
            ));
        }
        let fingerprint = append.fingerprint()?;
        if let Some(committed) = current
            .committed_steps
            .find(append.run_id.as_ref(), append.step_id.as_str())
        {
            if committed.fingerprint == fingerprint.as_str() {
                let revision = SessionRevision::new(committed.committed_revision);
                return Ok(Self::receipt(append, revision));
            }
            return Err(ContextAppendError::ContentConflict {
                run_id: append.run_id.clone(),
                step_id: append.step_id.clone(),
            });
        }
        let actual = SessionRevision::new(current.revision);
        if actual != append.expected_revision {
            let receipt_only_advances = current
                .run_slices
                .iter()
                .find(|slice| slice.run_id == append.run_id.as_ref())
                .and_then(|slice| {
                    slice
                        .steps
                        .iter()
                        .find(|step| step.step_id == append.step_id.as_str())
                })
                .is_some_and(|step| step.outcome.is_none());
            // 内部续步没有先行的输入或回执。检查点只更新任务，允许在最新
            // 代上追加该步，但不能跨过用户输入、清空、压缩或其他收口。
            let task_only_advances = current.task_only_revisions.as_ref().is_some_and(|range| {
                *range.end() == current.revision && range.contains(&append.expected_revision.get())
            });
            if !receipt_only_advances && !task_only_advances {
                return Err(ContextAppendError::RevisionConflict {
                    expected: append.expected_revision,
                    actual,
                });
            }
        }

        let mut candidate = (*current).clone();
        candidate.revision += 1;
        candidate.updated_at = share::time::now_iso();
        candidate.tasks = SessionSnapshotState::Captured(self.task_persist.collect_snapshot());
        candidate.workspace = SessionSnapshotState::Captured(self.workspace_persist.snapshot());
        if let Some(cursor) = cursor {
            let matches = candidate.task_progress.pending.iter().any(|notice| {
                notice.through == cursor.through && notice.revision == cursor.revision
            });
            // Revocation advances `acknowledged` over the withdrawn prefix; a
            // receipt for that already-delivered step stays idempotent.
            let revoked_prefix =
                cursor.through != 0 && cursor.through <= candidate.task_progress.acknowledged;
            if (!matches && !revoked_prefix)
                || append.finalize_cause != crate::FinalizeCause::Completed
            {
                return Err(ContextAppendError::RevisionConflict {
                    expected: append.expected_revision,
                    actual,
                });
            }
            if matches {
                candidate
                    .task_progress
                    .confirm_delivery(&cursor)
                    .map_err(ContextAppendError::Storage)?;
            }
        }
        candidate.append_finalized_outcome(
            append.run_id.as_ref(),
            append.step_id.as_str(),
            FinalizedOutcomeRecord {
                finalize_cause: append.finalize_cause,
                duration_ms: append.duration_ms,
                messages: append.messages.clone().into(),
                receipts: append.receipts.clone(),
                api_input_tokens: append.api_input_tokens,
                fingerprint: fingerprint.as_str().to_string(),
                committed_revision: candidate.revision,
            },
        );
        candidate.committed_steps = candidate.committed_steps.append(CommittedStep {
            run_id: append.run_id.to_string(),
            step_id: append.step_id.as_str().to_string(),
            fingerprint: fingerprint.as_str().to_string(),
            committed_revision: candidate.revision,
        });

        self.persist_candidate(&current, &candidate)
            .await
            .map_err(ContextAppendError::Storage)?;
        let revision = SessionRevision::new(candidate.revision);
        self.publish_generation(&current, candidate)
            .map_err(ContextAppendError::Storage)?;
        Ok(Self::receipt(append, revision))
    }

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
        log::info!(target: crate::LOG_TARGET,
            "[compact] terminal trigger={trigger} outcome={outcome} reason={reason} quality={quality} elapsed_ms={} metrics={}",
            started.elapsed().as_millis(), metrics.as_deref().unwrap_or("null"));
        result
    }

    async fn clear(&self, session_id: &SessionId) -> Result<(), ContextPortError> {
        let _mutation = self.mutation_gate.lock().await;
        let current = self
            .session
            .read()
            .map_err(|error| ContextPortError::SessionRepository(error.to_string()))?
            .clone();
        if current.id != session_id.as_str() {
            return Err(ContextPortError::SessionNotFound(session_id.clone()));
        }
        // 先准备空快照，等会话写入成功后再安装，避免写入失败丢失现有任务。
        let cleared_tasks = task::TaskSnapshotData::empty();
        let task_clear = self
            .task_persist
            .prepare_restore(&cleared_tasks)
            .map_err(|error| ContextPortError::SessionRepository(error.to_string()))?;
        let mut candidate = (*current).clone();
        candidate.chats.clear();
        candidate.compact = None;
        candidate.run_slices = candidate.run_slices.cleared();
        candidate.committed_steps = candidate.committed_steps.cleared();
        candidate.skill_load_records.clear();
        candidate.task_progress = Default::default();
        candidate.revision += 1;
        candidate.updated_at = share::time::now_iso();
        candidate.tasks = SessionSnapshotState::Captured(cleared_tasks);
        candidate.workspace = SessionSnapshotState::Captured(self.workspace_persist.snapshot());
        // `/clear` 是逻辑断点：磁盘 step 成员无限保留，state 记录 clear
        // 边界，由 writer 按 persisted manifest 计算并返回对齐后的快照。
        let fallback = candidate.clone();
        let cleared = match self
            .writer
            .commit_clearing_history(&current, candidate)
            .await
        {
            Ok(cleared) => cleared,
            Err(commit_error) => {
                // 数据集可能被外部清空（空集 + 内存修订号 N > 0）：磁盘是空集、
                // 内存是唯一真相源，尝试以全量快照重建一次。writer 对非空
                // 数据集 fail-closed，普通 IO 错误不会被此兜底掩盖。空数据集
                // 没有可截断的持久化 step，边界保持 None。
                let mut fallback = fallback;
                fallback.cleared_after = None;
                self.writer
                    .rebuild_empty_dataset(&current.id, &fallback)
                    .await
                    .map_err(|_| ContextPortError::SessionRepository(commit_error))?;
                fallback
            }
        };
        self.publish_generation(&current, cleared)
            .map_err(ContextPortError::SessionRepository)?;
        // 即使清空前后任务都为空，旧提案也必须失效。检查点先取得同一把
        // 写锁，释放锁前替换绑定，避免旧提案通过相同的空快照基线。
        self.task_persist.commit_restore(task_clear);
        (self.reset_tracking)(&current.id);
        Ok(())
    }
}

// ── Sub run 存档工厂（#2160 P2） ────────────────────────────────────

/// 构建 sub run 的可持久化上下文。
///
/// 与 main 的唯一差异是**来源标记与落盘位置**：`origin = SubRun` 让 writer 把
/// 存档写进 `<project>/subruns/<sub-id>.dataset`，从而与父 session 解耦、
/// 不进 session 枚举。其余（append 契约、revision、receipts、终态 finalize）
/// 完全复用 main 的 `CanonicalSessionRepository`，不新增第二套写入协议。
pub struct SubRunContextFactory {
    writer: Arc<dyn CanonicalSessionWriter>,
    task_persist: Arc<dyn task::TaskPersist>,
    workspace_persist: Arc<dyn project::WorkspaceWriter>,
    skill_catalog: Option<Arc<dyn tools::published::skill::SkillCatalogPort>>,
    query_factory: Option<Arc<dyn crate::ports::SkillQueryFactory>>,
    instructions_loaded: Option<Arc<dyn share::instructions::InstructionsLoadedNotifier>>,
}

/// 子会话所属的父会话与父运行。
#[derive(Debug, Clone, Default)]
pub struct SubRunOriginData {
    pub parent_session_id: String,
    pub parent_run_id: String,
}

impl SubRunContextFactory {
    pub fn new(
        writer: Arc<dyn CanonicalSessionWriter>,
        task_persist: Arc<dyn task::TaskPersist>,
        workspace_persist: Arc<dyn project::WorkspaceWriter>,
    ) -> Self {
        Self {
            writer,
            task_persist,
            workspace_persist,
            skill_catalog: None,
            query_factory: None,
            instructions_loaded: None,
        }
    }

    pub fn with_skill_catalog(
        mut self,
        catalog: Arc<dyn tools::published::skill::SkillCatalogPort>,
        query_factory: Arc<dyn crate::ports::SkillQueryFactory>,
    ) -> Self {
        self.skill_catalog = Some(catalog);
        self.query_factory = Some(query_factory);
        self
    }

    pub fn with_instructions_loaded(
        mut self,
        notifier: Arc<dyn share::instructions::InstructionsLoadedNotifier>,
    ) -> Self {
        self.instructions_loaded = Some(notifier);
        self
    }

    /// 构建一个空的 sub session 上下文（后续 append 由 runtime 的 Step 提交驱动）。
    pub fn build(
        &self,
        sub_session_id: &str,
        origin: &SubRunOriginData,
        workspace: crate::domain::session::PersistedWorkspaceContext,
    ) -> ContextPorts {
        let mut session = CanonicalSession::empty(sub_session_id.to_owned());
        session.metadata.origin = Some(crate::domain::session::SessionOrigin::SubRun);
        session.metadata.parent_session_id = Some(origin.parent_session_id.clone());
        session.metadata.parent_run_id = Some(origin.parent_run_id.clone());
        session.workspace = crate::domain::session::SessionSnapshotState::Captured(workspace);

        let factory = MainContextFactory {
            task_persist: Some(self.task_persist.clone()),
            workspace_persist: Some(self.workspace_persist.clone()),
            writer: self.writer.clone(),
            skill_catalog: self.skill_catalog.clone(),
            query_factory: self.query_factory.clone(),
            instructions_loaded: self.instructions_loaded.clone(),
            // #2208：子 agent 不注入主会话的用户组件段（见 `specs/3.5-tools.md`）。
            tool_guidance_body: String::new(),
            guardrails_body: String::new(),
        };
        factory.build(
            Arc::new(RwLock::new(Arc::new(session))),
            // sub 不读写 Memory：与 #1385 的 NoOpMemory 口径一致。
            Arc::new(RwLock::new(Arc::new(memory::api::NoOpMemory))),
            Arc::new(tokio::sync::Mutex::new(())),
        )
    }
}

impl crate::ports::SubRunContextFactoryPort for SubRunContextFactory {
    fn build(
        &self,
        sub_session_id: &str,
        origin: &SubRunOriginData,
        workspace: share::session_types::PersistedWorkspaceContext,
    ) -> ContextPorts {
        SubRunContextFactory::build(self, sub_session_id, origin, workspace)
    }
}

#[cfg(test)]
mod autocompact_attempt_tests {
    use super::*;
    use crate::domain::compact::AutoCompactStateSnapshot;
    use std::sync::{Arc, Mutex};

    fn state_handle() -> Arc<Mutex<crate::domain::compact::AutoCompactState>> {
        Arc::new(Mutex::new(
            crate::domain::compact::AutoCompactState::default(),
        ))
    }

    fn permit(
        state: &Arc<Mutex<crate::domain::compact::AutoCompactState>>,
        failure_limit: u8,
    ) -> AutoCompactAttemptPermit {
        AutoCompactAttemptPermit {
            state: Arc::clone(state),
            failure_limit,
            half_open_probe: false,
            finished: false,
        }
    }

    fn snapshot(
        state: &Arc<Mutex<crate::domain::compact::AutoCompactState>>,
    ) -> AutoCompactStateSnapshot {
        state.lock().unwrap().snapshot()
    }

    fn committed_outcome() -> Result<CompactOutcome, ContextPortError> {
        Ok(CompactOutcome::Committed(crate::domain::CompactResult {
            summary: "summary".to_string(),
            recent_messages: Vec::new(),
            discarded_messages: Vec::new(),
            source_positions: Vec::new(),
            source_revision: SessionRevision::new(1),
            quality: crate::domain::CompactSummaryQuality::LocalOnly,
            metrics: Box::default(),
        }))
    }

    #[test]
    fn terminal_status_keeps_reasons_separate_and_redacted() {
        use CompactSkipReason::*;
        for reason in [
            Cancelled,
            CircuitBreakerOpen,
            RevisionConflict,
            SummaryDecodeFailed,
            BudgetConvergenceFailed,
            SemanticValidationFailed,
        ] {
            let result = Ok(CompactOutcome::Skipped(reason));
            let (status, label, _) = compact_terminal(&result);
            assert_eq!(
                status,
                if reason.is_failure() {
                    "failed"
                } else {
                    "skipped"
                }
            );
            assert_eq!(label, reason.label());
        }
        let error = Err(ContextPortError::SessionRepository(
            "private message".into(),
        ));
        assert_eq!(
            compact_terminal(&error),
            ("failed", "session_repository", "unknown")
        );
        assert_eq!(
            compact_terminal(&committed_outcome()),
            ("committed", "none", "LocalOnly")
        );
    }

    #[test]
    fn cancelled_skip_is_neutral_and_does_not_trip_breaker() {
        let state = state_handle();
        permit(&state, 1).finish(&Ok(CompactOutcome::Skipped(CompactSkipReason::Cancelled)));
        let snapshot = snapshot(&state);
        assert_eq!(snapshot.consecutive_failures, 0);
        assert!(!snapshot.circuit_broken);
    }

    #[test]
    fn revision_conflict_is_neutral_and_does_not_trip_breaker() {
        let state = state_handle();
        permit(&state, 1).finish(&Ok(CompactOutcome::Skipped(
            CompactSkipReason::RevisionConflict,
        )));
        let snapshot = snapshot(&state);
        assert_eq!(snapshot.consecutive_failures, 0);
        assert!(!snapshot.circuit_broken);
    }

    #[test]
    fn revision_conflict_returns_a_half_open_probe() {
        let state = state_handle();
        let now = std::time::Instant::now();
        let later = now + std::time::Duration::from_secs(60);
        {
            let mut locked = state.lock().unwrap();
            locked.record_failure(1, now);
            assert!(locked.try_begin_attempt_at(later));
        }
        let mut attempt = permit(&state, 1);
        attempt.half_open_probe = true;
        attempt.finish(&Ok(CompactOutcome::Skipped(
            CompactSkipReason::RevisionConflict,
        )));
        assert!(state.lock().unwrap().try_begin_attempt_at(later));
        assert_eq!(snapshot(&state).consecutive_failures, 1);
    }

    #[test]
    fn checkpoint_diagnostics_do_not_echo_untrusted_values() {
        use crate::domain::compact::CheckpointError;
        assert_eq!(
            sanitized_compact_reason(&CheckpointError::InvalidStatus {
                value: "private".into()
            }),
            "invalid_status"
        );
        assert_eq!(
            sanitized_compact_reason(&CheckpointError::UnknownSection {
                section: "private".into()
            }),
            "unknown_section"
        );
    }

    #[test]
    fn decode_skip_is_a_real_failure_but_is_not_reported_as_breaker() {
        let state = state_handle();
        permit(&state, 2).finish(&Ok(CompactOutcome::Skipped(
            CompactSkipReason::SummaryDecodeFailed,
        )));
        let snapshot = snapshot(&state);
        assert_eq!(snapshot.consecutive_failures, 1);
        assert!(!snapshot.circuit_broken);
    }

    #[test]
    fn commit_error_is_a_real_failure_that_can_trip_breaker() {
        let state = state_handle();
        permit(&state, 1).finish(&Err(ContextPortError::Compact(
            "durable commit failed".to_string(),
        )));
        let snapshot = snapshot(&state);
        assert_eq!(snapshot.consecutive_failures, 1);
        assert!(snapshot.circuit_broken);
    }

    #[test]
    fn committed_outcome_resets_failure_state() {
        let state = state_handle();
        {
            let mut locked = state.lock().unwrap();
            locked.record_failure(2, std::time::Instant::now());
            locked.record_failure(2, std::time::Instant::now());
        }
        assert!(snapshot(&state).circuit_broken);
        permit(&state, 2).finish(&committed_outcome());
        let snapshot = snapshot(&state);
        assert_eq!(snapshot.consecutive_failures, 0);
        assert!(!snapshot.circuit_broken);
    }

    #[test]
    fn checkpoint_budget_error_maps_to_budget_convergence_not_breaker() {
        let error = crate::domain::compact::CheckpointError::ProtectedSectionsExceedBudget {
            estimated_tokens: 900,
            budget: 100,
        };
        assert_eq!(
            compact_generation_skip_reason(&error),
            CompactSkipReason::BudgetConvergenceFailed
        );
        assert!(!compact_generation_skip_reason(&error).is_circuit_breaker());
    }

    #[test]
    fn checkpoint_decode_error_maps_to_decode_failure_not_breaker() {
        let error = crate::domain::compact::CheckpointError::MissingSection {
            section: "Current Objective",
        };
        assert_eq!(
            compact_generation_skip_reason(&error),
            CompactSkipReason::SummaryDecodeFailed
        );
    }
}
