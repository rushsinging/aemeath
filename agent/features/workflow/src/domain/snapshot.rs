//! Workflow 聚合持久化快照（#2083）：全部状态的 serde 形态。

use serde::{Deserialize, Serialize};

use super::attempt::AttemptRecord;
use super::tool_data::{EvidenceRef, SuccessorDecision};
use super::trace::StepSpan;
use super::{ActiveMode, EdgeDefinition, NodeDefinition, NodeId, NodeStatus, WorkflowStatus};

/// 单节点的持久化状态条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSnapshotEntry {
    pub node_id: NodeId,
    pub status: NodeStatus,
    /// 当前 attempt 序号（D4：一次 agent 派发 = 一个 attempt；旧快照缺省 1）。
    #[serde(default = "default_attempt")]
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<EvidenceRef>,
    /// agent 结论草稿位（D4）：单条当前有效值；main 提交时可采纳或改写。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    #[serde(default)]
    pub exits: Vec<SuccessorDecision>,
    /// S1：执行记录权威；旧快照缺失时由 legacy 字段合成。
    #[serde(default)]
    pub attempts: std::collections::BTreeMap<u32, AttemptRecord>,
}

/// 节点窗口索引：保留完成次序、显式取代关系与 main step 归属，不改 canonical。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeContextState {
    #[serde(default)]
    pub completion_seq: u64,
    /// 节点完成时间；summary 前缀缓存依赖该值稳定。
    #[serde(default)]
    pub completed_at: String,
    #[serde(default)]
    pub supersedes: Vec<NodeId>,
    #[serde(default)]
    pub main_spans: Vec<StepSpan>,
    /// main span 按 attempt 分区；旧快照缺失时由 `main_spans` 兼容。
    #[serde(default)]
    pub main_spans_by_attempt: std::collections::BTreeMap<u32, Vec<StepSpan>>,
    /// 已废弃 attempt 的证据（重派归档，重建轨迹用）。
    #[serde(default)]
    pub attempt_evidence: std::collections::BTreeMap<u32, Vec<EvidenceRef>>,
    /// 已废弃 attempt 序号。
    #[serde(default)]
    pub abandoned_attempts: Vec<u32>,
    /// 各 attempt 开始时间（重建 SegmentOpened 用）。
    #[serde(default)]
    pub attempt_opened_at: std::collections::BTreeMap<u32, String>,
    /// 旧快照兼容：只有 step id、无 session/run，无法进入轨迹索引但仍可撤离窗口。
    #[serde(default)]
    pub main_step_ids: Vec<String>,
}

/// 聚合全量快照：Graph 定义 + 节点状态 + 生命周期 + 结论 / 证据 / 出口。
/// S5：新图继承旧图当前有效目标的记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InheritedObjective {
    pub from_workflow_id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowSnapshotData {
    pub workflow_id: String,
    /// 单调提交版本；每次成功变更 +1，0 仅用于旧快照兼容。
    #[serde(default)]
    pub revision: u64,
    pub name: String,
    pub objective: String,
    #[serde(default)]
    pub objective_revisions: Vec<super::ObjectiveRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<super::ObjectiveResolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// S5：本图取代的旧图（新图 -> 旧图）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    /// S5：从旧图继承的目标及 revision。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_objective: Option<InheritedObjective>,
    pub root_node_id: NodeId,
    /// 多 Active work 时由 main 显式 serve；旧快照缺省无选择。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_node_id: Option<NodeId>,
    #[serde(default)]
    pub node_context: std::collections::HashMap<String, NodeContextState>,
    pub nodes: Vec<NodeDefinition>,
    pub edges: Vec<EdgeDefinition>,
    pub node_entries: Vec<NodeSnapshotEntry>,
    pub status: WorkflowStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_mode: Option<ActiveMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_mode: Option<ActiveMode>,
    /// 是否发生过 Replan（D2 简单出口判定；旧快照缺省 false）。
    #[serde(default)]
    pub had_replan: bool,
    pub updated_at: String,
}

/// 旧快照没有 attempt 字段时按 1 兼容。
fn default_attempt() -> u32 {
    1
}
