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

pub(crate) struct ContextApplicationService {
    session: Arc<dyn SessionRepository>,
    prompt: Arc<dyn ContextPromptSource>,
    memory: Arc<dyn ContextMemorySource>,
    /// 本 Session 冻结的注入内容（#1777）。记忆块属于可缓存 system
    /// prefix：每轮重新检索会让内容漂移，直接损害 provider 的 prompt cache
    /// 命中率。刷新点只有「Session 首次」与「compact 成功后」。
    frozen_injection: std::sync::Arc<std::sync::Mutex<Option<FrozenInjection>>>,
    /// compact 成功后置位：下一轮 build window 重新检索并替换冻结内容。
    injection_refresh_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Reminder 会话状态（#2146 方案 A）：session 级事实 store（数据）+ Run 级
    /// 调度管线（关联同一把锁，避免双锁顺序问题）。
    reminder_state: std::sync::Arc<std::sync::Mutex<ReminderSessionState>>,
    /// #2160 D5：节点 summary 来源（workflow 开启且装配时才有值）。
    workflow_summaries: Option<Arc<dyn crate::ports::WorkflowSummarySourcePort>>,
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
    materialization: crate::ports::MemoryMaterialization,
}

impl ContextApplicationService {
    pub fn new(
        session: Arc<dyn SessionRepository>,
        prompt: Arc<dyn ContextPromptSource>,
        memory: Arc<dyn ContextMemorySource>,
    ) -> Self {
        Self {
            session,
            prompt,
            memory,
            frozen_injection: std::sync::Arc::new(std::sync::Mutex::new(None)),
            injection_refresh_pending: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                false,
            )),
            reminder_state: std::sync::Arc::new(std::sync::Mutex::new(
                ReminderSessionState::default(),
            )),
            workflow_summaries: None,
        }
    }

    /// #2160 D5：注入节点 summary 来源（未注入时窗口结构完全不变）。
    pub fn with_workflow_summaries(
        mut self,
        source: Arc<dyn crate::ports::WorkflowSummarySourcePort>,
    ) -> Self {
        self.workflow_summaries = Some(source);
        self
    }

    /// 从**未合并**的 head summaries 收集需要退休的已完成 step（#2160 D5）。
    /// 退休只影响窗口候选，不修改 canonical。
    fn retired_step_ids(&self) -> std::collections::HashSet<String> {
        self.workflow_summaries
            .as_ref()
            .map(|source| {
                source
                    .head_summaries()
                    .iter()
                    .flat_map(|summary| summary.retired_step_ids.iter().cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 组装 summaries 区（已 append 的顺序，最旧在前）。
    ///
    /// 区段感知 compact（#2160 D5）的第一半：summaries 区**不走 LLM**，超阈值时
    /// 只在窗口视图里本地合并最旧几条（canonical 不含 summary，故不受影响）。
    /// 合并会改写前缀 → 这里显式记为**前缀缓存重建点**（日志可观测），append 期
    /// 与重建后的缓存命中率不得混算。
    fn workflow_summary_prefix(&self) -> Vec<crate::domain::ContextMessage> {
        let Some(source) = self.workflow_summaries.as_ref() else {
            return Vec::new();
        };
        let all = source.head_summaries();
        let superseded: std::collections::HashSet<String> = all
            .iter()
            .flat_map(|summary| summary.supersedes.iter().cloned())
            .collect();
        let pointer =
            |summary: &crate::NodeSummaryData| format!("{}#{}", summary.node_id, summary.attempt);
        let is_superseded = |summary: &crate::NodeSummaryData| {
            superseded.contains(&summary.node_id) || superseded.contains(&pointer(summary))
        };
        let mut summaries: Vec<_> = all
            .into_iter()
            .filter(|summary| summary.has_locator() && !is_superseded(summary))
            .map(crate::NodeSummaryData::bounded)
            .collect();
        summaries.sort_by(|left, right| {
            (left.completion_seq, &left.workflow_id, &left.node_id).cmp(&(
                right.completion_seq,
                &right.workflow_id,
                &right.node_id,
            ))
        });
        let mut messages: Vec<_> = summaries
            .iter()
            .enumerate()
            .map(|(index, summary)| summary.to_message(index as u64))
            .collect();
        if messages.len() > crate::domain::compact::constants::SUMMARIES_MERGE_THRESHOLD {
            if let Some(merged) = crate::merge_oldest_summaries(
                &messages,
                crate::domain::compact::constants::SUMMARIES_KEEP_RECENT,
            ) {
                log::info!(
                    target: crate::LOG_TARGET,
                    "workflow_summaries_prefix_rebuilt before={} after={} merged={}",
                    messages.len(),
                    merged.len(),
                    messages.len() - merged.len() + 1
                );
                messages = merged;
            }
        }
        while messages.len() > 1
            && summary_region_chars(&messages)
                > crate::domain::compact::constants::SUMMARIES_REGION_CHAR_LIMIT
        {
            let dropped = messages.remove(0);
            let _ = dropped;
            log::warn!(
                target: crate::LOG_TARGET,
                "workflow_summaries_budget_trim remaining={} limit={}",
                messages.len(),
                crate::domain::compact::constants::SUMMARIES_REGION_CHAR_LIMIT
            );
        }
        messages
    }

    /// 取本轮的注入内容：命中冻结则复用，否则检索并冻结。
    async fn injection_for(
        &self,
        request: &ContextRequestData,
    ) -> Result<crate::ports::MemoryMaterialization, ContextPortError> {
        let refresh = self
            .injection_refresh_pending
            .swap(false, std::sync::atomic::Ordering::Relaxed);
        if !refresh {
            if let Some(frozen) = self
                .frozen_injection
                .lock()
                .expect("injection lock poisoned")
                .as_ref()
                .filter(|frozen| frozen.session_id == request.session_id)
            {
                return Ok(frozen.materialization.clone());
            }
        }
        let materialization = self
            .memory
            .materialize(request)
            .await
            .map_err(ContextPortError::MemoryMaterialization)?;
        *self
            .frozen_injection
            .lock()
            .expect("injection lock poisoned") = Some(FrozenInjection {
            session_id: request.session_id.clone(),
            materialization: materialization.clone(),
        });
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
        self.injection_refresh_pending
            .store(true, std::sync::atomic::Ordering::Relaxed);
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
            // 已完成节点退休：先于 snip/microcompact，只删 finalized 命中 step 的过程。
            let retired_step_ids = self.retired_step_ids();
            let candidate = candidate.without_finalized_steps(&retired_step_ids);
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
        // #2160 D5：summaries 区置于窗口最前（system prompt 之后、当前节点段之前）。
        // 前缀缓存约束只有「稳定在前、变化在尾」：节点完成才 append。
        let summary_prefix = self.workflow_summary_prefix();
        if !summary_prefix.is_empty() {
            messages = messages.with_prefix(summary_prefix);
        }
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
            let retired = self.retired_step_ids();
            let overlaps_workflow_summaries = !retired.is_empty()
                && snapshot
                    .active_summary_step_ids
                    .iter()
                    .any(|step_id| retired.contains(step_id));
            if overlaps_workflow_summaries {
                log::info!(
                    target: crate::LOG_TARGET,
                    "active_summary_shadowed_by_workflow_summaries covered={}",
                    snapshot.active_summary_step_ids.len()
                );
            } else {
                let budget = crate::domain::token_budget::summary_budget(request.context_size);
                let estimated_tokens = crate::domain::token_budget::estimate_tokens(&summary);
                let summary = if estimated_tokens > budget {
                    let decoded = crate::domain::compact::CanonicalCompactSummary::decode(&summary)
                        .map_err(|error| {
                            ContextPortError::Compact(format!(
                                "active_summary 超出预算且无法解析为 canonical checkpoint：{error}"
                            ))
                        })?;
                    let task_state_companion = decoded.task_state_companion().map(str::to_string);
                    let bounded_checkpoint = decoded
                        .into_checkpoint()
                        .degrade_to_budget(budget)
                        .map_err(|error| {
                            ContextPortError::Compact(format!(
                                "active_summary 超出预算且无法安全降级：{error}"
                            ))
                        })?;
                    let bounded_summary = match task_state_companion {
                        Some(companion) => format!(
                            "{}{}{companion}",
                            bounded_checkpoint.render(),
                            crate::domain::compact::TASK_STATE_HEADING
                        ),
                        None => bounded_checkpoint.render(),
                    };
                    let bounded_tokens =
                        crate::domain::token_budget::estimate_tokens(&bounded_summary);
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
                    content: summary,
                    cacheable: true,
                    cache_break: false,
                });
            }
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
        let mut effective = request.clone();
        effective.retired_step_ids = self.retired_step_ids();
        let outcome = self.session.commit_compaction(&effective).await?;
        // 仅在真实提交后体检：Skipped 时会话状态未变，重建无意义。
        if matches!(outcome, CompactOutcome::Committed(_)) {
            // #1777：compact 重写了对话，冻结的注入内容随之过期。
            self.mark_injection_stale();
            // Reminder 统一管线：按 per-kind compact 处置重开（07-reminder-pipeline.md）。
            self.reminder_compact_committed(&request.run_id);
            if let Some(report) = self.post_compaction_usage_check(&request.source).await {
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
        Ok(outcome)
    }
}

#[async_trait]
impl ContextAppendPort for ContextApplicationService {
    async fn clear_session(&self, session_id: &SessionId) -> Result<(), ContextPortError> {
        let cleared = self.session.clear(session_id).await?;
        // 清除的是该 Session 的冻结注入，下一次窗口重新注入。
        let mut frozen = self
            .frozen_injection
            .lock()
            .expect("injection lock poisoned");
        if frozen
            .as_ref()
            .is_some_and(|held| &held.session_id == session_id)
        {
            *frozen = None;
        }
        Ok(cleared)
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
/// summaries 区当前字符规模（只统计 Reminder body，作为保守预算）。
fn summary_region_chars(messages: &[crate::domain::ContextMessage]) -> usize {
    messages
        .iter()
        .flat_map(|message| message.content.iter())
        .map(|block| match block {
            share::message::ContentBlock::Reminder { body, .. } => body.chars().count(),
            share::message::ContentBlock::Text { text } => text.chars().count(),
            _ => 0,
        })
        .sum()
}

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
