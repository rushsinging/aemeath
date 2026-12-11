//! 协议类型 ↔ `workflow` 领域命令 / 结果的映射。

use crate::domain::types::workflow::{
    WorkflowCreateResult, WorkflowEdgeInput, WorkflowEdgeResult, WorkflowEvidenceRefInput,
    WorkflowFactSummaryResult, WorkflowListResult, WorkflowNewNodeInput, WorkflowNodeInput,
    WorkflowNodeUpdateResult, WorkflowNodeViewResult, WorkflowPendingRewritesInput,
    WorkflowQueryResult, WorkflowRejoinEdgeInput, WorkflowReplanBoundaryInput,
    WorkflowReplanResult, WorkflowRoleInput, WorkflowSuccessorInput, WorkflowSuccessorTargetInput,
    WorkflowSummaryResult, WorkflowUpdateResult,
};
use workflow::{
    ActiveMode, AllowedAction, EdgeDefinition, EvidenceKind, EvidenceRef, FactSummaryData,
    LifecycleResultData, ListWorkflowsData, NodeDefinition, NodeId, NodeKind, NodeStatus,
    NodeSummaryCounts, NodeUpdateResultData, NodeViewData, PendingNodeUpdate, PendingRewrites,
    RejoinEdge, ReplanBoundary, ReplanResultData, Role, SuccessorDecision, WorkflowDetailData,
    WorkflowStatus, WorkflowSummaryData, WorkflowToolError,
};

pub(super) fn status_label(status: WorkflowStatus) -> &'static str {
    match status {
        WorkflowStatus::Active => "active",
        WorkflowStatus::Inactive => "inactive",
        WorkflowStatus::Completed => "completed",
        WorkflowStatus::Cancelled => "cancelled",
        WorkflowStatus::Failed => "failed",
    }
}

pub(super) fn mode_label(mode: ActiveMode) -> &'static str {
    match mode {
        ActiveMode::Executing => "executing",
        ActiveMode::Replanning => "replanning",
    }
}

fn kind_label(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Work => "work",
        NodeKind::Confirm => "confirm",
        NodeKind::Complete => "complete",
    }
}

pub(super) fn node_status_label(status: NodeStatus) -> &'static str {
    match status {
        NodeStatus::Pending => "pending",
        NodeStatus::Active => "active",
        NodeStatus::Completed => "completed",
        NodeStatus::Failed => "failed",
        NodeStatus::Stopped => "stopped",
        NodeStatus::Skipped => "skipped",
    }
}

pub(super) fn role_label(role: Role) -> &'static str {
    match role {
        Role::Planner => "planner",
        Role::Explorer => "explorer",
        Role::Architect => "architect",
        Role::Implementer => "implementer",
        Role::Verifier => "verifier",
        Role::Reviewer => "reviewer",
    }
}

pub(super) fn role_from_input(role: WorkflowRoleInput) -> Role {
    match role {
        WorkflowRoleInput::Planner => Role::Planner,
        WorkflowRoleInput::Explorer => Role::Explorer,
        WorkflowRoleInput::Architect => Role::Architect,
        WorkflowRoleInput::Implementer => Role::Implementer,
        WorkflowRoleInput::Verifier => Role::Verifier,
        WorkflowRoleInput::Reviewer => Role::Reviewer,
    }
}

pub(super) fn allowed_action_label(action: AllowedAction) -> &'static str {
    match action {
        AllowedAction::Activate => "activate",
        AllowedAction::Deactivate => "deactivate",
        AllowedAction::Complete => "complete",
        AllowedAction::Cancel => "cancel",
        AllowedAction::Fail => "fail",
        AllowedAction::Replan => "replan",
        AllowedAction::NodeComplete => "node_complete",
        AllowedAction::NodeFail => "node_fail",
        AllowedAction::Revise => "revise",
    }
}

pub(super) fn evidence_kind_label(kind: EvidenceKind) -> &'static str {
    match kind {
        EvidenceKind::ToolResult => "tool_result",
        EvidenceKind::SubAgentOutput => "sub_agent_output",
        EvidenceKind::BackgroundTask => "background_task",
        EvidenceKind::UserMessage => "user_message",
    }
}

fn evidence_locator_from_input(
    input: &crate::domain::types::workflow::WorkflowEvidenceLocatorInput,
) -> workflow::EvidenceLocator {
    workflow::EvidenceLocator {
        session_id: share::ids::SessionId::new(&input.session_id),
        run_id: share::ids::RunId::new(&input.run_id),
        step_id: share::ids::RunStepId::new(&input.step_id),
        message_index: input.message_index,
    }
}

fn evidence_locator_to_result(
    locator: workflow::EvidenceLocator,
) -> crate::domain::types::workflow::WorkflowEvidenceLocatorInput {
    crate::domain::types::workflow::WorkflowEvidenceLocatorInput {
        session_id: locator.session_id.to_string(),
        run_id: locator.run_id.to_string(),
        step_id: locator.step_id.to_string(),
        message_index: locator.message_index,
    }
}

pub(super) fn evidence_ref_from_input(input: &WorkflowEvidenceRefInput) -> EvidenceRef {
    EvidenceRef {
        locator: evidence_locator_from_input(&input.locator),
        kind: match input.kind {
            crate::domain::types::workflow::WorkflowEvidenceKindInput::ToolResult => {
                EvidenceKind::ToolResult
            }
            crate::domain::types::workflow::WorkflowEvidenceKindInput::SubAgentOutput => {
                EvidenceKind::SubAgentOutput
            }
            crate::domain::types::workflow::WorkflowEvidenceKindInput::BackgroundTask => {
                EvidenceKind::BackgroundTask
            }
            crate::domain::types::workflow::WorkflowEvidenceKindInput::UserMessage => {
                EvidenceKind::UserMessage
            }
        },
    }
}

pub(super) fn evidence_refs_from_input(
    refs: &Option<Vec<WorkflowEvidenceRefInput>>,
) -> Vec<EvidenceRef> {
    refs.as_deref()
        .unwrap_or_default()
        .iter()
        .map(evidence_ref_from_input)
        .collect()
}

pub(super) fn successor_from_input(input: &WorkflowSuccessorInput) -> SuccessorDecision {
    match &input.target {
        WorkflowSuccessorTargetInput::Select { node_id } => SuccessorDecision::Select {
            node_id: NodeId::new(node_id),
            reason: input.reason.clone(),
        },
        WorkflowSuccessorTargetInput::Create { node, next_node_id } => SuccessorDecision::Create {
            node: new_successor_node_from_input(node),
            next_node_id: NodeId::new(next_node_id),
            reason: input.reason.clone(),
        },
    }
}

/// `create` 分支：系统生成真实 `wnd_` id，节点定义直接来自协议输入。
fn new_successor_node_from_input(input: &WorkflowNewNodeInput) -> NodeDefinition {
    NodeDefinition {
        node_id: new_node_id(),
        kind: node_kind_from_input(input.node_kind),
        role: input.role.map(role_from_input),
        description: input.description.clone(),
        completion_criteria: Some(input.completion_criteria.clone()),
    }
}

fn node_kind_from_input(kind: crate::domain::types::workflow::WorkflowNodeKindInput) -> NodeKind {
    match kind {
        crate::domain::types::workflow::WorkflowNodeKindInput::Work => NodeKind::Work,
        crate::domain::types::workflow::WorkflowNodeKindInput::Confirm => NodeKind::Confirm,
        crate::domain::types::workflow::WorkflowNodeKindInput::Complete => NodeKind::Complete,
    }
}

pub(super) fn successors_from_input(
    successors: &Option<Vec<WorkflowSuccessorInput>>,
) -> Vec<SuccessorDecision> {
    successors
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(successor_from_input)
        .collect()
}

/// 为节点生成 shared typed id（`wnd_` 前缀雪花，`wfl_` 同款逻辑：
/// 字典序 = 时间序、全局唯一，replan 新节点与旧图 NEVER 相撞）。
pub(super) fn new_node_id() -> NodeId {
    NodeId::new_v7()
}

/// 按下标从生成 id 数组取两端（越界 None）。
pub(super) fn edge_from_indexes(
    input: &WorkflowEdgeInput,
    ids: &[NodeId],
) -> Option<EdgeDefinition> {
    Some(EdgeDefinition {
        from_node_id: ids.get(input.from_index)?.clone(),
        to_node_id: ids.get(input.to_index)?.clone(),
    })
}

/// 解析 replan `new_edges`：下标成对出现在 `new_nodes` 内部或跨（new → rejoin target 由
/// `rejoin_edges` 表达，此处仅处理 new_nodes 内部下标）；越界直接丢弃该边由 Kernel 兜底。
pub(super) fn edges_from_indexes(
    input: &Option<Vec<WorkflowEdgeInput>>,
    ids: &[NodeId],
) -> Vec<EdgeDefinition> {
    input
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|edge| {
            let from = ids.get(edge.from_index)?;
            let to = ids.get(edge.to_index)?;
            Some(EdgeDefinition {
                from_node_id: from.clone(),
                to_node_id: to.clone(),
            })
        })
        .collect()
}

pub(super) fn node_from_input(input: &WorkflowNodeInput) -> NodeDefinition {
    NodeDefinition {
        node_id: new_node_id(),
        kind: match input.kind {
            crate::domain::types::workflow::WorkflowNodeKindInput::Work => NodeKind::Work,
            crate::domain::types::workflow::WorkflowNodeKindInput::Confirm => NodeKind::Confirm,
            crate::domain::types::workflow::WorkflowNodeKindInput::Complete => NodeKind::Complete,
        },
        role: input.role.map(role_from_input),
        description: input.description.clone(),
        completion_criteria: input.completion_criteria.clone(),
    }
}

/// create/replan 通用：逐节点生成雪花 id；返回 (定义, 生成 id 顺序表)。
pub(super) fn nodes_from_input(input: &[WorkflowNodeInput]) -> (Vec<NodeDefinition>, Vec<NodeId>) {
    let mut ids = Vec::with_capacity(input.len());
    let definitions = input
        .iter()
        .map(|node| {
            let definition = node_from_input(node);
            ids.push(definition.node_id.clone());
            definition
        })
        .collect();
    (definitions, ids)
}

pub(super) fn boundary_from_input(input: &WorkflowReplanBoundaryInput) -> ReplanBoundary {
    ReplanBoundary {
        trigger_node_id: NodeId::new(&input.trigger_node_id),
        stopped_node_ids: input.stopped_node_ids.iter().map(NodeId::new).collect(),
        frozen_fact_refs: input
            .frozen_fact_refs
            .iter()
            .map(evidence_ref_from_input)
            .collect(),
    }
}

pub(super) fn rejoin_edges_from_input(
    input: &[WorkflowRejoinEdgeInput],
    new_node_ids: &[NodeId],
) -> Vec<RejoinEdge> {
    input
        .iter()
        .filter_map(|edge| {
            Some(RejoinEdge {
                from_node_id: new_node_ids.get(edge.from_index)?.clone(),
                target_node_id: NodeId::new(&edge.target_node_id),
            })
        })
        .collect()
}

pub(super) fn pending_rewrites_from_input(
    input: &Option<WorkflowPendingRewritesInput>,
) -> Option<PendingRewrites> {
    input.as_ref().map(|rewrites| PendingRewrites {
        update: rewrites
            .update
            .iter()
            .map(|update| PendingNodeUpdate {
                node_id: NodeId::new(&update.node_id),
                description: update.description.clone(),
                role: update.role.map(role_from_input),
                completion_criteria: update.completion_criteria.clone(),
            })
            .collect(),
        remove: rewrites.remove.iter().map(NodeId::new).collect(),
    })
}

fn node_summary_to_result(
    counts: NodeSummaryCounts,
) -> crate::domain::types::workflow::WorkflowNodeSummaryResult {
    crate::domain::types::workflow::WorkflowNodeSummaryResult {
        pending: counts.pending,
        active: counts.active,
        completed: counts.completed,
        failed: counts.failed,
        stopped: counts.stopped,
    }
}

fn summary_to_result(summary: WorkflowSummaryData) -> WorkflowSummaryResult {
    WorkflowSummaryResult {
        workflow_id: summary.workflow_id,
        name: summary.name,
        status: status_label(summary.status).to_owned(),
        active_mode: summary.active_mode.map(|mode| mode_label(mode).to_owned()),
        pending_mode: summary.pending_mode.map(|mode| mode_label(mode).to_owned()),
        node_summary: node_summary_to_result(summary.node_summary),
        updated_at: summary.updated_at,
    }
}

pub(super) fn create_result(
    summary: WorkflowSummaryData,
    node_ids: Vec<NodeId>,
    root_node_id: NodeId,
    complete_node_id: NodeId,
    node_count: usize,
) -> WorkflowCreateResult {
    let create_summary = summary_to_result(summary);
    WorkflowCreateResult {
        workflow_id: create_summary.workflow_id,
        node_ids: node_ids.iter().map(|id| id.to_string()).collect(),
        status: create_summary.status,
        active_mode: create_summary.active_mode,
        root_node_id: root_node_id.to_string(),
        complete_node_id: complete_node_id.to_string(),
        node_count,
    }
}

pub(super) fn list_result(data: ListWorkflowsData) -> WorkflowListResult {
    WorkflowListResult {
        workflows: data.workflows.into_iter().map(summary_to_result).collect(),
        total: data.total,
        limit: data.limit,
        offset: data.offset,
    }
}

fn node_view_to_result(node: NodeViewData) -> WorkflowNodeViewResult {
    WorkflowNodeViewResult {
        node_id: node.node_id.to_string(),
        kind: kind_label(node.kind).to_owned(),
        role: node.role.map(|role| role_label(role).to_owned()),
        status: node_status_label(node.status).to_owned(),
        description: node.description,
        completion_criteria: node.completion_criteria,
        conclusion: node.conclusion,
        evidence_refs: node
            .evidence_refs
            .into_iter()
            .map(|evidence| WorkflowEvidenceRefInput {
                locator: evidence_locator_to_result(evidence.locator),
                kind: match evidence.kind {
                    EvidenceKind::ToolResult => {
                        crate::domain::types::workflow::WorkflowEvidenceKindInput::ToolResult
                    }
                    EvidenceKind::SubAgentOutput => {
                        crate::domain::types::workflow::WorkflowEvidenceKindInput::SubAgentOutput
                    }
                    EvidenceKind::BackgroundTask => {
                        crate::domain::types::workflow::WorkflowEvidenceKindInput::BackgroundTask
                    }
                    EvidenceKind::UserMessage => {
                        crate::domain::types::workflow::WorkflowEvidenceKindInput::UserMessage
                    }
                },
            })
            .collect(),
        successors: node
            .successors
            .into_iter()
            .map(successor_to_result)
            .collect(),
    }
}

/// 领域出口决定 → 协议视图（query / fetch 回显）。
fn successor_to_result(decision: SuccessorDecision) -> WorkflowSuccessorInput {
    match decision {
        SuccessorDecision::Select { node_id, reason } => WorkflowSuccessorInput {
            target: WorkflowSuccessorTargetInput::Select {
                node_id: node_id.to_string(),
            },
            reason,
        },
        SuccessorDecision::Create {
            node,
            next_node_id,
            reason,
        } => WorkflowSuccessorInput {
            target: WorkflowSuccessorTargetInput::Create {
                node: WorkflowNewNodeInput {
                    node_kind: node_kind_to_input(node.kind),
                    role: node.role.map(role_to_input),
                    description: node.description,
                    completion_criteria: node.completion_criteria.unwrap_or_default(),
                },
                next_node_id: next_node_id.to_string(),
            },
            reason,
        },
    }
}

fn role_to_input(role: Role) -> WorkflowRoleInput {
    match role {
        Role::Planner => WorkflowRoleInput::Planner,
        Role::Explorer => WorkflowRoleInput::Explorer,
        Role::Architect => WorkflowRoleInput::Architect,
        Role::Implementer => WorkflowRoleInput::Implementer,
        Role::Verifier => WorkflowRoleInput::Verifier,
        Role::Reviewer => WorkflowRoleInput::Reviewer,
    }
}

fn node_kind_to_input(kind: NodeKind) -> crate::domain::types::workflow::WorkflowNodeKindInput {
    match kind {
        NodeKind::Work => crate::domain::types::workflow::WorkflowNodeKindInput::Work,
        NodeKind::Confirm => crate::domain::types::workflow::WorkflowNodeKindInput::Confirm,
        NodeKind::Complete => crate::domain::types::workflow::WorkflowNodeKindInput::Complete,
    }
}

fn fact_to_result(fact: FactSummaryData) -> WorkflowFactSummaryResult {
    WorkflowFactSummaryResult {
        locator: evidence_locator_to_result(fact.locator),
        kind: evidence_kind_label(fact.kind).to_owned(),
        source: fact.source,
        related_node_ids: fact
            .related_node_ids
            .iter()
            .map(|id| id.to_string())
            .collect(),
        at: fact.at,
    }
}

pub(super) fn query_result(data: WorkflowDetailData) -> WorkflowQueryResult {
    WorkflowQueryResult {
        workflow_id: data.workflow_id,
        name: data.name,
        objective: data.objective,
        status: status_label(data.status).to_owned(),
        active_mode: data.active_mode.map(|mode| mode_label(mode).to_owned()),
        pending_mode: data.pending_mode.map(|mode| mode_label(mode).to_owned()),
        root_node_id: data.root_node_id.to_string(),
        complete_node_id: data.complete_node_id.to_string(),
        nodes: data.nodes.into_iter().map(node_view_to_result).collect(),
        edges: data
            .edges
            .into_iter()
            .map(|edge| WorkflowEdgeResult {
                from_node_id: edge.from_node_id.to_string(),
                to_node_id: edge.to_node_id.to_string(),
            })
            .collect(),
        facts: data.facts.into_iter().map(fact_to_result).collect(),
        allowed_actions: data
            .allowed_actions
            .into_iter()
            .map(|action| allowed_action_label(action).to_owned())
            .collect(),
    }
}

pub(super) fn update_result(data: LifecycleResultData) -> WorkflowUpdateResult {
    WorkflowUpdateResult {
        workflow_id: data.workflow_id,
        status: status_label(data.status).to_owned(),
        objective_revision: data.objective_revision,
        active_mode: data.active_mode.map(|mode| mode_label(mode).to_owned()),
        pending_mode: data.pending_mode.map(|mode| mode_label(mode).to_owned()),
    }
}

pub(super) fn node_update_result(data: NodeUpdateResultData) -> WorkflowNodeUpdateResult {
    WorkflowNodeUpdateResult {
        workflow_id: data.workflow_id,
        node_id: data.node_id.to_string(),
        node_status: node_status_label(data.node_status).to_owned(),
        status: status_label(data.status).to_owned(),
        active_mode: data.active_mode.map(|mode| mode_label(mode).to_owned()),
        activated_node_ids: data.activated_node_ids.iter().map(|id| id.to_string()).collect(),
        stopped_node_ids: data.stopped_node_ids.iter().map(|id| id.to_string()).collect(),
        replan_boundary: data.replan_boundary.map(|boundary| WorkflowReplanBoundaryInput {
            trigger_node_id: boundary.trigger_node_id.to_string(),
            stopped_node_ids: boundary
                .stopped_node_ids
                .iter()
                .map(|id| id.to_string())
                .collect(),
            frozen_fact_refs: boundary
                .frozen_fact_refs
                .into_iter()
                .map(|evidence| WorkflowEvidenceRefInput {
                    locator: evidence_locator_to_result(evidence.locator),
                    kind: match evidence.kind {
                        EvidenceKind::ToolResult => {
                            crate::domain::types::workflow::WorkflowEvidenceKindInput::ToolResult
                        }
                        EvidenceKind::SubAgentOutput => crate::domain::types::workflow::WorkflowEvidenceKindInput::SubAgentOutput,
                        EvidenceKind::BackgroundTask => crate::domain::types::workflow::WorkflowEvidenceKindInput::BackgroundTask,
                        EvidenceKind::UserMessage => crate::domain::types::workflow::WorkflowEvidenceKindInput::UserMessage,
                    },
                })
                .collect(),
        }),
    }
}

pub(super) fn replan_result(data: ReplanResultData) -> WorkflowReplanResult {
    WorkflowReplanResult {
        workflow_id: data.workflow_id,
        status: status_label(data.status).to_owned(),
        active_mode: data.active_mode.map(|mode| mode_label(mode).to_owned()),
        activated_node_ids: data
            .activated_node_ids
            .iter()
            .map(|id| id.to_string())
            .collect(),
        applied_node_ids: data
            .applied_node_ids
            .iter()
            .map(|id| id.to_string())
            .collect(),
        retired_pending_node_ids: data
            .retired_pending_node_ids
            .iter()
            .map(|id| id.to_string())
            .collect(),
    }
}

/// typed business error → LLM 可见的结构化 JSON 文本。
pub(super) fn error_text(error: &WorkflowToolError) -> String {
    serde_json::to_string(error).unwrap_or_else(|_| error.to_string())
}
