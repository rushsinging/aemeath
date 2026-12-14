//! Workflow Tool 的领域命令 / 查询 / 结果类型（设计文档 §5.1–§5.6 的领域形态）。
//!
//! 协议 JSON 类型定义在 `tools` crate 的 domain types；本模块承载端口语义，
//! 由 adapter 负责双向映射。

use serde::{Deserialize, Serialize};

use super::{
    ActiveMode, EdgeDefinition, NodeDefinition, NodeId, NodeKind, NodeStatus, Role, WorkflowStatus,
};

/// evidence 引用的可解析定位（#2160 D4 / §15.9）。
///
/// 取代原先不可解析的 `fact_id`：指向 canonical 存档中的**某条消息**。
/// 四元组由 `workflow_fetch_trace` / 回查链路解析为具体成员与消息序号。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceLocator {
    /// `ses_` typed id。
    pub session_id: share::ids::SessionId,
    /// `run_` typed id（sub run 复用同一类型）。
    pub run_id: share::ids::RunId,
    /// `stp_` typed id。
    pub step_id: share::ids::RunStepId,
    /// 该 RunStep 成员内的消息序号（canonical 无 message id）。
    pub message_index: u32,
}

/// evidence 引用形态（设计文档 §5.7）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub locator: EvidenceLocator,
    pub kind: EvidenceKind,
}

/// 被引用事实的类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    ToolResult,
    SubAgentOutput,
    BackgroundTask,
    UserMessage,
}

/// 节点出口决定（设计文档 §3.2）。
///
/// 判别联合消除「字段是否存在」的隐式分支：select 只引用既有直接后继，
/// create 创建新节点并显式声明该节点的初始后继。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SuccessorDecision {
    Select {
        node_id: NodeId,
        reason: String,
    },
    Create {
        node: crate::domain::NodeDefinition,
        next_node_id: NodeId,
        reason: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum TaggedSuccessorDecision {
    Select {
        node_id: NodeId,
        reason: String,
    },
    Create {
        node: NodeDefinition,
        next_node_id: NodeId,
        reason: String,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SuccessorDecisionRepr {
    Tagged(TaggedSuccessorDecision),
    /// 旧快照只有 node_id/description/new_node；读取时统一归一为 select。
    Legacy {
        node_id: NodeId,
        description: String,
        #[serde(default)]
        new_node: Option<NodeDefinition>,
    },
}

impl<'de> Deserialize<'de> for SuccessorDecision {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(match SuccessorDecisionRepr::deserialize(deserializer)? {
            SuccessorDecisionRepr::Tagged(TaggedSuccessorDecision::Select { node_id, reason }) => {
                Self::Select { node_id, reason }
            }
            SuccessorDecisionRepr::Tagged(TaggedSuccessorDecision::Create {
                node,
                next_node_id,
                reason,
            }) => Self::Create {
                node,
                next_node_id,
                reason,
            },
            SuccessorDecisionRepr::Legacy {
                node_id,
                description,
                new_node,
            } => Self::Select {
                node_id: new_node.map(|node| node.node_id).unwrap_or(node_id),
                reason: description,
            },
        })
    }
}

impl SuccessorDecision {
    pub fn target_node_id(&self) -> &NodeId {
        match self {
            Self::Select { node_id, .. } => node_id,
            Self::Create { node, .. } => &node.node_id,
        }
    }

    pub fn reason(&self) -> &str {
        match self {
            Self::Select { reason, .. } | Self::Create { reason, .. } => reason,
        }
    }
}

/// Replan 的历史边界（设计文档 §3.6）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplanBoundary {
    pub trigger_node_id: NodeId,
    pub stopped_node_ids: Vec<NodeId>,
    pub frozen_fact_refs: Vec<EvidenceRef>,
}

/// continuation 的重入边；target 必须是既有 Pending 非 CompleteNode。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejoinEdge {
    pub from_node_id: NodeId,
    pub target_node_id: NodeId,
}

/// 尚未生效结构的重组声明。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PendingRewrites {
    #[serde(default)]
    pub update: Vec<PendingNodeUpdate>,
    #[serde(default)]
    pub remove: Vec<NodeId>,
}

/// 对既有 Pending Node 的字段更新；`None` 表示不改。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingNodeUpdate {
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<String>,
}

/// `workflow_create` 的领域命令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorkflowSpec {
    pub name: String,
    pub objective: String,
    pub root_node_id: NodeId,
    pub nodes: Vec<NodeDefinition>,
    pub edges: Vec<EdgeDefinition>,
}

/// `workflow_update` 的聚合生命周期动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleAction {
    Activate,
    Deactivate,
    Complete,
    Cancel,
    Fail,
    /// 追加可审计目标修订；必须携带用户答复 evidence。
    Revise,
}

/// `workflow_update` 的领域命令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateWorkflowCommand {
    pub workflow_id: String,
    pub action: LifecycleAction,
    /// complete / fail / cancel 必填；activate / deactivate 禁止。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<EvidenceRef>,
    /// revise 必填的新当前目标；其他动作禁止。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<String>,
    /// complete 必填：本次收口对应的当前目标 revision（初始为 0）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_revision: Option<u64>,
    /// cancel 可选：新 workflow 取代本图时由 create 回填。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
}

/// `workflow_update_node` 的节点动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeAction {
    /// 仅完成当前节点；即使是最小图，也不会隐式完成整个 workflow。
    Complete,
    /// 完成当前节点，并显式确认整个用户目标已完成（D2 简单出口）。
    CompleteWorkflow,
    /// 明确重做同一节点：推进 attempt、作废旧草稿，不触发 replan。
    /// 选择当前服务的 Active work 节点，不改变节点状态。
    Serve,
    Redispatch,
    Fail,
}

/// `workflow_update_node` 的领域命令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateNodeCommand {
    pub workflow_id: String,
    pub node_id: NodeId,
    pub action: NodeAction,
    pub conclusion: String,
    #[serde(default)]
    pub evidence_refs: Vec<EvidenceRef>,
    /// 非 CompleteNode 完成时必填、≥1；fail 与 CompleteNode 完成时禁止。
    #[serde(default)]
    pub successors: Vec<SuccessorDecision>,
    /// completion_scope=workflow 必填：收口对应的当前目标 revision。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_revision: Option<u64>,
    /// 本次节点产出取代的同图已完成旧节点；空表示不取代任何节点。
    #[serde(default)]
    pub supersedes: Vec<NodeId>,
}

/// `workflow_replan` 的领域命令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplanWorkflowCommand {
    pub workflow_id: String,
    pub boundary: ReplanBoundary,
    #[serde(default)]
    pub new_nodes: Vec<NodeDefinition>,
    #[serde(default)]
    pub new_edges: Vec<EdgeDefinition>,
    pub entry_node_ids: Vec<NodeId>,
    pub rejoin_edges: Vec<RejoinEdge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_rewrites: Option<PendingRewrites>,
}

/// `workflow_list` 的查询。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWorkflowsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<WorkflowStatus>,
    pub limit: usize,
    pub offset: usize,
}

/// `workflow_query` 的查询。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryWorkflowQuery {
    pub workflow_id: String,
    pub include_facts: bool,
}

/// 节点计数摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NodeSummaryCounts {
    pub pending: usize,
    pub active: usize,
    pub completed: usize,
    pub failed: usize,
    pub stopped: usize,
}

/// `workflow_list` 的单项摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowSummaryData {
    pub workflow_id: String,
    pub name: String,
    pub status: WorkflowStatus,
    pub active_mode: Option<ActiveMode>,
    /// Inactive 时可能为 `Some(Replanning)`；其余状态为 `None`。
    pub pending_mode: Option<ActiveMode>,
    pub node_summary: NodeSummaryCounts,
    pub updated_at: String,
}

/// `workflow_list` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWorkflowsData {
    pub workflows: Vec<WorkflowSummaryData>,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
}

/// 节点视图（含结论与出口）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeViewData {
    pub node_id: NodeId,
    pub kind: NodeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    pub status: NodeStatus,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<EvidenceRef>,
    #[serde(default)]
    pub successors: Vec<SuccessorDecision>,
}

/// 可引用执行事实的摘要（由 Runtime 提供，Workflow 只透传）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactSummaryData {
    pub locator: EvidenceLocator,
    pub kind: EvidenceKind,
    pub source: String,
    #[serde(default)]
    pub related_node_ids: Vec<NodeId>,
    pub at: String,
}

/// Kernel 计算的当前合法操作提示（不构成授权）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllowedAction {
    Activate,
    Deactivate,
    Complete,
    Cancel,
    Fail,
    Revise,
    Replan,
    NodeComplete,
    NodeFail,
}

/// `workflow_query` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDetailData {
    pub workflow_id: String,
    pub name: String,
    pub objective: String,
    pub objective_revision: u64,
    #[serde(default)]
    pub objective_revisions: Vec<crate::domain::ObjectiveRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<crate::domain::ObjectiveResolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_objective: Option<crate::domain::InheritedObjective>,
    pub status: WorkflowStatus,
    pub active_mode: Option<ActiveMode>,
    pub pending_mode: Option<ActiveMode>,
    pub root_node_id: NodeId,
    pub complete_node_id: NodeId,
    pub nodes: Vec<NodeViewData>,
    pub edges: Vec<EdgeDefinition>,
    #[serde(default)]
    pub facts: Vec<FactSummaryData>,
    pub allowed_actions: Vec<AllowedAction>,
}

/// 生命周期操作的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleResultData {
    pub workflow_id: String,
    pub status: WorkflowStatus,
    pub objective_revision: u64,
    pub active_mode: Option<ActiveMode>,
    pub pending_mode: Option<ActiveMode>,
}

/// 节点更新的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeUpdateResultData {
    pub workflow_id: String,
    pub node_id: NodeId,
    pub node_status: NodeStatus,
    pub status: WorkflowStatus,
    pub active_mode: Option<ActiveMode>,
    #[serde(default)]
    pub activated_node_ids: Vec<NodeId>,
    #[serde(default)]
    pub stopped_node_ids: Vec<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replan_boundary: Option<ReplanBoundary>,
}

/// Replan 的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplanResultData {
    pub workflow_id: String,
    pub status: WorkflowStatus,
    pub active_mode: Option<ActiveMode>,
    #[serde(default)]
    pub activated_node_ids: Vec<NodeId>,
    #[serde(default)]
    pub applied_node_ids: Vec<NodeId>,
    #[serde(default)]
    pub retired_pending_node_ids: Vec<NodeId>,
}
