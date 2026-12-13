//! Context：会话上下文的编排、持久化与压缩决策。
//!
//! # Published Language（四类语法，#1707 收敛·两阶段）
//!
//! | 组 | 实体 |
//! |---|---|
//! | 工厂 | `wire_isolated_context{_with_skill,_with_workspace_skills}`（isolated_context 家族）；Main Session 协调（resume 原子协议）已迁 runtime `SessionSwitchCoordinator`（#2025） |
//! | 角色和职能 | `ContextPort`（+context_port 模块 glob 面）、`SessionManagementPort`、适配器实现体（composition 装配面）；Main Session 协调已迁 runtime `SessionSwitchCoordinator`（#2025） |
//! | 数据和生命周期 | 36 个 Data（ContextRequest/StepReceipt/Compact*/ToolReceipt*/Session 展示类）；session 持久化内核（SessionCodec/Generation 族等）已内部化 pub(crate) |
//! | Error | SessionManagementError/ContextPortError/ContextAppendError/AcceptedInputError（活跃 match 保留）；MainSessionError 内部化（wire 出口统一 SdkError） |
//!
//! 实测修正（调研"零消费 65"口径错误——真死仅 2）：52 符号内部化后经
//! 编译器/测试暴露真消费 16 处恢复 pub（glob 链 11 + 签名载荷 5）；
//! 集成测试 20 文件（9782 行）搬 src/integration_tests/。
//! 按 docs/design/03-engineering/05-published-language.md SOP。

/// Context Management crate — 对话历史容器、上下文压缩、token 预算、提示组装、记忆注入。
///
/// 设计文档：`docs/design/02-modules/context-management/README.md`
mod constants;
pub(crate) use constants::LOG_TARGET;

mod adapters;
// 契约测试经 crate 根消费（canonical_session_repository / isolated_context_with_skill）。
#[cfg(test)]
// 测试编译下部分导入仅特定 test target 使用，显式标注未用豁免。
#[allow(unused_imports)]
pub(crate) use adapters::capture_session_lifecycle;
mod application;
mod domain;
mod ports;

#[cfg(test)]
pub(crate) use adapters::wire_isolated_context_with_skill;
pub use adapters::{
    wire_isolated_context, wire_isolated_context_with_workspace_skills, wire_session_management,
};
pub use adapters::{
    MainContextFactory, NoOpCanonicalSessionWriter, SubRunContextFactory, SubRunOriginData,
};
pub use domain::reminder::{
    render_invocation_reminder_body, CompactBehavior, InjectBehavior, RefreshTrigger,
    ReminderDedup, ReminderEnqueue, ReminderEventSource, ReminderFactData, ReminderFactLifetime,
    ReminderKind, ReminderPlacement, ReminderPolicy, ReminderPriority, ReminderSnapshot,
};
pub use domain::session::{
    DisplayHistoryStepIndexData, DisplayHistoryStepWindowData, SessionManagementError,
    SessionRestoreStepData,
};
pub use ports::SessionManagementPort;
pub use ports::SubRunContextFactoryPort;

// 窄 façade根导出（#1022 收口：内部层 mod 私有，跨 BC 消费只经 crate 根与语义模块）
#[cfg(test)]
pub(crate) use adapters::{
    decode_session, skill_prompt_budget, AtomicBlobSessionStore, CanonicalSessionRepository,
    CanonicalSessionWriter, CommittedMemoryRetrieveAdapter, DatasetSessionReader,
    InMemorySessionRepository, LegacySessionDecoder, NoOpContextMemorySource, SkillPromptSource,
};
pub use adapters::{
    DatasetCanonicalSessionWriter, DatasetSessionManagement, SessionPromptInputsData,
    SystemPromptAssembly, WorkspaceSkillQueryFactory,
};
#[cfg(test)]
pub(crate) use application::ContextApplicationService;
#[cfg(test)]
pub(crate) use application::{SessionLoadError, SessionPersistenceService};
pub use domain::session::CanonicalSession;
// #2160 §15.9：`workflow_fetch_trace` 需要按 (run, step) 定位 canonical 成员
// 并读取其已提交消息，故把存档视图类型的只读面提到生产导出。
#[cfg(test)]
pub(crate) use domain::session::{
    project_dir_segment, AcceptedInputRecord, ActiveCompactMarker, ChatSegment, RunStepCursor,
    SessionCodec, SessionCodecError, SessionCommitPlan, SessionGenerationCodec,
    SessionGenerationManifest, SessionGenerationWireError, CURRENT_SESSION_SCHEMA_VERSION,
};
pub use domain::session::{
    CommittedRunSlice, CommittedRunStep, FinalizedOutcomeRecord, SessionHistory,
};
#[cfg(test)]
pub(crate) use domain::ContextMessages;
pub use domain::{
    AcceptedInputAppendData, AcceptedInputError, CompactLlmBinding, ContextAppendData,
    SessionRevision, Urgency,
};
// #2160 D5：节点 summary 投影与 summaries 区本地合并（窗口视图侧能力）。
pub use domain::compact::node_summary::{
    is_node_summary, merge_oldest_summaries, summary_region_len, NodeSummaryData,
    NODE_SUMMARY_DIGEST_KIND, NODE_SUMMARY_KIND,
};
pub use domain::{
    BackgroundProcessCompletionStatus, BackgroundProcessReminderItemData, CompactOutcome,
    CompactRequestData, CompactTrigger, CompactionDecisionData, ContextAppendError,
    ContextPortError, ContextRequestData, ContextWindowData, DecisionReason, FinalizeCause,
    InvocationReminderData, Language, MemoryRecallEntryData, RunStepReceiptData,
    SessionAppendReceiptData, SubAgentPromptData, SubAgentWorkflowOwnershipData,
    TaskProgressReminderData, TaskProgressReminderItemData, TaskProgressStatus,
    ToolCallIdentityData, ToolOutcomeKindData, ToolReceiptMutationData, ToolReceiptMutationError,
    ToolReceiptMutationReceiptData, ToolTerminalReceiptData, WorkflowStateModeData,
};
pub use ports::{
    ContextAppendPort, ContextCompactPort, ContextPorts, ContextWindowPort, ReminderControlPort,
    WorkflowSummaryFn, WorkflowSummarySourcePort,
};
#[cfg(test)]
pub(crate) use ports::{
    ContextMemorySource, ContextPromptSource, MemoryMaterialization, PromptMaterialization,
    PromptMaterializationError, SessionGeneration, SessionItem, SessionRepository,
    SessionSnapshotStore, SessionStoreError, SkillQueryFactory,
};

pub mod api {
    pub use crate::domain::session::{DisplayHistoryStepIndexData, DisplayHistoryStepWindowData};
}

pub mod context_port {
    // 消费方（runtime::ports）显式转发集；新增消费先扩本列表。
    #[cfg(test)]
    pub(crate) use crate::domain::ContextMessage;
    pub use crate::domain::{
        AcceptedInputAppendData, AcceptedInputError, CompactOutcome, CompactRequestData,
        CompactTrigger, CompactionDecisionData, ContextAppendData, ContextAppendError,
        ContextPortError, ContextRequestData, ContextWindowData, DecisionReason, FinalizeCause,
        Language, RunStepReceiptData, SessionAppendReceiptData, SessionRevision, SystemBlock,
        TokenBudget, ToolOutcomeKindData, Urgency,
    };
    pub use crate::ports::{
        ContextAppendPort, ContextCompactPort, ContextPorts, ContextWindowPort,
        ReminderControlPort, WorkflowSummaryFn, WorkflowSummarySourcePort,
    };
}

pub mod tool_receipt {
    //! 工具回执的持久化细节类型：Context 内部账本与 Runtime 测试替身消费，
    //! 不属于跨 BC 稳定契约。
    pub use crate::domain::tool_receipt::{ToolCallReceiptData, ToolCallState};
}

pub mod compact {
    pub use crate::adapters::compact_summary::messages_selected_for_precompact_memory;
    // #2133 评测执行面：直接调用真实压缩管线（与生产同一实现，不走简化替身）。
    pub use crate::adapters::compact_summary::{compact_messages_with_llm, CompactTail};
    #[cfg(test)]
    pub(crate) use crate::domain::compact::{
        microcompact_exploration, snip_superseded_exploration, CheckpointSections,
        ContextReadCandidate, ContextReadRun, ContextReadStep, ContinuationCheckpoint,
        ContinuationStatus, ProtectedRunPolicy,
    };
    pub use crate::domain::compact::{
        CompactMetricsData, CompactProgressFn, CompactStageData, CompactWorkData,
    };
    #[cfg(test)]
    pub(crate) use crate::domain::token_budget::{estimate_tokens, summary_budget};
    pub use crate::domain::{estimate_messages_tokens, estimate_tool_schemas_tokens};
    pub use crate::domain::{CompactResult, CompactSkipReason, CompactSummaryQuality};
    pub use task::{
        CompactTaskBatchStatusData, CompactTaskItemData, CompactTaskSnapshotData,
        CompactTaskStatusData,
    };
}

pub mod guidance {
    pub use crate::adapters::prompt::{assess_guidance, init_guidance_dir};
    #[cfg(test)]
    pub(crate) use crate::adapters::prompt::{resolve_guidance, universal_execution_discipline};
}

pub mod session {
    pub use crate::domain::session::{
        new_session_id, CanonicalSession, SessionMetadata, SessionRestore, SessionResumeLoad,
    };
}

#[cfg(test)]
mod integration_tests {
    mod application_service_contract;
    mod application_service_failures;
    mod canonical_session_repository;
    mod context_port_contract;
    mod dataset_session_reader;
    mod dataset_session_writer;
    mod guidance_contract;
    mod in_memory_session_backing;
    mod injection_freeze;
    mod isolated_context_with_skill;
    mod session_envelope_codec;
    mod session_management_port_contract;
    mod session_persistence_service;
    mod session_recovery_scenarios;
    mod session_snapshot_store_contract;
    mod skill_prompt_pipeline;
    mod structured_context_candidate;
    mod subrun_persistence;
    mod tool_receipt_persistence_contract;
}
