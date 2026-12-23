//! Main Session 切换协议实现：加载 → 4-BC prepare → 同步 commit → CAS。
//!
//! 平移自 context `application/main_session.rs::resume_prepared` 与
//! `adapters/session_resume.rs::resume_session`（#2025）：prepare 全部成功
//! 才 commit，任一失败 committed 四元组不动。

use std::sync::Arc;
use std::time::Instant;

use config::{PreparedProjectConfigData, ProjectConfigLocationData};
use context::session::{CanonicalSession, SessionRestore};
use context::SessionManagementError;
use memory::api::ProjectMemoryKey;
use project::same_project_identity;
use project::WorkspaceRestoreData;

use super::coordinator::SessionSwitchCoordinator;
use super::error::MainSessionError;
use crate::LOG_TARGET;

impl SessionSwitchCoordinator {
    /// resume 入口：加载 canonical session → 独占切换协议 → 组装 resume 视图。
    pub async fn resume_session(
        &self,
        session_id: &str,
    ) -> Result<context::session::SessionRestore, SessionManagementError> {
        self.resume_with_model(session_id, |_, _| Ok(((), None)))
            .await
            .map(|(view, ())| view)
    }

    /// 在目标会话和项目配置均已加载、尚未替换当前会话时准备模型。
    pub(crate) async fn resume_with_model<T>(
        &self,
        session_id: &str,
        prepare: impl FnOnce(
            Option<&str>,
            &share::config::domain::snapshot::ConfigSnapshot,
        ) -> Result<(T, Option<String>), String>,
    ) -> Result<(SessionRestore, T), SessionManagementError> {
        let started = Instant::now();
        let _exclusive = self.gate.acquire_owned_exclusive().await.map_err(|_| {
            SessionManagementError::Resume(MainSessionError::GateClosed.to_string())
        })?;
        let _mutation = self.mutation_gate.write().await;
        let project = self.project_identity();
        log::debug!(
            target: LOG_TARGET,
            "resume_lifecycle boundary=runtime_session_switch stage=session_load_started session_id={}",
            session_id
        );
        let loaded = self
            .session_management
            .load_for_resume(session_id, &project)
            .await?;
        let display_history = loaded.display_history;
        let session = loaded.active_session;
        if session.id != session_id
            || display_history.as_ref().is_some_and(|index| {
                index.session_id() != session_id || index.generation_revision() != session.revision
            })
        {
            return Err(SessionManagementError::Resume(
                "恢复会话身份或历史版本不匹配".into(),
            ));
        }
        log::debug!(
            target: LOG_TARGET,
            "resume_lifecycle boundary=runtime_session_switch stage=session_load_completed session_id={} committed_steps={} elapsed_ms={}",
            session_id,
            session.committed_steps.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        let model = self
            .resume_prepared(session, prepare)
            .await
            .map_err(|error| SessionManagementError::Resume(error.to_string()))?;
        let restore_started = Instant::now();
        let committed = self.committed_session();
        let restore = if display_history.is_some() {
            SessionRestore::active_from_canonical(&committed)
        } else {
            SessionRestore::from_canonical(&committed)
        };
        log::debug!(
            target: LOG_TARGET,
            "resume_lifecycle boundary=runtime_session_switch stage=restore_completed session_id={} display_index_steps={} legacy_steps={} active_messages={} elapsed_ms={} restore_ms={}",
            committed.id,
            display_history.as_ref().map_or(0, |index| index.steps().len()),
            restore.display_steps.len(),
            restore.active_messages.len(),
            started.elapsed().as_secs_f64() * 1000.0,
            restore_started.elapsed().as_secs_f64() * 1000.0
        );
        // 回执 = SessionRestore（恢复结果领域形态；对外视图由消费边界映射）。
        let restore = match display_history {
            Some(index) => restore.with_display_history(index.after_metadata_commit(&committed)),
            None => restore,
        };
        Ok((restore, model))
    }

    /// 独占区切换协议：先 prepare 全部参与方（Project → Config → Model → Memory →
    /// TaskData），全部成功后同步 commit；任一 prepare 失败保持旧状态。
    ///
    /// **禁止跨项目 resume**：持久化的 workspace 身份必须先匹配当前活跃
    /// 工作区身份。Git worktree 按 common-dir 匹配，非 git 项目按 canonical
    /// root 匹配。
    async fn resume_prepared<T>(
        &self,
        mut session: CanonicalSession,
        prepare: impl FnOnce(
            Option<&str>,
            &share::config::domain::snapshot::ConfigSnapshot,
        ) -> Result<(T, Option<String>), String>,
    ) -> Result<T, MainSessionError> {
        // ── 1. Project prepare ──
        // workspace 快照经提取方法取得；缺失（Missing/CapturedEmpty）无安全
        // 默认值，直接拒绝。worktree 根失效由 domain 侧降级到 initial_cwd
        // 并清空 worktree 栈，不再按错误文案做特判兜底。
        let workspace_dto = match session.workspace_snapshot() {
            Some(dto) => dto.clone(),
            None => return Err(MainSessionError::WorkspaceMissing),
        };
        let prepared_workspace: WorkspaceRestoreData =
            self.workspace_persist.prepare_restore(&workspace_dto)?;
        if let Some(origin) = prepared_workspace.downgraded_from() {
            // 降级事实落在日志与（后续会话保存时的）workspace 快照上：会话
            // 可从 initial_cwd 继续，是否重建 worktree 交给模型按需判断。
            log::warn!(
                target: LOG_TARGET,
                "workspace restore downgraded: session_id={} 原 workspace_root={origin} 已不可用，已回退 initial_cwd；重建 worktree 由模型判断",
                session.id
            );
        }

        let prepared_identity = prepared_workspace.project_identity().clone();
        let live_identity = self.workspace_read.project_identity();
        if !same_project_identity(&live_identity, &prepared_identity) {
            return Err(MainSessionError::ProjectMismatch);
        }

        // ── 2. Config prepare ──
        let config_location = self.build_config_location(&prepared_identity)?;
        let prepared_config: PreparedProjectConfigData = self
            .config_participant
            .prepare_for_project(&config_location)
            .await
            .map_err(MainSessionError::ConfigPrepare)?;

        let (model, model_key) = prepare(
            session.metadata.model.as_deref(),
            prepared_config.snapshot(),
        )
        .map_err(MainSessionError::SessionModel)?;

        // ── 3. Memory eager open ──
        let memory_key = ProjectMemoryKey::derive(
            &prepared_identity.initial_cwd,
            prepared_identity.git_common_dir.as_deref(),
        )?;
        let new_memory: Arc<dyn memory::api::MemoryPort> = self
            .memory_opener
            .open_memory(&memory_key, prepared_config.memory_config())
            .await?;

        // ── 4. TaskData prepare ──
        // Missing/CapturedEmpty 映射到清空语义，commit 时清掉陈旧任务。
        // 经 TaskRestoreAccess 窄 port（runtime 不直接持 Task 持久化类型）。
        let prepared_task = self
            .task_restore
            .prepare_session_restore(session.task_snapshot())
            .map_err(MainSessionError::TaskRestore)?;

        // 旧会话首次确定模型时，在全部参与方准备成功后保存。写入失败仍可保留原会话。
        if let Some(key) = model_key.filter(|key| session.metadata.model.as_ref() != Some(key)) {
            let mut metadata = session.metadata.clone();
            metadata.model = Some(key);
            Self::commit_metadata(
                self.session_management.as_ref(),
                &prepared_identity,
                &mut session,
                metadata,
            )
            .await
            .map_err(|error| MainSessionError::SessionModel(error.to_string()))?;
        }

        // 独占切换和 mutation 许可已阻止读历史和元数据提交，发布时重置旧版本范围。
        *self.history_revisions.write().await = Some(session.revision..=session.revision);

        // 所有可失败步骤已完成，发布准备好的工作区、任务、会话、记忆和配置。

        self.workspace_persist.commit_restore(prepared_workspace);
        self.task_restore.commit_session_restore(prepared_task);

        // 发布新的 committed Session + Memory。其它 shared permit 持有者被
        // exclusive permit 阻塞，此写无竞争。
        let session_arc = Arc::new(session);
        *self.committed_session.write().unwrap() = Arc::clone(&session_arc);
        *self.committed_memory.write().unwrap() = Arc::clone(&new_memory);

        // config commit 最后：commit_project 更新 ConfigReader 内部 watch，
        // 后续 bind_run 看到新 config。
        self.config_participant
            .commit_project(prepared_config)
            .await;
        *self.pending_session_restart_revision.write().unwrap() = None;

        Ok(model)
    }

    /// 从 prepared identity 推导 canonical project-config 位置。
    fn build_config_location(
        &self,
        identity: &share::session_types::ProjectIdentityData,
    ) -> Result<ProjectConfigLocationData, MainSessionError> {
        derive_config_location(identity)
    }
}

/// 从 [`share::session_types::ProjectIdentityData`] 推导 canonical
/// project-config 位置：search_root 取 identity 的 `initial_cwd`，
/// stable_identity 取 git 项目的 `git_common_dir`（非 git 取 `initial_cwd`），
/// 与 [`ProjectMemoryKey`] 的推导口径一致。
pub(super) fn derive_config_location(
    identity: &share::session_types::ProjectIdentityData,
) -> Result<ProjectConfigLocationData, MainSessionError> {
    let search_root = std::path::PathBuf::from(&identity.initial_cwd);
    let stable_identity: &[u8] = match identity.git_common_dir.as_deref() {
        Some(common) if !common.is_empty() => common.as_bytes(),
        _ => identity.initial_cwd.as_bytes(),
    };
    ProjectConfigLocationData::try_from_project_identity(search_root, stable_identity)
        .map_err(MainSessionError::ConfigLocation)
}
