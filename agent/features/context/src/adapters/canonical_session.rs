use share::ids::SessionId;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;

#[cfg(test)]
use crate::application::compact_session::{
    compact_generation_skip_reason, compact_terminal, sanitized_compact_reason,
    AutoCompactAttemptPermit,
};
use crate::application::compact_session::{
    CompactSessionBoundary, CompactSessionUseCase, CompactSource, GeneratedCompact,
};
use crate::domain::session::{
    AcceptedInputRecord, ActiveCompactMarker, CanonicalSession, CommittedStep,
    FinalizedOutcomeRecord, SessionCommitPlan, SessionSnapshotState,
};
use crate::domain::{
    AcceptedInputAppendData, AcceptedInputError, CompactOutcome, CompactSkipReason,
    ContextAppendData, ContextAppendError, ContextPortError, SessionAppendReceiptData,
    SessionRevision, ToolReceiptMutationData, ToolReceiptMutationError,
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

    /// 内存未装入时按游标补读已有步骤。仅保留内存快照的 writer 没有额外历史。
    async fn load_persisted_step(
        &self,
        _session: &CanonicalSession,
        _cursor: &crate::domain::session::RunStepCursor,
    ) -> Result<Option<crate::domain::session::CommittedRunStep>, String> {
        Ok(None)
    }

    /// 高频 step 推进（工具回执等）的提交入口：`after` 相对 `before` 仅推进了
    /// `advanced_steps` 指向的 step，并可能刷新 state / metadata。
    ///
    /// 默认以内存已装载步骤构建 preserving 完整提交计划后委托 [`Self::commit`]；
    /// 能读取持久化 generation manifest 的 writer 可覆写为增量提交，避免重复
    /// 编码未变化的历史 step 成员。
    async fn commit_step_advance(
        &self,
        before: &CanonicalSession,
        after: &CanonicalSession,
        _advanced_steps: &[crate::domain::session::RunStepCursor],
    ) -> Result<(), String> {
        let plan = SessionCommitPlan::between_loaded_steps(before, after)
            .map_err(|error| error.to_string())?;
        self.commit(&after.id, before.revision, plan).await
    }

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

    /// 提交完整候选；仅 writer 能明确确认目标数据集为空且可安全重建时
    /// 才在失败后执行一次全量重建。默认实现对既有 writer 保持兼容。
    async fn commit_with_empty_rebuild(
        &self,
        session_id: &str,
        expected_revision: u64,
        plan: SessionCommitPlan,
        after: &CanonicalSession,
    ) -> Result<(), String> {
        match self.commit(session_id, expected_revision, plan).await {
            Ok(()) => Ok(()),
            Err(commit_error) => match self.rebuild_empty_dataset(&after.id, after).await {
                Ok(()) => Ok(()),
                Err(_) => Err(commit_error),
            },
        }
    }

    /// 推进 step 并保留外部清空后的安全重建语义；默认实现兼容既有 writer。
    async fn commit_step_advance_with_empty_rebuild(
        &self,
        before: &CanonicalSession,
        after: &CanonicalSession,
        advanced_steps: &[crate::domain::session::RunStepCursor],
    ) -> Result<(), String> {
        match self
            .commit_step_advance(before, after, advanced_steps)
            .await
        {
            Ok(()) => Ok(()),
            Err(commit_error) => match self.rebuild_empty_dataset(&after.id, after).await {
                Ok(()) => Ok(()),
                Err(_) => Err(commit_error),
            },
        }
    }

    /// `/clear` 提交并保留外部清空后的安全重建语义；默认实现兼容既有 writer。
    async fn commit_clearing_history_with_empty_rebuild(
        &self,
        before: &CanonicalSession,
        after: CanonicalSession,
    ) -> Result<CanonicalSession, String> {
        let fallback = after.clone();
        match self.commit_clearing_history(before, after).await {
            Ok(cleared) => Ok(cleared),
            Err(commit_error) => {
                let mut fallback = fallback;
                fallback.cleared_after = None;
                match self.rebuild_empty_dataset(&before.id, &fallback).await {
                    Ok(()) => Ok(fallback),
                    Err(_) => Err(commit_error),
                }
            }
        }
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
    /// 构建 per-session 活状态的 ContextPorts 聚合。
    pub fn build(
        &self,
        session: Arc<RwLock<Arc<CanonicalSession>>>,
        memory: Arc<RwLock<Arc<dyn memory::api::MemoryPort>>>,
        mutation_gate: Arc<SessionMutationGate>,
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
        let repository = Arc::new(CanonicalSessionRepository::new(
            session,
            task_persist,
            workspace_persist,
            Arc::clone(&self.writer),
            mutation_gate,
        ));
        let compaction = CompactSessionUseCase::<super::compact_summary::ProviderCompactModel>::new(
            repository.clone(),
        );
        ContextPorts::from_service(Arc::new(
            crate::application::ContextApplicationService::new(
                repository,
                prompt,
                Arc::new(crate::adapters::CommittedMemoryRetrieveAdapter::new(memory)),
            )
            .with_compaction(Arc::new(compaction)),
        ))
    }
}

mod receipt_batch;

/// 同一活跃会话的所有写者共享。回执可以同时登记，但每次只有一个批次能读改写。
#[derive(Default)]
pub struct SessionMutationGate {
    admission: Arc<tokio::sync::RwLock<()>>,
    receipt_commit: Arc<tokio::sync::Mutex<()>>,
}

impl SessionMutationGate {
    /// 非回执变更独占会话。许可可以随已接纳的提交一起移交，直至内存发布完成。
    pub async fn write(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        Arc::clone(&self.admission).write_owned().await
    }
}

/// 接纳前仍允许取消。接纳后，由同一任务持有许可直到写入和发布均结束，
/// 等待者消失不能让下一位写者读到落后于磁盘的内存版本。
async fn finish_commit<T: Send + 'static>(
    permit: impl Send + 'static,
    commit: impl std::future::Future<Output = T> + Send + 'static,
) -> Result<T, String> {
    tokio::spawn(async move {
        let _permit = permit;
        commit.await
    })
    .await
    .map_err(|error| format!("会话提交任务中断，需重新读取已提交版本：{error}"))
}

struct StepAdvance {
    candidate: CanonicalSession,
    cursor: crate::domain::session::RunStepCursor,
    disk_only: bool,
}

#[derive(Clone)]
pub(crate) struct CanonicalSessionRepository {
    receipt_batch: Arc<receipt_batch::ReceiptBatch>,
    session: Arc<RwLock<Arc<CanonicalSession>>>,
    task_persist: Arc<dyn task::TaskPersist>,
    workspace_persist: Arc<dyn project::WorkspaceWriter>,
    writer: Arc<dyn CanonicalSessionWriter>,
    mutation_gate: Arc<SessionMutationGate>,
}

impl CanonicalSessionRepository {
    pub fn new(
        session: Arc<RwLock<Arc<CanonicalSession>>>,
        task_persist: Arc<dyn task::TaskPersist>,
        workspace_persist: Arc<dyn project::WorkspaceWriter>,
        writer: Arc<dyn CanonicalSessionWriter>,
        mutation_gate: Arc<SessionMutationGate>,
    ) -> Self {
        Self {
            session,
            task_persist,
            workspace_persist,
            writer,
            mutation_gate,
            receipt_batch: Arc::default(),
        }
    }

    async fn commit_compact_candidate(
        &self,
        session_id: &SessionId,
        source: &CompactSource,
        generated: GeneratedCompact,
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<CompactOutcome, ContextPortError> {
        let _mutation = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Ok(CompactOutcome::Skipped(CompactSkipReason::Cancelled)),
            guard = self.mutation_gate.write() => guard,
        };
        if cancellation.is_cancelled() {
            log::debug!(target: crate::LOG_TARGET,
                "[compact] stage=commit outcome=skipped reason=cancelled action=abort_under_write_lock");
            return Ok(CompactOutcome::Skipped(CompactSkipReason::Cancelled));
        }
        let current = self
            .session
            .read()
            .map_err(|error| ContextPortError::SessionRepository(error.to_string()))?
            .clone();
        if current.id != session_id.as_str() {
            return Err(ContextPortError::SessionNotFound(session_id.clone()));
        }
        let Some(cut) = &source.cut else {
            return Ok(CompactOutcome::Skipped(CompactSkipReason::ResumeProtection));
        };
        let actual_revision = SessionRevision::new(current.revision);
        if actual_revision != source.revision {
            // 生成期间允许尾部追加。前缀内登记工具可能只改回执、不改消息，需复核同一切点的证据。
            let current_steps = current.flattened_steps_from_marker();
            if !Self::is_append_only_prefix(&source.visible_steps, &current_steps)
                || crate::domain::compact::ToolHistory::freeze(&current, &cut.start_at).as_ref()
                    != Some(&cut.tool_history)
            {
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
        let mut candidate = (*current).clone();
        candidate.compact = Some(ActiveCompactMarker {
            summary: generated.summary.clone(),
            start_at: Some(cut.start_at.clone()),
            source_revision: source.revision.get(),
            tool_history: cut.tool_history.clone(),
        });
        // compact 以 summary 替代窗口后，skill 注入内容不再可见，去重前提
        // （内容仍在窗口）失效：必须随窗口一起失效记录，否则同 revision 的
        // 再次加载会命中 AlreadyLoaded 拒绝重发，模型永远拿不回内容。
        candidate.skill_load_records.clear();
        candidate.revision += 1;
        candidate.updated_at = share::time::now_iso();
        let repo = self.clone();
        finish_commit(_mutation, async move {
            repo.persist_candidate(&current, &candidate)
                .await
                .map_err(ContextPortError::Compact)?;
            repo.publish_generation(&current, candidate)
                .map_err(ContextPortError::SessionRepository)
        })
        .await
        .map_err(ContextPortError::SessionRepository)??;
        Ok(CompactOutcome::Committed(crate::domain::CompactResult {
            summary: generated.summary,
            recent_messages: generated.recent_messages,
            discarded_messages: source.messages[..cut.window.split_point].to_vec(), // allow unsafe_text_op: Vec slice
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
        SessionCommitPlan::between_loaded_steps(before, after).map_err(|error| error.to_string())
    }

    async fn persist_candidate(
        &self,
        before: &CanonicalSession,
        after: &CanonicalSession,
    ) -> Result<(), String> {
        let plan = Self::build_commit_plan(before, after)?;
        self.writer
            .commit_with_empty_rebuild(&after.id, before.revision, plan, after)
            .await
    }

    /// 分页窗口外或 clear 前的步骤只临时装入本次变更，避免丢失同一步的其它字段。
    async fn prepare_step_advance(
        &self,
        current: &CanonicalSession,
        run_id: &str,
        step_id: &str,
    ) -> Result<StepAdvance, String> {
        let cursor = crate::domain::session::RunStepCursor {
            run_id: run_id.to_owned(),
            step_id: step_id.to_owned(),
        };
        let mut candidate = current.clone();
        let prior = if current.run_slices.step(run_id, step_id).is_none() {
            self.writer.load_persisted_step(current, &cursor).await?
        } else {
            None
        };
        let disk_only = prior.is_some();
        if let Some(step) = prior {
            candidate.run_slices = candidate.run_slices.with_persisted_step(run_id, step);
        }
        candidate.revision = current
            .revision
            .checked_add(1)
            .ok_or("Session revision overflow")?;
        Ok(StepAdvance {
            candidate,
            cursor,
            disk_only,
        })
    }

    async fn commit_step_advance(
        &self,
        current: &Arc<CanonicalSession>,
        advance: StepAdvance,
    ) -> Result<SessionRevision, String> {
        let StepAdvance {
            mut candidate,
            cursor,
            disk_only,
        } = advance;
        let revision = SessionRevision::new(candidate.revision);
        candidate.updated_at = share::time::now_iso();
        candidate.tasks = SessionSnapshotState::Captured(self.task_persist.collect_snapshot());
        candidate.workspace = SessionSnapshotState::Captured(self.workspace_persist.snapshot());
        if disk_only {
            // 迟到提交不移动活动窗口的压缩起点，也不重新填充清空过的完成账本。
            candidate.compact = current.compact.clone();
            candidate.committed_steps = current.committed_steps.clone();
        }
        let advanced_steps = [cursor];
        if disk_only {
            // 临时装入的步骤不能充当全量快照。若原代消失，拒绝重建和发布。
            self.writer
                .commit_step_advance(current, &candidate, &advanced_steps)
                .await?;
            candidate.run_slices = current.run_slices.clone();
        } else {
            self.writer
                .commit_step_advance_with_empty_rebuild(current, &candidate, &advanced_steps)
                .await?;
        }
        self.publish_generation(current, candidate)?;
        Ok(revision)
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

/// 仓储边界：同一修订的冻结快照与带前置条件的原子提交。
#[async_trait]
impl CompactSessionBoundary for CanonicalSessionRepository {
    async fn compact_snapshot(
        &self,
        session_id: &SessionId,
    ) -> Result<Arc<CanonicalSession>, ContextPortError> {
        let _mutation = self.mutation_gate.write().await;
        let current = self
            .session
            .read()
            .map_err(|error| ContextPortError::SessionRepository(error.to_string()))?;
        if current.id != session_id.as_str() {
            return Err(ContextPortError::SessionNotFound(session_id.clone()));
        }
        Ok(Arc::clone(&current))
    }

    async fn commit_generated_compact(
        &self,
        session_id: &SessionId,
        source: &CompactSource,
        generated: GeneratedCompact,
        cancellation: &tokio_util::sync::CancellationToken,
    ) -> Result<CompactOutcome, ContextPortError> {
        self.commit_compact_candidate(session_id, source, generated, cancellation)
            .await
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
        let _mutation = self.mutation_gate.write().await;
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
        let mut advance = self
            .prepare_step_advance(&current, append.run_id.as_ref(), append.step_id.as_str())
            .await
            .map_err(AcceptedInputError::Storage)?;
        let candidate = &mut advance.candidate;
        if let Some(input) =
            candidate.accepted_input(append.run_id.as_ref(), append.step_id.as_str())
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
        let repo = self.clone();
        let revision = finish_commit(_mutation, async move {
            repo.commit_step_advance(&current, advance).await
        })
        .await
        .and_then(std::convert::identity)
        .map_err(AcceptedInputError::Storage)?;
        Ok(Self::accepted_receipt(append, revision))
    }

    async fn advance_tool_receipt(
        &self,
        mutation: ToolReceiptMutationData,
    ) -> Result<ToolReceiptMutationReceiptData, ToolReceiptMutationError> {
        self.advance_receipts(mutation).await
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
        let _mutation_guard = self.mutation_gate.write().await;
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
        let repo = self.clone();
        finish_commit(_mutation_guard, async move {
            repo.persist_candidate(&current, &candidate).await?;
            repo.publish_generation(&current, candidate)
        })
        .await
        .flatten()
        .map_err(tools::published::skill::SkillLoadStateError::Storage)?;
        Ok(decision)
    }

    async fn append_finalized(
        &self,
        append: &ContextAppendData,
    ) -> Result<SessionAppendReceiptData, ContextAppendError> {
        let _mutation = self.mutation_gate.write().await;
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
        let mut advance = self
            .prepare_step_advance(&current, append.run_id.as_ref(), append.step_id.as_str())
            .await
            .map_err(ContextAppendError::Storage)?;
        let candidate = &mut advance.candidate;
        let step = candidate
            .run_slices
            .step(append.run_id.as_ref(), append.step_id.as_str());
        if let Some(outcome) = step.and_then(|step| step.outcome.as_ref()) {
            if outcome.fingerprint == fingerprint.as_str() {
                return Ok(Self::receipt(
                    append,
                    SessionRevision::new(outcome.committed_revision),
                ));
            }
            return Err(ContextAppendError::ContentConflict {
                run_id: append.run_id.clone(),
                step_id: append.step_id.clone(),
            });
        }
        let actual = SessionRevision::new(current.revision);
        if actual != append.expected_revision && (advance.disk_only || step.is_none()) {
            return Err(ContextAppendError::RevisionConflict {
                expected: append.expected_revision,
                actual,
            });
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

        let repo = self.clone();
        let revision = finish_commit(_mutation, async move {
            repo.commit_step_advance(&current, advance).await
        })
        .await
        .and_then(std::convert::identity)
        .map_err(ContextAppendError::Storage)?;
        Ok(Self::receipt(append, revision))
    }

    async fn clear(&self, session_id: &SessionId) -> Result<(), ContextPortError> {
        let _mutation = self.mutation_gate.write().await;
        let current = self
            .session
            .read()
            .map_err(|error| ContextPortError::SessionRepository(error.to_string()))?
            .clone();
        if current.id != session_id.as_str() {
            return Err(ContextPortError::SessionNotFound(session_id.clone()));
        }
        let mut candidate = (*current).clone();
        candidate.chats.clear();
        candidate.compact = None;
        candidate.run_slices = candidate.run_slices.cleared();
        candidate.committed_steps = candidate.committed_steps.cleared();
        candidate.skill_load_records.clear();
        candidate.revision += 1;
        candidate.updated_at = share::time::now_iso();
        candidate.tasks = SessionSnapshotState::Captured(self.task_persist.collect_snapshot());
        candidate.workspace = SessionSnapshotState::Captured(self.workspace_persist.snapshot());
        // `/clear` 是逻辑断点：磁盘 step 成员无限保留，state 记录 clear
        // 边界，由 writer 按 persisted manifest 计算并返回对齐后的快照。
        let repo = self.clone();
        finish_commit(_mutation, async move {
            let cleared = repo
                .writer
                .commit_clearing_history_with_empty_rebuild(&current, candidate)
                .await?;
            repo.publish_generation(&current, cleared)
        })
        .await
        .flatten()
        .map_err(ContextPortError::SessionRepository)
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
            Arc::default(),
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

    fn permit_at(
        state: &Arc<Mutex<crate::domain::compact::AutoCompactState>>,
        failure_limit: u8,
        at: std::time::Instant,
    ) -> AutoCompactAttemptPermit {
        let attempt = state
            .lock()
            .unwrap()
            .try_begin_attempt_at(at)
            .expect("attempt admitted by breaker");
        AutoCompactAttemptPermit {
            state: Arc::clone(state),
            failure_limit,
            attempt,
            finished: false,
        }
    }

    fn permit(
        state: &Arc<Mutex<crate::domain::compact::AutoCompactState>>,
        failure_limit: u8,
    ) -> AutoCompactAttemptPermit {
        permit_at(state, failure_limit, std::time::Instant::now())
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
        let probe = {
            let mut locked = state.lock().unwrap();
            let first = locked
                .try_begin_attempt_at(now)
                .expect("plain attempt admitted");
            locked.record_failure(1, now, first);
            locked
                .try_begin_attempt_at(later)
                .expect("half-open probe admitted")
        };
        let attempt = AutoCompactAttemptPermit {
            state: Arc::clone(&state),
            failure_limit: 1,
            attempt: probe,
            finished: false,
        };
        attempt.finish(&Ok(CompactOutcome::Skipped(
            CompactSkipReason::RevisionConflict,
        )));
        assert!(state.lock().unwrap().try_begin_attempt_at(later).is_some());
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
        let now = std::time::Instant::now();
        {
            let mut locked = state.lock().unwrap();
            let first = locked
                .try_begin_attempt_at(now)
                .expect("first attempt admitted");
            locked.record_failure(2, now, first);
            let second = locked
                .try_begin_attempt_at(now)
                .expect("second attempt admitted");
            locked.record_failure(2, now, second);
        }
        assert!(snapshot(&state).circuit_broken);
        let attempt = permit_at(&state, 2, now + std::time::Duration::from_secs(60));
        attempt.finish(&committed_outcome());
        let snapshot = snapshot(&state);
        assert_eq!(snapshot.consecutive_failures, 0);
        assert!(!snapshot.circuit_broken);
    }

    #[test]
    fn late_half_open_probe_drop_does_not_consume_the_new_probe() {
        let state = state_handle();
        let now = std::time::Instant::now();
        let later = now + std::time::Duration::from_secs(60);
        let old_attempt = {
            let mut locked = state.lock().unwrap();
            let first = locked
                .try_begin_attempt_at(now)
                .expect("plain attempt admitted");
            locked.record_failure(1, now, first);
            let old_probe = locked
                .try_begin_attempt_at(later)
                .expect("old half-open probe admitted");
            AutoCompactAttemptPermit {
                state: Arc::clone(&state),
                failure_limit: 1,
                attempt: old_probe,
                finished: false,
            }
        };
        // 旧探测进行期间另一次提交成功复位，随后再次熔断。
        {
            let mut locked = state.lock().unwrap();
            locked.record_success();
            let second = locked
                .try_begin_attempt_at(now)
                .expect("plain attempt admitted before new trip");
            locked.record_failure(1, now, second);
        }
        assert_eq!(snapshot(&state).recovery_probes_remaining, 1);
        drop(old_attempt);
        let snapshot = snapshot(&state);
        assert!(snapshot.circuit_broken);
        assert_eq!(snapshot.recovery_probes_remaining, 1);
        // 新周期仍拥有可用的半开探测。
        assert!(state.lock().unwrap().try_begin_attempt_at(later).is_some());
    }

    #[test]
    fn late_half_open_probe_success_does_not_reset_the_new_breaker() {
        let state = state_handle();
        let now = std::time::Instant::now();
        let later = now + std::time::Duration::from_secs(60);
        let old_attempt = {
            let mut locked = state.lock().unwrap();
            let first = locked
                .try_begin_attempt_at(now)
                .expect("plain attempt admitted");
            locked.record_failure(1, now, first);
            let old_probe = locked
                .try_begin_attempt_at(later)
                .expect("old half-open probe admitted");
            AutoCompactAttemptPermit {
                state: Arc::clone(&state),
                failure_limit: 1,
                attempt: old_probe,
                finished: false,
            }
        };
        {
            let mut locked = state.lock().unwrap();
            locked.record_success();
            let second = locked
                .try_begin_attempt_at(now)
                .expect("plain attempt admitted before new trip");
            locked.record_failure(1, now, second);
        }
        old_attempt.finish(&committed_outcome());
        let snapshot = snapshot(&state);
        assert!(snapshot.circuit_broken);
        assert_eq!(snapshot.consecutive_failures, 1);
        assert_eq!(snapshot.recovery_probes_remaining, 1);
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
