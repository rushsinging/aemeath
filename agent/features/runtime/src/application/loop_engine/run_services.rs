use std::sync::Arc;

use async_trait::async_trait;
use share::message::Message;
use tokio_util::sync::CancellationToken;

use crate::application::hook::stop_coordination::{
    StopHookExecutionContext, StopHookObserver, StopHookOutcome,
};
use crate::application::interaction::coordinator::{
    InteractionCompletionContext, InteractionCompletionContextProvider,
};
use crate::application::interaction::port::InteractionPort;
use crate::application::loop_engine::chat::events::ChatEventSink as _;
use crate::application::loop_engine::chat::RuntimeStreamEvent;
use crate::application::loop_engine::compaction::{CompactionCoordinator, CompactionObserver};
use crate::application::loop_engine::context_request::{
    ContextRequestCoordinator, ContextRequestSource,
};
use crate::application::loop_engine::step_persistence::{
    AcceptedInputObserver, StepPersistenceCoordinator,
};
use crate::application::loop_engine::{
    CompactProgressView, CompactionPort, InteractionMailboxPort, LoopEngineError,
    ModelInvocationPort, PendingInteractionWork, ReflectionPhasePort, StepCommit,
    StepPersistencePort, ToolGuardDecision, ToolOrchestrationPort,
};
use crate::application::reflection::{ReflectionRunOutcome, ReflectionTaskAdapter};
use crate::application::run::context::RuntimeContext;
use crate::application::run::execution_state::RunExecutionState;
use crate::application::tool::tool_result_materializer::ToolResultMaterializer;
use crate::ports::{ContextRequestData as _CtxRequestData, RunStepId};

pub(crate) struct ContextRequest<'a> {
    pub runtime_context: &'a RuntimeContext,
    pub session_id: &'a str,
    /// 工作区根与 git 事实：Context 组装系统提示的输入，Runtime 启动时探测。
    pub workspace_root: &'a std::path::Path,
    pub workspace_is_git: bool,
    pub model_id: &'a str,
    pub language: &'a str,
    pub agent_roles: std::collections::HashMap<String, share::config::AgentRoleDefinition>,
    pub config: &'a crate::application::run::config::RunConfigSnapshot,
    pub context_size: usize,
    pub max_output_tokens: usize,
    pub raw_tool_schemas: Vec<serde_json::Value>,
    /// 子 agent 专用输入；`None` = main agent（#2208）。
    pub sub_agent: Option<context::SubAgentPromptData>,
}

pub(crate) struct RuntimeStepPersistence<'a, O> {
    run_id: sdk::RunId,
    context_request: ContextRequest<'a>,
    input_prefix: Option<Message>,
    accepted_input: O,
}

impl<'a, O> RuntimeStepPersistence<'a, O>
where
    O: AcceptedInputObserver,
{
    pub(crate) fn new(
        run_id: sdk::RunId,
        context_request: ContextRequest<'a>,
        input_prefix: Option<Message>,
        accepted_input: O,
    ) -> Self {
        Self {
            run_id,
            context_request,
            input_prefix,
            accepted_input,
        }
    }

    fn source(&self) -> ContextRequestSource<'_> {
        ContextRequestSource {
            runtime_context: self.context_request.runtime_context,
            session_id: self.context_request.session_id,
            workspace_root: self.context_request.workspace_root,
            workspace_is_git: self.context_request.workspace_is_git,
            model_id: self.context_request.model_id,
            language: self.context_request.language,
            agent_roles: self.context_request.agent_roles.clone(),
            config: self.context_request.config,
            context_size: self.context_request.context_size,
            max_output_tokens: self.context_request.max_output_tokens,
            raw_tool_schemas: self.context_request.raw_tool_schemas.clone(),
            sub_agent: self.context_request.sub_agent.clone(),
        }
    }
}

#[async_trait]
impl<O> StepPersistencePort for RuntimeStepPersistence<'_, O>
where
    O: AcceptedInputObserver,
{
    fn take_step_input_prefix(&mut self) -> Option<Message> {
        self.input_prefix.take()
    }

    fn build_context_request(
        &self,
        execution: &RunExecutionState,
        _run_id: &sdk::RunId,
        step_id: &RunStepId,
    ) -> Option<_CtxRequestData> {
        let request = ContextRequestCoordinator::new(self.source()).build_request(
            &self.run_id,
            step_id,
            execution.step_outcome(),
        );
        Some(request)
    }

    async fn accept_step_input(
        &mut self,
        execution: &mut RunExecutionState,
        step_id: &RunStepId,
    ) -> Result<(), LoopEngineError> {
        // Reminder 统一管线：step 边界推进 OnStepInterval 周期重建
        // （07-reminder-pipeline.md；run_started 已以 step=0 提供首次注入）。
        // Main 与 Derived 统一在此推进 step 计数（历史实现 Derived 在
        // invoke 前递增、Main 不递增导致 OnStepInterval 在 Main 从不触发）。
        let step_ordinal = execution.advance_step_ordinal();
        // #2146 数据化：step 边界推送任务进度事实（数据在 Runtime），
        // 管线下一次 step_advanced 按 OnStepInterval 倍数入队。
        let task_progress_source =
            crate::application::loop_engine::chat::reminder_sources::TaskProgressReminderSource::new(
                self.context_request.runtime_context.task(),
                share::config::TaskListConfig::default().max_lines,
            );
        match task_progress_source.fact() {
            Some(fact) => self
                .context_request
                .runtime_context
                .context()
                .reminders
                .push_reminder_fact(&self.run_id, fact),
            // 无任务 = 无内容：显式失效，避免 Rebuild 时重注入陈旧进度。
            None => self
                .context_request
                .runtime_context
                .context()
                .reminders
                .remove_reminder_fact(&context::ReminderKind::task_progress()),
        }
        // Workflow 状态事实（#2088）：每 step 重新取快照（数据化后数据面
        // 由 Runtime 负责新鲜度），状态未变由 SkipIfUnchanged 去重。
        if let Some(probe) = self.context_request.runtime_context.workflow_probe() {
            let workflow_source =
                crate::application::loop_engine::chat::reminder_sources::WorkflowStateReminderSource::new(
                    probe,
                );
            match workflow_source.fact() {
                Some(fact) => self
                    .context_request
                    .runtime_context
                    .context()
                    .reminders
                    .push_reminder_fact(&self.run_id, fact),
                None => self
                    .context_request
                    .runtime_context
                    .context()
                    .reminders
                    .remove_reminder_fact(&context::ReminderKind::workflow_state()),
            }
        }
        self.context_request
            .runtime_context
            .context()
            .reminders
            .reminder_step_advanced(&self.run_id, step_ordinal as u64);
        // per-message 记忆召回（#1834）：开关开启时先预物化（评分 await），
        // 再触发 pipeline 的 OnUserMessage 重建——保证注入的是当轮快照。
        if let Some(recall_source) = self.context_request.runtime_context.memory_recall() {
            let latest_user_text = execution
                .accepted_input_snapshot()
                .iter()
                .rev()
                .find(|message| message.role == share::message::Role::User)
                .map(|message| {
                    message
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            share::message::ContentBlock::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .filter(|text| !text.trim().is_empty());
            if let Some(text) = latest_user_text {
                recall_source.refresh(&text).await;
            }
            match recall_source.fact() {
                Some(fact) => self
                    .context_request
                    .runtime_context
                    .context()
                    .reminders
                    .push_reminder_fact(&self.run_id, fact),
                // 召回为空/评分未通过：显式失效，不得保留上一轮快照。
                None => self
                    .context_request
                    .runtime_context
                    .context()
                    .reminders
                    .remove_reminder_fact(&context::ReminderKind::memory_recall()),
            }
            self.context_request
                .runtime_context
                .context()
                .reminders
                .reminder_user_message_received(&self.run_id);
        }
        StepPersistenceCoordinator::from_context(self.context_request.runtime_context)
            .accept_step_input(execution, step_id, &mut self.accepted_input)
            .await
    }

    async fn load_step_receipts(
        &mut self,
        request: &crate::ports::ContextRequestData,
    ) -> Result<Vec<crate::ports::RunStepReceiptData>, LoopEngineError> {
        StepPersistenceCoordinator::from_context(self.context_request.runtime_context)
            .load_step_receipts(request)
            .await
    }

    async fn persist_step_commit(&mut self, commit: &StepCommit) -> Result<(), LoopEngineError> {
        StepPersistenceCoordinator::from_context(self.context_request.runtime_context)
            .persist_step_commit(commit)
            .await
    }
}

pub(crate) struct RuntimeCompaction<'a, O> {
    runtime_context: &'a RuntimeContext,
    observer: O,
}

impl<'a, O> RuntimeCompaction<'a, O>
where
    O: CompactionObserver,
{
    pub(crate) fn new(runtime_context: &'a RuntimeContext, observer: O) -> Self {
        Self {
            runtime_context,
            observer,
        }
    }
}

#[async_trait]
impl<O> CompactionPort for RuntimeCompaction<'_, O>
where
    O: CompactionObserver,
{
    async fn needs_compaction(
        &mut self,
        execution: &mut RunExecutionState,
    ) -> Result<bool, LoopEngineError> {
        CompactionCoordinator::from_context(self.runtime_context)
            .needs_compaction(execution)
            .await
    }

    async fn compact(
        &mut self,
        execution: &mut RunExecutionState,
        cancel: &CancellationToken,
        progress: std::sync::Arc<dyn CompactProgressView>,
    ) -> Result<(), LoopEngineError> {
        let task_snapshot =
            crate::application::loop_engine::chat::task_snapshot::build_compact_task_snapshot(
                &*self.runtime_context.task_ref().clone(),
            );
        CompactionCoordinator::from_context(self.runtime_context)
            .compact(
                execution,
                &mut self.observer,
                progress,
                task_snapshot,
                cancel.clone(),
            )
            .await
    }
}

/// 生产反思端口：判定材料与反思执行的唯一装配点（状态机与
/// activity 由 engine phase 持有，本端口只回答「有没有要做的事」并执行反思）。
/// 持有与压缩观察者共享的 PreCompact 材料槽：观察者在 Committed 时暂存，本端口
/// 在 engine 的 Compacting 相位内取出（反思禁用时取出即丢弃，不滞留不空走往返）。
pub(crate) struct RuntimeReflection<'a> {
    runtime_context: &'a RuntimeContext,
    reflection_tasks: ReflectionTaskAdapter,
    system_prompt: String,
    language: String,
    pre_compact_material: crate::application::loop_engine::chat::reflection::PreCompactMaterialSlot,
    /// Interval 反思材料槽（#1827 游标增量）：session driver 在 Run 启动时读游标、
    /// 切片历史增量装入；判定时取出与 Run 内消息拼接。
    interval_material:
        crate::application::loop_engine::chat::reflection::IntervalReflectionMaterialSlot,
}

impl<'a> RuntimeReflection<'a> {
    pub(crate) fn new(
        runtime_context: &'a RuntimeContext,
        reflection_tasks: ReflectionTaskAdapter,
        system_prompt: String,
        language: String,
        pre_compact_material: crate::application::loop_engine::chat::reflection::PreCompactMaterialSlot,
        interval_material: crate::application::loop_engine::chat::reflection::IntervalReflectionMaterialSlot,
    ) -> Self {
        Self {
            runtime_context,
            reflection_tasks,
            system_prompt,
            language,
            pre_compact_material,
            interval_material,
        }
    }

    /// 反思成功 terminal 的 Usage 记账唯一实现。
    ///
    /// Interval/PreCompact（本端口 `run_reflection`）与 Manual
    /// （`ChatManualReflection`）共用本函数，经共享
    /// [`crate::application::model::invocation::record_successful_usage`]
    /// 恰好落 1 条 `UsageRecordData`；Failed/Cancelled/TimedOut/DisabledSkipped
    /// 不调用故不记账，retry/fallback 发生在执行层内部，只有最终
    /// `Succeeded` 终态会经过这里（不重复记账）。
    ///
    /// Manual Reflection Run 无 RunStep：`run_step_id=None` 时生成仅记账用的
    /// UUIDv7；`model_invocation_id` 同理。不发布 cost。
    pub(crate) fn detached_usage_recording(
        runtime_context: &RuntimeContext,
        run_id: &sdk::RunId,
        run_step_id: Option<&sdk::RunStepId>,
        model: provider::ModelInfo,
    ) -> crate::application::loop_engine::chat::reflection::DetachedUsageRecording {
        crate::application::loop_engine::chat::reflection::DetachedUsageRecording {
            usage_sink: runtime_context.usage_sink(),
            model,
            session_id: sdk::SessionId::new(runtime_context.skill_load_session_id()),
            run_id: run_id.clone(),
            // Manual Reflection Run 无 RunStep：仅记账 id（PR 披露）。
            run_step_id: run_step_id.cloned(),
        }
    }
}

#[async_trait]
impl ReflectionPhasePort for RuntimeReflection<'_> {
    /// Interval 判定与材料组装（#1827 游标增量）：频控命中时取材料槽的历史增量
    /// 切片，与当前 Run 内消息拼接；游标推进基准 = 装槽时历史总长 + Run 内消息数
    /// （Run 内消息 commit 后恰好接在历史尾部）。槽空（无游标/失效回退）时退化为
    /// 仅当前 Run 消息且 coverage_end=None（不推进游标）。
    fn interval_reflection_messages(
        &self,
        step_count: usize,
        messages: &[Message],
    ) -> Option<crate::application::loop_engine::engine::IntervalReflectionMaterial> {
        let memory_config = self.runtime_context.config_ref().config().memory();
        if !crate::application::loop_engine::chat::reflection::should_run_turn_reflection(
            memory_config,
            step_count,
        ) {
            return None;
        }
        Some(match self.interval_material.take() {
            Some(staged) => {
                let coverage_end = staged.history_len_at_stage + messages.len() as u64;
                let mut combined = staged.messages;
                combined.extend_from_slice(messages);
                crate::application::loop_engine::engine::IntervalReflectionMaterial {
                    messages: combined,
                    coverage_end: Some(coverage_end),
                }
            }
            None => crate::application::loop_engine::engine::IntervalReflectionMaterial {
                messages: messages.to_vec(),
                coverage_end: None,
            },
        })
    }

    fn take_pre_compact_messages(
        &self,
    ) -> Option<crate::application::loop_engine::chat::reflection::PreCompactReflectionMaterial>
    {
        self.pre_compact_material
            .take_for_reflection(self.runtime_context.config_ref().config().memory())
    }

    fn restore_pre_compact_material(
        &mut self,
        material: &crate::application::loop_engine::chat::reflection::PreCompactReflectionMaterial,
    ) {
        self.pre_compact_material.restore(material);
    }

    async fn run_reflection(
        &mut self,
        trigger: crate::application::reflection::ReflectionTaskTrigger,
        messages: Vec<Message>,
        run_id: &sdk::RunId,
        run_step_id: Option<&sdk::RunStepId>,
        coverage_end: Option<u64>,
        cancel: CancellationToken,
    ) -> Result<ReflectionRunOutcome, LoopEngineError> {
        // #2002 M2：完成侧副作用（Succeeded usage 记账、memory update notice、
        // PreCompact 槽游标推进）随 hook 迁到 detached 完成点——同步路径不再
        // 等待终态（Interval 现状的记账缺口由此补齐，三触发同一路径）。
        let pre_compact_slot = matches!(
            trigger,
            crate::application::reflection::ReflectionTaskTrigger::PreCompact
        )
        .then(|| self.pre_compact_material.clone());
        let completion_hook =
            crate::application::loop_engine::chat::reflection::detached_completion_hook(
                self.runtime_context.event_sink(),
                self.language.clone(),
                Some(Self::detached_usage_recording(
                    self.runtime_context,
                    run_id,
                    run_step_id,
                    self.runtime_context.provider_ref().model.clone(),
                )),
                pre_compact_slot,
                coverage_end,
                trigger,
            );
        let outcome = crate::application::loop_engine::chat::reflection::run(
            &self.reflection_tasks,
            trigger,
            self.runtime_context.config_ref().config().memory(),
            messages,
            self.runtime_context.provider_ref(),
            &self.system_prompt,
            &self.language,
            self.runtime_context.memory_ref(),
            self.runtime_context.reflection_history_ref(),
            coverage_end,
            cancel,
            Some(completion_hook),
        )
        .await;
        Ok(outcome)
    }
}

#[async_trait]
pub(crate) trait InteractionPublisher: Send {
    fn interaction_port(&self) -> &dyn InteractionPort;
    fn completion_context(
        &self,
        step_cancel: CancellationToken,
    ) -> InteractionCompletionContext<'_>;
    async fn publish(
        &mut self,
        execution: &RunExecutionState,
        request: &sdk::InteractionRequest,
    ) -> Result<(), LoopEngineError>;
}

pub(crate) struct RuntimeInteraction<P> {
    publisher: P,
}

impl<P> RuntimeInteraction<P>
where
    P: InteractionPublisher,
{
    pub(crate) fn new(publisher: P) -> Self {
        Self { publisher }
    }
}

impl<P> InteractionCompletionContextProvider for RuntimeInteraction<P>
where
    P: InteractionPublisher,
{
    fn interaction_completion_context(
        &self,
        step_cancel: CancellationToken,
    ) -> InteractionCompletionContext<'_> {
        self.publisher.completion_context(step_cancel)
    }
}

#[async_trait]
impl<P> InteractionMailboxPort for RuntimeInteraction<P>
where
    P: InteractionPublisher,
{
    fn interaction_port(&self) -> &dyn InteractionPort {
        self.publisher.interaction_port()
    }

    async fn publish_interaction(
        &mut self,
        execution: &RunExecutionState,
        request: &sdk::InteractionRequest,
    ) -> Result<(), LoopEngineError> {
        self.publisher.publish(execution, request).await
    }

    fn set_pending_interaction_work(
        &mut self,
        execution: &mut RunExecutionState,
        work: PendingInteractionWork,
    ) {
        execution.set_pending_interaction_work(work);
    }
}

pub(crate) struct ChatInteractionPublisher<'a> {
    pub runtime_context: &'a RuntimeContext,
    pub tool_context: tools::published::execution::ToolExecutionContext,
    pub materializer: &'a ToolResultMaterializer,
    pub session_id: &'a str,
}

#[async_trait]
impl InteractionPublisher for ChatInteractionPublisher<'_> {
    fn interaction_port(&self) -> &dyn InteractionPort {
        self.runtime_context.interaction_ref().as_ref()
    }

    fn completion_context(
        &self,
        step_cancel: CancellationToken,
    ) -> InteractionCompletionContext<'_> {
        InteractionCompletionContext::new(
            self.tool_context.with_cancellation(Arc::new(
                crate::application::run::context::RunCancellationScope::from_token(step_cancel),
            )),
            self.runtime_context.tool_execution_ref().as_ref(),
            self.runtime_context.tool_catalog_ref(),
            self.materializer,
            self.session_id,
        )
    }

    async fn publish(
        &mut self,
        _execution: &RunExecutionState,
        request: &sdk::InteractionRequest,
    ) -> Result<(), LoopEngineError> {
        self.runtime_context
            .event_sink()
            .send_event(RuntimeStreamEvent::InteractionRequested {
                request: request.clone(),
            })
            .await;
        Ok(())
    }
}

pub(crate) struct ProgressInteractionPublisher<'a> {
    pub runtime_context: &'a RuntimeContext,
    pub tool_context: tools::published::execution::ToolExecutionContext,
    pub session_id: &'a str,
    pub materializer: &'a ToolResultMaterializer,
    pub progress: &'a (dyn Fn(Option<usize>, &str) + Send + Sync),
}

#[async_trait]
impl InteractionPublisher for ProgressInteractionPublisher<'_> {
    fn interaction_port(&self) -> &dyn InteractionPort {
        self.runtime_context.interaction_ref().as_ref()
    }

    fn completion_context(
        &self,
        step_cancel: CancellationToken,
    ) -> InteractionCompletionContext<'_> {
        InteractionCompletionContext::new(
            self.tool_context.with_cancellation(Arc::new(
                crate::application::run::context::RunCancellationScope::from_token(step_cancel),
            )),
            self.runtime_context.tool_execution_ref().as_ref(),
            self.runtime_context.tool_catalog_ref(),
            self.materializer,
            self.session_id,
        )
    }

    async fn publish(
        &mut self,
        execution: &RunExecutionState,
        request: &sdk::InteractionRequest,
    ) -> Result<(), LoopEngineError> {
        (self.progress)(
            Some(execution.run_ordinal()),
            &format!("Interaction: id={}", request.id),
        );
        Ok(())
    }
}

pub(crate) struct RuntimeModelInvocation<O> {
    observer: O,
}

impl<O> RuntimeModelInvocation<O>
where
    O: crate::application::model::invocation::ModelInvocationObserver,
{
    pub(crate) fn new(observer: O) -> Self {
        Self { observer }
    }
}

#[async_trait]
impl<O> ModelInvocationPort for RuntimeModelInvocation<O>
where
    O: crate::application::model::invocation::ModelInvocationObserver,
{
    async fn invoke_model(
        &mut self,
        execution: &mut RunExecutionState,
        run_id: &sdk::RunId,
        step_id: &sdk::RunStepId,
        invocation_id: &sdk::ModelInvocationId,
        cancel: &CancellationToken,
    ) -> Result<
        (
            crate::application::loop_engine::ModelStep,
            crate::application::loop_engine::StepTokenUsage,
        ),
        LoopEngineError,
    > {
        let run_step = execution.step_ordinal();
        logging::within(
            logging::LogContextPatch {
                run_step: logging::FieldPatch::Set(run_step),
                request_id: logging::FieldPatch::Clear,
                ..logging::LogContextPatch::default()
            },
            crate::application::model::invocation::orchestrate_model_invocation(
                &mut self.observer,
                execution,
                run_id,
                step_id,
                invocation_id,
                cancel,
            ),
        )
        .await
    }

    async fn take_streaming_tool_results(
        &mut self,
    ) -> Vec<crate::application::loop_engine::chat::streaming_tool::StreamingToolRoundResult> {
        match self.observer.streaming_tool() {
            Some(executor) => executor.take_results().await,
            None => Vec::new(),
        }
    }
}

pub(crate) struct RuntimeToolOrchestration<'a, O> {
    coordinator: crate::application::tool::coordination::ToolRoundCoordinator<'a, O>,
}

impl<'a, O> RuntimeToolOrchestration<'a, O>
where
    O: crate::application::tool::coordination::ToolRoundObserver,
{
    pub(crate) fn new(
        context: crate::application::tool::coordination::ToolRoundContext<'a>,
        observer: O,
    ) -> Self {
        Self {
            coordinator: crate::application::tool::coordination::ToolRoundCoordinator::new(
                context, observer,
            ),
        }
    }
}

#[async_trait]
impl<O> ToolOrchestrationPort for RuntimeToolOrchestration<'_, O>
where
    O: crate::application::tool::coordination::ToolRoundObserver,
{
    async fn execute_tools(
        &mut self,
        execution: &mut RunExecutionState,
        run_id: &sdk::RunId,
        step_id: &sdk::RunStepId,
        calls: &[(crate::application::tool::agent::ToolCall, ToolGuardDecision)],
        cancel: &CancellationToken,
    ) -> Result<crate::application::tool::coordination::ToolRoundOutcome, LoopEngineError> {
        self.coordinator
            .execute(execution, run_id, step_id, calls, cancel)
            .await
    }

    async fn finalize_streaming_tool_results(
        &mut self,
        execution: &mut RunExecutionState,
        step_id: &sdk::RunStepId,
        rounds: Vec<
            crate::application::loop_engine::chat::streaming_tool::StreamingToolRoundResult,
        >,
        cancel: &CancellationToken,
    ) -> Result<crate::application::tool::coordination::ToolRoundOutcome, LoopEngineError> {
        self.coordinator
            .finalize_streaming(execution, step_id, rounds, cancel)
            .await
    }
}

pub(crate) struct RuntimeStopHook<O> {
    context: StopHookExecutionContext,
    observer: O,
}

impl<O> RuntimeStopHook<O> {
    pub(crate) fn new(context: StopHookExecutionContext, observer: O) -> Self {
        Self { context, observer }
    }
}

#[async_trait]
impl<O> StopHookObserver for RuntimeStopHook<O>
where
    O: StopHookObserver,
{
    fn stop_hook_execution_context(&self) -> Option<StopHookExecutionContext> {
        Some(self.context.clone())
    }

    fn install_stop_hook_feedback(&mut self, message: Message) {
        self.observer.install_stop_hook_feedback(message);
    }

    async fn observe_stop_hook_outcome(
        &mut self,
        execution: &RunExecutionState,
        outcome: &StopHookOutcome,
    ) -> Result<(), LoopEngineError> {
        self.observer
            .observe_stop_hook_outcome(execution, outcome)
            .await
    }
}
