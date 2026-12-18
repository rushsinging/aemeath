use super::*;

/// Monotonic per-Run drain epoch. Each successful drain call increments
/// the epoch. Callers pass their expected epoch for mismatch detection
/// (#1272 per-run drain-or-seal linearization).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DrainEpoch(pub u64);

impl DrainEpoch {
    /// Advance to the next epoch.
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptedUserInput {
    UserMessage {
        input_id: sdk::InputId,
        text: String,
        images: Vec<sdk::ChatInputImage>,
    },
    SkillRequest(sdk::SkillRequest),
}

impl AcceptedUserInput {
    pub fn from_event(event: sdk::ChatInputEvent) -> Result<Self, sdk::ChatInputEvent> {
        match event {
            sdk::ChatInputEvent::UserMessage { id, text, images } => Ok(Self::UserMessage {
                input_id: id,
                text,
                images,
            }),
            sdk::ChatInputEvent::SkillRequest(request) => Ok(Self::SkillRequest(request)),
            other => Err(other),
        }
    }

    pub fn into_event(self) -> sdk::ChatInputEvent {
        match self {
            Self::UserMessage {
                input_id,
                text,
                images,
            } => sdk::ChatInputEvent::UserMessage {
                id: input_id,
                text,
                images,
            },
            Self::SkillRequest(request) => sdk::ChatInputEvent::SkillRequest(request),
        }
    }

    pub fn input_id(&self) -> &sdk::InputId {
        match self {
            Self::UserMessage { input_id, .. } => input_id,
            Self::SkillRequest(request) => &request.input_id,
        }
    }

    pub fn model_message(&self) -> share::message::Message {
        let message = match self {
            Self::UserMessage { text, images, .. } if images.is_empty() => {
                share::message::Message::user(text.clone())
            }
            Self::UserMessage { text, images, .. } => share::message::Message::user_with_images(
                text.clone(),
                images
                    .iter()
                    .cloned()
                    .map(|image| (image.id, image.base64, image.media_type))
                    .collect(),
            ),
            Self::SkillRequest(request) => share::message::Message::skill_request(
                crate::application::loop_engine::input::format_skill_request(request, "en"),
                share::message::SkillRequestMetadata {
                    skill: request.skill.clone(),
                    arguments: request.arguments.clone(),
                    raw_input: request.raw_input.clone(),
                },
            ),
        };
        // 真实用户输入的唯一构造收口：盖输入时刻，供 Context window
        // 渲染 LLM 时间前缀；canonical 文本不变。
        message.with_user_input_timestamp(chrono::Local::now().fixed_offset())
    }

    pub fn withdraw_text(&self) -> String {
        match self {
            Self::UserMessage { text, .. } => text.clone(),
            Self::SkillRequest(request) => request.raw_input.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopInput {
    pub text: String,
    pub input_id: Option<sdk::InputId>,
    pub images: Vec<sdk::ChatInputImage>,
    pub accepted: Option<AcceptedUserInput>,
}

impl LoopInput {
    pub fn accepted(input: AcceptedUserInput) -> Self {
        let input_id = Some(input.input_id().clone());
        let message = input.model_message();
        Self {
            text: message.text_content(),
            input_id,
            images: Vec::new(),
            accepted: Some(input),
        }
    }

    pub fn input_id(&self) -> Option<&sdk::InputId> {
        self.input_id.as_ref()
    }

    pub fn message(&self) -> share::message::Message {
        if let Some(input) = self.accepted.as_ref() {
            return input.model_message();
        }
        let message = if self.images.is_empty() {
            share::message::Message::user(self.text.clone())
        } else {
            share::message::Message::user_with_images(
                self.text.clone(),
                self.images
                    .iter()
                    .cloned()
                    .map(|image| (image.id, image.base64, image.media_type))
                    .collect(),
            )
        };
        // 未走 gate 的兜底输入同样是真实用户输入：盖输入时刻。
        message.with_user_input_timestamp(chrono::Local::now().fixed_offset())
    }
}

#[derive(Debug, Clone, Default)]
pub struct StepTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cache_creation_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub context_window: u64,
    /// 估算：system prompt tokens
    pub est_system_tokens: usize,
    /// 估算：tool schemas tokens
    pub est_tool_tokens: usize,
    /// 估算：messages tokens
    pub est_message_tokens: usize,
    /// API 返回的 stop_reason（如 "end_turn" / "max_tokens" / "tool_use"）
    pub stop_reason: String,
}

impl StepTokenUsage {
    /// 估算总量（system + tools + messages）
    pub fn est_total(&self) -> usize {
        self.est_system_tokens + self.est_tool_tokens + self.est_message_tokens
    }
}

#[derive(Clone)]
pub enum ModelStep {
    Complete {
        text: String,
    },
    #[cfg(test)]
    Continue {
        text: String,
    },
    Tools {
        text: String,
        calls: Vec<ToolCall>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolGuardDecision {
    Allow,
    SoftBlock { reason: String },
}

/// #1248 TaskData 5: A tool call that was suspended for user interaction.
/// Carries the suspension details needed to form a `UserQuestions` intent.
#[derive(Debug, Clone, PartialEq)]
pub struct SuspendedToolCall {
    pub call: ToolCall,
    pub questions: Vec<SuspendedQuestion>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuspendedQuestion {
    pub prompt: String,
    pub options: Vec<sdk::OptionItem>,
    pub allow_multi: bool,
    pub allow_free_input: bool,
    pub default: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolStep {
    Continue,
    ContinueWithFuseBypass(Vec<sdk::ToolCallId>),
    #[cfg(test)]
    AwaitUser,
    /// #1248 TaskData 5: Tool execution produced one or more suspensions
    /// that should be resolved through the interaction coordinator.
    InteractionSuspended {
        suspended: Vec<SuspendedToolCall>,
        /// #1248: Completed (non-interaction) results from this round.
        /// The port already recorded them as messages/events; the engine
        /// must advance these tool calls to their final status.
        completed_results: Vec<(sdk::ToolCallId, ToolCallStatus)>,
        fuse_bypassed: Vec<sdk::ToolCallId>,
    },
    /// #1248 TaskData 5: Some tool calls require approval before execution.
    /// The engine creates ToolApproval intents for each.
    AwaitingToolApproval {
        calls_needing_approval: Vec<ApprovalRequiredCall>,
        /// #1248: Completed (non-interaction) results from this round.
        completed_results: Vec<(sdk::ToolCallId, ToolCallStatus)>,
        fuse_bypassed: Vec<sdk::ToolCallId>,
    },
}

/// #1248 TaskData 5: A tool call that needs approval before execution.
/// Carries the full ToolCall and AuthorizationContext so the approval
/// flow can execute directly without re-evaluating policy.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequiredCall {
    pub call: ToolCall,
    pub authorization: share::tools_vocab::AuthorizationContext,
    pub reason: String,
    pub subject: String,
}

/// #1248: Outcome of `finish_interaction_work` on the port.
/// Tells the engine what happened so it can advance tool calls
/// and decide whether to start the next interaction or complete the step.
#[derive(Debug)]
pub enum InteractionWorkOutcome {
    /// Interaction resolved normally — the port wrote tool result messages,
    /// sent ToolResult events, and marked the result.
    Completed {
        /// The tool call id that was resolved.
        call_id: sdk::ToolCallId,
        /// Final tool call status (Success or Error).
        status: ToolCallStatus,
        /// Remaining interaction items still in the queue (excluding the resolved one).
        remaining_queue: Vec<PendingInteractionItem>,
        /// Whether the materialized result should trigger the next model invocation.
        schedule_tool_results: bool,
    },
}

/// #1248: A single pending interaction item in the port's queue.
/// The engine writes the queue when more than one interaction is needed
/// in a single round, and the port reads it back on each `finish_interaction_work`
/// call so the outcome carries the updated queue.
#[derive(Debug, Clone)]
pub struct PendingInteractionItem {
    /// The request_id for this interaction (matches metadata.request_id).
    pub request_id: sdk::InteractionRequestId,
    /// Continuation type from when the interaction was created.
    pub continuation: InteractionContinuation,
    /// For suspensions: the suspended tool call (present if UserQuestions).
    pub suspended_call: Option<SuspendedToolCall>,
    /// For approvals: the approval call (present if ToolApproval).
    pub approval_call: Option<ApprovalRequiredCall>,
}

/// #1248: Pending interaction work stored on the port when a round produces
/// more than one interaction-worthy call.  The engine writes this once per
/// round; the port drains items as each resolves.
#[derive(Debug, Clone, Default)]
pub struct PendingInteractionWork {
    /// The interaction currently being resolved (the one that was started via
    /// coordinator and is now being finished).  Holds the full SuspendedToolCall
    /// or ApprovalRequiredCall so `finish_interaction_work` can use the original
    /// call's provider_id/name and, for approvals, execute the tool directly.
    pub current: Option<PendingInteractionItem>,
    /// Remaining interaction queue (items not yet started).
    /// Front = next to start after `current` resolves.
    pub queue: Vec<PendingInteractionItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopDirective {
    Terminal,
    AwaitUser,
}

/// Returned by `drain_input` to tell the engine what to do next.
///
/// #1272 Per-run drain-or-seal contract:
/// - `Ready` carries a **non-empty** batch of user input.
/// - `InternalContinuation` is for engine-driven continuations: stop hook
///   feedback or recorded tool results. The batch can be empty (pure
///   continuation) or carry any user input that arrived alongside it.
/// - `EmptyAndSealed` is the unique terminal gate.
///
/// Each variant carries a [`DrainEpoch`] for per-run linearization.
#[derive(Debug, Clone)]
pub enum DrainOutcome {
    /// User input is ready for the next step. The batch SHOULD be non-empty;
    /// use [`DrainOutcome::ready`] to construct. An empty batch is detected
    /// by `run_loop` and reported as `LoopEngineError::Adapter` (#1272).
    Ready {
        batch: Vec<LoopInput>,
        epoch: DrainEpoch,
    },
    /// Engine-driven continuation (stop-hook feedback or tool results).
    InternalContinuation {
        kind: InternalContinuationKind,
        batch: Vec<LoopInput>,
        epoch: DrainEpoch,
    },
    /// No more work: seal the Run and transition to Completed.
    EmptyAndSealed { epoch: DrainEpoch },
    /// No user input available while awaiting user. Buffer is not sealed;
    /// epoch is not advanced. Caller should return AwaitUser and retry
    /// with the same expected epoch (#1272).
    NoInput { epoch: DrainEpoch },
}

impl DrainOutcome {
    /// Construct a `Ready` outcome. Does not panic on empty batch — an
    /// empty `Ready` is detected by `run_loop` at the shared consumption
    /// point and reported as `LoopEngineError::Adapter` (#1272 close-out).
    /// Adapters should still avoid producing empty Ready; for no-work seal
    /// use `DrainOutcome::EmptyAndSealed` directly.
    #[cfg(test)]
    pub fn ready(batch: Vec<LoopInput>, epoch: DrainEpoch) -> Self {
        Self::Ready { batch, epoch }
    }

    /// The epoch carried by this outcome — used by the engine to validate
    /// per-run linearization (#1272).
    pub fn epoch(&self) -> DrainEpoch {
        match self {
            Self::Ready { epoch, .. }
            | Self::InternalContinuation { epoch, .. }
            | Self::EmptyAndSealed { epoch }
            | Self::NoInput { epoch } => *epoch,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalContinuationKind {
    /// Stop hook produced feedback; the model should see it as a system prefix.
    StopHookFeedback { feedback: String },
    /// Tool results have been recorded; the model should read them.
    ToolResults,
    /// Background-task wakeup Run (#252): no user input exists; the step is
    /// driven by the reminder pipeline (completion facts injected at the
    /// window tail). Without this continuation an empty first drain would
    /// seal the Run before the model is ever invoked.
    BackgroundProcessWakeup,
}

#[derive(Debug, thiserror::Error)]
pub enum LoopEngineError {
    #[error("activity coordination error: {0}")]
    Activity(#[from] ActivityError),
    #[error("run state error: {0}")]
    Domain(#[from] RunTransitionError),
    #[error("loop adapter requested context compaction: {0}")]
    NeedsCompaction(String),
    #[error("loop adapter error: {0}")]
    Adapter(String),
    #[error("loop operation cancelled")]
    Cancelled,
}

#[async_trait]
pub trait InputPort: Send {
    async fn drain_input(
        &mut self,
        expected_epoch: DrainEpoch,
    ) -> Result<DrainOutcome, LoopEngineError>;

    /// 把 drain 出的用户输入批回流 session 输入队列：单用途 Run（Manual
    /// Compaction/Reflection）NEVER 进入模型调用，busy 期间到达的 user message
    /// 必须由下一个会话 Run 消费，本 Run 走向 `EmptyAndSealed` 正常收口。
    /// 仅 `InputMode::SessionQueue` 的 adapter（`BufferedInputAdapter`）需要覆写；
    /// 默认实现报错以暴露未接线（单用途 Run 只在 session 主流上创建）。
    fn defer_user_batch(&mut self, batch: Vec<LoopInput>) -> Result<(), LoopEngineError> {
        let _ = batch;
        Err(LoopEngineError::Adapter(
            "InputPort::defer_user_batch 未覆写：单用途 Run 的用户输入回流未接线".to_string(),
        ))
    }

    fn schedule_internal_continuation(&mut self, _kind: InternalContinuationKind) {}

    /// Drain input while the Run is AwaitingUser without sealing the input source.
    async fn await_user_input(
        &mut self,
        expected_epoch: DrainEpoch,
    ) -> Result<DrainOutcome, LoopEngineError> {
        log::debug!(
            target: crate::LOG_TARGET,
            "InputPort::await_user_input 使用默认实现（epoch {:?}）：该 adapter 未覆写等待输入能力",
            expected_epoch,
        );
        Err(LoopEngineError::Adapter(format!(
            "该 adapter 未覆写 await_user_input（epoch {:?}）：可进入 AwaitingUser 的 adapter 必须实现该方法，保证空输入时返回 NoInput 而非 seal buffer",
            expected_epoch,
        )))
    }
}

#[async_trait]
pub trait EventSinkPort: Send {
    async fn emit(
        &mut self,
        execution: &mut RunExecutionState,
        events: Vec<RuntimeLifecycleEvent>,
    ) -> Result<(), LoopEngineError>;
}

#[async_trait]
pub trait RunControlPort: Send + Sync {
    fn take_control(&self, run_id: &sdk::RunId) -> Option<crate::domain::agent_run::RunControl>;
}

#[async_trait]
pub trait RunLifecyclePort: Send + Sync {
    fn register_step_scope(
        &self,
        run_id: &sdk::RunId,
        step_id: sdk::RunStepId,
        cancel: CancellationToken,
    );
    fn clear_step_scope(&self, run_id: &sdk::RunId, step_id: &sdk::RunStepId);
}

#[async_trait]
pub trait InteractionMailboxPort:
    crate::application::interaction::coordinator::InteractionCompletionContextProvider + Send
{
    fn interaction_port(&self) -> &dyn crate::application::interaction::port::InteractionPort {
        static UNAVAILABLE: std::sync::LazyLock<
            crate::application::interaction::port::UnavailableInteractionPort,
        > = std::sync::LazyLock::new(
            crate::application::interaction::port::UnavailableInteractionPort::default,
        );
        &*UNAVAILABLE
    }
    async fn publish_interaction(
        &mut self,
        _execution: &RunExecutionState,
        _request: &sdk::InteractionRequest,
    ) -> Result<(), LoopEngineError> {
        Ok(())
    }
    fn set_pending_interaction_work(
        &mut self,
        _execution: &mut RunExecutionState,
        _work: PendingInteractionWork,
    ) {
    }
}

pub(super) fn loop_input_message(input: &LoopInput) -> share::message::Message {
    input.message()
}

pub(super) fn freeze_step<P>(
    execution: &mut RunExecutionState,
    persistence: &mut P,
    run_id: &sdk::RunId,
    step_id: &sdk::RunStepId,
    inputs: &[LoopInput],
) where
    P: StepPersistencePort + ?Sized,
{
    persistence.observe_step_frozen(step_id);
    let prefix = persistence.take_step_input_prefix();
    let has_prefix = prefix.is_some();
    execution.freeze_step_input_messages(prefix, inputs.iter().map(loop_input_message).collect());
    if has_prefix {
        execution.extend_messages(inputs.iter().map(loop_input_message));
    }
    execution.replace_adopted_input(
        inputs
            .iter()
            .filter_map(|input| {
                input
                    .input_id()
                    .map(|id| (id.clone(), loop_input_message(input)))
            })
            .collect(),
    );
    if let Some(request) = persistence.build_context_request(execution, run_id, step_id) {
        execution.replace_context_state(request, None);
    }
}

#[derive(Debug, Clone)]
pub struct StepCommit {
    pub request: Option<crate::ports::ContextRequestData>,
    pub step_id: sdk::RunStepId,
    pub expected_revision: Option<crate::ports::SessionRevision>,
    pub cause: crate::ports::FinalizeCause,
    pub duration_ms: Option<u64>,
    pub messages: Vec<share::message::Message>,
    pub receipts: Vec<crate::ports::RunStepReceiptData>,
}

pub(super) fn prepare_step_commit(
    execution: &RunExecutionState,
    step_id: &sdk::RunStepId,
    cause: crate::ports::FinalizeCause,
) -> StepCommit {
    let request = execution.context_request().cloned();
    if let Some(request) = request.as_ref() {
        debug_assert_eq!(&request.step_id, step_id);
    }
    StepCommit {
        request,
        step_id: step_id.clone(),
        expected_revision: execution
            .context_window()
            .map(|window| window.backing_revision),
        cause,
        duration_ms: execution
            .step_elapsed()
            .map(|duration| duration.as_millis().try_into().unwrap_or(u64::MAX)),
        messages: execution.step_outcome(),
        receipts: Vec::new(),
    }
}

pub(super) async fn finalize_step<P>(
    execution: &mut RunExecutionState,
    persistence: &mut P,
    step_id: &sdk::RunStepId,
    cause: crate::ports::FinalizeCause,
) -> Result<(), LoopEngineError>
where
    P: StepPersistencePort + ?Sized,
{
    let commit = prepare_step_commit(execution, step_id, cause);
    persistence.persist_step_commit(&commit).await?;
    execution.commit_step_messages();
    Ok(())
}

#[async_trait]
pub trait StepPersistencePort: Send {
    fn observe_step_frozen(&mut self, _step_id: &sdk::RunStepId) {}
    fn take_step_input_prefix(&mut self) -> Option<share::message::Message> {
        None
    }
    fn build_context_request(
        &self,
        _execution: &RunExecutionState,
        _run_id: &sdk::RunId,
        _step_id: &sdk::RunStepId,
    ) -> Option<crate::ports::ContextRequestData> {
        None
    }
    async fn accept_step_input(
        &mut self,
        _execution: &mut RunExecutionState,
        _step_id: &sdk::RunStepId,
    ) -> Result<(), LoopEngineError> {
        Ok(())
    }
    async fn load_step_receipts(
        &mut self,
        _request: &crate::ports::ContextRequestData,
    ) -> Result<Vec<crate::ports::RunStepReceiptData>, LoopEngineError> {
        Ok(Vec::new())
    }
    async fn persist_step_commit(&mut self, _commit: &StepCommit) -> Result<(), LoopEngineError> {
        Ok(())
    }
}

/// Compact 进度视图回调（#1500）：`(stage, current, total)`——
/// `current/total` 为 map-reduce chunk 计数，单次摘要时为 `None`。
/// Loop Engine 提供实现（转发到 Activity 观测），Runtime 透传给 Context。
/// 闭包形式可自动实现（F: Fn + Send + Sync）。
pub trait CompactProgressView: Send + Sync {
    fn emit(&self, stage: sdk::CompactStageView, work: sdk::CompactWorkView);
}

impl<F> CompactProgressView for F
where
    F: Fn(sdk::CompactStageView, sdk::CompactWorkView) + Send + Sync,
{
    fn emit(&self, stage: sdk::CompactStageView, work: sdk::CompactWorkView) {
        self(stage, work)
    }
}

#[async_trait]
pub trait CompactionPort: Send {
    async fn needs_compaction(
        &mut self,
        execution: &mut RunExecutionState,
    ) -> Result<bool, LoopEngineError>;
    async fn compact(
        &mut self,
        execution: &mut RunExecutionState,
        cancel: &CancellationToken,
        progress: std::sync::Arc<dyn CompactProgressView>,
    ) -> Result<(), LoopEngineError>;
}

/// 手动上下文压缩结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManualCompactionOutcome {
    /// 已提交新的压缩检查点。
    Committed,
    /// 没有足够内容可压缩，本次跳过。
    Skipped,
}

/// 手动上下文压缩端口：只由产生手动压缩 Run 的来源装配，承载 idle `/compact`
/// 所需的会话级入参（system prompt、context size、task snapshot）与用户可见结果发布。
#[async_trait]
pub trait ManualCompactionPort: Send {
    async fn manual_compact(
        &mut self,
        run_id: &sdk::RunId,
        cancel: &CancellationToken,
        progress: std::sync::Arc<dyn CompactProgressView>,
    ) -> Result<ManualCompactionOutcome, LoopEngineError>;
}

/// 手动反思执行结果。统一异步链路（#2002）：Manual 派发即收口——`Ready` 的
/// status 表达派发结果（Succeeded=已后台开始 / Failed=未派发），执行终态
/// （成功有变更的 notice、失败日志）由 detached 完成点 hook 负责；取消/超时
/// 属 detached 内部处理（cancel 不影响异步），Run 侧不再有对应变体。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManualReflectionOutcome {
    /// 派发已收口（后台开始或未派发），Run 继续收口 `Completed`。
    Ready(crate::application::reflection::ReflectionTaskCompletionStatus),
}

/// 手动反思端口：只由产生手动反思 Run 的来源装配，承载装配前冻结的 committed
/// 会话消息快照并发布用户可见终态文案。状态机与 `Reflection` activity 由
/// engine 的 `execute_manual_reflection` 持有，端口只执行反思并映射终态。
#[async_trait]
pub trait ManualReflectionPort: Send {
    async fn run_manual_reflection(
        &mut self,
        run_id: &sdk::RunId,
        cancel: &CancellationToken,
    ) -> Result<ManualReflectionOutcome, LoopEngineError>;
}

/// 反思执行端口：engine 持有状态机与 activity，端口只提供判定材料与执行能力。
///
/// 反思的执行点在 engine（`BeginReflection`/`ReflectionCompleted`
/// 转移与 `Reflection` activity 只在 engine 可达），端口不得自行驱动状态机。
/// Interval 反思材料（#1827 游标增量）：待反思消息快照 + 游标推进基准。
/// Interval 在触发时获取同一份已提交的会话快照，只在成功后记住末条消息的位置。
pub struct IntervalReflectionMaterial {
    pub messages: Vec<share::message::Message>,
    pub coverage_end: Option<crate::application::loop_engine::chat::reflection::ReflectionCoverage>,
}

#[async_trait]
pub trait ReflectionPhasePort: Send {
    /// Interval 判定：命中频控且配置开启时返回待反思材料；未命中/禁用返回 None。
    ///
    /// 唯一生产调用形态是 `ModelStep::Complete` 路径（必然无未完成工具轮），
    /// 因此判定只需配置与 step_count，不需要 stop_reason。
    async fn interval_reflection_messages(
        &mut self,
        step_count: usize,
        messages: &[share::message::Message],
    ) -> Option<IntervalReflectionMaterial>;

    /// 取走 compaction observer 暂存的 PreCompact 材料（已按最新 `Succeeded` 游标
    /// 过滤为未覆盖残余，`coverage_end` = 丢弃段压缩前末位置）；未暂存或整段已被
    /// 游标覆盖（已 reflect 的 context 不再进入 reflect）返回 None。
    ///
    /// 语义由生产端口实现：反思配置关闭时丢弃暂存材料并返回 None——材料不滞留到
    /// 下次 compact，engine 也不空走一次 Reflecting 往返。
    fn take_pre_compact_messages(
        &self,
    ) -> Option<crate::application::loop_engine::chat::reflection::PreCompactReflectionMaterial>;

    /// BusySkipped 时把未派发的 PreCompact 残余回填材料槽滞留（下次 compact 后
    /// 再试）；下次 `CompactOutcome::Committed` 暂存新丢弃段时覆盖滞留并记 log。
    fn restore_pre_compact_material(
        &mut self,
        material: &crate::application::loop_engine::chat::reflection::PreCompactReflectionMaterial,
    );

    /// 执行一次反思（内部含 timeout/cancel select），返回终态 outcome。
    /// 任何 outcome（含 Failed/Cancelled/TimedOut）都不得终止宿主 Run——收口语义由 engine phase 统一负责。
    /// `coverage_end`：反思游标推进基准（#1827），仅 Succeeded 落盘时写入记录。
    async fn run_reflection(
        &mut self,
        trigger: crate::application::reflection::ReflectionTaskTrigger,
        messages: Vec<share::message::Message>,
        run_id: &sdk::RunId,
        run_step_id: Option<&sdk::RunStepId>,
        coverage_end: Option<crate::application::loop_engine::chat::reflection::ReflectionCoverage>,
        cancel: CancellationToken,
    ) -> Result<crate::application::reflection::ReflectionRunOutcome, LoopEngineError>;
}

#[async_trait]
pub trait ModelInvocationPort: Send {
    async fn invoke_model(
        &mut self,
        execution: &mut RunExecutionState,
        run_id: &sdk::RunId,
        step_id: &sdk::RunStepId,
        invocation_id: &sdk::ModelInvocationId,
        cancel: &CancellationToken,
    ) -> Result<(ModelStep, StepTokenUsage), LoopEngineError>;
    /// #1494：取走边流边执行的旁路结果（流中 ToolCallCompleted 已执行完的轮次）。
    /// 非空时 engine 的 Tools 阶段跳过 `execute_tools`，直接汇总缓冲结果。
    async fn take_streaming_tool_results(
        &mut self,
    ) -> Vec<crate::application::loop_engine::chat::streaming_tool::StreamingToolRoundResult> {
        Vec::new()
    }
}

#[async_trait]
pub trait ToolOrchestrationPort: Send {
    async fn execute_tools(
        &mut self,
        execution: &mut RunExecutionState,
        run_id: &sdk::RunId,
        step_id: &sdk::RunStepId,
        calls: &[(ToolCall, ToolGuardDecision)],
        cancel: &CancellationToken,
    ) -> Result<crate::application::tool::coordination::ToolRoundOutcome, LoopEngineError>;

    /// #1494：汇总边流边执行的旁路结果（不再执行工具，只 materialize + 状态登记）。
    async fn finalize_streaming_tool_results(
        &mut self,
        execution: &mut RunExecutionState,
        step_id: &sdk::RunStepId,
        rounds: Vec<
            crate::application::loop_engine::chat::streaming_tool::StreamingToolRoundResult,
        >,
        cancel: &CancellationToken,
    ) -> Result<crate::application::tool::coordination::ToolRoundOutcome, LoopEngineError>;
}

#[async_trait]
pub trait StuckHandlingPort: Send {
    async fn on_stuck(
        &mut self,
        execution: &RunExecutionState,
        decision: &StuckDecision,
    ) -> Result<(), LoopEngineError>;
}
