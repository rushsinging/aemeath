use share::ids::SessionId;
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;

use crate::application::reminder_pipeline::ReminderPipeline;
use crate::domain::reminder::{ReminderEventSource, ReminderFactData, ReminderKind};
use crate::domain::{
    AcceptedInputAppendData, AcceptedInputError, CompactOutcome, CompactRequestData,
    CompactionDecisionData, ContextAppendData, ContextAppendError, ContextMessage,
    ContextPortError, ContextRequestData, ContextWindowData, RunId, SessionAppendReceiptData,
    SessionRevision, SystemBlock, ToolReceiptMutationData, ToolReceiptMutationError,
    ToolReceiptMutationReceiptData,
};
use crate::ports::{
    ContextAppendPort, ContextCompactPort, ContextMemorySource, ContextPromptSource,
    ContextWindowPort, ReminderControlPort, SessionRepository,
};
use crate::LOG_TARGET;

#[derive(Clone)]
pub(crate) struct ContextApplicationService {
    session: Arc<dyn SessionRepository>,
    compaction: Option<Arc<dyn crate::ports::SessionCompaction>>,
    prompt: Arc<dyn ContextPromptSource>,
    memory: Arc<dyn ContextMemorySource>,
    /// 本 Session 冻结的注入内容。记忆块属于可缓存 system
    /// prefix：每轮重新检索会让内容漂移，直接损害 provider 的 prompt cache
    /// 命中率。刷新点只有「Session 首次」与「compact 成功后」。
    frozen_injection: std::sync::Arc<std::sync::Mutex<Option<FrozenInjection>>>,
    /// compact 成功后递增的注入世代：下一代窗口重新检索并替换冻结内容。
    /// 只有成功写回的此次检索才会推进冻结项的世代；刷新失败或取消不会
    /// 提前消费失效状态，旧缓存也不会阻止下一轮重新检索。
    injection_generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Reminder 会话状态：session 级事实 store（数据）+ Run 级
    /// 调度管线（关联同一把锁，避免双锁顺序问题）。
    reminder_state: std::sync::Arc<std::sync::Mutex<ReminderSessionState>>,
}

/// Reminder 会话状态：事实数据跨 Run 驻留，调度管线随 Run 创建/销毁。
#[derive(Default)]
struct ReminderSessionState {
    store: crate::domain::reminder::ReminderFactStore,
    pipelines: HashMap<crate::domain::RunId, ReminderPipeline>,
}

/// 注入冻结状态。绑定 `session_id`：resume 切换到新 Session 视为该 Session
/// 的首次注入。
#[derive(Debug, Clone)]
struct FrozenInjection {
    session_id: SessionId,
    /// 冻结项所属的注入世代；只有与当前世代一致时才允许复用缓存。
    generation: u64,
    materialization: crate::ports::MemoryMaterialization,
}

impl ContextApplicationService {
    pub(crate) fn with_compaction(
        mut self,
        compaction: Arc<dyn crate::ports::SessionCompaction>,
    ) -> Self {
        self.compaction = Some(compaction);
        self
    }

    pub fn new(
        session: Arc<dyn SessionRepository>,
        prompt: Arc<dyn ContextPromptSource>,
        memory: Arc<dyn ContextMemorySource>,
    ) -> Self {
        Self {
            session,
            compaction: None,
            prompt,
            memory,
            frozen_injection: std::sync::Arc::new(std::sync::Mutex::new(None)),
            injection_generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            reminder_state: std::sync::Arc::new(std::sync::Mutex::new(
                ReminderSessionState::default(),
            )),
        }
    }

    /// 取本轮的注入内容：命中当前世代的冻结则复用，否则检索并冻结。
    async fn injection_for(
        &self,
        request: &ContextRequestData,
    ) -> Result<crate::ports::MemoryMaterialization, ContextPortError> {
        use std::sync::atomic::Ordering;
        let generation = self.injection_generation.load(Ordering::SeqCst);
        if let Some(frozen) = self
            .frozen_injection
            .lock()
            .expect("injection lock poisoned")
            .as_ref()
            .filter(|frozen| {
                frozen.session_id == request.session_id && frozen.generation == generation
            })
        {
            return Ok(frozen.materialization.clone());
        }
        let materialization = self
            .memory
            .materialize(request)
            .await
            .map_err(ContextPortError::MemoryMaterialization)?;
        let mut frozen = self
            .frozen_injection
            .lock()
            .expect("injection lock poisoned");
        // 检索期间若已有更新的压缩提交（或清除），旧世代的迟到结果不能覆盖
        // 更新世代，也不能消费掉仍在等待的刷新状态。
        if self.injection_generation.load(Ordering::SeqCst) == generation {
            *frozen = Some(FrozenInjection {
                session_id: request.session_id.clone(),
                generation,
                materialization: materialization.clone(),
            });
        }
        drop(frozen);
        Ok(materialization)
    }

    /// compact 改写了对话历史，冻结的注入内容随之过期。
    /// 取走本 Run 待落盘的注入 reminder 消息（无管线返回空）。
    fn take_pending_reminder_messages(&self, run_id: &RunId) -> Vec<ContextMessage> {
        self.reminder_state
            .lock()
            .expect("reminder state lock poisoned")
            .pipelines
            .get_mut(run_id)
            .map(|pipeline| pipeline.take_pending_persist_messages())
            .unwrap_or_default()
    }

    fn mark_injection_stale(&self) {
        self.injection_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// compact `Committed` 后的 reminder 处置（run_id 来自 CompactRequestData）。
    fn reminder_compact_committed(&self, run_id: &RunId) {
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        let ReminderSessionState { store, pipelines } = &mut *state;
        if let Some(pipeline) = pipelines.get_mut(run_id) {
            pipeline.compact_committed(store);
        }
    }

    /// build_window 的 reminder 注入：无管线（W2 迁移期）返回空产物。
    fn reminder_injection_for(
        &self,
        request: &ContextRequestData,
    ) -> crate::application::reminder_pipeline::ReminderWindowInjection {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        let ReminderSessionState { store, pipelines } = &mut *state;
        match pipelines.get_mut(&request.run_id) {
            Some(pipeline) => pipeline.inject_into_window(
                store,
                request.language.as_str(),
                &now,
                crate::domain::REMINDER_INJECTION_TOKEN_BUDGET,
            ),
            None => crate::application::reminder_pipeline::ReminderWindowInjection::default(),
        }
    }

    async fn build_candidate(
        &self,
        request: &ContextRequestData,
    ) -> Result<ContextWindowData, ContextPortError> {
        #[cfg(test)]
        let build_started = std::time::Instant::now();
        #[cfg(test)]
        let snapshot_started = std::time::Instant::now();
        let snapshot = self
            .session
            .snapshot(&request.session_id)
            .await
            .map_err(ContextPortError::SessionRepository)?;
        #[cfg(test)]
        {
            let (snapshot_committed_steps, snapshot_shared_messages) =
                snapshot.messages.shared_backing_metrics();
            crate::application::performance::record_snapshot(
                snapshot.revision.get(),
                snapshot.messages.len(),
                snapshot_committed_steps,
                snapshot_shared_messages,
                snapshot_started.elapsed(),
            );
        }
        #[cfg(test)]
        let messages_started = std::time::Instant::now();
        let committed_messages = if let Some(history) = snapshot.structured_history.as_ref() {
            let candidate = crate::domain::compact::ContextReadCandidate::from_history(
                history,
                request.run_id.as_ref(),
                crate::domain::compact::ProtectedRunPolicy::latest_complete_runs(3),
            );
            let candidate = if request.config_snapshot.context_snip_enabled() {
                crate::domain::compact::snip_superseded_exploration(&candidate)
            } else {
                candidate
            };
            let candidate = if request.config_snapshot.context_microcompact_enabled() {
                crate::domain::compact::microcompact_exploration(&candidate)
            } else {
                candidate
            };
            candidate.messages()
        } else {
            snapshot.messages.clone()
        };
        let mut messages = committed_messages.with_pending(request.pending_messages.clone());
        // Reminder 统一管线注入（07-reminder-pipeline.md）：Run-scoped
        // 管线按 policy 注入（placement / dedup / 预算 / 拼装）。
        let reminder_injection = self.reminder_injection_for(request);
        if let Some(tail_message) = reminder_injection.tail_user_message.clone() {
            messages = messages.with_pending(vec![share::message::Message::user(tail_message)]);
        }
        // LLM 视图收口（specs/3.7 §18）：为带输入时刻的 user 消息渲染时间前缀；
        // canonical 与持久化 JSON 不含前缀，无 created_at 的消息原样保留。
        let messages = messages.map_messages(render_user_input_timestamp_prefix);
        #[cfg(test)]
        let messages_assembly_duration = messages_started.elapsed();

        #[cfg(test)]
        let prompt_started = std::time::Instant::now();
        let prompt = self
            .prompt
            .materialize(request)
            .await
            .map_err(ContextPortError::PromptMaterialization)?;
        #[cfg(test)]
        crate::application::performance::record_prompt(prompt_started.elapsed());
        #[cfg(test)]
        let memory_started = std::time::Instant::now();
        let memory = self.injection_for(request).await?;
        #[cfg(test)]
        crate::application::performance::record_memory(memory_started.elapsed());

        #[cfg(test)]
        let blocks_started = std::time::Instant::now();
        let mut blocks = prompt.cacheable;
        blocks.extend(memory.blocks);
        blocks.extend(reminder_injection.system_tail_blocks);
        if let Some(summary) = snapshot.active_summary {
            let budget = crate::domain::token_budget::summary_budget(request.context_size);
            let estimated_tokens = crate::domain::token_budget::estimate_tokens(&summary);
            let view = crate::domain::compact::historical_context(&summary);
            let overhead = crate::domain::token_budget::estimate_tokens(&view)
                .saturating_sub(estimated_tokens);
            let budget = budget.saturating_sub(overhead);
            let summary = if estimated_tokens > budget {
                let decoded = crate::domain::compact::CanonicalCompactSummary::decode(&summary)
                    .map_err(|error| {
                        ContextPortError::Compact(format!(
                            "active_summary 超出预算且无法解析为 canonical checkpoint：{error}"
                        ))
                    })?;
                let bounded_summary = decoded.render_within_budget(budget).map_err(|error| {
                    ContextPortError::Compact(format!(
                        "active_summary 超出预算且无法安全降级：{error}"
                    ))
                })?;
                let bounded_tokens = crate::domain::token_budget::estimate_tokens(&bounded_summary);
                if bounded_tokens > budget {
                    return Err(ContextPortError::Compact(format!(
                        "active_summary 结构化降级后仍超出预算：{bounded_tokens} tokens > budget {budget}"
                    )));
                }
                log::warn!(
                    target: crate::LOG_TARGET,
                    "active_summary 超出预算，按 checkpoint 语义降级：{estimated_tokens} -> {bounded_tokens} tokens（预算 {budget}）",
                );
                bounded_summary
            } else {
                summary
            };
            blocks.push(SystemBlock {
                kind: "active_summary".into(),
                content: crate::domain::compact::historical_context(&summary),
                cacheable: true,
                cache_break: false,
            });
        }
        if let Some(last_cacheable) = blocks.last_mut() {
            last_cacheable.cache_break = true;
        }
        blocks.extend(prompt.uncached);

        #[cfg(test)]
        {
            let (tool_result_blocks, tool_result_content_bytes) =
                context_message_tool_result_metrics(&messages);
            crate::application::performance::record_assembly(
                crate::application::performance::AssemblyMetrics {
                    pending_messages: request.pending_messages.len(),
                    final_messages: messages.len(),
                    system_blocks: blocks.len(),
                    tool_result_blocks,
                    tool_result_content_bytes,
                },
                messages_assembly_duration.saturating_add(blocks_started.elapsed()),
            );
        }
        #[cfg(test)]
        let decision_started = std::time::Instant::now();
        let token_estimation =
            crate::domain::context_decision::token_budget(request, &messages, &blocks);
        let decision = crate::domain::context_decision::calculate(request, &messages, &blocks);
        #[cfg(test)]
        crate::application::performance::record_decision(
            token_estimation.total_tokens,
            request.last_api_total_tokens,
            decision.decision_token_count,
            decision.reason,
            decision_started.elapsed(),
        );
        let window = ContextWindowData {
            backing_revision: snapshot.revision,
            system_blocks: blocks,
            messages,
            tool_schemas: request.tool_schemas.clone(),
            token_estimation,
            compaction_decision: decision,
        };
        #[cfg(test)]
        crate::application::performance::record_build(build_started.elapsed());
        Ok(window)
    }

    /// compact 提交后的占用体检报告（防震荡观测信号）。
    pub(crate) async fn post_compaction_usage_check(
        &self,
        source: &ContextRequestData,
    ) -> Option<PostCompactionUsageReport> {
        // compact 刚重置 usage baseline，source 里携带的 provider 旧值
        // 不代表提交后的状态，强制走 heuristic 估算路径。
        let mut source = source.clone();
        source.last_api_total_tokens = None;
        match self.build_candidate(&source).await {
            Ok(candidate) => Some(PostCompactionUsageReport {
                decision_token_count: candidate.compaction_decision.decision_token_count,
                threshold: candidate.compaction_decision.threshold,
            }),
            Err(error) => {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "compact 后占用体检失败（不阻断）：{error}"
                );
                None
            }
        }
    }
}

/// compact 提交后的占用体检结果。
///
/// 估算仍高于 threshold 的 50% 视为贴线：保留消息 + system/tool schema
/// 固定底盘几轮后将再次触发 auto-compact（震荡循环）。体检只产出
/// 报告与告警，不阻断 compact、不自动二次压缩。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PostCompactionUsageReport {
    decision_token_count: usize,
    threshold: usize,
}

impl PostCompactionUsageReport {
    pub fn decision_token_count(&self) -> usize {
        self.decision_token_count
    }

    pub fn threshold(&self) -> usize {
        self.threshold
    }

    /// 估算是否仍高于 threshold 的一半（贴线，震荡风险）。
    pub fn exceeds_half_threshold(&self) -> bool {
        self.decision_token_count > self.threshold / 2
    }
}

#[cfg(test)]
fn context_message_tool_result_metrics(messages: &crate::domain::ContextMessages) -> (usize, u64) {
    messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            share::message::ContentBlock::ToolResult { content, .. } => Some(content),
            _ => None,
        })
        .fold((0usize, 0u64), |(count, bytes), content| {
            (
                count.saturating_add(1),
                bytes.saturating_add(u64::try_from(content.to_string().len()).unwrap_or(u64::MAX)),
            )
        })
}

#[async_trait]
impl ContextWindowPort for ContextApplicationService {
    async fn build_window(
        &self,
        request: &ContextRequestData,
    ) -> Result<ContextWindowData, ContextPortError> {
        self.build_candidate(request).await
    }
}

#[async_trait]
impl ContextCompactPort for ContextApplicationService {
    async fn needs_compaction(
        &self,
        request: &ContextRequestData,
    ) -> Result<CompactionDecisionData, ContextPortError> {
        Ok(self.build_candidate(request).await?.compaction_decision)
    }

    async fn compact(
        &self,
        request: &CompactRequestData,
    ) -> Result<CompactOutcome, ContextPortError> {
        let Some(compaction) = &self.compaction else {
            return Ok(CompactOutcome::Skipped(
                crate::domain::CompactSkipReason::ResumeProtection,
            ));
        };
        // 等待者退出时只取消本次尝试。接纳前由快照、生成或写锁等待响应取消，
        // 接纳后同一任务负责观察实际提交结果、更新熔断器并重置注入状态。
        let mut attempt = request.clone();
        attempt.cancellation = request.cancellation.child_token();
        let attempt_cancellation = attempt.cancellation.clone();
        let _cancel_on_drop = attempt.cancellation.clone().drop_guard();
        let compaction = Arc::clone(compaction);
        let service = self.clone();
        let outcome = tokio::spawn(async move {
            let outcome = compaction.commit_compaction(&attempt).await?;
            if matches!(outcome, CompactOutcome::Committed(_)) {
                service.mark_injection_stale();
                service.reminder_compact_committed(&attempt.run_id);
            }
            Ok::<_, ContextPortError>(outcome)
        })
        .await
        .map_err(|error| ContextPortError::Compact(format!("压缩任务中断：{error}")))??;
        // 仅在真实提交后体检：Skipped 时会话状态未变，重建无意义。
        // 提交已落盘后，体检只是可中断的观测：等待 prompt、memory 或锁期间
        // 取消（含上层 deadline 触发的取消）只放弃体检，仍返回真实成功。
        if matches!(outcome, CompactOutcome::Committed(_)) {
            let checkup = self.post_compaction_usage_check(&request.source);
            tokio::pin!(checkup);
            tokio::select! {
                biased;
                _ = attempt_cancellation.cancelled() => {}
                report = &mut checkup => {
                    if let Some(report) = report {
                        if report.exceeds_half_threshold() {
                            log::warn!(
                                target: crate::LOG_TARGET,
                                "compact 提交后估算仍贴线（{} > threshold/2 = {}）：保留消息与固定底盘几轮后将再次触发 auto-compact；若频繁出现，考虑增大 context window 或调小保留窗口",
                                report.decision_token_count(),
                                report.threshold() / 2
                            );
                        }
                    }
                }
            }
        }
        Ok(outcome)
    }
}

#[async_trait]
impl ContextAppendPort for ContextApplicationService {
    async fn clear_session(&self, session_id: &SessionId) -> Result<(), ContextPortError> {
        self.session.clear(session_id).await?;
        // 首次检索尚未写回时也要失效。共用服务上的其他会话可以继续复用有效缓存。
        let mut frozen = self
            .frozen_injection
            .lock()
            .expect("injection lock poisoned");
        let prior = self
            .injection_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(held) = frozen.as_mut() {
            if &held.session_id == session_id {
                *frozen = None;
            } else if held.generation == prior {
                held.generation = prior.wrapping_add(1);
            }
        }
        Ok(())
    }

    async fn current_revision(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionRevision>, ContextPortError> {
        self.session
            .current_revision(session_id)
            .await
            .map_err(ContextPortError::SessionRepository)
    }

    async fn append_accepted_input(
        &self,
        append: &AcceptedInputAppendData,
    ) -> Result<SessionAppendReceiptData, AcceptedInputError> {
        self.session.append_accepted_input(append).await
    }

    async fn advance_tool_receipt(
        &self,
        mutation: ToolReceiptMutationData,
    ) -> Result<ToolReceiptMutationReceiptData, ToolReceiptMutationError> {
        self.session.advance_tool_receipt(mutation).await
    }

    async fn step_receipts(
        &self,
        session_id: &SessionId,
        run_id: &sdk::RunId,
        step_id: &sdk::RunStepId,
    ) -> Result<Vec<crate::domain::RunStepReceiptData>, ToolReceiptMutationError> {
        self.session
            .step_receipts(session_id, run_id, step_id)
            .await
    }

    async fn compare_and_record_skill_load(
        &self,
        mutation: tools::published::skill::SkillLoadMutation,
    ) -> Result<
        tools::published::skill::SkillLoadDecision,
        tools::published::skill::SkillLoadStateError,
    > {
        self.session.compare_and_record_skill_load(mutation).await
    }

    async fn append_and_persist(
        &self,
        append: &ContextAppendData,
    ) -> Result<SessionAppendReceiptData, ContextAppendError> {
        // #1848 尾部注入类 reminder 显式落盘：flush 本 Run 待落盘的注入
        // 消息并前置到提交消息头部（canonical 顺序 u → R → a/tool），
        // 使注入轮后的请求前缀逐 token 稳定（prompt cache 命中）。
        // runtime 调用零改动；fingerprint 保留调用方原值——重试路径
        //（pending 已 flush）幂等早退不重复插入。
        let pending_reminders = self.take_pending_reminder_messages(&append.run_id);
        if pending_reminders.is_empty() {
            return self.session.append_finalized(append).await;
        }
        let mut enriched = append.clone();
        let mut messages = pending_reminders;
        messages.extend(append.messages.iter().cloned());
        enriched.messages = messages;
        self.session.append_finalized(&enriched).await
    }
}

impl ReminderControlPort for ContextApplicationService {
    /// Reminder 管线句柄：Run 启动创建（同 RunId 重复创建替换旧管线），
    /// 并清空该 Run 允许的 `RunScoped` 事实（每 Run 重新判定）。
    fn create_reminder_pipeline(&self, run_id: RunId, allowed: Vec<ReminderKind>) {
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        state.store.reset_run_scoped(&allowed);
        state
            .pipelines
            .insert(run_id, ReminderPipeline::new(allowed));
    }

    /// Runtime 推送一条提醒事实（#2146 数据化接口 + 方案 A 生命周期）：
    /// `OneShot` 直接入队（消费型）；`Snapshot` / `RunScoped` 写入 session
    /// 级 store，由时机方法在对应 refresh 触发时入队。
    fn push_reminder_fact(&self, run_id: &RunId, fact: ReminderFactData) {
        if !fact.is_valid() {
            log::warn!(
                target: LOG_TARGET,
                "reminder_fact_rejected reason=invalid_fact kind={}",
                fact.kind.as_str(),
            );
            return;
        }
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        let ReminderSessionState { store, pipelines } = &mut *state;
        let Some(pipeline) = pipelines.get_mut(run_id) else {
            log::warn!(
                target: LOG_TARGET,
                "reminder_fact_rejected reason=no_pipeline kind={}",
                fact.kind.as_str(),
            );
            return;
        };
        if !pipeline.allows(&fact.kind) {
            log::warn!(
                target: LOG_TARGET,
                "reminder_fact_rejected reason=kind_not_allowed kind={}",
                fact.kind.as_str(),
            );
            return;
        }
        match fact.lifetime {
            crate::domain::reminder::ReminderFactLifetime::OneShot => pipeline.push_oneshot(fact),
            _ => store.push(fact),
        }
    }

    /// 显式失效：生产者「无内容」时清除该 kind 的驻留事实
    /// （不得靠不推送隐式保留旧值）。
    fn remove_reminder_fact(&self, kind: &ReminderKind) {
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        state.store.remove(kind);
        // 队列里尚未注入的陈旧条目一并失效（否则失效后仍可能被注入）。
        for pipeline in state.pipelines.values_mut() {
            pipeline.discard_pending(kind);
        }
    }

    /// Run 收口前查询：仍未注入的 OneShot 回滚标识（供宿主撤销交付标记）。
    fn drain_uninjected_oneshot_keys(&self, run_id: &RunId) -> Vec<String> {
        self.reminder_state
            .lock()
            .expect("reminder state lock poisoned")
            .pipelines
            .get_mut(run_id)
            .map(ReminderPipeline::drain_uninjected_oneshot_keys)
            .unwrap_or_default()
    }

    /// Reminder 管线句柄：Run 结束销毁（事实数据留在 store，跨 Run 存活）。
    fn drop_reminder_pipeline(&self, run_id: &RunId) {
        self.reminder_state
            .lock()
            .expect("reminder state lock poisoned")
            .pipelines
            .remove(run_id);
    }

    /// Run 启动事件：OnRunStart 类事实入队。
    fn reminder_run_started(&self, run_id: &RunId) {
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        let ReminderSessionState { store, pipelines } = &mut *state;
        if let Some(pipeline) = pipelines.get_mut(run_id) {
            pipeline.run_started(store);
        }
    }

    /// Runtime 推送 reminder 事件：OnEvent(source) 匹配的事实入队。
    fn reminder_handle_event(&self, run_id: &RunId, event_source: &ReminderEventSource) {
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        let ReminderSessionState { store, pipelines } = &mut *state;
        if let Some(pipeline) = pipelines.get_mut(run_id) {
            pipeline.handle_event(store, event_source);
        }
    }

    /// task store 变更事件：OnTaskMutation 类事实入队。
    fn reminder_task_mutated(&self, run_id: &RunId) {
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        let ReminderSessionState { store, pipelines } = &mut *state;
        if let Some(pipeline) = pipelines.get_mut(run_id) {
            pipeline.task_mutated(store);
        }
    }

    /// step 边界事件：OnStepInterval(n) 在步数为 n 的倍数时入队。
    fn reminder_step_advanced(&self, run_id: &RunId, step: u64) {
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        let ReminderSessionState { store, pipelines } = &mut *state;
        if let Some(pipeline) = pipelines.get_mut(run_id) {
            pipeline.step_advanced(store, step);
        }
    }

    fn reminder_user_message_received(&self, run_id: &RunId) {
        let mut state = self
            .reminder_state
            .lock()
            .expect("reminder state lock poisoned");
        let ReminderSessionState { store, pipelines } = &mut *state;
        if let Some(pipeline) = pipelines.get_mut(run_id) {
            pipeline.user_message_received(store);
        }
    }
}

/// 为带用户输入时刻的 user 消息渲染 LLM 时间前缀 `[YYYY-MM-DD HH:MM ±ZZZZ] `，
/// 仅作用于 ContextWindow 视图（canonical message 与落盘 JSON 不变）。
/// 返回 `None` 表示原样保留：非 user、无 `created_at`（系统生成 / tool result /
/// reminder）或无 Text block 的消息都不加前缀。
pub(crate) fn render_user_input_timestamp_prefix(
    message: &share::message::Message,
) -> Option<share::message::Message> {
    if message.role != share::message::Role::User {
        return None;
    }
    let created_at = message.metadata.as_ref()?.created_at?;
    let prefix =
        crate::domain::user_input_timestamp::render_user_input_timestamp_prefix(&created_at);
    let mut rendered = message.clone();
    let first_text = rendered.content.iter_mut().find_map(|block| match block {
        share::message::ContentBlock::Text { text } => Some(text),
        _ => None,
    })?;
    *first_text = format!("{prefix}{first_text}");
    Some(rendered)
}
