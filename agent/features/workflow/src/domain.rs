//! Workflow Graph 领域类型与 Kernel 校验（设计文档 §2、§3、§5.8）。
pub mod attempt;
pub mod kernel;
pub mod minimal_graph;
pub mod session_context;
pub mod snapshot;
pub mod tool_data;
pub mod tool_error;
pub mod trace;

pub use attempt::{AttemptExecutionState, AttemptRecord, AttemptRecovery, AttemptTerminal};
pub use kernel::Kernel;
pub use minimal_graph::minimal_plan_spec;
pub use session_context::{SessionWorkflowContext, SessionWorkflowMode, SessionWorkflowModeReason};
pub use trace::{AttemptState, NodeAttemptTrace, StepSpan, TraceEvent};

#[cfg(test)]
mod kernel_tests;

use serde::{Deserialize, Serialize};

/// 目标修订：原始 objective 不覆盖，修订作为可审计版本追加。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectiveRevision {
    pub revision: u64,
    pub text: String,
    pub reason: String,
    pub recorded_at: String,
}

/// 完成时绑定到哪个目标版本，避免用旧目标 summary 收口新目标。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectiveResolution {
    pub revision: u64,
    pub summary: String,
}

/// Workflow 聚合五状态（设计文档 §2.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStatus {
    Active,
    Inactive,
    Completed,
    Cancelled,
    Failed,
}

/// Active Workflow 的两种模式（设计文档 §2.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveMode {
    Executing,
    Replanning,
}

/// Node 类型三分类（设计文档 §3.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Work,
    Confirm,
    Complete,
}

/// Node 六状态；Skipped 表示本次执行未选择且已不可达的分支。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Pending,
    Active,
    Completed,
    Failed,
    Stopped,
    Skipped,
}

/// Node Role 六元封闭集合（设计文档 §3.5）。
///
/// 与可配置的 Sub-agent Role 保持独立；派发时只校验兼容类别，不绑定具体模型或实例。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Planner,
    Explorer,
    Architect,
    Implementer,
    Verifier,
    Reviewer,
}

impl Role {
    /// Node Role 唯一映射的 Sub-agent 配置 `role_name`。
    ///
    /// 两套 Role 保持独立：Node Role 决定职责与能力契约，Sub-agent Role 是其
    /// 唯一执行类别；同 role 的多个实例只代表不同模型，不扩展能力语义。
    pub fn subagent_role(self) -> Option<&'static str> {
        match self {
            Self::Planner => None,
            Self::Explorer => Some("explorer"),
            Self::Architect => Some("planner"),
            Self::Implementer => Some("coder"),
            Self::Verifier => Some("tester"),
            Self::Reviewer => Some("reviewer"),
        }
    }
}

/// Node 身份标识：shared typed id（`wnd_`，兼容 legacy UUIDv7）。
pub use share::ids::NodeId;

/// 节点定义（静态结构；运行状态由聚合持有，此处只描述定义）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDefinition {
    pub node_id: NodeId,
    pub kind: NodeKind,
    /// kind = work 时必填；confirm / complete 禁止。
    pub role: Option<Role>,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<String>,
}

/// 静态 Edge；不含业务条件，业务条件由 SuccessorDecision 承载（#2086 范围）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeDefinition {
    pub from_node_id: NodeId,
    pub to_node_id: NodeId,
}

/// 一次 `workflow_create` 提交的完整 DAG 提案（设计文档 §5.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub name: String,
    pub objective: String,
    pub root_node_id: NodeId,
    pub nodes: Vec<NodeDefinition>,
    pub edges: Vec<EdgeDefinition>,
}

/// Graph 结构不变量违规的细分原因（设计文档 §5.8 `GraphInvariantViolation` 附加上下文）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphInvariantReason {
    MissingNode,
    MultipleRoots,
    RootIsSpecialKind,
    MissingCompleteNode,
    MultipleCompleteNodes,
    CompleteNodeHasSuccessor,
    NodeWithoutSuccessor,
    UnreachableNode,
    NoPathToCompleteNode,
    CycleDetected,
    SelfLoop,
    RoleOnSpecialKind,
    WorkNodeMissingRole,
}

/// Kernel 结构校验错误；本层只产生 `GraphInvariantViolation` 语义。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("GraphInvariantViolation: {reason:?}")]
pub struct GraphError {
    pub reason: GraphInvariantReason,
    /// 违规对象（node id / edge 端点），供修复上下文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

pub use snapshot::{InheritedObjective, NodeSnapshotEntry, WorkflowSnapshotData};
pub use tool_data::{
    AllowedAction, CreateWorkflowSpec, EvidenceKind, EvidenceLocator, EvidenceRef, FactSummaryData,
    LifecycleAction, LifecycleResultData, ListWorkflowsData, ListWorkflowsQuery, NodeAction,
    NodeSummaryCounts, NodeUpdateResultData, NodeViewData, PendingNodeUpdate, PendingRewrites,
    QueryWorkflowQuery, RejoinEdge, ReplanBoundary, ReplanResultData, ReplanWorkflowCommand,
    SuccessorDecision, UpdateNodeCommand, UpdateWorkflowCommand, WorkflowDetailData,
    WorkflowSummaryData,
};
pub use tool_error::WorkflowToolError;
