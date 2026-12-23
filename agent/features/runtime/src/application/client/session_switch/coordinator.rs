//! Main Session 切换协调者：持有切换协议的全部编排参与方，
//! 只开口协议方法、NEVER 暴露依赖转发访问器（#2025）。
//!
//! 平移自 context `application/main_session.rs` 的协议主体：行为语义
//! 等价（bind = shared permit，resume = exclusive permit，NEVER
//! shared→exclusive 升级），宿主归 runtime——resume 的发起、时序与回执
//! 本就在 runtime，编排参与方随协议携带。

use std::sync::{Arc, RwLock as StdRwLock};

use config::ports::{ConfigReader, ProjectConfigParticipant};
use context::session::CanonicalSession;
use context::MainContextFactory;
use context::SessionManagementError;
use context::SessionManagementPort;
use memory::api::{MemoryOpener, MemoryPort};
use project::{WorkspaceReader, WorkspaceWriter};
use share::config::domain::snapshot::ConfigSnapshot;
use share::session_types::ProjectIdentityData;
use task::TaskRestoreAccess;

use super::bound::BoundMainRun;
use super::gate::{SessionSwitchClosed, SessionSwitchGate};

/// 装配 [`SessionSwitchCoordinator`] 所需的全部跨 BC 参与方。
///
/// composition 注入各 BC port；协调者持有它们仅供切换协议内部使用。
pub struct SessionSwitchDependencies {
    pub workspace: project::Workspace,
    pub task_restore: Arc<dyn TaskRestoreAccess>,
    pub config_reader: Arc<dyn ConfigReader>,
    pub config_participant: Arc<dyn ProjectConfigParticipant>,
    pub memory_opener: Box<dyn MemoryOpener>,
    /// composition 注入的唯一 Session 管理 Port。协议只在 resume / metadata
    /// 更新时借用；Runtime 侧 Session 命令持同一 Arc。
    pub session_management: Arc<dyn SessionManagementPort>,
    pub context_factory: Arc<MainContextFactory>,
}

/// 带初始 committed 状态的完整装配入参（测试与 bootstrap 共用）。
pub struct SessionSwitchCoordinatorBuilder {
    pub workspace_read: Arc<dyn WorkspaceReader>,
    pub workspace_persist: Arc<dyn WorkspaceWriter>,
    pub task_restore: Arc<dyn TaskRestoreAccess>,
    pub config_reader: Arc<dyn ConfigReader>,
    pub config_participant: Arc<dyn ProjectConfigParticipant>,
    pub memory_opener: Box<dyn MemoryOpener>,
    pub session_management: Arc<dyn SessionManagementPort>,
    pub initial_session: CanonicalSession,
    pub initial_memory: Arc<dyn MemoryPort>,
    pub context_factory: Arc<MainContextFactory>,
}

/// Main Session 切换协调者。
///
/// 职责边界：`gate` + committed 四元组（session / memory / context /
/// config snapshot）的原子切换协议。config / workspace / task port 仅在
/// 协议内部使用（prepare / commit），NEVER 向外转发。
pub struct SessionSwitchCoordinator {
    pub(super) gate: SessionSwitchGate,
    pub(super) workspace_read: Arc<dyn WorkspaceReader>,
    pub(super) workspace_persist: Arc<dyn WorkspaceWriter>,
    pub(super) task_restore: Arc<dyn TaskRestoreAccess>,
    pub(super) config_reader: Arc<dyn ConfigReader>,
    pub(super) config_participant: Arc<dyn ProjectConfigParticipant>,
    pub(super) memory_opener: Box<dyn MemoryOpener>,
    pub(super) session_management: Arc<dyn SessionManagementPort>,
    pub(super) committed_session: Arc<StdRwLock<Arc<CanonicalSession>>>,
    pub(super) committed_memory: Arc<StdRwLock<Arc<dyn MemoryPort>>>,
    pub(super) pending_session_restart_revision:
        Arc<StdRwLock<Option<share::config::domain::snapshot::ConfigRevision>>>,
    pub(super) context: context::ContextPorts,
    pub(super) mutation_gate: Arc<context::session::SessionMutationGate>,
    // 本次恢复后，连续且仅修改 metadata 的已提交版本。None 表示尚未恢复过会话。
    // 读历史与修改元数据互斥，避免读窗口过程中连续提交使其版本过期。
    pub(super) history_revisions: Arc<tokio::sync::RwLock<Option<std::ops::RangeInclusive<u64>>>>,
}

impl SessionSwitchCoordinator {
    /// 从跨 BC 依赖与初始 committed 状态组装协调者。
    pub fn assemble(builder: SessionSwitchCoordinatorBuilder) -> Self {
        let committed_session = Arc::new(StdRwLock::new(Arc::new(builder.initial_session)));
        let committed_memory = Arc::new(StdRwLock::new(builder.initial_memory));
        let mutation_gate = Arc::new(context::session::SessionMutationGate::default());
        let context = builder.context_factory.build(
            Arc::clone(&committed_session),
            Arc::clone(&committed_memory),
            Arc::clone(&mutation_gate),
        );
        let pending_session_restart_revision = Arc::new(StdRwLock::new(None));
        Self {
            gate: SessionSwitchGate::new(),
            workspace_read: builder.workspace_read,
            workspace_persist: builder.workspace_persist,
            task_restore: builder.task_restore,
            config_reader: builder.config_reader,
            config_participant: builder.config_participant,
            memory_opener: builder.memory_opener,
            session_management: builder.session_management,
            committed_session,
            committed_memory,
            pending_session_restart_revision,
            context,
            mutation_gate,
            history_revisions: Arc::default(),
        }
    }

    /// 测试钩子：以注入的 ContextPorts（如记录型装饰器）替代 factory 产物组装。
    #[cfg(any(test, feature = "dev"))]
    pub fn assemble_with_ports(
        builder: SessionSwitchCoordinatorBuilder,
        context: context::ContextPorts,
    ) -> Self {
        let committed_session = Arc::new(StdRwLock::new(Arc::new(builder.initial_session)));
        let committed_memory = Arc::new(StdRwLock::new(builder.initial_memory));
        let mutation_gate = Arc::new(context::session::SessionMutationGate::default());
        let pending_session_restart_revision = Arc::new(StdRwLock::new(None));
        Self {
            gate: SessionSwitchGate::new(),
            workspace_read: builder.workspace_read,
            workspace_persist: builder.workspace_persist,
            task_restore: builder.task_restore,
            config_reader: builder.config_reader,
            config_participant: builder.config_participant,
            memory_opener: builder.memory_opener,
            session_management: builder.session_management,
            committed_session,
            committed_memory,
            pending_session_restart_revision,
            context,
            mutation_gate,
            history_revisions: Arc::default(),
        }
    }

    // ── 协议最小读取 ──

    /// 当前 committed canonical session（cheap Arc clone）。
    pub fn committed_session(&self) -> Arc<CanonicalSession> {
        Arc::clone(&self.committed_session.read().unwrap())
    }

    /// 会话当前 reasoning 档位控制（#2032）：metadata 的
    /// `reasoning_effort` 视为用户显式选择，缺省/非法回退模型默认档。
    /// bootstrap 投影与 run_launch 初始状态共用此单一语义。
    pub(crate) fn committed_reasoning_control(
        &self,
        model_default: share::reasoning::ReasoningLevel,
    ) -> crate::application::run::session_reasoning::SessionReasoningControl {
        crate::application::run::session_reasoning::SessionReasoningControl::restore(
            self.committed_session()
                .metadata
                .reasoning_effort
                .as_deref(),
            model_default,
        )
    }

    /// 当前 committed config snapshot（四元组读取，语义同 context 侧直读）。
    pub fn committed_config_snapshot(&self) -> ConfigSnapshot {
        self.config_reader.committed_snapshot()
    }

    /// 当前 committed Context port。
    pub fn committed_context(&self) -> &context::ContextPorts {
        &self.context
    }

    /// 当前 committed memory port。
    pub fn committed_memory(&self) -> Arc<dyn MemoryPort> {
        Arc::clone(&self.committed_memory.read().unwrap())
    }

    /// 协议内使用的项目身份（resume 按 project 加载 / 校验）。
    pub(crate) fn project_identity(&self) -> ProjectIdentityData {
        self.workspace_read.project_identity()
    }

    /// 标记需要重启会话以应用新 config revision。
    pub fn mark_session_restart_required(
        &self,
        revision: share::config::domain::snapshot::ConfigRevision,
    ) {
        *self.pending_session_restart_revision.write().unwrap() = Some(revision);
    }

    /// 读取待应用的重启 revision（无则 `None`）。
    pub fn pending_session_restart_revision(
        &self,
    ) -> Option<share::config::domain::snapshot::ConfigRevision> {
        *self.pending_session_restart_revision.read().unwrap()
    }

    // ── shared-permit 协议 ──

    /// 非阻塞取 shared permit：Run 创建（含 sub-run）准入尝试，
    /// 切换进行中返回 `Err`（对齐 context 侧 gate 语义）。
    pub fn try_acquire_shared(
        &self,
    ) -> Result<super::gate::OwnedSessionSharedPermit, super::gate::SessionSwitchInProgress> {
        self.gate.try_acquire_shared()
    }

    /// shared permit 内执行读取：idle 期磁盘 session 操作（如 `/session export`）
    /// 的最小 gate-aware 读路径，防止与 resume 竞态。
    pub async fn with_shared<F, R>(&self, f: F) -> Result<R, SessionSwitchClosed>
    where
        F: std::future::Future<Output = R>,
    {
        let _permit = self.gate.acquire_shared().await?;
        Ok(f.await)
    }

    /// 捕获 committed 四元组（session / memory / context / config snapshot）。
    ///
    /// 返回的 [`BoundMainRun`] 生命周期内持有 shared permit，阻塞
    /// resume（exclusive）直到所有绑定 drop；四个字段同一瞬间读取，
    /// 相互一致。
    pub async fn bind_run(&self) -> Result<BoundMainRun, SessionSwitchClosed> {
        let permit = self.gate.acquire_shared().await?;
        let session = self.committed_session();
        let memory = self.committed_memory();
        let config = self.config_reader.committed_snapshot();
        Ok(BoundMainRun::new(
            permit,
            session,
            self.context.clone(),
            memory,
            config,
        ))
    }

    pub(crate) async fn load_display_history(
        &self,
        request: &sdk::DisplayHistoryWindowRequest,
    ) -> Result<context::DisplayHistoryStepWindowData, SessionManagementError> {
        self.with_shared(async {
            let revisions = self.history_revisions.read().await;
            let current = self.committed_session();
            let revision = revisions
                .as_ref()
                .filter(|range| {
                    request.session_id == current.id
                        && *range.end() == current.revision
                        && range.contains(&request.generation_revision)
                })
                .map_or(request.generation_revision, |_| current.revision);
            self.session_management
                .load_display_history_steps(
                    &request.session_id,
                    &self.project_identity(),
                    revision,
                    &request.member_names,
                )
                .await
        })
        .await
        .map_err(|error| SessionManagementError::Resume(error.to_string()))?
    }

    // ── metadata 协议（mutation_gate 串行化）──

    /// 原子更新活跃会话 metadata（覆盖式：调用方读现值-改字段-回传整份）。
    ///
    /// `model` / `reasoning_effort` 由单字段提交路径维护。通用更新在
    /// `mutation_gate` 内以最新 committed 快照为准保留这两个字段，避免并发
    /// 改名使用旧快照覆盖会话级模型/档位选择。
    pub async fn update_active_session_metadata(
        &self,
        update: context::session::SessionMetadata,
    ) -> Result<(), SessionManagementError> {
        self.update_active_session_metadata_with(None, move |latest| {
            let mut merged = update;
            merged.model = latest.model.clone();
            merged.reasoning_effort = latest.reasoning_effort.clone();
            merged
        })
        .await
    }

    /// 原子更新活跃会话的单个 metadata 字段。
    ///
    /// `expected_session_id` 在 `mutation_gate` 内与当前 committed 会话比对，
    /// 防止切换竞态下跨会话更新。已有会话按门内最新 committed 快照只应用目标
    /// 字段变化，再落盘并同步 revision；未落盘的全新空会话只更新内存快照。
    pub(crate) async fn update_active_session_metadata_field(
        &self,
        expected_session_id: &str,
        apply: impl FnOnce(&mut context::session::SessionMetadata),
    ) -> Result<(), SessionManagementError> {
        let expected_session_id = expected_session_id.to_owned();
        self.update_active_session_metadata_with(Some(expected_session_id), move |latest| {
            let mut merged = latest.clone();
            apply(&mut merged);
            merged
        })
        .await
    }

    async fn update_active_session_metadata_with<F>(
        &self,
        expected_session_id: Option<String>,
        derive_metadata: F,
    ) -> Result<(), SessionManagementError>
    where
        F: FnOnce(&context::session::SessionMetadata) -> context::session::SessionMetadata,
    {
        let _mutation = self.mutation_gate.write().await;
        let before = self.committed_session();
        if let Some(expected_session_id) = expected_session_id.as_deref() {
            if before.id != expected_session_id {
                return Err(SessionManagementError::Storage(format!(
                    "目标会话不是当前活跃会话，拒绝 metadata 更新: target={expected_session_id}, active={}",
                    before.id
                )));
            }
        }
        let metadata = derive_metadata(&before.metadata);
        if metadata == before.metadata {
            return Ok(());
        }

        // 首次未落盘的全新空会话：只在 mutation_gate 内合并到 committed 内存，
        // 不创建空盘档、不增加 revision；首条输入提交时随会话一起持久化。
        let mut revisions = self.history_revisions.clone().write_owned().await;
        if revisions.is_none() && Self::is_empty_initial_session(&before) {
            let mut updated = (*before).clone();
            updated.metadata = metadata;
            *self
                .committed_session
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(updated);
            return Ok(());
        }

        let project = self.project_identity();

        // 提交任务持有许可直至发布。成功回执直接携带已提交版本，避免二次读取失败或跨代。
        let management = Arc::clone(&self.session_management);
        let committed = Arc::clone(&self.committed_session);
        tokio::spawn(async move {
            let _permit = _mutation;
            let mut merged = (*before).clone();
            Self::commit_metadata(management.as_ref(), &project, &mut merged, metadata).await?;
            if let Some(range) = revisions.as_mut() {
                // 中间出现过其他写入时，不跨越追加、压缩或清空形成的版本边界。
                let start = if *range.end() == before.revision {
                    *range.start()
                } else {
                    before.revision
                };
                *range = start..=merged.revision;
            }
            *committed
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(merged);
            Ok(())
        })
        .await
        .map_err(|error| {
            SessionManagementError::Storage(format!("会话元数据提交任务中断：{error}"))
        })?
    }

    /// 从写入回执更新活动快照，避免提交后的第二次读取引入跨代数据。
    pub(super) async fn commit_metadata(
        management: &dyn SessionManagementPort,
        project: &share::session_types::ProjectIdentityData,
        session: &mut CanonicalSession,
        metadata: context::session::SessionMetadata,
    ) -> Result<(), SessionManagementError> {
        let disk = management
            .update_metadata_for_project(&session.id, project, session.revision, metadata)
            .await?;
        if disk.id != session.id || Some(disk.revision) != session.revision.checked_add(1) {
            return Err(SessionManagementError::Storage(format!(
                "元数据提交回执不匹配：期望会话 {} 的版本 {} 后继，收到 {} 版本 {}",
                session.id, session.revision, disk.id, disk.revision
            )));
        }
        session.revision = disk.revision;
        session.updated_at = disk.updated_at;
        session.metadata = disk.metadata;
        Ok(())
    }

    fn is_empty_initial_session(session: &CanonicalSession) -> bool {
        session.revision == 0
            && session.chats.is_empty()
            && session.run_slices.is_empty()
            && session.committed_steps.is_empty()
            && session.compact.is_none()
            && session.skill_load_records.is_empty()
    }
}
