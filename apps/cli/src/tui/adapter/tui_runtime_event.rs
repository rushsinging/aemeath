//! TUI-owned event language for Runtime stream observations.
//!
//! This module deliberately contains no SDK or runtime resource types. The
//! adapter converter is the only boundary allowed to construct these values.
//!
//! Some structs are not yet exercised by production; retained as DTO reserves
//! for #1246 / #944 5B.

use super::runtime_view::{TuiChatMessage, TuiToolResultImage};
use crate::tui::model::conversation::interaction::{
    UiInteractionRequestId, UiQueuedInputId, UiRunId, UiRunStepId,
};
use crate::tui::view_model::markdown_spacing::MarkdownSpacingPolicy;
use crate::tui::view_model::status::ReasoningLevelView;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct UiActivityId(String);

impl From<&str> for UiActivityId {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl UiActivityId {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiActivityChangeKind {
    Started,
    Updated,
    Finished,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TuiActivitySource {
    Run,
    RunStep(UiRunStepId),
    ModelInvocation(String),
    ToolCall(String),
    HookDispatch(UiActivityId),
    Compaction(UiActivityId),
    Reflection(UiActivityId),
    Interaction(String),
    SubRun(UiRunId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiRunPhaseKind {
    DrainingInput,
    PreparingContext,
    ApplyingResponse,
    AwaitingToolApproval,
    ExecutingTools,
    FinalizingStep,
    CancellingStep,
    Terminating,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiActivityKind {
    Run,
    RunPhase(TuiRunPhaseKind),
    ModelInvocation,
    ToolCall,
    HookDispatch,
    Compaction,
    Reflection,
    Interaction,
    SubRun,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiActivityState {
    Running,
    Waiting,
    Succeeded,
    Failed,
    Cancelled,
    Terminated,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiActivityAudience {
    User,
    Operational,
    Diagnostic,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiRunPurpose {
    Main,
    Derived,
    Reflection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiModelStreamState {
    Invoking,
    WaitingForFirstToken,
    Streaming,
    Retrying,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiHookPoint {
    PreToolUse,
    UserPromptSubmit,
    PreCompact,
    PermissionRequest,
    Elicitation,
    UserPromptExpansion,
    Stop,
    PostToolUse,
    PostToolUseFailure,
    PostCompact,
    PostToolBatch,
    ElicitationResult,
    SessionStart,
    SessionEnd,
    SubRunStart,
    SubRunStop,
    TaskCreated,
    TaskCompleted,
    Notification,
    InstructionsLoaded,
    StopFailure,
    PermissionDenied,
    ConfigChange,
    CwdChanged,
    FileChanged,
    TeammateIdle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiCompactStage {
    Preparing,
    Generating,
    Mapping,
    Reducing,
    Refreshing,
    Finalizing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiCompactWork {
    Indeterminate,
    Determinate { completed: u32, total: u32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiInteractionKind {
    ToolApproval,
    UserQuestion,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TuiActivityDetail {
    Run {
        purpose: TuiRunPurpose,
    },
    Phase {
        phase: TuiRunPhaseKind,
    },
    Model {
        model: String,
        attempt: u32,
        stream: TuiModelStreamState,
    },
    Tool {
        name: String,
        summary: Option<String>,
        parallel_count: u16,
    },
    Hook {
        point: TuiHookPoint,
        script: String,
        attempt: u8,
    },
    Compact {
        stage: TuiCompactStage,
        work: TuiCompactWork,
    },
    Reflection {
        trigger: TuiReflectionTrigger,
    },
    Interaction {
        kind: TuiInteractionKind,
    },
    SubRun {
        role: String,
        model: String,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct TuiActivityTiming {
    pub(crate) total_elapsed_ms: u64,
    pub(crate) active_elapsed_ms: u64,
    pub(crate) state_elapsed_ms: u64,
    pub(crate) started_at_unix_ms: Option<u64>,
    pub(crate) finished_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiActivityObservation {
    pub(crate) id: UiActivityId,
    pub(crate) run_id: UiRunId,
    pub(crate) run_step_id: Option<UiRunStepId>,
    pub(crate) parent_activity_id: Option<UiActivityId>,
    pub(crate) source: TuiActivitySource,
    pub(crate) kind: TuiActivityKind,
    pub(crate) state: TuiActivityState,
    pub(crate) detail: TuiActivityDetail,
    pub(crate) audience: TuiActivityAudience,
    pub(crate) revision: u64,
    pub(crate) timing: TuiActivityTiming,
}

impl TuiActivityObservation {
    /// 主 spinner / 取消目标的 live root 判据：Main 或 Manual Reflection Run 的
    /// 根活动处于 Running/Waiting。spinner 摘要、快照落账与 Esc/Ctrl-C 取消目标
    /// 三处共用本判据（DRY），NEVER 在各消费点复制内联 match。
    pub(crate) fn is_live_main_root(&self) -> bool {
        self.kind == TuiActivityKind::Run
            && self.parent_activity_id.is_none()
            && matches!(
                self.state,
                TuiActivityState::Running | TuiActivityState::Waiting
            )
            && matches!(
                self.detail,
                TuiActivityDetail::Run {
                    purpose: TuiRunPurpose::Main | TuiRunPurpose::Reflection
                }
            )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiActivitySnapshot {
    pub(crate) run_id: UiRunId,
    pub(crate) revision: u64,
    pub(crate) heartbeat_sequence: u64,
    pub(crate) activities: Vec<TuiActivityObservation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiRunContext {
    pub(crate) chat_id: String,
    pub(crate) run_id: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiToolCallStatus {
    PendingArgs,
    Ready,
    Running,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiRunTerminationReason {
    UserExit,
    DoubleCtrlC,
    QuitCommand,
    ProcessSignal,
    SessionShutdown,
    ParentStepCancelled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TuiRunEvent {
    Started,
    AwaitingUser,
    Resumed,
    Completed {
        result: String,
    },
    Failed {
        error: String,
    },
    Stuck {
        reason: String,
    },
    DrainingInput,
    TerminationRequested {
        reason: TuiRunTerminationReason,
        deadline_unix_millis: u64,
    },
    Terminated {
        reason: TuiRunTerminationReason,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TuiRunStepEvent {
    Started,
    Completed,
    CancellationRequested,
    FinalizationStarted,
    Cancelled {
        terminal: TuiRunStepCancellationTerminal,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiRunStepCancellationTerminal {
    Cancelled,
    CancellationUnconfirmed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiInteractionRequest {
    pub(crate) request_id: UiInteractionRequestId,
    pub(crate) run_id: UiRunId,
    pub(crate) tool_call_id: Option<String>,
    pub(crate) body: TuiInteractionBody,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TuiInteractionBody {
    UserQuestions(Vec<TuiUserQuestion>),
    ToolApproval(TuiToolApprovalPrompt),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiOptionItem {
    pub(crate) title: String,
    pub(crate) description: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiUserQuestion {
    pub(crate) prompt: String,
    pub(crate) options: Vec<TuiOptionItem>,
    pub(crate) allow_multi: bool,
    pub(crate) allow_free_input: bool,
    pub(crate) default: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiToolApprovalPrompt {
    pub(crate) tool_name: String,
    pub(crate) args_summary: String,
    pub(crate) risk_level: TuiRiskLevel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiRiskLevel {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiWorkspaceSnapshot {
    pub(crate) path_base: String,
    pub(crate) workspace_root: String,
    pub(crate) context_stack: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiSessionResumeFailureKind {
    NotFound,
    Corrupt,
    Io,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiReflectionTrigger {
    Interval,
    PreCompact,
    Manual,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiReflectionStatus {
    Running,
    Succeeded,
    Failed,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiReflectionApplyStatus {
    NotApplied,
    Applied,
    PartiallyApplied,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiReflectionErrorCategory {
    LlmCall,
    EmptyResponse,
    Parse,
    InvalidSuggestion,
    Apply,
    History,
    Cancelled,
    TimedOut,
    Interrupted,
    CapacityNotMet,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiMemoryLayer {
    Global,
    Project,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiMemoryCategory {
    Fact,
    Decision,
    Preference,
    Pattern,
    Pitfall,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiMemorySuggestion {
    pub(crate) layer: TuiMemoryLayer,
    pub(crate) category: TuiMemoryCategory,
    pub(crate) content: String,
    pub(crate) tags: Vec<String>,
    pub(crate) reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiReflectionRecord {
    pub(crate) id: String,
    pub(crate) timestamp: u64,
    pub(crate) trigger: TuiReflectionTrigger,
    pub(crate) status: TuiReflectionStatus,
    pub(crate) deviations: usize,
    pub(crate) suggestions: usize,
    pub(crate) outdated: usize,
    pub(crate) apply_status: TuiReflectionApplyStatus,
    pub(crate) error_category: Option<TuiReflectionErrorCategory>,
    pub(crate) token_usage: Option<(u32, u32)>,
    pub(crate) duration_ms: u64,
    /// 偏差观察文本（仅显式内容查询时非空）。
    pub(crate) deviation_texts: Vec<String>,
    /// 建议记忆内容（仅显式内容查询时非空）。
    pub(crate) suggested_memories: Vec<TuiMemorySuggestion>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiModelSummary {
    pub(crate) provider: String,
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) context_window: usize,
    pub(crate) max_tokens: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiSessionSummary {
    pub(crate) id: String,
    pub(crate) title: Option<String>,
    pub(crate) project: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    pub(crate) message_count: usize,
    pub(crate) preview: Option<String>,
    pub(crate) summary: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiProjectInfo {
    pub(crate) cwd: String,
    pub(crate) path_base: String,
    pub(crate) workspace_root: String,
    pub(crate) git_branch: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiConfigField {
    Model,
    PermissionMode,
    Memory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiConfigChangeCause {
    ClientUpdate,
    ProjectCommit,
    FileReload,
}

/// 配置变更可被应用的最早安全边界（对齐 SDK `ConfigApplicationScopeView`）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TuiConfigApplicationScope {
    Immediate,
    SessionRestartRequired,
    Run,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiConfigView {
    pub(crate) model_name: String,
    pub(crate) provider: Option<String>,
    pub(crate) has_api_key: bool,
    pub(crate) permission_mode: String,
    pub(crate) markdown: bool,
    pub(crate) verbose: bool,
    pub(crate) markdown_spacing: MarkdownSpacingPolicy,
    pub(crate) context_size: usize,
    pub(crate) logging_level: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiSubRunIdentity {
    pub(crate) agent_id: String,
    pub(crate) run_id: UiRunId,
    pub(crate) parent_chat_id: String,
    pub(crate) parent_run_id: UiRunId,
    pub(crate) spawned_by_tool_call_id: String,
    pub(crate) sub_session_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TuiSubRunActivityKind {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolOutput {
        tool_name: String,
        text: String,
    },
    ToolResult {
        tool_call_id: String,
        tool_name: String,
        output: String,
        content: serde_json::Value,
        is_error: bool,
    },
    Terminal {
        outcome: TuiSubRunTerminalOutcome,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TuiSubRunTerminalOutcome {
    Completed,
    Failed { error: String },
    Cancelled,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TuiSubRunStarted {
    pub(crate) identity: TuiSubRunIdentity,
    pub(crate) sequence: u64,
    pub(crate) role: Option<String>,
    pub(crate) model: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TuiSubRunActivity {
    pub(crate) identity: TuiSubRunIdentity,
    pub(crate) sequence: u64,
    pub(crate) sequence_index: u32,
    pub(crate) kind: TuiSubRunActivityKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiSkillView {
    pub(crate) name: String,
    pub(crate) aliases: Vec<String>,
    pub(crate) slash_command: Option<String>,
    pub(crate) slash_aliases: Vec<String>,
    pub(crate) description: String,
    pub(crate) argument_hint: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TuiSkillSlashRoute {
    pub(crate) skill: String,
    pub(crate) slash_command: String,
    pub(crate) aliases: Vec<String>,
    pub(crate) argument_hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TuiRuntimeEvent {
    Noop,
    ActivityChanged {
        kind: TuiActivityChangeKind,
        activity: TuiActivityObservation,
    },
    ActivitySnapshot(TuiActivitySnapshot),
    SkillsUpdated {
        revision: String,
        skills: Vec<TuiSkillView>,
        slash_routes: Vec<TuiSkillSlashRoute>,
    },
    AssistantTextDelta {
        context: TuiRunContext,
        delta: String,
    },
    ThinkingDelta {
        context: TuiRunContext,
        delta: String,
    },
    BlockComplete {
        context: TuiRunContext,
        text: String,
    },
    ToolCallStarted {
        context: TuiRunContext,
        id: String,
        provider_id: Option<String>,
        name: String,
        index: usize,
    },
    ToolCallArgumentsDelta {
        context: TuiRunContext,
        id: String,
        provider_id: Option<String>,
        name: String,
        index: usize,
        delta: String,
    },
    ToolCallStateChanged {
        context: TuiRunContext,
        id: String,
        provider_id: Option<String>,
        name: String,
        index: usize,
        arguments: Option<serde_json::Value>,
        status: TuiToolCallStatus,
    },
    ToolResult {
        context: TuiRunContext,
        id: String,
        provider_id: String,
        tool_name: String,
        output: String,
        content: serde_json::Value,
        is_error: bool,
        images: Vec<TuiToolResultImage>,
        /// runtime supervisor 测量的工具执行耗时（毫秒，#1666）。
        duration_ms: Option<u64>,
    },
    SystemMessage(String),
    ModelInvocationRetrying {
        context: TuiRunContext,
        attempt: u32,
        delay_ms: u128,
    },
    Usage {
        input: u32,
        output: u32,
        last_input: u32,
        elapsed_secs: f64,
    },
    Error(String),
    TurnStarted {
        messages: Vec<TuiChatMessage>,
    },
    MicrocompactCompleted {
        messages: Vec<TuiChatMessage>,
        cleared_count: usize,
    },
    SessionMessageStateChanged {
        message_count: usize,
        revision: u64,
    },
    HookNotice(crate::tui::adapter::runtime_view::TuiHookNotice),
    ApiError {
        messages: Vec<TuiChatMessage>,
        error: String,
    },
    CompactOperationRolledBack {
        messages: Vec<TuiChatMessage>,
    },
    CompactOperationCompleted {
        messages: Vec<TuiChatMessage>,
        notice: String,
    },
    UserMessagesAdopted {
        items: Vec<TuiChatMessage>,
        queued: Vec<TuiChatMessage>,
    },
    UserMessagesQueued {
        queued: Vec<TuiChatMessage>,
    },
    /// 控制类命令队列的全量快照（#1816）。入队序号用于与消息队列合并排序。
    ControlCommandsQueued {
        queued: Vec<(UiQueuedInputId, String)>,
    },
    Done {
        context: TuiRunContext,
        duration_ms: Option<u64>,
    },
    Run {
        run_id: UiRunId,
        parent_run_id: Option<UiRunId>,
        event: TuiRunEvent,
    },
    RunStep {
        run_id: UiRunId,
        parent_run_id: Option<UiRunId>,
        step_id: UiRunStepId,
        event: TuiRunStepEvent,
    },
    InteractionRequested(TuiInteractionRequest),
    ToolOutputDelta {
        context: TuiRunContext,
        tool_id: String,
        delta: String,
    },
    SubRunStarted(TuiSubRunStarted),
    SubRunActivity(TuiSubRunActivity),
    Cancelled {
        context: TuiRunContext,
        duration_ms: u64,
    },
    LiveTps(f64),
    RunChanged(usize),
    WorkspaceSnapshot(TuiWorkspaceSnapshot),
    SessionReset,
    UserMessagesWithdrawn {
        texts: Vec<String>,
    },
    ThinkingChanged {
        enabled: bool,
        /// 用户请求档位（/think 选择值，#2032）。
        requested: ReasoningLevelView,
        /// clamp 到模型能力上限后的映射档位（#1616 状态栏直接显示）。
        effective: ReasoningLevelView,
    },
    CommandResultText {
        text: String,
        is_error: bool,
    },
    ModelSwitched {
        display_name: String,
        context_window: usize,
        reasoning_active: Option<bool>,
        /// 切换后生效的 reasoning 深度（#1616 状态栏直接显示）。
        reasoning_level: Option<ReasoningLevelView>,
        /// 切换后模型全档映射表（#2032 /think 对话框逐档映射标注）。
        reasoning_effort_map: Vec<(ReasoningLevelView, ReasoningLevelView)>,
    },
    ContextEstimated {
        estimated_tokens: usize,
        system_tokens: usize,
        context_size: usize,
        usage_percentage: f64,
        message_count: usize,
    },
    SessionResumed {
        workspace: TuiWorkspaceSnapshot,
        steps: Vec<super::runtime_view::TuiResumedSessionStep>,
        display_history: Option<super::runtime_view::TuiDisplayHistoryIndex>,
        session_id: String,
        created_at: u64,
        compacted: bool,
    },
    SessionResumeFailed {
        kind: TuiSessionResumeFailureKind,
        id: String,
        message: String,
    },
    ReflectionHistory {
        records: Vec<TuiReflectionRecord>,
    },
    ModelList {
        models: Vec<TuiModelSummary>,
    },
    SessionList {
        sessions: Vec<TuiSessionSummary>,
    },
    ProjectInfo {
        project: TuiProjectInfo,
    },
    RuntimeStatusChanged {
        status: Box<super::runtime_status::TuiRuntimeStatus>,
    },
    BackgroundProcessCountChanged {
        active: usize,
    },
    ReflectionActiveChanged {
        active: bool,
    },
    TaskStateChanged {
        state: Box<super::runtime_view::TuiTaskState>,
    },
    ConfigChanged {
        cause: TuiConfigChangeCause,
        changed_fields: Vec<TuiConfigField>,
        view: TuiConfigView,
    },
    ConfigReloaded {
        changed_keys: Vec<String>,
        scopes: Vec<TuiConfigApplicationScope>,
        view: TuiConfigView,
    },
}

#[cfg(test)]
#[path = "tui_runtime_event_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tui_event_naming_tests.rs"]
mod tui_event_naming_tests;
