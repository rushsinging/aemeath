use sdk::ids::{ChatId, ChatRunId, ToolCallId};
use share::message::Message;
use share::reasoning::ReasoningLevel;
use share::session_types::PersistedWorkspaceContext;
use std::future::Future;
use std::pin::Pin;
use tools::ImageData;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeRunContext {
    pub chat_id: ChatId,
    pub run_id: ChatRunId,
}

impl RuntimeRunContext {
    pub fn new(chat_id: ChatId, run_id: ChatRunId) -> Self {
        Self { chat_id, run_id }
    }
}

pub type EventFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeToolCallStatus {
    PendingArgs,
    Ready,
    Running,
}

/// Compact 进度阶段（re-export from context crate）。

#[derive(Debug, Clone)]
pub struct RuntimeResumedSessionStep {
    pub run_id: String,
    pub step_id: String,
    pub message_segments: Vec<std::sync::Arc<[Message]>>,
    pub agent_sub_sessions: std::collections::BTreeMap<String, String>,
    pub finalize_cause: Option<context::FinalizeCause>,
    pub duration_ms: Option<u64>,
}

#[derive(Debug)]
pub enum RuntimeActivityEvent {
    Snapshot(sdk::ActivitySnapshotView),
}

#[derive(Debug)]
pub enum RuntimeStreamEvent {
    AssistantTextDelta {
        context: RuntimeRunContext,
        delta: String,
    },
    ThinkingDelta {
        context: RuntimeRunContext,
        delta: String,
    },
    BlockComplete {
        context: RuntimeRunContext,
        text: String,
    },
    ToolCallStarted {
        context: RuntimeRunContext,
        id: ToolCallId,
        provider_id: Option<String>,
        name: String,
        index: usize,
    },
    ToolCallArgumentsDelta {
        context: RuntimeRunContext,
        id: ToolCallId,
        provider_id: Option<String>,
        name: String,
        index: usize,
        delta: String,
    },
    ToolCallStateChanged {
        context: RuntimeRunContext,
        id: ToolCallId,
        provider_id: Option<String>,
        name: String,
        index: usize,
        arguments: Option<serde_json::Value>,
        status: RuntimeToolCallStatus,
    },
    ToolResult {
        context: RuntimeRunContext,
        id: ToolCallId,
        provider_id: String,
        tool_name: String,
        output: String,
        content: serde_json::Value,
        is_error: bool,
        images: Vec<ImageData>,
        /// supervisor 测量的工具执行耗时（毫秒）；非 supervisor 路径
        /// （policy denied / guard blocked / cancelled）为 None（#1666）。
        duration_ms: Option<u64>,
    },
    SystemMessage(String),
    ModelInvocationRetrying {
        context: RuntimeRunContext,
        attempt: u32,
        delay: std::time::Duration,
    },
    Usage {
        input: u32,
        output: u32,
        last_input: u32,
        elapsed_secs: f64,
    },
    MicrocompactCompleted {
        messages: Vec<Message>,
        cleared_count: usize,
    },
    SessionMessageStateChanged {
        message_count: usize,
        revision: u64,
    },
    /// Hook 用户可见 typed notice；与活动观测及消息状态同步职责分离。
    HookNotice(share::message::HookNotice),
    ApiError {
        messages: Vec<Message>,
        error: String,
    },
    CompactOperationRolledBack {
        messages: Vec<Message>,
    },
    CompactOperationCompleted {
        messages: Vec<Message>,
        notice: String,
    },
    TurnStarted {
        messages: Vec<Message>,
    },
    /// 用户输入被 gate 接纳（idle 直发或 batch drain）。
    /// items = 本批接纳的消息（InputId + 派生 Message）；
    /// queued = gate 处理后仍留在 buffer 中的排队消息快照（一般空，batch drain 时可能有剩余）。
    /// TUI 用 items 清占位/渲染正式消息，用 queued 重渲染 queue 区域。
    UserMessagesAdopted {
        items: Vec<(sdk::InputId, Message)>,
        queued: Vec<(sdk::InputId, Message)>,
    },
    /// busy 阶段收到新输入并存入 runtime 内部 buffer 后的确认。
    /// queued = 当前 buffer 全量快照。TUI 据此全量重渲染 queue 区域。
    UserMessagesQueued {
        queued: Vec<(sdk::InputId, Message)>,
    },
    /// loop 执行 reset 清理（messages + pending）后发出，通知 TUI 同步清镜像。
    SessionReset,
    /// 批量撤回 pending 输入（#391 S3）。
    ///
    /// texts 为被撤回输入的文本：用户消息原文 + 排队控制命令的展示文本
    /// （#1816 撤回语义覆盖所有待处理输入）。TUI 收到后清全部占位并
    /// `texts.join("\n")` 还原输入框，用户可编辑后重新提交。
    UserMessagesWithdrawn {
        texts: Vec<String>,
    },
    /// 控制类命令队列的全量快照（#1816）。
    ///
    /// queued 为 `(入队序号, 展示文本)`：序号是跨「消息队列 / 命令队列」的
    /// 全局排序依据（UUIDv7 单调），文本由 `ChatInputEvent::queue_display_text`
    /// 单点派生。入队、重新排队与消费后各发一次，UI 整列重渲染。
    ControlCommandsQueued {
        queued: Vec<(sdk::InputId, String)>,
    },
    Done {
        context: RuntimeRunContext,
    },
    DoneWithDuration {
        context: RuntimeRunContext,
        duration: std::time::Duration,
    },
    RunStarted {
        run_id: sdk::RunId,
        parent_run_id: Option<sdk::RunId>,
    },
    Cancelled {
        context: RuntimeRunContext,
        duration: std::time::Duration,
    },
    LiveTps(f64),
    RunChanged(usize),
    InteractionRequested {
        request: sdk::InteractionRequest,
    },
    /// 工具 stdout 流式输出增量（如 Bash 长输出命令）。
    ToolOutputDelta {
        context: RuntimeRunContext,
        tool_id: ToolCallId,
        delta: String,
    },
    SubRunStarted(tools::published::sub_run::SubRunStartedEvent),
    SubRunActivity(tools::published::sub_run::SubRunActivityEvent),
    SkillsUpdated {
        snapshot: tools::published::skill::SkillCatalogSnapshot,
    },
    WorkingDirectoryChanged {
        path_base: String,
        workspace_root: String,
        workspace: PersistedWorkspaceContext,
    },
    /// 配置/指令/guidance 文件变更通知。
    ConfigReloaded {
        changed_keys: Vec<String>,
        view: sdk::ConfigView,
    },

    /// 模型切换完成通知（#567）。runtime idle 分支解析 selection 构建 client 后回传结果。
    ModelSwitched {
        result: sdk::ModelSwitchResult,
    },
    /// Reasoning 档位调节完成通知（#497 / #2032）。runtime idle 分支执行 set_thinking 后回传结果。
    /// `requested` 是用户请求档位；`effective` 是 clamp 到模型能力上限后的映射档位。
    ThinkingChanged {
        enabled: bool,
        requested: ReasoningLevel,
        effective: ReasoningLevel,
    },
    /// 上下文估算完成通知（#497）。runtime idle 分支执行 estimate 后回传结果。
    ContextEstimated {
        estimate: sdk::ContextEstimate,
        message_count: usize,
    },
    /// 查询命令执行完成，返回纯文本结果（#497）。
    CommandResultText {
        text: String,
        is_error: bool,
    },
    /// 会话恢复完成通知（#497）。
    SessionResumed {
        steps: Vec<RuntimeResumedSessionStep>,
        display_history: Option<context::api::DisplayHistoryStepIndexData>,
        session_id: String,
        created_at: u64,
        compacted: bool,
    },
    /// 会话恢复失败（#636 D2）。区分 not_found / corrupt / io，前端展示对应错误。
    SessionResumeFailed {
        kind: sdk::SessionResumeFailureKind,
        id: String,
        message: String,
    },
    /// Reflection 历史安全视图回传（#899）。
    ReflectionHistory {
        records: Vec<sdk::ReflectionHistoryView>,
    },
    /// #567：模型列表回传。
    ModelList {
        models: Vec<sdk::ModelSummary>,
    },
    /// #567：会话列表回传。
    SessionList {
        sessions: Vec<sdk::SessionItemList>,
    },
    /// #567：项目上下文回传。
    ProjectInfo {
        project: sdk::ProjectContext,
    },
    TaskStateChanged {
        state: Box<sdk::TaskStateView>,
    },
    RuntimeStatusChanged {
        status: Box<sdk::RuntimeStatusView>,
    },
    /// #252：后台进程活动数变化（spinner 显示）。
    BackgroundProcessCountChanged {
        active: usize,
    },
    /// Reflect 异步进行中标志（TUI status line）。
    ReflectionActiveChanged {
        active: bool,
    },
}

pub trait ChatEventSink: Clone + Send + Sync + 'static {
    fn send_event<'a>(&'a self, event: RuntimeStreamEvent) -> EventFuture<'a>;

    fn try_send_event(&self, event: RuntimeStreamEvent);

    fn send_activity_event(&self, _event: RuntimeActivityEvent) {}

    fn send_lifecycle_event<'a>(
        &'a self,
        _event: crate::domain::agent_run::RuntimeLifecycleEvent,
    ) -> EventFuture<'a> {
        Box::pin(async {})
    }
}

trait DynChatEventSink: Send + Sync {
    fn send_event<'a>(&'a self, event: RuntimeStreamEvent) -> EventFuture<'a>;
    fn try_send_event(&self, event: RuntimeStreamEvent);
    fn send_activity_event(&self, event: RuntimeActivityEvent);
    fn send_lifecycle_event<'a>(
        &'a self,
        event: crate::domain::agent_run::RuntimeLifecycleEvent,
    ) -> EventFuture<'a>;
}

impl<S> DynChatEventSink for S
where
    S: ChatEventSink,
{
    fn send_event<'a>(&'a self, event: RuntimeStreamEvent) -> EventFuture<'a> {
        ChatEventSink::send_event(self, event)
    }

    fn try_send_event(&self, event: RuntimeStreamEvent) {
        ChatEventSink::try_send_event(self, event);
    }

    fn send_activity_event(&self, event: RuntimeActivityEvent) {
        ChatEventSink::send_activity_event(self, event);
    }

    fn send_lifecycle_event<'a>(
        &'a self,
        event: crate::domain::agent_run::RuntimeLifecycleEvent,
    ) -> EventFuture<'a> {
        ChatEventSink::send_lifecycle_event(self, event)
    }
}

#[derive(Clone)]
pub struct ChatEventSinkHandle {
    inner: std::sync::Arc<dyn DynChatEventSink>,
    message_state_revision: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl ChatEventSinkHandle {
    pub fn new<S>(sink: S) -> Self
    where
        S: ChatEventSink,
    {
        Self {
            inner: std::sync::Arc::new(sink),
            message_state_revision: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    pub async fn send_message_state_changed(&self, message_count: usize) {
        let revision = self
            .message_state_revision
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1);
        ChatEventSink::send_event(
            self,
            RuntimeStreamEvent::SessionMessageStateChanged {
                message_count,
                revision,
            },
        )
        .await;
    }
}

impl ChatEventSink for ChatEventSinkHandle {
    fn send_event<'a>(&'a self, event: RuntimeStreamEvent) -> EventFuture<'a> {
        self.inner.send_event(event)
    }

    fn try_send_event(&self, event: RuntimeStreamEvent) {
        self.inner.try_send_event(event);
    }

    fn send_activity_event(&self, event: RuntimeActivityEvent) {
        self.inner.send_activity_event(event);
    }

    fn send_lifecycle_event<'a>(
        &'a self,
        event: crate::domain::agent_run::RuntimeLifecycleEvent,
    ) -> EventFuture<'a> {
        self.inner.send_lifecycle_event(event)
    }
}

#[cfg(test)]
#[path = "events_naming_tests.rs"]
mod events_naming_tests;
