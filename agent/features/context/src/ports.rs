use share::ids::SessionId;

use async_trait::async_trait;

use crate::domain::{
    AcceptedInputAppendData, AcceptedInputError, CompactOutcome, CompactRequestData,
    ContextAppendData, ContextAppendError, ContextMessages, ContextPortError, ContextRequestData,
    SessionAppendReceiptData, SessionRevision, SystemBlock, ToolReceiptMutationData,
    ToolReceiptMutationError, ToolReceiptMutationReceiptData,
};

pub mod context_port;
pub mod session_management;
pub mod session_snapshot_store;
pub(crate) use crate::domain::PromptMaterializationError;
pub use context_port::{
    ContextAppendPort, ContextCompactPort, ContextPorts, ContextWindowPort, ReminderControlPort,
};
pub use session_management::{SessionManagementPort, SubRunContextFactoryPort};
pub(crate) use session_snapshot_store::{
    SessionGeneration, SessionSnapshotStore, SessionStoreError,
};

pub trait SessionDecoder: Send + Sync {
    fn decode(
        &self,
        bytes: &[u8],
    ) -> Result<crate::domain::session::DecodedSession, crate::domain::session::SessionCodecError>;
}

#[derive(Debug, Clone)]
pub(crate) struct SessionItem {
    pub revision: SessionRevision,
    pub messages: ContextMessages,
    pub structured_history: Option<crate::domain::session::SessionHistory>,
    pub active_summary: Option<String>,
}

pub(crate) use crate::domain::session::TaskNoticeCursor;

pub(crate) struct TaskNoticeView {
    pub cursor: TaskNoticeCursor,
    /// 净变化为空时可静默收敛该前缀，不产生消息。
    pub body: Option<String>,
}

#[async_trait]
pub(crate) trait SessionRepository: Send + Sync {
    async fn snapshot(&self, session_id: &SessionId) -> Result<SessionItem, String>;

    fn task_notice(
        &self,
        _request: &ContextRequestData,
        _revision: SessionRevision,
    ) -> Option<TaskNoticeView> {
        None
    }

    async fn append_with_task_notice(
        &self,
        append: &ContextAppendData,
        cursor: Option<TaskNoticeCursor>,
    ) -> Result<SessionAppendReceiptData, ContextAppendError> {
        if cursor.is_some() {
            return Err(ContextAppendError::Storage("会话不支持任务提醒确认".into()));
        }
        self.append_finalized(append).await
    }

    /// 会话当前提交修订号：Step 收口提交的 CAS 基准。
    ///
    /// 调用方持有的是构建窗口时的旧快照，而本 step 自身的 accepted-input 与
    /// 工具回执推进都会递增修订号；收口前取一次当前值，避免把自己的写入
    /// 误判成并发冲突。`None` 表示实现不向调用方暴露修订号。
    async fn current_revision(
        &self,
        _session_id: &SessionId,
    ) -> Result<Option<SessionRevision>, String> {
        Ok(None)
    }
    async fn append_accepted_input(
        &self,
        _append: &AcceptedInputAppendData,
    ) -> Result<SessionAppendReceiptData, AcceptedInputError> {
        Err(AcceptedInputError::Storage(
            "此 SessionRepository 未实现已接受输入持久化".to_string(),
        ))
    }
    async fn advance_tool_receipt(
        &self,
        _mutation: ToolReceiptMutationData,
    ) -> Result<ToolReceiptMutationReceiptData, ToolReceiptMutationError> {
        Err(ToolReceiptMutationError::Storage(
            "此 SessionRepository 未实现 Tool receipt 持久化".to_string(),
        ))
    }
    async fn step_receipts(
        &self,
        _session_id: &SessionId,
        _run_id: &sdk::RunId,
        _step_id: &sdk::RunStepId,
    ) -> Result<Vec<crate::domain::RunStepReceiptData>, ToolReceiptMutationError> {
        Err(ToolReceiptMutationError::Storage(
            "此 SessionRepository 未实现 Step receipt 查询".to_string(),
        ))
    }
    async fn compare_and_record_skill_load(
        &self,
        _mutation: tools::published::skill::SkillLoadMutation,
    ) -> Result<
        tools::published::skill::SkillLoadDecision,
        tools::published::skill::SkillLoadStateError,
    > {
        Err(tools::published::skill::SkillLoadStateError::Storage(
            "此 SessionRepository 未实现 Skill 加载状态持久化".to_string(),
        ))
    }
    async fn append_finalized(
        &self,
        append: &ContextAppendData,
    ) -> Result<SessionAppendReceiptData, ContextAppendError>;
    async fn commit_compaction(
        &self,
        request: &CompactRequestData,
    ) -> Result<CompactOutcome, ContextPortError>;
    async fn clear(&self, session_id: &SessionId) -> Result<(), ContextPortError>;
}

#[derive(Debug, Clone)]
pub(crate) struct PromptMaterialization {
    pub cacheable: Vec<SystemBlock>,
    pub uncached: Vec<SystemBlock>,
}

/// Context-owned 查询工厂：为每次 `materialize(request)` 从 request/config
/// 与 live Project `WorkspaceReader` 快照构造 `tools::published::skill::SkillQuery`。
pub trait SkillQueryFactory: Send + Sync {
    fn query(&self, request: &ContextRequestData) -> tools::published::skill::SkillQuery;
}

#[async_trait]
pub(crate) trait ContextPromptSource: Send + Sync {
    async fn materialize(
        &self,
        request: &ContextRequestData,
    ) -> Result<PromptMaterialization, PromptMaterializationError>;
}

#[derive(Debug, Clone)]
pub(crate) struct MemoryMaterialization {
    pub blocks: Vec<SystemBlock>,
    /// 内容派生 revision（记忆注入结果变更检测；单元测试断言其随命中内容变化，
    /// 生产读侧待接线——接线落地前放行 dead_code）。
    #[allow(dead_code)]
    pub revision: u64,
}

#[async_trait]
pub(crate) trait ContextMemorySource: Send + Sync {
    async fn materialize(
        &self,
        request: &ContextRequestData,
    ) -> Result<MemoryMaterialization, String>;
}
