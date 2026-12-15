//! Context Management 领域策略、Published Language 与内部能力。

pub mod compact;
mod constants;
pub(crate) mod context_decision;
#[cfg(test)]
#[path = "domain/context_decision_tests.rs"]
mod context_decision_tests;
#[cfg(test)]
#[path = "domain/context_messages_map_tests.rs"]
mod context_messages_map_tests;
pub mod reminder;
#[cfg(test)]
#[path = "domain/reminder_tests.rs"]
mod reminder_tests;
pub mod session;
pub(crate) mod token_budget;
pub mod tool_receipt;
#[cfg(test)]
mod tool_receipt_tests;
pub(crate) mod user_input_timestamp;
#[cfg(test)]
#[path = "domain/user_input_timestamp_tests.rs"]
mod user_input_timestamp_tests;

pub use compact::CompactProgressFn;
pub use constants::REMINDER_INJECTION_TOKEN_BUDGET;
pub use token_budget::{
    autocompact_threshold, effective_context_window, estimate_message_tokens,
    estimate_messages_tokens, estimate_tokens, estimate_tool_schemas_tokens, MIN_EFFECTIVE_WINDOW,
};

pub use tool_receipt::{
    ToolCallIdentityData, ToolCallReceiptData, ToolCallState, ToolReceiptMutationData,
    ToolReceiptMutationError, ToolReceiptMutationReceiptData, ToolTerminalReceiptData,
};

use serde::ser::SerializeSeq;
use serde::{Deserialize, Serialize};
use share::ids::InteractionRequestId;
use std::collections::HashMap;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use share::config::domain::snapshot::ConfigSnapshot;
use share::config::AgentRoleDefinition;
pub use share::ids::{RunId, RunStepId, SessionId};
pub use share::message::Message as ContextMessage;
use share::reasoning::ReasoningLevel;

/// 界面语言：决定 guidance 文件从 `{language}/` 子目录优先加载。
///
/// 取值域封闭为已知语言；配置层仍存 `String`，在 `from_config` 边界归一化，
/// 未知值降级 `En` 并记 warn，保证新配置项不会因拼写错误中断会话启动。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Language {
    #[default]
    En,
    Zh,
}

impl Language {
    /// 从配置字符串归一化；未知语言降级 `En`。
    pub fn from_config(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zh-hans" => Self::Zh,
            "en" | "en-us" | "" => Self::En,
            other => {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[context] unknown language={other:?} action=fallback_en"
                );
                Self::En
            }
        }
    }

    /// 线上/磁盘表示：guidance 子目录名。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Zh => "zh",
        }
    }
}

impl std::fmt::Display for Language {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ContentFingerprint(String);

impl ContentFingerprint {
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// Session backing 的单调 revision。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionRevision(u64);

impl SessionRevision {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// 仅对单次 Provider invocation 可见的结构化提醒。
///
/// Runtime 负责产生 intent 与生命周期；Context 负责本地化渲染、排序和预算。
/// 这些值 **NEVER** 写入 canonical Session。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InvocationReminderData {
    TaskProgress(TaskProgressReminderData),
    GuidanceSourcesChanged {
        /// 变更的 guidance / instruction 文件路径（Remind 引导 LLM Read 的目标）。
        paths: Vec<String>,
    },
    /// aemeath.json 配置变更（含 agents 名册，#2046）：会话冻结快照不变，
    /// 下次会话生效全文——本 Remind 是会话内模型感知配置变更的唯一通道。
    ConfigSourcesChanged {
        /// 变更键（ConfigReloaded 的 changed_keys）。
        changed_keys: Vec<String>,
    },
    ModelGuidanceMismatch {
        session_model_id: String,
        run_model_id: String,
    },
    /// A reflection run changed memory before this Run started. The body only
    /// says how many entries changed and how to look them up — the content
    /// itself stays out of the prompt.
    MemoryUpdated {
        changed: usize,
    },
    /// per-message 记忆主动召回：与当前用户消息最相关的记忆条目预览。
    MemoryRecall {
        entries: Vec<MemoryRecallEntryData>,
    },
    /// 后台进程完成通知（#252）：转后台 tool call 的终态事实。
    /// 轻量通知只带输出尾部截断；完整数据由 background_processes tool 查询。
    BackgroundProcessCompleted {
        items: Vec<BackgroundProcessReminderItemData>,
    },
    /// Workflow 状态提示（#2088）：只声明 workflow id 与当前模式，
    /// 不携带 Graph 内容（Graph 由 workflow_query 读取）。
    WorkflowState {
        workflow_id: String,
        mode: WorkflowStateModeData,
    },
    /// StuckGuard 重复行为提醒：只携带诊断原因，纠偏指令由渲染模板统一给出。
    StuckGuard {
        reason: String,
    },
}

/// Workflow 活跃模式（渲染语义枚举归 Context，runtime 侧映射）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStateModeData {
    Executing,
    Replanning,
}

/// 记忆召回条目预览（id + 截断内容）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecallEntryData {
    pub id: String,
    pub content_preview: String,
}

/// 后台进程完成通知条目（渲染语义枚举归 Context；runtime 侧终态转换映射）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundProcessReminderItemData {
    pub task_id: String,
    pub tool_name: String,
    pub status: BackgroundProcessCompletionStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundProcessCompletionStatus {
    Succeeded,
    Failed,
    TimedOut,
    Cancelled,
}

impl InvocationReminderData {
    pub fn guidance_sources_changed(paths: Vec<String>) -> Self {
        Self::GuidanceSourcesChanged { paths }
    }

    pub fn config_sources_changed(changed_keys: Vec<String>) -> Self {
        Self::ConfigSourcesChanged { changed_keys }
    }

    pub fn model_guidance_mismatch(
        session_model_id: impl Into<String>,
        run_model_id: impl Into<String>,
    ) -> Self {
        Self::ModelGuidanceMismatch {
            session_model_id: session_model_id.into(),
            run_model_id: run_model_id.into(),
        }
    }

    pub fn task_progress(progress: TaskProgressReminderData) -> Self {
        Self::TaskProgress(progress)
    }

    pub fn memory_updated(changed: usize) -> Self {
        Self::MemoryUpdated { changed }
    }

    pub fn memory_recall(entries: Vec<MemoryRecallEntryData>) -> Self {
        Self::MemoryRecall { entries }
    }

    pub fn background_process_completed(items: Vec<BackgroundProcessReminderItemData>) -> Self {
        Self::BackgroundProcessCompleted { items }
    }

    /// StuckGuard 重复行为提醒载荷。
    pub fn stuck_guard(reason: impl Into<String>) -> Self {
        Self::StuckGuard {
            reason: reason.into(),
        }
    }

    pub const fn kind(&self) -> &'static str {
        match self {
            Self::TaskProgress(_) => "task_progress",
            Self::GuidanceSourcesChanged { .. } => "guidance_sources_changed",
            Self::ConfigSourcesChanged { .. } => "config_sources_changed",
            Self::ModelGuidanceMismatch { .. } => "model_guidance_mismatch",
            Self::MemoryUpdated { .. } => "memory_updated",
            Self::MemoryRecall { .. } => "memory_recall",
            Self::BackgroundProcessCompleted { .. } => "background_process",
            Self::WorkflowState { .. } => "workflow_state",
            Self::StuckGuard { .. } => "stuck_guard",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskProgressReminderData {
    pub total: usize,
    pub completed: usize,
    pub items: Vec<TaskProgressReminderItemData>,
    pub hidden_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskProgressReminderItemData {
    pub sequence: u64,
    pub subject: String,
    pub status: TaskProgressStatus,
    pub blocked_by_sequences: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskProgressStatus {
    Completed,
    InProgress,
    Pending,
}

/// 子 agent system prompt 输入（#2208）：`None` 表示 main agent。
///
/// sub 与 main 共用同一 context 装配；本类型只提供 sub 静态内容的差异化输入
/// （role working_style、wall-clock 超时、`system_suffix`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubAgentPromptData {
    /// 角色名（内置 planner/coder/explorer/tester/reviewer 或 config 自定义）。
    pub role: String,
    /// 本 Run 的 wall-clock 超时（秒）。
    pub timeout_secs: u64,
    /// `agents.names.<name>.system_suffix`，追加在 sub static prompt 最末。
    pub system_suffix: Option<String>,
}

/// 构建 window 的不可变输入；历史由 Context backing 独占。
#[derive(Debug, Clone)]
pub struct ContextRequestData {
    pub session_id: SessionId,
    pub request_id: InteractionRequestId,
    pub run_id: RunId,
    pub step_id: RunStepId,
    pub pending_messages: Vec<ContextMessage>,
    /// 工作区根：系统提示里的 `{cwd_str}` 与该会话的相对路径解析基。
    pub workspace_root: std::path::PathBuf,
    /// 工作区是否为 git 仓库：由 Runtime 在构造请求时探测并携带，
    /// 使 Context 组装静态提示时无需再起子进程。
    pub workspace_is_git: bool,
    pub model_id: String,
    pub effective_reasoning: ReasoningLevel,
    pub language: Language,
    pub agent_roles: HashMap<String, AgentRoleDefinition>,
    pub config_snapshot: ConfigSnapshot,
    pub context_size: usize,
    pub max_output_tokens: usize,
    /// The most recent API-reported total tokens: normalized input plus output.
    /// `None` while no run has completed yet (first run or after baseline reset).
    pub last_api_total_tokens: Option<u64>,
    /// Heuristic 估算滑动校准系数（#1626）：provider 上报 usage 与当轮
    /// heuristic 估算的 EMA 比值，由 runtime 维护并注入。仅作用于
    /// [`DecisionReason::HeuristicFallback`] 路径；`None` 或超出
    /// `[0.5, 2.0]` 的值按 1.0（不校准）处理。
    pub heuristic_calibration: Option<f64>,
    /// 工具 schema（`tools::ToolDefinition` 稳定类型；估算由 context 内部完成）。
    pub tool_schemas: Vec<tools::ToolDefinition>,
    pub tool_schema_tokens: usize,
    /// 子 agent 专用输入；`None` = main agent（#2208）。
    pub sub_agent: Option<SubAgentPromptData>,
}

/// Context-owned system block；不是任何 Provider wire DTO。
///
/// `cacheable` 表示内容属于低频变化的 cacheable prefix；`cache_break` 表示
/// prefix 的唯一逻辑断点，Provider adapter 只为该块生成 wire cache marker。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemBlock {
    pub kind: String,
    pub content: String,
    pub cacheable: bool,
    pub cache_break: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TokenBudget {
    pub system_tokens: usize,
    pub tool_schema_tokens: usize,
    pub message_tokens: usize,
    pub total_tokens: usize,
}

#[derive(Debug, Clone, Default)]
pub struct ContextMessages {
    committed_steps: Arc<[Arc<[ContextMessage]>]>,
    pending: Arc<[ContextMessage]>,
    len: usize,
}

impl ContextMessages {
    pub fn from_pending(messages: Vec<ContextMessage>) -> Self {
        let len = messages.len();
        Self {
            committed_steps: Arc::from([]),
            pending: messages.into(),
            len,
        }
    }

    pub fn from_committed_steps(
        committed_steps: Vec<Arc<[ContextMessage]>>,
        pending: Vec<ContextMessage>,
    ) -> Self {
        let len = committed_steps
            .iter()
            .map(|messages| messages.len())
            .sum::<usize>()
            .saturating_add(pending.len());
        Self {
            committed_steps: committed_steps.into(),
            pending: pending.into(),
            len,
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg(test)]
    pub(crate) fn shared_backing_metrics(&self) -> (usize, usize) {
        (
            self.committed_steps.len(),
            self.committed_steps
                .iter()
                .map(|messages| messages.len())
                .sum(),
        )
    }

    pub fn with_pending(&self, pending: Vec<ContextMessage>) -> Self {
        let mut committed_steps = self.committed_steps.to_vec();
        if !self.pending.is_empty() {
            committed_steps.push(Arc::clone(&self.pending));
        }
        Self::from_committed_steps(committed_steps, pending)
    }

    /// 逐条变换消息：闭包返回 `Some(new)` 替换该消息，返回 `None` 原样保留。
    /// 无替换的 committed step / pending 段复用原 Arc payload（不 clone 大段）；
    /// 不增删消息，顺序与 len 不变。
    pub fn map_messages(
        &self,
        mut mutate: impl FnMut(&ContextMessage) -> Option<ContextMessage>,
    ) -> Self {
        fn map_step(
            step: &[ContextMessage],
            mutate: &mut impl FnMut(&ContextMessage) -> Option<ContextMessage>,
        ) -> Option<Arc<[ContextMessage]>> {
            let mut mapped: Option<Vec<ContextMessage>> = None;
            for (index, message) in step.iter().enumerate() {
                match mutate(message) {
                    Some(replacement) => {
                        mapped
                            .get_or_insert_with(|| step[..index].to_vec())
                            .push(replacement);
                    }
                    None => {
                        if let Some(mapped) = mapped.as_mut() {
                            mapped.push(message.clone());
                        }
                    }
                }
            }
            mapped.map(Vec::into)
        }

        let committed_steps = self
            .committed_steps
            .iter()
            .map(|step| map_step(step, &mut mutate).unwrap_or_else(|| Arc::clone(step)))
            .collect();
        let pending =
            map_step(&self.pending, &mut mutate).unwrap_or_else(|| Arc::clone(&self.pending));
        Self::from_committed_steps(committed_steps, pending.to_vec())
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &ContextMessage> {
        self.committed_steps
            .iter()
            .flat_map(|messages| messages.iter())
            .chain(self.pending.iter())
    }

    pub fn get(&self, index: usize) -> Option<&ContextMessage> {
        self.iter().nth(index)
    }

    pub fn first(&self) -> Option<&ContextMessage> {
        self.iter().next()
    }

    pub fn last(&self) -> Option<&ContextMessage> {
        self.iter().next_back()
    }

    pub fn to_vec(&self) -> Vec<ContextMessage> {
        self.iter().cloned().collect()
    }
}

impl Serialize for ContextMessages {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut sequence = serializer.serialize_seq(Some(self.len()))?;
        for message in self.iter() {
            sequence.serialize_element(message)?;
        }
        sequence.end()
    }
}

impl std::ops::Index<usize> for ContextMessages {
    type Output = ContextMessage;

    fn index(&self, index: usize) -> &Self::Output {
        self.get(index)
            .expect("Context message index out of bounds")
    }
}

impl From<Vec<ContextMessage>> for ContextMessages {
    fn from(messages: Vec<ContextMessage>) -> Self {
        Self::from_pending(messages)
    }
}

/// Context window 及同一冻结输入上计算的压缩决策。
#[derive(Debug, Clone)]
pub struct ContextWindowData {
    pub backing_revision: SessionRevision,
    pub system_blocks: Vec<SystemBlock>,
    pub messages: ContextMessages,
    /// 工具 schema（`tools::ToolDefinition` 稳定类型；估算由 context 内部完成）。
    pub tool_schemas: Vec<tools::ToolDefinition>,
    pub token_estimation: TokenBudget,
    pub compaction_decision: CompactionDecisionData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    None,
    Monitor,
    Should,
    Must,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionReason {
    /// Provider-reported normalized total tokens used directly (no heuristic view).
    ActualProviderUsage,
    /// No provider usage available; full candidate heuristic estimate used.
    HeuristicFallback,
    /// Provider usage 相对本地估算超出可信区间，预判改用本地估算。
    HeuristicPreferred,
    /// Effective window below [`MIN_EFFECTIVE_WINDOW`] even after the output
    /// reservation clamp — the context window itself is misconfigured and
    /// autocompact is disabled to prevent a compaction storm (#1626).
    MisconfiguredWindow,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionDecisionData {
    pub needed: bool,
    pub urgency: Urgency,
    /// Token count used for the decision — either provider-reported actual usage
    /// or the heuristic candidate estimate. Named to distinguish it from
    /// operation progress.
    pub decision_token_count: usize,
    pub threshold: usize,
    pub context_size: usize,
    pub effective_window: usize,
    pub reason: DecisionReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactTrigger {
    Automatic,
    Manual,
}

/// compact 摘要的 LLM 绑定（调用方按轮注入；依赖 provider 通用端口）。
#[derive(Clone)]
pub struct CompactLlmBinding {
    /// 通用 LLM 调用端口（runtime 注入 provider 实现，#2146 单端口：
    /// 文本消费走端口默认方法 `invoke_text`，取消走 `request.cancellation`）。
    pub invoker: std::sync::Arc<dyn provider::LlmInvokePort>,
    /// 目标 compact 模型。
    pub model: provider::ModelInfo,
    /// 摘要输出上限。
    pub max_output_tokens: u32,
    /// compact 调用模型的输入窗口（None = 与注入窗口一致）。
    pub compact_context_window: Option<usize>,
    /// compact 调用的推理档位（#2133：语义任务默认开思考，成本经 usage 统计）。
    pub reasoning: share::reasoning::ReasoningLevel,
    /// map 阶段并发上限（配置 `context.compact_concurrency`，默认 5，上限 10）。
    pub max_concurrency: usize,
}

#[derive(Clone)]
pub struct CompactRequestData {
    pub run_id: RunId,
    pub source_revision: SessionRevision,
    pub source: ContextRequestData,
    pub trigger: CompactTrigger,
    /// 压缩进度回调（#1500）：Preparing/Summarizing/Finalizing 阶段与
    /// map-reduce chunk 计数实时上报；`None` 表示调用方不关心进度。
    pub progress: Option<Arc<dyn CompactProgressFn>>,
    /// 当前 typed TaskData 快照：参与 Rust-owned checkpoint 协调，并由同一快照
    /// 确定性渲染非权威 `Current Task State` companion。
    pub task_snapshot: Option<task::CompactTaskSnapshotData>,
    /// 本轮 LLM 摘要绑定（#1863 反转）：`None` = 本地压缩。
    /// invoker 为通用 LLM 文本端口（provider PL），模型/窗口/预算由调用方
    /// 按轮解析注入——context 不定义专用生成器抽象。
    pub llm: Option<CompactLlmBinding>,
    /// 当前 Run 的取消信号。摘要生成必须合作式消费；取消后不得提交 fallback。
    pub cancellation: tokio_util::sync::CancellationToken,
}

impl std::fmt::Debug for CompactRequestData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompactRequestData")
            .field("run_id", &self.run_id)
            .field("source_revision", &self.source_revision)
            .field("source", &self.source)
            .field("trigger", &self.trigger)
            .field("progress", &self.progress.as_ref().map(|_| "<callback>"))
            .field(
                "task_snapshot",
                &self.task_snapshot.as_ref().map(|snapshot| {
                    (
                        snapshot.revision(),
                        snapshot.batch_id(),
                        snapshot.items().len(),
                    )
                }),
            )
            .field("cancelled", &self.cancellation.is_cancelled())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactSummaryQuality {
    Llm,
    LlmWithLocalBudgetDegradation,
    PartialMapFallback {
        degraded_chunks: usize,
        /// 降级原因标签（LLM 错误类别摘要，展示用）。
        failure: String,
    },
    LocalFallback(String),
    LocalOnly,
}

impl CompactSummaryQuality {
    /// 稳定的质量标签，诊断详情与统计维度分开。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Llm => "Llm",
            Self::LlmWithLocalBudgetDegradation => "LlmWithLocalBudgetDegradation",
            Self::PartialMapFallback { .. } => "PartialMapFallback",
            Self::LocalFallback(_) => "LocalFallback",
            Self::LocalOnly => "LocalOnly",
        }
    }

    /// 仅标记生成路径。用户目标、约束等语义仍需独立验收。
    pub fn is_model_success(&self) -> bool {
        matches!(self, Self::Llm)
    }
}

#[derive(Debug, Clone)]
pub struct CompactResult {
    pub summary: String,
    pub recent_messages: Vec<ContextMessage>,
    /// 冻结快照中实际被摘要替代（移出窗口）的 early 消息（#2240 AC-10）。
    /// 与摘要、recent tail、最终 marker 共用同一 `compact_window_with_budget`
    /// 切分计划；Runtime 的 PreCompact 反思与记忆取材必须直接消费该段，
    /// NEVER 从压缩后的会话或 Runtime 窗口重算——避免取到压缩期间新追加的消息。
    pub discarded_messages: Vec<ContextMessage>,
    /// 冻结窗口的完整位置序列。前 discarded_messages.len() 条对应移出段，
    /// 其余用于识别已覆盖到保留段的反思，不包含压缩期间追加的消息。
    pub source_positions: Vec<share::message::MessagePosition>,
    pub source_revision: SessionRevision,
    pub quality: CompactSummaryQuality,
    /// 本次压缩的观测指标（#2132）：形状/阶段耗时/降级计数。
    /// 与 `[compact]` 日志同源，供评测与运维结构化消费。
    /// 装箱避免 `CompactOutcome` 枚举被指标字段撑大（每次压缩只分配一次）。
    pub metrics: Box<crate::domain::compact::CompactMetricsData>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactSkipReason {
    ResumeProtection,
    HookBlocked,
    CircuitBreakerOpen,
    Cancelled,
    /// 结构变更（clear / 二次 compact / marker 移动）造成的 revision 冲突。
    RevisionConflict,
    /// 摘要无法解码为 canonical checkpoint；不等同于熔断。
    SummaryDecodeFailed,
    /// 摘要预算收敛失败（保护分区超过预算）；不等同于熔断。
    BudgetConvergenceFailed,
    /// 语义校验或约束协调失败；模型返回成功不代表语义验收通过。
    SemanticValidationFailed,
}

impl CompactSkipReason {
    /// 中性跳过：没有发生真实压缩故障，不得计入连续失败。
    pub fn is_neutral(self) -> bool {
        matches!(
            self,
            Self::ResumeProtection
                | Self::HookBlocked
                | Self::CircuitBreakerOpen
                | Self::Cancelled
                | Self::RevisionConflict
        )
    }

    /// 真实压缩故障：计入连续失败，但仍不得伪报为熔断。
    pub fn is_failure(self) -> bool {
        matches!(
            self,
            Self::SummaryDecodeFailed
                | Self::BudgetConvergenceFailed
                | Self::SemanticValidationFailed
        )
    }

    /// 是否为断路器本身打开的跳过。
    pub fn is_circuit_breaker(self) -> bool {
        matches!(self, Self::CircuitBreakerOpen)
    }

    /// 稳定的诊断标签；不携带摘要正文或 provider 原文。
    pub fn label(self) -> &'static str {
        match self {
            Self::ResumeProtection => "resume_protection",
            Self::HookBlocked => "hook_blocked",
            Self::CircuitBreakerOpen => "circuit_breaker_open",
            Self::Cancelled => "cancelled",
            Self::RevisionConflict => "revision_conflict",
            Self::SummaryDecodeFailed => "summary_decode_failed",
            Self::BudgetConvergenceFailed => "budget_convergence_failed",
            Self::SemanticValidationFailed => "semantic_validation_failed",
        }
    }
}

#[derive(Debug, Clone)]
pub enum CompactOutcome {
    Committed(CompactResult),
    Skipped(CompactSkipReason),
}

/// finalized view 的收口原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FinalizeCause {
    Completed,
    UserCancelledStep,
    RunTerminated,
}

/// Tool/Agent 调用已经收敛的稳定结果种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolOutcomeKindData {
    Success,
    Failure,
    Denied,
    Cancelled,
    TimedOut,
    CancellationUnconfirmed,
    Suspended,
}

fn default_cleanup_confirmation() -> tools::CleanupConfirmation {
    tools::CleanupConfirmation::NotApplicable
}

/// finalized Step 中可确定重放的 Tool/Agent receipt（纯数据 DTO）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStepReceiptData {
    pub call_id: String,
    pub index: usize,
    pub outcome: ToolOutcomeKindData,
    pub agent: bool,
    pub summary: Option<String>,
    /// 终态清理确认（B2 补齐：与 ToolTerminalReceiptData 对齐；旧盘缺省 NotApplicable）。
    #[serde(default = "default_cleanup_confirmation")]
    pub cleanup: tools::CleanupConfirmation,
    pub possible_side_effects: Vec<String>,
    pub unfinished_call_ids: Vec<String>,
}

/// 已绑定到 RunStep 的不可变 user 输入提交载荷。
#[derive(Debug, Clone)]
pub struct AcceptedInputAppendData {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub step_id: RunStepId,
    pub source_request_id: InteractionRequestId,
    pub messages: Vec<ContextMessage>,
}

impl AcceptedInputAppendData {
    /// 内容指纹（内容寻址，#1863 内化：与提交方无关，逐字节兼容旧实现）。
    pub(crate) fn fingerprint(&self) -> Result<ContentFingerprint, AcceptedInputError> {
        let payload = serde_json::to_vec(&(
            self.session_id.as_str(),
            self.run_id.to_string(),
            self.step_id.as_str(),
            &self.messages,
        ))
        .map_err(|error| {
            AcceptedInputError::Storage(format!("accepted input 指纹编码失败：{error}"))
        })?;
        Ok(ContentFingerprint::new(format!(
            "{:x}",
            Sha256::digest(payload)
        )))
    }
}

/// accepted input append 的 typed failure。
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum AcceptedInputError {
    #[error("RunStep 已接受输入冲突：run={run_id} step={step_id}")]
    ContentConflict { run_id: RunId, step_id: RunStepId },
    #[error("Session 不存在：{0}")]
    SessionNotFound(SessionId),
    #[error("Session 已接受输入持久化失败：{0}")]
    Storage(String),
}

/// 单个 finalized RunStep 的不可变提交载荷。
#[derive(Debug, Clone)]
pub struct ContextAppendData {
    pub session_id: SessionId,
    pub expected_revision: SessionRevision,
    pub run_id: RunId,
    pub step_id: RunStepId,
    pub source_request_id: InteractionRequestId,
    pub finalize_cause: FinalizeCause,
    pub duration_ms: Option<u64>,
    pub messages: Vec<ContextMessage>,
    pub receipts: Vec<RunStepReceiptData>,
    pub api_input_tokens: Option<u64>,
}

/// 会话追加（finalized step / accepted input）durable commit 的统一确定性回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAppendReceiptData {
    pub run_id: RunId,
    pub step_id: RunStepId,
    pub committed_revision: SessionRevision,
}

impl ContextAppendData {
    /// 内容指纹（内容寻址，#1863 内化：与提交方无关，逐字节兼容旧实现）。
    pub(crate) fn fingerprint(&self) -> Result<ContentFingerprint, ContextAppendError> {
        let payload = serde_json::to_vec(&(
            self.session_id.as_str(),
            self.run_id.to_string(),
            self.step_id.as_str(),
            format!("{:?}", self.finalize_cause),
            self.duration_ms,
            &self.messages,
            self.receipts
                .iter()
                .map(|receipt| {
                    (
                        &receipt.call_id,
                        receipt.index,
                        format!("{:?}", receipt.outcome),
                        receipt.agent,
                        receipt.summary.as_deref(),
                        &receipt.cleanup,
                        &receipt.possible_side_effects,
                        &receipt.unfinished_call_ids,
                    )
                })
                .collect::<Vec<_>>(),
            self.api_input_tokens,
        ))
        .map_err(|error| {
            ContextAppendError::Storage(format!("ContextAppendData 指纹编码失败：{error}"))
        })?;
        Ok(ContentFingerprint::new(format!(
            "{:x}",
            Sha256::digest(payload)
        )))
    }
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ContextAppendError {
    #[error("Session revision 冲突：期望 {expected:?}，实际 {actual:?}")]
    RevisionConflict {
        expected: SessionRevision,
        actual: SessionRevision,
    },
    #[error("RunStep 内容冲突：run={run_id} step={step_id}")]
    ContentConflict { run_id: RunId, step_id: RunStepId },
    #[error("Session 不存在：{0}")]
    SessionNotFound(SessionId),
    #[error("Session 持久化失败：{0}")]
    Storage(String),
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum PromptMaterializationError {
    /// 集成测试构造用（基线块失败注入）。
    #[cfg(test)]
    #[cfg(test)]
    #[error("Baseline prompt block failure: {0}")]
    Baseline(String),
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ContextPortError {
    #[error("Session 不存在：{0}")]
    SessionNotFound(SessionId),
    #[error("Session backing 读取失败：{0}")]
    SessionRepository(String),
    #[error("Prompt 物化失败：{0}")]
    PromptMaterialization(PromptMaterializationError),
    #[error("Memory 物化失败：{0}")]
    MemoryMaterialization(String),
    #[error("Context 压缩失败：{0}")]
    Compact(String),
}

impl ContextPortError {
    /// 压缩终态日志和可见回执只允许输出固定原因，禁止打印底层错误正文。
    pub fn compact_reason(&self) -> &'static str {
        match self {
            Self::SessionNotFound(_) => "session_not_found",
            Self::SessionRepository(_) => "session_repository",
            Self::Compact(_) => "durable_commit",
            Self::PromptMaterialization(_) => "prompt_materialization",
            Self::MemoryMaterialization(_) => "memory_materialization",
        }
    }
}

#[cfg(test)]
#[path = "domain/context_fingerprint_tests.rs"]
mod context_fingerprint_tests;

#[cfg(test)]
mod language_tests;
