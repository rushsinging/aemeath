//! Session 级 Workflow 协调上下文（#2160 D1 / Selecting）。
//!
//! 这是 Workflow BC 拥有的 Session 级协调状态，**不是** Context BC 的对话历史，
//! 也不进入 `SessionMetadata`——否则基础设施会反向依赖支撑域。
//!
//! 职责边界：
//! - 只回答「本 Session 现在能不能干活、必须先选哪张图」；
//! - 不持有 Workflow 状态本体（那在各聚合里）；
//! - 不驱动 Run 生命周期。
//!
//! 持久化形态由 `adapters::file_persistence` 的 Session 索引文件承载（旧文件缺字段
//! 时按 [`SessionWorkflowMode::Executing`] 兼容）。
//!
//! # 与 WorkflowStatus 的区别
//!
//! `SessionWorkflowMode` 是 Session 级协调状态，不是第六个 `WorkflowStatus`：
//! 同一时刻一个 Session 只有一个 mode，而 Session 可保存 0..n 个 Workflow。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::WorkflowStatus;

/// Session 级协调状态（设计文档 §2.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionWorkflowMode {
    /// 有 Active Workflow（或刚建图尚待激活），可以正常推进工作。
    #[default]
    Executing,
    /// 无 Active 但存在 Inactive 候选：必须先 `activate` 或 `create`。
    Selecting,
}

impl SessionWorkflowMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Executing => "executing",
            Self::Selecting => "selecting",
        }
    }
}

/// mode 变更原因（诊断与回执用，不参与状态机判定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionWorkflowModeReason {
    /// Session 启动 / resume 时没有任何候选，Runtime 会建最小图（D1）。
    NoCandidates,
    /// 有 Inactive 候选但无 Active，必须选择（Selecting 入口）。
    InactiveCandidates,
    /// 已激活某张图。
    Activated,
    /// 已新建图。
    Created,
    /// `/clear` 或显式 reset。
    Reset,
}

/// Session 级 Workflow 上下文：可见集合 + active 指针 + 协调状态。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorkflowContext {
    pub session_id: String,
    workflow_ids: BTreeSet<String>,
    /// 每个 Workflow 的最后已提交 revision；旧索引缺字段时按未知兼容。
    #[serde(default)]
    workflow_revisions: std::collections::BTreeMap<String, u64>,
    active_workflow_id: Option<String>,
    #[serde(default)]
    mode: SessionWorkflowMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode_reason: Option<SessionWorkflowModeReason>,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    updated_at: String,
    /// RRR4：项目标识；只读轨迹可见性按项目范围统一，Session 写权限不变。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_dir: Option<String>,
}

impl SessionWorkflowContext {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            workflow_ids: BTreeSet::new(),
            workflow_revisions: std::collections::BTreeMap::new(),
            active_workflow_id: None,
            mode: SessionWorkflowMode::Executing,
            mode_reason: None,
            revision: 0,
            updated_at: String::new(),
            project_dir: None,
        }
    }

    /// 反序列化后校正不变量：active 指针必须指向可见集合内的 id。
    ///
    /// 悬空指针视为损坏数据（fail-closed），由调用方转为 `PersistenceError::Corrupt`。
    pub fn validate(&self) -> Result<(), String> {
        if let Some(active) = &self.active_workflow_id {
            if !self.workflow_ids.contains(active) {
                return Err(format!(
                    "active_workflow_id {active} 不在 workflow_ids 集合内"
                ));
            }
        }
        Ok(())
    }

    pub fn project_dir(&self) -> Option<&str> {
        self.project_dir.as_deref()
    }

    pub fn set_project_dir(&mut self, project_dir: impl Into<String>) {
        let project_dir = project_dir.into();
        if !project_dir.trim().is_empty() {
            self.project_dir = Some(project_dir);
        }
    }

    pub fn mode(&self) -> SessionWorkflowMode {
        self.mode
    }

    pub fn mode_reason(&self) -> Option<SessionWorkflowModeReason> {
        self.mode_reason
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn workflow_ids(&self) -> &BTreeSet<String> {
        &self.workflow_ids
    }

    pub fn active_workflow_id(&self) -> Option<&str> {
        self.active_workflow_id.as_deref()
    }

    /// 是否应立即由 Runtime 建最小图（D1）：无 Active 且无任何可见实体。
    pub fn should_autostart_minimal_graph(&self) -> bool {
        self.active_workflow_id.is_none() && self.workflow_ids.is_empty()
    }

    /// 登记一个 Workflow 及其当前状态（create / 生命周期变更后调用）。
    pub fn register(&mut self, workflow_id: impl Into<String>, status: WorkflowStatus) {
        let workflow_id = workflow_id.into();
        self.register_visible(workflow_id.clone(), status);
        self.workflow_revisions.entry(workflow_id).or_insert(0);
    }

    /// 注册可见集合并记录该 Workflow 的已提交 revision。
    pub fn register_with_revision(
        &mut self,
        workflow_id: impl Into<String>,
        status: WorkflowStatus,
        revision: u64,
    ) {
        let workflow_id = workflow_id.into();
        self.register_visible(workflow_id.clone(), status);
        self.workflow_revisions.insert(workflow_id, revision);
    }

    /// 索引记录的已提交 revision；旧索引返回 None。
    pub fn workflow_revision(&self, workflow_id: &str) -> Option<u64> {
        self.workflow_revisions.get(workflow_id).copied()
    }

    /// 提交成功后推进索引 revision。
    pub fn set_workflow_revision(&mut self, workflow_id: &str, revision: u64) {
        if self.workflow_ids.contains(workflow_id) {
            self.workflow_revisions
                .insert(workflow_id.to_owned(), revision);
        }
    }

    fn register_visible(&mut self, workflow_id: String, status: WorkflowStatus) {
        self.workflow_ids.insert(workflow_id.clone());
        match status {
            WorkflowStatus::Active => self.active_workflow_id = Some(workflow_id),
            _ => {
                if self.active_workflow_id.as_deref() == Some(workflow_id.as_str()) {
                    self.active_workflow_id = None;
                }
            }
        }
    }

    /// 从可见集合移除（`/clear` 或统一清理后）。
    pub fn forget(&mut self, workflow_id: &str) {
        self.workflow_ids.remove(workflow_id);
        self.workflow_revisions.remove(workflow_id);
        if self.active_workflow_id.as_deref() == Some(workflow_id) {
            self.active_workflow_id = None;
        }
    }

    /// Selecting 的候选：可见集合中处于 Inactive 的 Workflow（按 id 升序）。
    ///
    /// `status_of` 由调用方提供（store 持有各聚合的真实状态）。
    pub fn candidates<F>(&self, status_of: F) -> Vec<String>
    where
        F: Fn(&str) -> Option<WorkflowStatus>,
    {
        self.workflow_ids
            .iter()
            .filter(|id| status_of(id) == Some(WorkflowStatus::Inactive))
            .cloned()
            .collect()
    }

    /// 以聚合真实状态为唯一真相源，重建可见集合、active 指针与 mode。
    ///
    /// 规则（设计文档 §2.2）：
    /// 1. 有 Active → `Executing`；
    /// 2. 无 Active 但存在 Inactive 候选 → `Selecting`；
    /// 3. 无 Active 且无候选 → `Executing`（待 D1 建图或用户操作）。
    ///
    /// 集合与指针整体重算而非增量维护，避免 `register` / `forget` 与聚合
    /// 状态漂移（active 指针悬空会让 `create` 误判冲突）。
    pub fn reconcile<I>(&mut self, statuses: I) -> SessionWorkflowMode
    where
        I: IntoIterator<Item = (String, WorkflowStatus)>,
    {
        let statuses: std::collections::BTreeMap<String, WorkflowStatus> =
            statuses.into_iter().collect();
        self.workflow_ids = statuses.keys().cloned().collect();
        self.active_workflow_id = statuses
            .iter()
            .find(|(_, status)| **status == WorkflowStatus::Active)
            .map(|(id, _)| id.clone());
        let next = if self.active_workflow_id.is_some() {
            (SessionWorkflowMode::Executing, None)
        } else {
            let has_candidates = statuses
                .values()
                .any(|status| *status == WorkflowStatus::Inactive);
            if has_candidates {
                (
                    SessionWorkflowMode::Selecting,
                    Some(SessionWorkflowModeReason::InactiveCandidates),
                )
            } else {
                (
                    SessionWorkflowMode::Executing,
                    Some(SessionWorkflowModeReason::NoCandidates),
                )
            }
        };
        self.apply_mode(next.0, next.1);
        self.mode
    }

    /// Selecting 退出：显式激活某张图。
    pub fn resolve_selecting(&mut self, workflow_id: impl Into<String>) {
        self.active_workflow_id = Some(workflow_id.into());
        self.apply_mode(
            SessionWorkflowMode::Executing,
            Some(SessionWorkflowModeReason::Activated),
        );
    }

    /// 新建图：登记并直接进入 Executing。
    pub fn on_created(&mut self, workflow_id: impl Into<String>) {
        let workflow_id = workflow_id.into();
        self.workflow_ids.insert(workflow_id.clone());
        self.active_workflow_id = Some(workflow_id);
        self.apply_mode(
            SessionWorkflowMode::Executing,
            Some(SessionWorkflowModeReason::Created),
        );
    }

    /// `/clear`：清空可见集合与 active 指针。
    pub fn reset(&mut self) {
        self.workflow_ids.clear();
        self.active_workflow_id = None;
        self.apply_mode(
            SessionWorkflowMode::Executing,
            Some(SessionWorkflowModeReason::Reset),
        );
    }

    fn apply_mode(&mut self, mode: SessionWorkflowMode, reason: Option<SessionWorkflowModeReason>) {
        if self.mode != mode {
            self.mode = mode;
            self.revision = self.revision.saturating_add(1);
        }
        self.mode_reason = reason;
    }
}

#[cfg(test)]
#[path = "session_context_tests.rs"]
mod tests;
