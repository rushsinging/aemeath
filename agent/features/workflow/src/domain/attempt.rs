//! Attempt 一等领域模型（Workflow V2 · S1 / #2220）。
//!
//! `(workflow_id, node_id, attempt)` 是一次执行的唯一身份。草稿、main spans、
//! evidence、终态与历史都挂在 [`AttemptRecord`] 上；节点只保留业务结论与状态。

use serde::{Deserialize, Serialize};

use super::tool_data::EvidenceRef;
use super::trace::StepSpan;

/// 一次执行的生命周期状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptExecutionState {
    /// 已预留但尚未真正启动（启动准备失败可释放，不消耗业务执行）。
    #[default]
    Reserved,
    /// 子执行已启动并持有该 attempt。
    Running,
    /// 执行者已交回结果；不等于节点 Completed。
    Returned,
    /// 执行者失败返回。
    Failed,
    /// 执行者被取消。
    Cancelled,
    /// 被显式重派取代，历史保留。
    Abandoned,
}

impl AttemptExecutionState {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Reserved | Self::Running)
    }

    pub const fn accepts_evidence(self) -> bool {
        matches!(self, Self::Running | Self::Returned)
    }
}

/// 恢复判定：进程重启时对未收口 attempt 的事实结论。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptRecovery {
    /// 正常执行路径。
    #[default]
    Clean,
    /// 进程在执行中退出；外部副作用可能已发生，禁止自动重放。
    Interrupted,
}

/// 派发终态（由 runtime 映射 AgentRunTerminal）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptTerminal {
    Returned,
    Failed,
    Cancelled,
}

impl AttemptTerminal {
    pub const fn state(self) -> AttemptExecutionState {
        match self {
            Self::Returned => AttemptExecutionState::Returned,
            Self::Failed => AttemptExecutionState::Failed,
            Self::Cancelled => AttemptExecutionState::Cancelled,
        }
    }
}

/// 单次执行的完整记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AttemptRecord {
    pub attempt: u32,
    pub state: AttemptExecutionState,
    /// `None` = 尚未交回；`Some("")` = 已交回空结果。
    pub draft: Option<String>,
    pub main_spans: Vec<StepSpan>,
    pub evidence_refs: Vec<EvidenceRef>,
    #[serde(default)]
    pub recovery: AttemptRecovery,
}

impl Default for AttemptRecord {
    fn default() -> Self {
        Self {
            attempt: 0,
            state: AttemptExecutionState::Reserved,
            draft: None,
            main_spans: Vec::new(),
            evidence_refs: Vec::new(),
            recovery: AttemptRecovery::Clean,
        }
    }
}

impl AttemptRecord {
    pub fn new(attempt: u32) -> Self {
        Self {
            attempt,
            ..Self::default()
        }
    }
}
