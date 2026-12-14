//! Workflow 聚合：Graph 结构 + 节点状态 + 生命周期状态机（#2085）。
//!
//! 节点推进（node_update 的后继激活与 AND-join）由 #2086 承接；本文件
//! 冻结生命周期迁移、complete 条件与 allowed_actions 计算。

use std::collections::{HashMap, HashSet};

use crate::domain::tool_data::{AllowedAction, CreateWorkflowSpec, EvidenceRef, SuccessorDecision};
use crate::domain::tool_error::WorkflowToolError;
use crate::domain::{
    ActiveMode, EdgeDefinition, Kernel, NodeDefinition, NodeId, NodeStatus, WorkflowStatus,
};

/// 一次节点推进的结果（#2086）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvanceOutcome {
    pub node_status: NodeStatus,
    /// 本次提交激活的后继（AND-join 全齐才出现）。
    pub activated_node_ids: Vec<NodeId>,
    /// 仅 fail 时非空：同一提交中转 Stopped 的并行节点。
    pub stopped_node_ids: Vec<NodeId>,
}

/// Workflow 聚合根（内存态；持久化由 #2083 承接）。
#[derive(Debug, Clone)]
pub struct WorkflowAggregate {
    pub workflow_id: String,
    pub name: String,
    pub objective: String,
    objective_revisions: Vec<crate::domain::ObjectiveRevision>,
    resolution: Option<crate::domain::ObjectiveResolution>,
    superseded_by: Option<String>,
    supersedes: Option<String>,
    inherited_objective: Option<crate::domain::InheritedObjective>,
    pub root_node_id: NodeId,
    pub nodes: Vec<NodeDefinition>,
    pub edges: Vec<EdgeDefinition>,
    node_states: HashMap<String, NodeStatus>,
    node_conclusions: HashMap<String, String>,
    node_evidence: HashMap<String, Vec<EvidenceRef>>,
    node_exits: HashMap<String, Vec<SuccessorDecision>>,
    /// 每个节点的当前 attempt 序号（D4：一次 agent 派发 = 一个 attempt）。
    node_attempts: HashMap<String, u32>,
    /// S1：每个节点的执行记录；`(node, attempt)` 是草稿/证据/spans 的权威归属。
    attempt_records: HashMap<String, std::collections::BTreeMap<u32, crate::domain::AttemptRecord>>,
    /// 每个节点的 agent 结论草稿（D4：单条当前有效值，重派即替换）。
    node_drafts: HashMap<String, String>,
    selected_node_id: Option<NodeId>,
    node_context: HashMap<String, crate::domain::snapshot::NodeContextState>,
    status: WorkflowStatus,
    active_mode: Option<ActiveMode>,
    pending_mode: Option<ActiveMode>,
    /// 是否发生过 Replan（D2 简单出口要求「图未分裂过」）。
    had_replan: bool,
    pub updated_at: String,
    /// S2：单调提交版本；只在 `snapshot_for_commit` 中递增。
    state_revision: u64,
}

impl WorkflowAggregate {
    /// Kernel 校验 + 初始化：root 为唯一初始 Active Node，其余 Pending。
    pub fn new(
        spec: CreateWorkflowSpec,
        workflow_id: impl Into<String>,
        updated_at: impl Into<String>,
    ) -> Result<Self, WorkflowToolError> {
        let definition = crate::domain::WorkflowDefinition {
            name: spec.name.clone(),
            objective: spec.objective.clone(),
            root_node_id: spec.root_node_id.clone(),
            nodes: spec.nodes.clone(),
            edges: spec.edges.clone(),
        };
        if let Err(error) = Kernel::validate(&definition) {
            return Err(WorkflowToolError::GraphInvariantViolation {
                reason: error.reason,
                subject: error.subject,
            });
        }
        let mut node_states = HashMap::new();
        for node in &spec.nodes {
            node_states.insert(
                node.node_id.to_string(),
                if node.node_id == spec.root_node_id {
                    NodeStatus::Active
                } else {
                    NodeStatus::Pending
                },
            );
        }
        let node_attempts: HashMap<String, u32> = spec
            .nodes
            .iter()
            .map(|node| (node.node_id.to_string(), 1u32))
            .collect();
        Ok(Self {
            workflow_id: workflow_id.into(),
            name: spec.name,
            objective: spec.objective,
            objective_revisions: Vec::new(),
            resolution: None,
            superseded_by: None,
            supersedes: None,
            inherited_objective: None,
            root_node_id: spec.root_node_id,
            nodes: spec.nodes,
            edges: spec.edges,
            node_attempts,
            attempt_records: HashMap::new(),
            node_drafts: HashMap::new(),
            selected_node_id: None,
            node_context: HashMap::new(),
            node_states,
            node_conclusions: HashMap::new(),
            node_evidence: HashMap::new(),
            node_exits: HashMap::new(),
            status: WorkflowStatus::Active,
            active_mode: Some(ActiveMode::Executing),
            pending_mode: None,
            had_replan: false,
            updated_at: updated_at.into(),
            state_revision: 0,
        })
    }

    /// 输入归一：任意节点输入串 → 确定性 typed id 字符串（`wnd_` 原样保留）。
    ///
    /// 生产路径传入的已是 `wnd_` id（parse 保留）；测试与历史语义名（如
    /// `root`）映射为确定性 UUIDv7，保证同一输入恒等。
    fn key(node_id: &str) -> String {
        crate::domain::NodeId::new(node_id).to_string()
    }

    /// 唯一 Active work 自动选；多个 work 只能使用 main 显式 serve 的选择。
    pub fn serving_work_node(&self) -> Option<&NodeDefinition> {
        if self.status != WorkflowStatus::Active || self.active_mode != Some(ActiveMode::Executing)
        {
            return None;
        }
        let active = |node: &&NodeDefinition| {
            node.kind == crate::domain::NodeKind::Work
                && self.node_status(node.node_id.as_str()) == Some(NodeStatus::Active)
        };
        let nodes: Vec<_> = self.nodes.iter().filter(active).collect();
        match nodes.as_slice() {
            [only] => Some(*only),
            _ => self
                .selected_node_id
                .as_ref()
                .and_then(|selected| nodes.into_iter().find(|node| &node.node_id == selected)),
        }
    }

    pub fn select_serving_node(&mut self, node_id: &str) -> Result<(), WorkflowToolError> {
        let node_id = NodeId::new(node_id);
        if self.status != WorkflowStatus::Active
            || self.active_mode != Some(ActiveMode::Executing)
            || !self.nodes.iter().any(|node| {
                node.node_id == node_id
                    && node.kind == crate::domain::NodeKind::Work
                    && self.node_status(node_id.as_str()) == Some(NodeStatus::Active)
            })
        {
            return Err(WorkflowToolError::NodeNotActive {
                node_id: node_id.to_string(),
            });
        }
        self.selected_node_id = Some(node_id);
        Ok(())
    }

    pub(crate) fn set_completion_time(&mut self, node_id: &str, completed_at: &str) {
        self.node_context
            .entry(node_id.to_owned())
            .or_default()
            .completed_at = completed_at.to_owned();
    }

    pub(crate) fn set_attempt_opened_at(&mut self, node_id: &str, attempt: u32, at: &str) {
        self.node_context
            .entry(node_id.to_owned())
            .or_default()
            .attempt_opened_at
            .insert(attempt, at.to_owned());
    }

    /// 是否为唯一 CompleteNode（其 complete 不允许提交 successors）。
    pub(crate) fn is_complete_node(&self, node_id: &crate::domain::NodeId) -> bool {
        self.nodes
            .iter()
            .any(|node| node.node_id == *node_id && node.kind == crate::domain::NodeKind::Complete)
    }

    pub(crate) fn node_context(&self, node_id: &str) -> crate::domain::snapshot::NodeContextState {
        self.node_context.get(node_id).cloned().unwrap_or_default()
    }

    pub(crate) fn bind_main_span(&mut self, node_id: &str, span: crate::domain::StepSpan) {
        let attempt = self.node_attempt(node_id);
        let record = self
            .attempt_records
            .entry(node_id.to_owned())
            .or_default()
            .entry(attempt)
            .or_insert_with(|| crate::domain::AttemptRecord::new(attempt));
        if !record.main_spans.iter().any(|existing| existing == &span) {
            record.main_spans.push(span.clone());
        }
        let state = self.node_context.entry(node_id.to_owned()).or_default();
        if !state.main_spans.iter().any(|existing| existing == &span) {
            state.main_spans.push(span.clone());
        }
        let spans = state.main_spans_by_attempt.entry(attempt).or_default();
        if !spans.iter().any(|existing| existing == &span) {
            spans.push(span);
        }
    }

    /// 已废弃 attempt 的 main spans（重派时归档到轨迹）。
    pub(crate) fn archived_main_spans(
        &self,
        node_id: &str,
        before_attempt: u32,
    ) -> Vec<(u32, crate::domain::StepSpan)> {
        let Some(state) = self.node_context.get(node_id) else {
            return Vec::new();
        };
        state
            .main_spans_by_attempt
            .iter()
            .filter(|(attempt, _)| **attempt <= before_attempt)
            .flat_map(|(attempt, spans)| spans.iter().cloned().map(move |span| (*attempt, span)))
            .collect()
    }

    pub(crate) fn validate_supersedes(
        &self,
        node_id: &str,
        supersedes: &[NodeId],
    ) -> Result<(), WorkflowToolError> {
        if supersedes.iter().any(|previous| {
            previous.as_str() == node_id
                || self.node_status(previous.as_str()) != Some(NodeStatus::Completed)
        }) {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "supersedes 只允许引用同图已完成的旧节点".to_owned(),
            });
        }
        Ok(())
    }

    pub(crate) fn record_supersedes(&mut self, node_id: &str, supersedes: Vec<NodeId>) {
        self.node_context
            .entry(node_id.to_owned())
            .or_default()
            .supersedes = supersedes;
    }

    pub fn status(&self) -> WorkflowStatus {
        self.status
    }

    pub fn active_mode(&self) -> Option<ActiveMode> {
        self.active_mode
    }

    /// Inactive 携带的待恢复模式；其余状态恒为 `None`。
    pub fn pending_mode(&self) -> Option<ActiveMode> {
        self.pending_mode
    }

    pub fn node_status(&self, node_id: &str) -> Option<NodeStatus> {
        self.node_states.get(&Self::key(node_id)).copied()
    }

    pub fn node_conclusion(&self, node_id: &str) -> Option<&str> {
        self.node_conclusions
            .get(&Self::key(node_id))
            .map(String::as_str)
    }

    pub fn node_evidence(&self, node_id: &str) -> Option<Vec<EvidenceRef>> {
        let key = Self::key(node_id);
        if let Some(record) = self
            .attempt_records
            .get(&key)
            .and_then(|records| records.get(&self.node_attempt(&key)))
        {
            if !record.evidence_refs.is_empty() {
                return Some(record.evidence_refs.clone());
            }
        }
        self.node_evidence.get(&key).cloned()
    }

    /// 指定状态的节点 id（供查询视图与测试断言）。
    pub fn node_ids_with_status(&self, status: NodeStatus) -> impl Iterator<Item = &str> {
        self.node_states
            .iter()
            .filter(move |(_, node_status)| **node_status == status)
            .map(|(node_id, _)| node_id.as_str())
    }

    /// 受控入口：进入 Replanning。真实触发路径（node_update fail）由 #2086
    /// 接入；本方法供其复用与测试构造。
    pub fn enter_replanning(&mut self) {
        self.active_mode = Some(ActiveMode::Replanning);
    }

    /// 受控入口：标记节点 Completed（不带结论；供测试构造最小状态）。
    #[cfg(test)]
    pub(crate) fn mark_node_completed(&mut self, node_id: &str) -> Result<(), WorkflowToolError> {
        // 测试构造器：直接设置终态以构造 complete 条件场景（E5/E6），
        // 不走 Pending → Active → Completed 状态机；#2086 提供真实推进。
        let key = Self::key(node_id);
        match self.node_states.get_mut(&key) {
            Some(state) => {
                *state = NodeStatus::Completed;
                Ok(())
            }
            None => Err(WorkflowToolError::NodeNotActive {
                node_id: node_id.to_owned(),
            }),
        }
    }

    /// 受控入口：带结论与证据完成节点（#2086 的正式推进复用此语义并扩展
    /// 后继激活与 AND-join）。
    #[cfg(test)]
    pub(crate) fn complete_node_with(
        &mut self,
        node_id: &str,
        conclusion: String,
        evidence: Vec<EvidenceRef>,
    ) -> Result<(), WorkflowToolError> {
        self.mark_node_completed(node_id)?;
        let key = Self::key(node_id);
        self.node_conclusions.insert(key.clone(), conclusion);
        self.node_evidence.insert(key, evidence);
        Ok(())
    }

    /// 节点失败：目标 Active Node → Failed，其余并行 Active Node 原子转
    /// Stopped，Workflow 立即进入 Active(Replanning)（设计 §3.1）。
    /// 后继不激活、结论记录、完整推进语义由 #2086 扩展。
    pub fn fail_node(
        &mut self,
        node_id: &str,
        conclusion: String,
    ) -> Result<Vec<NodeId>, WorkflowToolError> {
        match self.node_states.get(node_id) {
            Some(NodeStatus::Active) => {}
            Some(_) => {
                return Err(WorkflowToolError::NodeNotActive {
                    node_id: node_id.to_owned(),
                })
            }
            None => {
                return Err(WorkflowToolError::NodeNotActive {
                    node_id: node_id.to_owned(),
                })
            }
        }
        let mut stopped = Vec::new();
        for (candidate, state) in self.node_states.iter_mut() {
            if *state == NodeStatus::Active && candidate.as_str() != node_id {
                *state = NodeStatus::Stopped;
                stopped.push(NodeId::new(candidate.clone()));
            }
        }
        self.node_states
            .insert(node_id.to_owned(), NodeStatus::Failed);
        self.node_conclusions.insert(node_id.to_owned(), conclusion);
        self.enter_replanning();
        Ok(stopped)
    }

    /// 原子应用 select/create 出口集合。
    ///
    /// select 只能引用扩展前的静态直接后继；create 的新节点 id 必须不存在，
    /// `next_node_id` 必须指向扩展前已存在节点。整图再次过 Kernel，失败不污染原图。
    fn expand_successors(
        &mut self,
        node_id: &str,
        successors: &[SuccessorDecision],
    ) -> Result<(), WorkflowToolError> {
        let invalid = |subject: String| WorkflowToolError::InvalidSuccessor { subject };
        let existing: HashSet<String> = self
            .nodes
            .iter()
            .map(|node| node.node_id.to_string())
            .collect();
        let direct: HashSet<String> = self
            .edges
            .iter()
            .filter(|edge| edge.from_node_id.as_str() == node_id)
            .map(|edge| edge.to_node_id.to_string())
            .collect();
        let mut created = HashSet::new();
        let mut targets = HashSet::new();
        let mut has_create = false;
        let mut expanded = self.clone();
        for decision in successors {
            if decision.reason().trim().is_empty() {
                return Err(invalid(format!(
                    "{node_id}; every successor requires a non-empty reason"
                )));
            }
            let target = decision.target_node_id().to_string();
            if !targets.insert(target.clone()) {
                return Err(invalid(format!("{target}; duplicate successor target")));
            }
            match decision {
                SuccessorDecision::Select {
                    node_id: target, ..
                } => {
                    if !direct.contains(&target.to_string()) {
                        return Err(invalid(format!(
                            "{}; select requires an existing direct successor; valid: {}",
                            target,
                            direct.iter().cloned().collect::<Vec<_>>().join(", ")
                        )));
                    }
                }
                SuccessorDecision::Create {
                    node, next_node_id, ..
                } => {
                    let key = node.node_id.to_string();
                    if existing.contains(&key) || created.contains(&key) {
                        return Err(invalid(format!("{key}; create node id already exists")));
                    }
                    if node.kind == crate::domain::NodeKind::Complete {
                        return Err(invalid(format!(
                            "{key}; create cannot create the unique CompleteNode"
                        )));
                    }
                    if node
                        .completion_criteria
                        .as_deref()
                        .map(str::trim)
                        .filter(|criteria| !criteria.is_empty())
                        .is_none()
                    {
                        return Err(invalid(format!(
                            "{key}; create requires completion_criteria"
                        )));
                    }
                    if !existing.contains(&next_node_id.to_string())
                        || created.contains(&next_node_id.to_string())
                    {
                        return Err(invalid(format!(
                            "{key}; next_node_id `{next_node_id}` must be an existing node, not another node created in this batch"
                        )));
                    }
                    has_create = true;
                    created.insert(key.clone());
                    expanded
                        .node_states
                        .insert(key.clone(), NodeStatus::Pending);
                    expanded.node_attempts.insert(key.clone(), 1);
                    expanded.nodes.push(node.clone());
                    expanded.edges.push(EdgeDefinition {
                        from_node_id: NodeId::new(node_id),
                        to_node_id: node.node_id.clone(),
                    });
                    expanded.edges.push(EdgeDefinition {
                        from_node_id: node.node_id.clone(),
                        to_node_id: next_node_id.clone(),
                    });
                }
            }
        }
        if has_create {
            let definition = crate::domain::WorkflowDefinition {
                name: expanded.name.clone(),
                objective: expanded.objective.clone(),
                root_node_id: expanded.root_node_id.clone(),
                nodes: expanded.nodes.clone(),
                edges: expanded.edges.clone(),
            };
            crate::domain::Kernel::validate(&definition).map_err(|error| {
                invalid(format!("create successor violates graph kernel: {error}"))
            })?;
        }
        *self = expanded;
        Ok(())
    }

    /// 节点推进：complete / fail + 出口决定 + 隐式 AND-join 激活（#2086）。
    ///
    /// 校验顺序固定（测试依赖）：Replanning 拒 → 节点状态 → successors
    /// 形状（fail 禁带 / complete 必填 / 直接后继 / 无重复 / CompleteNode 禁）
    /// → 状态迁移 → 激活判定。
    pub fn advance_node(
        &mut self,
        node_id: &str,
        action: crate::domain::tool_data::NodeAction,
        conclusion: String,
        evidence: Vec<EvidenceRef>,
        successors: Vec<SuccessorDecision>,
    ) -> Result<AdvanceOutcome, WorkflowToolError> {
        if self.active_mode == Some(ActiveMode::Replanning) {
            return Err(WorkflowToolError::WorkflowReplanning {
                workflow_id: self.workflow_id.clone(),
            });
        }
        let node_key = Self::key(node_id);
        let node_id = node_key.as_str();
        match self.node_states.get(node_id) {
            Some(NodeStatus::Active) => {}
            // Stopped / Pending：无推进资格（非冻结历史语义）。
            Some(NodeStatus::Pending | NodeStatus::Stopped | NodeStatus::Skipped) | None => {
                return Err(WorkflowToolError::NodeNotActive {
                    node_id: node_id.to_owned(),
                })
            }
            // Completed / Failed：不可逆冻结历史。
            Some(_) => {
                return Err(WorkflowToolError::NodeHistoryFrozen {
                    node_id: node_id.to_owned(),
                })
            }
        }
        let is_complete_action = matches!(
            action,
            crate::domain::tool_data::NodeAction::Complete
                | crate::domain::tool_data::NodeAction::CompleteWorkflow
        );
        let is_complete_node = self.nodes.iter().any(|node| {
            node.node_id.as_str() == node_id && node.kind == crate::domain::NodeKind::Complete
        });
        let rollback = self.clone();
        if is_complete_action && !is_complete_node {
            if successors.is_empty() {
                return Err(WorkflowToolError::InvalidSuccessor {
                    subject: format!(
                        "{node_id}; completion_scope=node requires at least one select/create successor"
                    ),
                });
            }
            self.expand_successors(node_id, &successors)?;
        } else if !successors.is_empty() {
            return Err(WorkflowToolError::InvalidSuccessor {
                subject: format!("{node_id}; this action does not accept successors"),
            });
        }
        // D4 采纳：main 提交时显式 conclusion 优先，空则回退 agent 草稿。
        let conclusion = self
            .adopt_conclusion(node_id, Some(conclusion))
            .unwrap_or_default();
        match action {
            crate::domain::tool_data::NodeAction::Serve
            | crate::domain::tool_data::NodeAction::Redispatch => {
                Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                    subject: "redispatch is handled as an attempt transition, not node completion"
                        .to_owned(),
                })
            }
            crate::domain::tool_data::NodeAction::Fail => {
                let stopped = self.fail_node(node_id, conclusion)?;
                self.node_evidence.insert(node_id.to_owned(), evidence);
                Ok(AdvanceOutcome {
                    node_status: NodeStatus::Failed,
                    activated_node_ids: Vec::new(),
                    stopped_node_ids: stopped,
                })
            }
            crate::domain::tool_data::NodeAction::Complete
            | crate::domain::tool_data::NodeAction::CompleteWorkflow => {
                // 状态迁移 + 记录。
                let next_seq = self
                    .node_context
                    .values()
                    .map(|state| state.completion_seq)
                    .max()
                    .unwrap_or(0)
                    + 1;
                self.node_context
                    .entry(node_id.to_owned())
                    .or_default()
                    .completion_seq = next_seq;
                self.node_states
                    .insert(node_id.to_owned(), NodeStatus::Completed);
                self.node_conclusions.insert(node_id.to_owned(), conclusion);
                self.node_evidence.insert(node_id.to_owned(), evidence);
                self.node_exits
                    .insert(node_id.to_owned(), successors.clone());
                self.propagate_skipped();
                let complete_node = self
                    .nodes
                    .iter()
                    .find(|node| node.kind == crate::domain::NodeKind::Complete)
                    .expect("kernel guarantees one CompleteNode");
                if self.node_status(complete_node.node_id.as_str()) == Some(NodeStatus::Skipped) {
                    *self = rollback;
                    return Err(WorkflowToolError::InvalidSuccessor {
                        subject: format!(
                            "{node_id}; successor set leaves no live path to the CompleteNode"
                        ),
                    });
                }

                // 激活判定：对每个被选中的直接后继做 AND-join 检查。
                let mut activated = Vec::new();
                if !is_complete_node {
                    for decision in &successors {
                        let target = decision.target_node_id();
                        if self.and_join_satisfied(target.as_str()) {
                            self.node_states
                                .insert(target.to_string(), NodeStatus::Active);
                            activated.push(target.clone());
                        }
                    }
                }
                Ok(AdvanceOutcome {
                    node_status: NodeStatus::Completed,
                    activated_node_ids: activated,
                    stopped_node_ids: Vec::new(),
                })
            }
        }
    }

    /// 一条边是否已在本次执行中被跳过。
    fn edge_is_skipped(&self, from_node_id: &str, to_node_id: &str) -> bool {
        match self.node_status(from_node_id) {
            Some(NodeStatus::Completed) => !self
                .node_exits
                .get(&Self::key(from_node_id))
                .is_some_and(|exits| {
                    exits
                        .iter()
                        .any(|exit| exit.target_node_id().as_str() == to_node_id)
                }),
            Some(NodeStatus::Failed | NodeStatus::Stopped | NodeStatus::Skipped) => true,
            Some(NodeStatus::Pending | NodeStatus::Active) | None => false,
        }
    }

    /// 将所有入边都已跳过的 Pending 节点传播为 Skipped。
    fn propagate_skipped(&mut self) {
        loop {
            let skipped: Vec<String> = self
                .nodes
                .iter()
                .filter(|node| self.node_status(node.node_id.as_str()) == Some(NodeStatus::Pending))
                .filter(|node| {
                    let incoming: Vec<_> = self
                        .edges
                        .iter()
                        .filter(|edge| edge.to_node_id == node.node_id)
                        .collect();
                    !incoming.is_empty()
                        && incoming.iter().all(|edge| {
                            self.edge_is_skipped(edge.from_node_id.as_str(), node.node_id.as_str())
                        })
                })
                .map(|node| node.node_id.to_string())
                .collect();
            if skipped.is_empty() {
                return;
            }
            for node_id in skipped {
                self.node_states.insert(node_id, NodeStatus::Skipped);
            }
        }
    }

    /// 隐式 AND-join：只等待仍可能到达目标的活动入边。
    ///
    /// Completed 前驱必须显式选择目标；未选择即 skipped。Failed / Stopped /
    /// Skipped 前驱不消耗 join；Pending / Active 前驱仍可能到达，必须等待。
    fn and_join_satisfied(&self, target_node_id: &str) -> bool {
        let incoming: Vec<_> = self
            .edges
            .iter()
            .filter(|edge| edge.to_node_id.as_str() == target_node_id)
            .collect();
        if incoming.is_empty() {
            return false;
        }
        incoming.iter().all(|edge| {
            let source = edge.from_node_id.as_str();
            match self.node_status(source) {
                // Completed 源只有两种：显式选择了目标，或该边已 skipped；两者都不再等待。
                Some(NodeStatus::Completed) => true,
                Some(NodeStatus::Failed | NodeStatus::Stopped | NodeStatus::Skipped) => true,
                Some(NodeStatus::Pending | NodeStatus::Active) | None => false,
            }
        })
    }

    /// 节点已提交的出口决定（查询视图消费）。
    pub fn node_exits(&self, node_id: &str) -> Option<Vec<SuccessorDecision>> {
        self.node_exits.get(&Self::key(node_id)).cloned()
    }

    /// Replanning continuation 提交（#2087）：校验 + 合并图验证 + 入口激活。
    ///
    /// 校验固定顺序：非 Replanning 拒 → 结构（rejoin/entry 非空）→ rejoin
    /// target 合法性（既有 Pending 非 CompleteNode，非本次新建）→ rewrites
    /// 只作用 Pending → new_nodes 禁 CompleteNode → 合并图多入口校验 →
    /// 提交（激活入口、退役 remove、回 Executing）。
    pub fn replan(
        &mut self,
        command: crate::domain::tool_data::ReplanWorkflowCommand,
    ) -> Result<crate::domain::tool_data::ReplanResultData, WorkflowToolError> {
        use crate::domain::tool_data::ReplanResultData;

        let pending_nodes: Vec<String> = self
            .nodes
            .iter()
            .filter(|node| {
                self.node_status(node.node_id.as_str()) == Some(NodeStatus::Pending)
                    && node.kind != crate::domain::NodeKind::Complete
            })
            .map(|node| node.node_id.to_string())
            .collect();
        let legal_targets = self.legal_rejoin_targets();
        let blocking_reason = if pending_nodes.is_empty() {
            "no pending non-complete node can serve as a rejoin target; only the complete node remains".to_owned()
        } else {
            format!(
                "pending nodes {pending_nodes:?} are not valid rejoin targets (new continuation must rejoin an existing pending non-complete node)"
            )
        };
        let replan_error = |subject: &str| {
            if legal_targets.is_empty() {
                WorkflowToolError::WorkflowCannotContinue {
                    workflow_id: self.workflow_id.clone(),
                    pending_nodes: pending_nodes.clone(),
                    blocking_reason: blocking_reason.clone(),
                    suggested_actions: vec![
                        "workflow_create with supersedes_workflow_id to continue in a linked workflow"
                            .to_owned(),
                        "workflow_update(cancel, superseded_by=...) if the goal is abandoned"
                            .to_owned(),
                        "workflow_update(fail, summary=...) to stop explicitly".to_owned(),
                    ],
                }
            } else {
                WorkflowToolError::InvalidReplanInput {
                    subject: subject.to_owned(),
                    legal_rejoin_targets: legal_targets.clone(),
                    suggested_actions: vec![format!(
                        "fix replan input and retry using one of {legal_targets:?}; do not call supersede while replan is still possible"
                    )],
                }
            }
        };

        if self.active_mode != Some(ActiveMode::Replanning) {
            return Err(WorkflowToolError::WorkflowNotReplanning {
                workflow_id: self.workflow_id.clone(),
            });
        }
        if command.rejoin_edges.is_empty() {
            return Err(replan_error("rejoin_edges is required"));
        }
        if command.entry_node_ids.is_empty() {
            return Err(replan_error("entry_node_ids is required"));
        }

        let new_ids: Vec<&str> = command
            .new_nodes
            .iter()
            .map(|node| node.node_id.as_str())
            .collect();

        // new_nodes 禁含 CompleteNode（禁止创建/替换）。
        if command
            .new_nodes
            .iter()
            .any(|node| node.kind == crate::domain::NodeKind::Complete)
        {
            return Err(WorkflowToolError::GraphInvariantViolation {
                reason: crate::domain::GraphInvariantReason::MultipleCompleteNodes,
                subject: None,
            });
        }

        // rejoin target：必须 Replan 前已存在 + 当前 Pending + 非 CompleteNode
        // + 不在 new_nodes；from 必须属于 continuation 新节点。
        for rejoin in &command.rejoin_edges {
            if !new_ids.contains(&rejoin.from_node_id.as_str()) {
                return Err(replan_error(
                    "rejoin from_node must be a new continuation node",
                ));
            }
            let target_ok = !new_ids.contains(&rejoin.target_node_id.as_str())
                && self
                    .nodes
                    .iter()
                    .any(|node| node.node_id == rejoin.target_node_id)
                && self.node_status(rejoin.target_node_id.as_str()) == Some(NodeStatus::Pending)
                && !self.nodes.iter().any(|node| {
                    node.node_id == rejoin.target_node_id
                        && node.kind == crate::domain::NodeKind::Complete
                });
            if !target_ok {
                return Err(replan_error(&format!(
                    "illegal rejoin target {}",
                    rejoin.target_node_id
                )));
            }
        }

        // rewrites：update / remove 只能作用于当前 Pending 节点。
        if let Some(rewrites) = &command.pending_rewrites {
            for update in &rewrites.update {
                match self.node_status(update.node_id.as_str()) {
                    Some(NodeStatus::Pending) => {}
                    Some(_) => {
                        return Err(WorkflowToolError::NodeHistoryFrozen {
                            node_id: update.node_id.to_string(),
                        })
                    }
                    None => {
                        return Err(WorkflowToolError::NodeHistoryFrozen {
                            node_id: update.node_id.to_string(),
                        })
                    }
                }
            }
            for removed in &rewrites.remove {
                let is_complete = self.nodes.iter().any(|node| {
                    node.node_id.as_str() == removed.as_str()
                        && node.kind == crate::domain::NodeKind::Complete
                });
                let is_pending = self.node_status(removed.as_str()) == Some(NodeStatus::Pending);
                if is_complete || !is_pending {
                    return Err(WorkflowToolError::NodeHistoryFrozen {
                        node_id: removed.to_string(),
                    });
                }
            }
        }

        // ── 合并图（当前有效 DAG）──────────────────────────────────────
        // 节点：new_nodes + 原 Pending（remove 除外，update 覆盖定义）+ 原 CompleteNode。
        // 边：new_edges + rejoin_edges + 原 edges 中两端均在有效节点集内的边。
        let removed_ids: Vec<&str> = command
            .pending_rewrites
            .as_ref()
            .map(|rewrites| rewrites.remove.iter().map(|id| id.as_str()).collect())
            .unwrap_or_default();

        let mut effective_nodes: Vec<crate::domain::NodeDefinition> = Vec::new();
        for node in &self.nodes {
            let status = self
                .node_status(node.node_id.as_str())
                .unwrap_or(NodeStatus::Pending);
            let is_effective = (status == NodeStatus::Pending
                && !removed_ids.contains(&node.node_id.as_str()))
                || node.kind == crate::domain::NodeKind::Complete;
            if !is_effective {
                continue;
            }
            let mut definition = node.clone();
            if let Some(rewrites) = &command.pending_rewrites {
                for update in &rewrites.update {
                    if update.node_id == node.node_id {
                        if let Some(description) = &update.description {
                            definition.description = description.clone();
                        }
                        if let Some(role) = update.role {
                            definition.role = Some(role);
                        }
                        if let Some(criteria) = &update.completion_criteria {
                            definition.completion_criteria = Some(criteria.clone());
                        }
                    }
                }
            }
            effective_nodes.push(definition);
        }
        let effective_ids: Vec<String> = effective_nodes
            .iter()
            .map(|node| node.node_id.to_string())
            .collect();
        effective_nodes.extend(command.new_nodes.iter().cloned());

        let mut effective_edges: Vec<crate::domain::EdgeDefinition> = self
            .edges
            .iter()
            .filter(|edge| {
                effective_ids
                    .iter()
                    .any(|id| id == edge.from_node_id.as_str())
                    && effective_ids
                        .iter()
                        .any(|id| id == edge.to_node_id.as_str())
            })
            .cloned()
            .collect();
        effective_edges.extend(command.new_edges.iter().cloned());
        effective_edges.extend(command.rejoin_edges.iter().map(|rejoin| {
            crate::domain::EdgeDefinition {
                from_node_id: rejoin.from_node_id.clone(),
                to_node_id: rejoin.target_node_id.clone(),
            }
        }));

        // 多入口合并校验。
        let all_effective: Vec<&str> = effective_nodes
            .iter()
            .map(|node| node.node_id.as_str())
            .collect();
        let complete_ids: Vec<&str> = effective_nodes
            .iter()
            .filter(|node| node.kind == crate::domain::NodeKind::Complete)
            .map(|node| node.node_id.as_str())
            .collect();
        // 无自环。
        if effective_edges
            .iter()
            .any(|edge| edge.from_node_id == edge.to_node_id)
        {
            return Err(replan_error("self loop in merged graph"));
        }
        // 无环（三色 DFS）。
        if Self::merged_graph_has_cycle(&effective_edges, &all_effective) {
            return Err(replan_error("cycle in merged graph"));
        }
        // 每个 entry 存在到 CompleteNode 的有向路径（BFS 每 entry）。
        for entry in &command.entry_node_ids {
            if !Self::merged_graph_reaches(
                &effective_edges,
                entry.as_str(),
                &complete_ids
                    .iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>(),
            ) {
                return Err(replan_error(&format!(
                    "entry {entry} has no path to complete node"
                )));
            }
        }
        // 非完节点至少一个后继（有效图内）。
        let has_successor = |node_id: &str| {
            effective_edges
                .iter()
                .any(|edge| edge.from_node_id.as_str() == node_id)
        };
        for node in &effective_nodes {
            if node.kind != crate::domain::NodeKind::Complete
                && !has_successor(node.node_id.as_str())
            {
                return Err(replan_error(&format!(
                    "node {} has no successor in merged graph",
                    node.node_id
                )));
            }
        }

        // ── 提交 ─────────────────────────────────────────────────────
        // 1) remove：退役 Pending（节点与其未发生边一并移出定义）。
        if !removed_ids.is_empty() {
            self.nodes
                .retain(|node| !removed_ids.contains(&node.node_id.as_str()));
            self.edges
                .retain(|edge| !removed_ids.contains(&edge.from_node_id.as_str()));
            for removed in &removed_ids {
                self.node_states.remove(*removed);
                self.node_conclusions.remove(*removed);
                self.node_evidence.remove(*removed);
                self.node_exits.remove(*removed);
            }
        }
        // 2) update：覆盖定义。
        if let Some(rewrites) = &command.pending_rewrites {
            for update in &rewrites.update {
                if let Some(definition) = self
                    .nodes
                    .iter_mut()
                    .find(|node| node.node_id == update.node_id)
                {
                    if let Some(description) = &update.description {
                        definition.description = description.clone();
                    }
                    if let Some(role) = update.role {
                        definition.role = Some(role);
                    }
                    if let Some(criteria) = &update.completion_criteria {
                        definition.completion_criteria = Some(criteria.clone());
                    }
                }
            }
        }
        // 3) 新节点与边并入；rejoin 边并入静态 Edge。
        for node in &command.new_nodes {
            self.node_states
                .insert(node.node_id.to_string(), NodeStatus::Pending);
        }
        self.nodes.extend(command.new_nodes.iter().cloned());
        self.edges.extend(command.new_edges.iter().cloned());
        for rejoin in &command.rejoin_edges {
            self.edges.push(crate::domain::EdgeDefinition {
                from_node_id: rejoin.from_node_id.clone(),
                to_node_id: rejoin.target_node_id.clone(),
            });
        }
        // 4) 激活入口（入口即合并图无前缀依赖的新节点）。
        let mut activated = Vec::new();
        for entry in &command.entry_node_ids {
            if self.node_status(entry.as_str()) == Some(NodeStatus::Pending) {
                self.node_states
                    .insert(entry.to_string(), NodeStatus::Active);
                activated.push(entry.clone());
            }
        }
        // 5) 回 Executing；图已分裂，D2 简单出口不再适用。
        self.active_mode = Some(ActiveMode::Executing);
        self.had_replan = true;

        let mut applied: Vec<NodeId> = command
            .new_nodes
            .iter()
            .map(|node| node.node_id.clone())
            .collect();
        if let Some(rewrites) = &command.pending_rewrites {
            applied.extend(rewrites.update.iter().map(|update| update.node_id.clone()));
        }
        Ok(ReplanResultData {
            workflow_id: self.workflow_id.clone(),
            status: self.status(),
            active_mode: self.active_mode,
            activated_node_ids: activated,
            applied_node_ids: applied,
            retired_pending_node_ids: removed_ids.iter().map(|id| NodeId::new(*id)).collect(),
        })
    }

    /// 合并图环检测（三色 DFS）。
    fn merged_graph_has_cycle(edges: &[crate::domain::EdgeDefinition], node_ids: &[&str]) -> bool {
        use std::collections::HashMap;
        let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
        for edge in edges {
            adjacency
                .entry(edge.from_node_id.as_str())
                .or_default()
                .push(edge.to_node_id.as_str());
        }
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            White,
            Grey,
            Black,
        }
        let mut marks: HashMap<&str, Mark> = node_ids.iter().map(|id| (*id, Mark::White)).collect();
        fn visit<'a>(
            node_id: &'a str,
            adjacency: &HashMap<&'a str, Vec<&'a str>>,
            marks: &mut HashMap<&'a str, Mark>,
        ) -> bool {
            match marks.get(node_id) {
                Some(Mark::Grey) => return false,
                Some(Mark::Black) => return true,
                _ => {}
            }
            marks.insert(node_id, Mark::Grey);
            if let Some(successors) = adjacency.get(node_id) {
                for successor in successors {
                    if !visit(successor, adjacency, marks) {
                        return false;
                    }
                }
            }
            marks.insert(node_id, Mark::Black);
            true
        }
        for node_id in node_ids {
            if !visit(node_id, &adjacency, &mut marks) {
                return true;
            }
        }
        false
    }

    /// 合并图 BFS：从 start 是否可达任一目标节点。
    fn merged_graph_reaches(
        edges: &[crate::domain::EdgeDefinition],
        start: &str,
        targets: &[String],
    ) -> bool {
        use std::collections::{HashMap, HashSet, VecDeque};
        let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
        for edge in edges {
            adjacency
                .entry(edge.from_node_id.as_str())
                .or_default()
                .push(edge.to_node_id.as_str());
        }
        let mut visited: HashSet<&str> = HashSet::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        queue.push_back(start);
        visited.insert(start);
        while let Some(current) = queue.pop_front() {
            if targets.iter().any(|target| target == current) {
                return true;
            }
            if let Some(successors) = adjacency.get(current) {
                for successor in successors {
                    if visited.insert(successor) {
                        queue.push_back(successor);
                    }
                }
            }
        }
        false
    }

    /// 全量快照（#2083 持久化）。
    /// 恢复落盘失败时把内存 revision 退回，保证下一次提交仍可从磁盘上一代递增。
    pub(crate) fn reset_state_revision(&mut self, revision: u64) {
        self.state_revision = revision;
    }

    /// 生成下一次提交的候选快照：先递增内部 revision，再投影。
    pub fn snapshot_for_commit(&mut self) -> crate::domain::snapshot::WorkflowSnapshotData {
        self.state_revision = self.state_revision.saturating_add(1);
        self.to_snapshot()
    }

    pub fn to_snapshot(&self) -> crate::domain::snapshot::WorkflowSnapshotData {
        use crate::domain::snapshot::{NodeSnapshotEntry, WorkflowSnapshotData};
        let node_entries = self
            .nodes
            .iter()
            .map(|node| NodeSnapshotEntry {
                node_id: node.node_id.clone(),
                status: self
                    .node_status(node.node_id.as_str())
                    .unwrap_or(NodeStatus::Pending),
                conclusion: self
                    .node_conclusion(node.node_id.as_str())
                    .map(str::to_owned),
                evidence_refs: self
                    .node_evidence(node.node_id.as_str())
                    .unwrap_or_default(),
                exits: self.node_exits(node.node_id.as_str()).unwrap_or_default(),
                attempt: self
                    .node_attempts
                    .get(node.node_id.as_str())
                    .copied()
                    .unwrap_or(1),
                draft: self.node_drafts.get(node.node_id.as_str()).cloned(),
                attempts: self
                    .attempt_records
                    .get(node.node_id.as_str())
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect();
        WorkflowSnapshotData {
            workflow_id: self.workflow_id.clone(),
            revision: self.state_revision,
            name: self.name.clone(),
            objective: self.objective.clone(),
            objective_revisions: self.objective_revisions.clone(),
            resolution: self.resolution.clone(),
            superseded_by: self.superseded_by.clone(),
            supersedes: self.supersedes.clone(),
            inherited_objective: self.inherited_objective.clone(),
            root_node_id: self.root_node_id.clone(),
            selected_node_id: self.selected_node_id.clone(),
            node_context: self.node_context.clone(),
            nodes: self.nodes.clone(),
            edges: self.edges.clone(),
            node_entries,
            status: self.status,
            active_mode: self.active_mode,
            pending_mode: self.pending_mode,
            had_replan: self.had_replan,
            updated_at: self.updated_at.clone(),
        }
    }

    /// 从快照恢复（resume）；结构非法（如引用悬空）时 Corrupt 语义拒绝。
    pub fn from_snapshot(
        snapshot: crate::domain::snapshot::WorkflowSnapshotData,
    ) -> Result<Self, crate::ports::PersistenceError> {
        let corrupt = |subject: &str| crate::ports::PersistenceError::Corrupt(subject.to_owned());
        let mut node_states = std::collections::HashMap::new();
        let mut node_conclusions = std::collections::HashMap::new();
        let mut node_evidence = std::collections::HashMap::new();
        let mut node_exits = std::collections::HashMap::new();
        let mut node_attempts = std::collections::HashMap::new();
        let mut node_drafts = std::collections::HashMap::new();
        let mut attempt_records = std::collections::HashMap::new();
        for entry in &snapshot.node_entries {
            let known = snapshot
                .nodes
                .iter()
                .any(|node| node.node_id == entry.node_id);
            if !known {
                return Err(corrupt(&format!("unknown node {}", entry.node_id)));
            }
            node_states.insert(entry.node_id.to_string(), entry.status);
            if let Some(conclusion) = &entry.conclusion {
                node_conclusions.insert(entry.node_id.to_string(), conclusion.clone());
            }
            node_evidence.insert(entry.node_id.to_string(), entry.evidence_refs.clone());
            node_exits.insert(entry.node_id.to_string(), entry.exits.clone());
            node_attempts.insert(entry.node_id.to_string(), entry.attempt.max(1));
            if let Some(draft) = &entry.draft {
                node_drafts.insert(entry.node_id.to_string(), draft.clone());
            }
            let mut records = entry.attempts.clone();
            if records.is_empty() {
                let context = snapshot.node_context.get(entry.node_id.as_str());
                let current = entry.attempt.max(1);
                let state = match (&entry.draft, entry.status) {
                    (Some(draft), _) if draft.is_empty() => {
                        crate::domain::AttemptExecutionState::Running
                    }
                    (Some(_), _) => crate::domain::AttemptExecutionState::Returned,
                    (_, NodeStatus::Completed) => crate::domain::AttemptExecutionState::Returned,
                    (_, NodeStatus::Failed) => crate::domain::AttemptExecutionState::Failed,
                    _ if !entry.evidence_refs.is_empty() => {
                        crate::domain::AttemptExecutionState::Returned
                    }
                    _ => crate::domain::AttemptExecutionState::Reserved,
                };
                records.insert(
                    current,
                    crate::domain::AttemptRecord {
                        attempt: current,
                        state,
                        draft: entry.draft.clone(),
                        main_spans: context
                            .and_then(|state| state.main_spans_by_attempt.get(&current).cloned())
                            .unwrap_or_else(|| {
                                context
                                    .map(|state| state.main_spans.clone())
                                    .unwrap_or_default()
                            }),
                        evidence_refs: entry.evidence_refs.clone(),
                        recovery: Default::default(),
                    },
                );
                if let Some(context) = context {
                    for attempt in &context.abandoned_attempts {
                        records
                            .entry(*attempt)
                            .or_insert_with(|| crate::domain::AttemptRecord {
                                attempt: *attempt,
                                state: crate::domain::AttemptExecutionState::Abandoned,
                                draft: None,
                                main_spans: context
                                    .main_spans_by_attempt
                                    .get(attempt)
                                    .cloned()
                                    .unwrap_or_default(),
                                recovery: Default::default(),
                                evidence_refs: context
                                    .attempt_evidence
                                    .get(attempt)
                                    .cloned()
                                    .unwrap_or_default(),
                            });
                    }
                }
            }
            attempt_records.insert(entry.node_id.to_string(), records);
        }
        for node in &snapshot.nodes {
            node_states
                .entry(node.node_id.to_string())
                .or_insert(NodeStatus::Pending);
        }
        Ok(Self {
            workflow_id: snapshot.workflow_id,
            name: snapshot.name,
            objective: snapshot.objective,
            objective_revisions: snapshot.objective_revisions,
            resolution: snapshot.resolution,
            superseded_by: snapshot.superseded_by,
            supersedes: snapshot.supersedes,
            inherited_objective: snapshot.inherited_objective,
            root_node_id: snapshot.root_node_id,
            nodes: snapshot.nodes,
            edges: snapshot.edges,
            node_states,
            node_conclusions,
            node_evidence,
            node_exits,
            node_attempts,
            attempt_records,
            node_drafts,
            selected_node_id: snapshot.selected_node_id,
            node_context: snapshot.node_context,
            status: snapshot.status,
            active_mode: snapshot.active_mode,
            pending_mode: snapshot.pending_mode,
            had_replan: snapshot.had_replan,
            updated_at: snapshot.updated_at,
            state_revision: snapshot.revision,
        })
    }

    /// agent 结论草稿（D4）：当前 attempt 的权威记录优先。
    pub fn node_draft(&self, node_id: &str) -> Option<&str> {
        let current = self.node_attempt(node_id);
        if let Some(record) = self
            .attempt_records
            .get(node_id)
            .and_then(|records| records.get(&current))
        {
            return record.draft.as_deref();
        }
        self.node_drafts.get(node_id).map(String::as_str)
    }

    /// 写入 / 替换节点草稿（重派即替换，**不改节点状态**）。
    ///
    /// 权限：草稿由 Runtime 在 agent 完成时写入；Completed 仍必须由 main
    /// 显式提交（§6.3）。
    /// 捕获的派发归属在开始与结束都校验，禁止晚到结果写入已关闭/重派节点。
    pub(crate) fn check_dispatch_binding(
        &self,
        binding: &crate::ports::ServingNodeHint,
    ) -> Result<(), crate::ports::PersistenceError> {
        if self.status != WorkflowStatus::Active
            || self.active_mode != Some(ActiveMode::Executing)
            || self.node_status(binding.node_id.as_str()) != Some(NodeStatus::Active)
            || self.node_attempt(binding.node_id.as_str()) != binding.attempt
        {
            return Err(crate::ports::PersistenceError::Corrupt(format!(
                "orphan/abandoned Agent result: {}/{} attempt {}",
                binding.workflow_id, binding.node_id, binding.attempt
            )));
        }
        Ok(())
    }

    /// 重派时清理当前节点证据；旧 attempt 的副本已归档在自身 record。
    pub(crate) fn clear_node_evidence(&mut self, node_id: &str) {
        let current = self.node_attempt(node_id);
        if let Some(record) = self
            .attempt_records
            .get_mut(node_id)
            .and_then(|records| records.get_mut(&current))
        {
            record.evidence_refs.clear();
        }
        self.node_evidence.remove(node_id);
    }

    pub fn set_node_draft(&mut self, node_id: &str, draft: impl Into<String>) {
        let draft = draft.into();
        let current = self.node_attempt(node_id);
        let record = self
            .attempt_records
            .entry(node_id.to_owned())
            .or_default()
            .entry(current)
            .or_insert_with(|| crate::domain::AttemptRecord::new(current));
        record.draft = Some(draft.clone());
        self.node_drafts.insert(node_id.to_owned(), draft);
    }

    /// 当前 attempt 的权威执行记录。
    pub fn attempt_record(
        &self,
        node_id: &str,
        attempt: u32,
    ) -> Option<&crate::domain::AttemptRecord> {
        self.attempt_records
            .get(node_id)
            .and_then(|records| records.get(&attempt))
    }

    /// RR7：当前图中仍可作为 Replan rejoin target 的节点（Pending、非 Complete、可到 Complete）。
    pub fn legal_rejoin_targets(&self) -> Vec<String> {
        let Some(complete_id) = self
            .nodes
            .iter()
            .find(|node| node.kind == crate::domain::NodeKind::Complete)
            .map(|node| node.node_id.clone())
        else {
            return Vec::new();
        };
        let mut targets = Vec::new();
        for node in &self.nodes {
            if node.kind == crate::domain::NodeKind::Complete
                || self.node_status(node.node_id.as_str())
                    != Some(crate::domain::NodeStatus::Pending)
            {
                continue;
            }
            if self.can_reach_complete(node.node_id.as_str(), complete_id.as_str()) {
                targets.push(node.node_id.to_string());
            }
        }
        targets.sort();
        targets
    }

    fn can_reach_complete(&self, start: &str, complete_id: &str) -> bool {
        let mut stack = vec![start.to_owned()];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(current) = stack.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if current == complete_id {
                return true;
            }
            for edge in &self.edges {
                if edge.from_node_id.as_str() == current {
                    stack.push(edge.to_node_id.to_string());
                }
            }
        }
        false
    }

    /// 是否已有执行历史（用于区分“从未执行的真实空图”和“索引缺失”）。
    pub fn has_execution_history(&self) -> bool {
        self.attempt_records.values().any(|records| {
            records.values().any(|record| {
                record.state != crate::domain::AttemptExecutionState::Reserved
                    || record.draft.is_some()
                    || !record.main_spans.is_empty()
                    || !record.evidence_refs.is_empty()
            })
        }) || self
            .node_evidence
            .values()
            .any(|evidence| !evidence.is_empty())
            || self.node_context.values().any(|state| {
                state.completion_seq > 0
                    || !state.main_spans.is_empty()
                    || !state.attempt_evidence.is_empty()
            })
            || self.nodes.iter().any(|node| {
                matches!(
                    self.node_status(node.node_id.as_str()),
                    Some(
                        crate::domain::NodeStatus::Completed
                            | crate::domain::NodeStatus::Failed
                            | crate::domain::NodeStatus::Stopped
                            | crate::domain::NodeStatus::Skipped
                    )
                )
            })
    }

    /// 指定节点仍在执行的 attempt 序号（含历史 attempt）；用于节点完成准入。
    pub fn running_attempt_ids(&self, node_id: &str) -> Vec<u32> {
        self.attempt_records
            .get(node_id)
            .map(|records| {
                records
                    .iter()
                    .filter(|(_, record)| {
                        record.state == crate::domain::AttemptExecutionState::Running
                    })
                    .map(|(attempt, _)| *attempt)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 启动恢复：进程退出后仍为 `Running` 的 attempt 一律标记中断并归档。
    ///
    /// 外部副作用是否已发生无法从 Workflow 侧判定，因此恢复为 `Abandoned` +
    /// `AttemptRecovery::Interrupted`，只解除“仍在运行”的假象，不自动重放。
    pub(crate) fn recover_interrupted_attempts(&mut self) -> Vec<(String, u32)> {
        let mut changed = Vec::new();
        for (node_id, records) in &mut self.attempt_records {
            for (attempt, record) in records {
                if record.state == crate::domain::AttemptExecutionState::Running {
                    record.state = crate::domain::AttemptExecutionState::Abandoned;
                    record.recovery = crate::domain::AttemptRecovery::Interrupted;
                    changed.push((node_id.clone(), *attempt));
                }
            }
        }
        changed
    }

    /// 仍未人工确认的中断执行，用于恢复提示。
    pub fn interrupted_attempts(&self) -> Vec<(String, u32)> {
        let mut interrupted = Vec::new();
        for (node_id, records) in &self.attempt_records {
            if self.node_status(node_id) != Some(crate::domain::NodeStatus::Active) {
                continue;
            }
            let current = self.node_attempt(node_id);
            for (attempt, record) in records {
                if *attempt == current
                    && record.recovery == crate::domain::AttemptRecovery::Interrupted
                {
                    interrupted.push((node_id.clone(), *attempt));
                }
            }
        }
        interrupted
    }

    /// 开始派发：仅允许把当前 `Reserved` attempt 推进到 `Running`。
    pub(crate) fn begin_dispatch_attempt(
        &mut self,
        node_id: &str,
        attempt: u32,
    ) -> Result<(), crate::ports::PersistenceError> {
        if self.node_attempt(node_id) != attempt {
            return Err(crate::ports::PersistenceError::Corrupt(format!(
                "stale dispatch attempt: node {node_id} current={} requested={attempt}",
                self.node_attempt(node_id)
            )));
        }
        let record = self
            .attempt_records
            .entry(node_id.to_owned())
            .or_default()
            .entry(attempt)
            .or_insert_with(|| crate::domain::AttemptRecord::new(attempt));
        if record.state != crate::domain::AttemptExecutionState::Reserved {
            return Err(crate::ports::PersistenceError::Corrupt(format!(
                "attempt already occupied: node {node_id} attempt {attempt} state={:?}",
                record.state
            )));
        }
        record.state = crate::domain::AttemptExecutionState::Running;
        Ok(())
    }

    /// 收口派发：Running → Returned/Failed/Cancelled；空结果由状态区分，不靠空草稿。
    pub(crate) fn finish_dispatch_attempt(
        &mut self,
        node_id: &str,
        attempt: u32,
        draft: String,
        evidence: &[EvidenceRef],
        terminal: crate::domain::AttemptTerminal,
    ) -> Result<(), crate::ports::PersistenceError> {
        if self.node_attempt(node_id) != attempt {
            return Err(crate::ports::PersistenceError::Corrupt(format!(
                "orphan/abandoned Agent result: node {node_id} current={} result={attempt}",
                self.node_attempt(node_id)
            )));
        }
        let record = self
            .attempt_records
            .entry(node_id.to_owned())
            .or_default()
            .entry(attempt)
            .or_insert_with(|| crate::domain::AttemptRecord::new(attempt));
        if record.state != crate::domain::AttemptExecutionState::Running {
            return Err(crate::ports::PersistenceError::Corrupt(format!(
                "attempt not running: node {node_id} attempt {attempt} state={:?}",
                record.state
            )));
        }
        record.state = terminal.state();
        record.draft = Some(draft.clone());
        for item in evidence {
            if !record.evidence_refs.contains(item) {
                record.evidence_refs.push(item.clone());
            }
        }
        self.node_drafts.insert(node_id.to_owned(), draft);
        self.node_evidence
            .insert(node_id.to_owned(), record.evidence_refs.clone());
        Ok(())
    }

    /// main 提交时的草稿采纳：显式 conclusion 优先，空则回退到草稿。
    fn adopt_conclusion(&self, node_id: &str, conclusion: Option<String>) -> Option<String> {
        match conclusion.map(|text| text.trim().to_owned()) {
            Some(text) if !text.is_empty() => Some(text),
            _ => self.node_draft(node_id).map(str::to_owned),
        }
    }

    /// 节点当前 attempt 序号（D4：一次 agent 派发 = 一个 attempt）。
    pub fn node_attempt(&self, node_id: &str) -> u32 {
        self.node_attempts.get(node_id).copied().unwrap_or(1)
    }

    /// 开启节点的新 attempt（重派）；返回递增后的序号。
    ///
    /// 语义：旧 attempt 的过程在 trace 里已落 `Abandoned` 事件，这里只推进
    /// 计数——重派**不触发 replan**（D4）。
    pub fn open_node_attempt(&mut self, node_id: &str) -> u32 {
        let key = node_id.to_owned();
        let next = self.node_attempts.get(&key).copied().unwrap_or(1) + 1;
        self.node_attempts.insert(key.clone(), next);
        self.attempt_records
            .entry(key)
            .or_default()
            .insert(next, crate::domain::AttemptRecord::new(next));
        next
    }

    /// 显式重派同一节点：旧执行必须已交回/失败/取消/仅预留；Running 不得被覆盖。
    pub fn redispatch_node(&mut self, node_id: &str) -> Result<u32, WorkflowToolError> {
        if self.node_status(node_id) != Some(NodeStatus::Active) {
            return Err(WorkflowToolError::NodeNotActive {
                node_id: node_id.to_owned(),
            });
        }
        let previous_attempt = self.node_attempt(node_id);
        let record = self
            .attempt_records
            .entry(node_id.to_owned())
            .or_default()
            .entry(previous_attempt)
            .or_insert_with(|| crate::domain::AttemptRecord::new(previous_attempt));
        if record.state == crate::domain::AttemptExecutionState::Running {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "cannot redispatch an attempt that is still Running".to_owned(),
            });
        }
        record.state = crate::domain::AttemptExecutionState::Abandoned;
        let evidence = record.evidence_refs.clone();
        let spans = record.main_spans.clone();
        let state = self.node_context.entry(node_id.to_owned()).or_default();
        state.attempt_evidence.insert(previous_attempt, evidence);
        if !state.abandoned_attempts.contains(&previous_attempt) {
            state.abandoned_attempts.push(previous_attempt);
        }
        state
            .main_spans_by_attempt
            .entry(previous_attempt)
            .or_insert(spans);
        self.node_evidence.remove(node_id);
        self.node_drafts.remove(node_id);
        Ok(self.open_node_attempt(node_id))
    }

    /// 是否仍是最小图 `plan → done`（D2 前提之一）。
    ///
    /// 判定只看结构：恰好两个节点、恰好一条边、一个 Work root 指向一个
    /// Complete 节点。结构等价于「未分裂」，再叠加 `had_replan` 兜底覆盖
    /// 「replan 后节点数恰好回到 2」的理论情形。
    pub fn is_minimal_graph(&self) -> bool {
        if self.nodes.len() != 2 || self.edges.len() != 1 {
            return false;
        }
        let edge = &self.edges[0];
        let root = self
            .nodes
            .iter()
            .find(|node| node.node_id == edge.from_node_id);
        let done = self
            .nodes
            .iter()
            .find(|node| node.node_id == edge.to_node_id);
        matches!(
            (root, done),
            (Some(root), Some(done))
                if root.kind == crate::domain::NodeKind::Work
                    && done.kind == crate::domain::NodeKind::Complete
                    && edge.from_node_id == self.root_node_id
        )
    }

    /// D2 简单出口是否成立：最小图 + 未 replan + 仍 Active(Executing)。
    pub fn simple_exit_eligible(&self) -> bool {
        self.status == WorkflowStatus::Active
            && self.active_mode == Some(ActiveMode::Executing)
            && !self.had_replan
            && self.is_minimal_graph()
    }

    /// 是否发生过 Replan（诊断/测试）。
    pub fn had_replan(&self) -> bool {
        self.had_replan
    }

    /// D2 简单出口：一次提交内完成 CompleteNode + 整个 Workflow。
    ///
    /// 前提由 [`Self::simple_exit_eligible`] 保证（最小图、未 replan、
    /// `Active(Executing)`）。CompleteNode 在最小图里没有实际工作，其结论
    /// 取 plan 节点提交的结论；不要求调用方再补一次显式 complete。
    pub fn complete_via_simple_exit(
        &mut self,
        summary: &str,
        resolved_revision: u64,
    ) -> Result<(), WorkflowToolError> {
        if !self.simple_exit_eligible() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "simple exit requires a minimal, never-replanned graph".to_owned(),
            });
        }
        self.validate_resolved_revision(resolved_revision)?;
        let complete_node_id = self
            .nodes
            .iter()
            .find(|node| node.kind == crate::domain::NodeKind::Complete)
            .map(|node| node.node_id.clone())
            .ok_or_else(|| WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "complete node is missing".to_owned(),
            })?;
        self.node_states
            .insert(complete_node_id.to_string(), NodeStatus::Completed);
        self.node_conclusions
            .entry(complete_node_id.to_string())
            .or_insert_with(|| summary.to_owned());
        self.complete_revision(summary, resolved_revision)
    }

    fn ensure_not_terminal(&self) -> Result<(), WorkflowToolError> {
        if matches!(
            self.status,
            WorkflowStatus::Completed | WorkflowStatus::Cancelled | WorkflowStatus::Failed
        ) {
            return Err(WorkflowToolError::WorkflowAlreadyTerminal {
                workflow_id: self.workflow_id.clone(),
            });
        }
        Ok(())
    }

    /// Inactive → Active，按 pending_mode 恢复。
    pub fn activate(&mut self) -> Result<(), WorkflowToolError> {
        self.ensure_not_terminal()?;
        if self.status != WorkflowStatus::Inactive {
            return Err(WorkflowToolError::WorkflowNotActive {
                workflow_id: self.workflow_id.clone(),
            });
        }
        self.status = WorkflowStatus::Active;
        self.active_mode = Some(self.pending_mode.unwrap_or(ActiveMode::Executing));
        Ok(())
    }

    /// Active(Executing|Replanning) → Inactive，保留 pending_mode。
    pub fn deactivate(&mut self) -> Result<(), WorkflowToolError> {
        self.ensure_not_terminal()?;
        if self.status != WorkflowStatus::Active {
            return Err(WorkflowToolError::WorkflowNotActive {
                workflow_id: self.workflow_id.clone(),
            });
        }
        // 设计 §2.1：仅 Replanning 挂起保留待恢复模式；Executing 挂起后
        // activate 默认回 Executing，pending_mode 为 None。
        self.pending_mode =
            (self.active_mode == Some(ActiveMode::Replanning)).then_some(ActiveMode::Replanning);
        self.status = WorkflowStatus::Inactive;
        self.active_mode = None;
        Ok(())
    }

    pub fn objective_revisions(&self) -> &[crate::domain::ObjectiveRevision] {
        &self.objective_revisions
    }

    pub fn resolution(&self) -> Option<&crate::domain::ObjectiveResolution> {
        self.resolution.as_ref()
    }

    pub fn superseded_by(&self) -> Option<&str> {
        self.superseded_by.as_deref()
    }

    pub fn supersedes(&self) -> Option<&str> {
        self.supersedes.as_deref()
    }

    pub fn inherited_objective(&self) -> Option<&crate::domain::InheritedObjective> {
        self.inherited_objective.as_ref()
    }

    pub(crate) fn set_supersedes(
        &mut self,
        supersedes: Option<String>,
        inherited: Option<crate::domain::InheritedObjective>,
    ) {
        self.supersedes = supersedes;
        self.inherited_objective = inherited;
    }

    pub fn current_objective(&self) -> (&str, u64) {
        (&self.objective, self.objective_revision())
    }

    pub fn has_failed_node(&self) -> bool {
        self.nodes.iter().any(|node| {
            self.node_status(node.node_id.as_str()) == Some(crate::domain::NodeStatus::Failed)
        })
    }

    pub fn objective_revision(&self) -> u64 {
        self.objective_revisions.len() as u64
    }

    /// 追加目标修订：必须由用户答复 evidence 驱动，原始 objective 不覆盖。
    pub fn revise_objective(
        &mut self,
        text: &str,
        reason: &str,
        evidence: &[EvidenceRef],
        recorded_at: &str,
    ) -> Result<u64, WorkflowToolError> {
        self.ensure_not_terminal()?;
        if text.trim().is_empty() || reason.trim().is_empty() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "revise requires non-empty objective and reason".to_owned(),
            });
        }
        if text.trim() == self.objective.trim() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "revise objective must differ from the current objective".to_owned(),
            });
        }
        if !evidence
            .iter()
            .any(|item| item.kind == crate::domain::tool_data::EvidenceKind::UserMessage)
        {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "revise requires user-message evidence".to_owned(),
            });
        }
        let revision = self.objective_revision() + 1;
        self.objective_revisions
            .push(crate::domain::ObjectiveRevision {
                revision,
                text: text.trim().to_owned(),
                reason: reason.trim().to_owned(),
                recorded_at: recorded_at.to_owned(),
            });
        self.objective = text.trim().to_owned();
        self.updated_at = recorded_at.to_owned();
        Ok(revision)
    }

    /// complete：仅 Active(Executing) 且 CompleteNode 已完成、无 Active Node，
    /// 并绑定当前目标 revision。
    pub fn complete_revision(
        &mut self,
        summary: &str,
        resolved_revision: u64,
    ) -> Result<(), WorkflowToolError> {
        self.validate_resolved_revision(resolved_revision)?;
        self.complete(summary)?;
        self.resolution = Some(crate::domain::ObjectiveResolution {
            revision: resolved_revision,
            summary: summary.to_owned(),
        });
        Ok(())
    }

    /// stale 目标版本校验（不修改状态）。
    pub fn validate_resolved_revision(
        &self,
        resolved_revision: u64,
    ) -> Result<(), WorkflowToolError> {
        if resolved_revision != self.objective_revision() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: format!(
                    "resolved objective revision {resolved_revision} is stale; current revision is {}",
                    self.objective_revision()
                ),
            });
        }
        Ok(())
    }

    /// complete：仅 Active(Executing) 且 CompleteNode 已完成、无 Active Node。
    pub fn complete(&mut self, summary: &str) -> Result<(), WorkflowToolError> {
        self.ensure_not_terminal()?;
        if self.status != WorkflowStatus::Active {
            return Err(WorkflowToolError::WorkflowNotActive {
                workflow_id: self.workflow_id.clone(),
            });
        }
        if self.active_mode == Some(ActiveMode::Replanning) {
            return Err(WorkflowToolError::WorkflowReplanning {
                workflow_id: self.workflow_id.clone(),
            });
        }
        if summary.trim().is_empty() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "summary is required for complete".to_owned(),
            });
        }
        let complete_done = self.nodes.iter().any(|node| {
            node.kind == crate::domain::NodeKind::Complete
                && self.node_status(node.node_id.as_str()) == Some(NodeStatus::Completed)
        });
        let no_active = self
            .node_ids_with_status(NodeStatus::Active)
            .next()
            .is_none();
        if !complete_done || !no_active {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: if complete_done {
                    "active nodes remain".to_owned()
                } else {
                    "complete node has no conclusion".to_owned()
                },
            });
        }
        self.status = WorkflowStatus::Completed;
        self.active_mode = None;
        self.pending_mode = None;
        Ok(())
    }

    /// cancel：Active 任意模式或 Inactive 均可。
    pub fn cancel(&mut self, reason: &str) -> Result<(), WorkflowToolError> {
        self.ensure_not_terminal()?;
        if reason.trim().is_empty() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "reason is required for cancel".to_owned(),
            });
        }
        self.status = WorkflowStatus::Cancelled;
        self.active_mode = None;
        self.pending_mode = None;
        Ok(())
    }

    pub fn supersede(
        &mut self,
        reason: &str,
        replacement_workflow_id: &str,
    ) -> Result<(), WorkflowToolError> {
        self.cancel(reason)?;
        self.superseded_by = Some(replacement_workflow_id.to_owned());
        Ok(())
    }

    pub fn mark_superseded_by(&mut self, replacement_workflow_id: &str) {
        self.superseded_by = Some(replacement_workflow_id.to_owned());
    }

    /// fail：仅 Active(Replanning)。
    pub fn fail(&mut self, reason: &str) -> Result<(), WorkflowToolError> {
        self.ensure_not_terminal()?;
        if self.status != WorkflowStatus::Active {
            return Err(WorkflowToolError::WorkflowNotActive {
                workflow_id: self.workflow_id.clone(),
            });
        }
        if self.active_mode != Some(ActiveMode::Replanning) {
            return Err(WorkflowToolError::WorkflowNotReplanning {
                workflow_id: self.workflow_id.clone(),
            });
        }
        if reason.trim().is_empty() {
            return Err(WorkflowToolError::CompletionConditionsUnsatisfied {
                subject: "reason is required for fail".to_owned(),
            });
        }
        self.status = WorkflowStatus::Failed;
        self.active_mode = None;
        self.pending_mode = None;
        Ok(())
    }

    /// Kernel 计算的当前合法操作提示（仅为提示，不构成授权）。
    pub fn allowed_actions(&self) -> Vec<AllowedAction> {
        match (self.status, self.active_mode) {
            (WorkflowStatus::Active, Some(ActiveMode::Executing)) => vec![
                AllowedAction::Deactivate,
                AllowedAction::Complete,
                AllowedAction::Cancel,
                AllowedAction::Revise,
                AllowedAction::NodeComplete,
                AllowedAction::NodeFail,
            ],
            (WorkflowStatus::Active, Some(ActiveMode::Replanning)) => vec![
                AllowedAction::Replan,
                AllowedAction::Fail,
                AllowedAction::Cancel,
                AllowedAction::Deactivate,
            ],
            (WorkflowStatus::Inactive, _) => vec![
                AllowedAction::Activate,
                AllowedAction::Cancel,
                AllowedAction::Revise,
            ],
            (WorkflowStatus::Completed | WorkflowStatus::Cancelled | WorkflowStatus::Failed, _) => {
                Vec::new()
            }
            (WorkflowStatus::Active, None) => Vec::new(),
        }
    }
}
