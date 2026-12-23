use async_trait::async_trait;

use share::session_types::ProjectIdentityData;

use crate::domain::session::{
    CanonicalSession, DisplayHistoryStepWindowData, SessionManagementError, SessionMetadata,
    SessionResumeLoad,
};

/// Context-owned Session identity management contract.
///
/// Composition supplies one implementation to both the runtime session-switch
/// coordinator and Runtime. Consumers never select Storage adapters or inspect blob protocol files.
#[async_trait]
pub trait SessionManagementPort: Send + Sync {
    /// Loads only a session whose persisted workspace has the current stable
    /// project identity. Git worktrees match by common-dir, non-git by root.
    async fn load_for_project(
        &self,
        id: &str,
        project: &ProjectIdentityData,
    ) -> Result<CanonicalSession, SessionManagementError>;

    /// 按 sub run session id 精确回查 canonical；不参与普通 session 枚举。
    async fn load_subrun_for_project(
        &self,
        id: &str,
        project: &ProjectIdentityData,
    ) -> Result<CanonicalSession, SessionManagementError> {
        let _ = (id, project);
        Err(SessionManagementError::NotFound(id.to_owned()))
    }

    async fn load_for_resume(
        &self,
        id: &str,
        project: &ProjectIdentityData,
    ) -> Result<SessionResumeLoad, SessionManagementError> {
        self.load_for_project(id, project)
            .await
            .map(|active_session| SessionResumeLoad {
                active_session,
                display_history: None,
            })
    }

    async fn load_display_history_steps(
        &self,
        id: &str,
        project: &ProjectIdentityData,
        generation_revision: u64,
        member_names: &[String],
    ) -> Result<DisplayHistoryStepWindowData, SessionManagementError> {
        let _ = (id, project, generation_revision, member_names);
        Err(SessionManagementError::Storage(
            "当前 Session 存储不支持按需 display history".to_string(),
        ))
    }

    /// Lists only sessions belonging to the supplied stable project identity.
    async fn list_for_project(
        &self,
        project: &ProjectIdentityData,
    ) -> Result<Vec<sdk::SessionItemList>, SessionManagementError>;

    /// Exports only a session belonging to the supplied stable project identity.
    async fn export_for_project(
        &self,
        id: &str,
        project: &ProjectIdentityData,
    ) -> Result<Vec<u8>, SessionManagementError>;

    /// Imports only a session whose persisted project identity matches the
    /// supplied current project.
    async fn import_for_project(
        &self,
        bytes: &[u8],
        project: &ProjectIdentityData,
    ) -> Result<sdk::SessionItemList, SessionManagementError>;

    /// Updates metadata only for a session belonging to the supplied stable
    /// project identity.
    ///
    /// `expected_revision` 必须等于最新读取的 `before.revision`；不匹配时返回
    /// `Storage` 且不落盘。成功时直接返回已经提交的完整快照，禁止回读。
    async fn update_metadata_for_project(
        &self,
        id: &str,
        project: &ProjectIdentityData,
        expected_revision: u64,
        update: SessionMetadata,
    ) -> Result<CanonicalSession, SessionManagementError>;

    /// Deletes only a session belonging to the supplied stable project identity.
    async fn delete_for_project(
        &self,
        id: &str,
        project: &ProjectIdentityData,
    ) -> Result<(), SessionManagementError>;
}

/// Sub run 存档上下文工厂端口。
///
/// Runtime 只依赖本端口：`None` 时 sub run 走 in-memory 上下文（现状），
/// `Some` 时由 context 侧构建带 canonical writer 的上下文，实现 sub 全程落盘。
pub trait SubRunContextFactoryPort: Send + Sync {
    fn build(
        &self,
        sub_session_id: &str,
        origin: &crate::adapters::SubRunOriginData,
        workspace: share::session_types::PersistedWorkspaceContext,
    ) -> crate::ports::context_port::ContextPorts;
}
