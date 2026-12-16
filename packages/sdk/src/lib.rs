//! AgentClient SDK — CLI 与 Agent Runtime 之间的唯一通信契约。
//!
//! `packages/sdk` 只放 trait + 公共类型，零业务依赖。
//! 实现在 `agent/runtime`。

pub mod activity;
#[cfg(test)]
#[path = "activity_tests.rs"]
mod activity_tests;
pub mod bootstrap;
pub mod change_set;
pub mod chat;
mod chat_event;
mod chat_result;
mod chat_view;
pub mod client;
pub mod commands;
pub mod config_form;
pub mod config_view;
pub mod connect;
pub mod content;
pub mod error;
pub mod models;
pub mod project;
pub mod run;
pub mod session;
pub mod session_lock;

/// 会话恢复失败分类（#636 D2）。顶层 re-export 方便 runtime / CLI 直接引用。
pub use chat_event::{
    DisplayHistoryIndex, DisplayHistoryStepReference, DisplayHistoryWindow,
    DisplayHistoryWindowRequest, LocalResumedSessionStep, LocalSessionResumeBacking,
    SessionResumeFailureKind, SessionResumeViewData,
};
pub mod task;
pub mod tool_input;
pub mod tool_result;
pub mod tui;
pub mod types;
pub mod update;
pub mod wire;

pub mod ids;
pub mod interaction;
mod runtime_status;

pub use activity::{
    ActivityAudienceView, ActivityChangeKind, ActivityDetailView, ActivityId, ActivityKindView,
    ActivitySnapshotView, ActivitySourceView, ActivityStateView, ActivityTimingView, ActivityView,
    CompactStageView, CompactWorkView, HookPointView, InteractionKindView, ModelStreamStateView,
    RunPhaseKindView, RunPurposeView,
};
pub use bootstrap::{ChatBootstrapArgs, LoggingOutputMode, NativeStderrMode};
pub use change_set::ChangeSet;
pub use chat::{
    AgentProgressEventView, AgentProgressKindView, AgentToolCallProgressView, ChatEvent,
    ChatEventContext, ChatInput, ChatInputEvent, ChatInputImage, ChatRequest, ChatResult,
    ChatStream, MemoryCategoryView, MemoryLayerView, MemorySuggestionView, OptionItem,
    ReflectionApplyStatusView, ReflectionErrorCategoryView, ReflectionHistoryView,
    ReflectionStatusView, ReflectionTokenUsageView, ReflectionTriggerView, ResumedSessionStep,
    ResumedStepFinalizeCause, RunStatusView, RunTimingView, SkillRequest, SubRunActivityEventView,
    SubRunActivityKindView, SubRunHistoryMessageView, SubRunHistoryView, SubRunIdentityView,
    SubRunStartedEventView, SubRunTerminalOutcomeView, ThinkingRequest, ToolCallStatusView,
    ToolProgressEventView, ToolResultImage, WorkspaceContextView, WorkspaceStackEntryView,
};
pub use client::{
    AgentClient, ConfigFormClient, ConnectClient, DisplayHistoryQuery, RunControlClient,
};
pub use commands::{
    ApplicationControlCommand, ApplicationControlTarget, CommandArgumentSchema, CommandCatalogPort,
    CommandCompletion, CommandDescriptor, CommandMechanism, CommandName, CommandParseError,
    CommandRoute, CommandRouterPort, CommandTarget, ContextEstimate, ModelSwitchResult,
    ParsedArguments, ReasoningEffortMapping, SkillRequestCommand, SlashInput, SnapshotQueryCommand,
    SnapshotQueryTarget,
};
pub use config_form::{
    ConfigFormAction, ConfigFormActionId, ConfigFormActionStyle, ConfigFormBusy,
    ConfigFormErrorKind, ConfigFormErrorView, ConfigFormField, ConfigFormFieldError,
    ConfigFormFieldId, ConfigFormFieldType, ConfigFormFieldValue, ConfigFormInvokeAction,
    ConfigFormOption, ConfigFormOptionId, ConfigFormOrigin, ConfigFormPage, ConfigFormPageError,
    ConfigFormPageId, ConfigFormRefreshPolicy, ConfigFormRevision, ConfigFormSessionId,
    ConfigFormStep, ConfigFormSubmitPage, ConfigFormTerminal, ConfigFormValue, ConfigFormView,
    ConfigFormWorkflowId,
};
pub use config_view::{
    ConfigApplicationScopeView, ConfigChangeCauseData, ConfigChangedEvent, ConfigFieldData,
    ConfigReloadedEvent, ConfigUpdateData, ConfigUpdateResult, ConfigView, ElementSpacingView,
    MarkdownSpacingModeView, MarkdownSpacingOverridesView, PermissionModeView,
};
pub use connect::{
    ConnectAvailableAction, ConnectCommand, ConnectDraftView, ConnectErrorKind, ConnectErrorView,
    ConnectExistingProviderView, ConnectModelDraftView, ConnectModelSpec, ConnectOrigin,
    ConnectOutcome, ConnectProbeErrorKind, ConnectProbeStatus, ConnectProviderOption,
    ConnectRecommendedModelOption, ConnectRevision, ConnectSessionId, ConnectStage, ConnectView,
};
pub use content::{ContentBlock, ImageSource};
pub use error::SdkError;
pub use ids::{
    new_typed_id, AgentId, ChatId, ChatRunId, IdParseError, InputId, InteractionRequestId,
    ModelInvocationId, RunId, RunStepId, SessionId, ToolCallId,
};
pub use interaction::{
    ApprovalDecision, InteractionCancelReason, InteractionCommandOutcome, InteractionReply,
    InteractionReplyError, InteractionRequest, InteractionRequestBody, RiskLevel,
    ToolApprovalPrompt, UserAnswer, UserQuestion,
};
pub use models::ModelSummary;
pub use project::ProjectContext;
pub use run::{
    CancelCurrentRunOutcome, CancelRunStepOutcome, ControlDeadline, RunStepCancellationTerminal,
    RunTerminationReason, TerminateRunOutcome,
};
pub use runtime_status::{ContextBudgetView, ContextDecisionSourceView, RuntimeStatusView};
pub use session::{
    ChatMessage, ChatMessageMetadata, ChatMessageSource, HookNoticeKindView, HookNoticeView,
    SessionItem, SessionItemList, SkillRequestMetadataView,
};
pub use share::message::ContentBlock as LocalResumeContentBlock;
pub use share::message::{
    HookNotice as LocalResumeHookNotice, HookNoticeKind as LocalResumeHookNoticeKind,
    Message as LocalResumeMessage, MessageSource as LocalResumeMessageSource,
    Role as LocalResumeRole,
};
/// Reasoning 深度枚举（#1616：CLI/TUI 状态栏展示经 SDK 转出，避免 cli 直依赖 share）。
pub use share::reasoning::ReasoningLevel;
pub use task::{
    TaskBatchStatusView, TaskBatchView, TaskItemStatusView, TaskItemView, TaskPriorityView,
    TaskStateView,
};
pub use tui::{
    classify_paste, resolve_local_image_path, ChatEventSink, ChatHandle, ChatInputEventPort,
    ClipboardImageView, InputEventFuture, InputEventOptFuture, MemoryConfigView, PasteKind,
    ReflectionConfigView, SkillSlashRouteView, SkillView, SkillsUpdatedEvent, TuiLaunchContext,
};
pub use types::{
    char_to_byte, format_tokens, ByteIdx, CharIdx, PermissionPrompt, StatusInfo, StrSlice,
    TaskState, TaskSummary,
};
pub use update::{UpdateResult, UpdateService, VersionCheck};
pub use utils::{slice_head, slice_tail};
