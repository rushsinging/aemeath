//! 六个 Workflow Tool 的协议类型（设计文档 §5.1–§5.7）。
//!
//! LLM 面向的 schema 载体；执行时由 adapter 映射为 `workflow` crate 的
//! 领域命令 / 查询，再由 `WorkflowToolBackend` 完成业务校验与提交。

use serde::{Deserialize, Serialize};

/// 节点类型三分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowNodeKindInput {
    /// 普通业务工作节点；root 也属于此类。
    Work,
    /// 通用确认语义节点。
    Confirm,
    /// 唯一正常拓扑出口；不执行可能失败的业务工作。
    Complete,
}

/// 节点角色六元封闭集合（MVP 仅语义标签，不驱动 Tool 裁剪）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRoleInput {
    Planner,
    Explorer,
    Architect,
    Implementer,
    Verifier,
    Reviewer,
}

/// 证据引用类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowEvidenceKindInput {
    ToolResult,
    SubAgentOutput,
    BackgroundTask,
    UserMessage,
}

/// Workflow 聚合状态（仅用于列表过滤）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStatusInput {
    Active,
    Inactive,
    Completed,
    Cancelled,
    Failed,
}

/// 聚合生命周期动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowLifecycleActionInput {
    /// Inactive → Active，按 pending_mode 恢复模式。
    Activate,
    /// Active(Executing|Replanning) → Inactive，保留 pending_mode。
    Deactivate,
    /// 仅 Active(Executing) 允许；需交付摘要。
    Complete,
    /// Active 任意模式或 Inactive → Cancelled；需理由。
    Cancel,
    /// 仅 Active(Replanning) 允许；需失败原因。
    Fail,
    /// 追加由用户答复驱动的目标修订；需 objective、summary 与 user_message evidence。
    Revise,
}

/// 节点动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowNodeActionInput {
    Complete,
    Serve,
    Redispatch,
    Fail,
}

/// 节点完成的范围。缺省为 `node`，避免计划完成被误判为整个目标完成。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowCompletionScopeInput {
    Node,
    Workflow,
}

/// 证据引用的可解析定位（#2160）：指向 canonical 存档中的某条消息。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowEvidenceLocatorInput {
    /// `ses_` typed id。
    pub session_id: String,
    /// `run_` typed id（sub run 复用同一类型）。
    pub run_id: String,
    /// `stp_` typed id。
    pub step_id: String,
    /// 该 RunStep 成员内的消息序号。
    pub message_index: u32,
}

/// 证据引用。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowEvidenceRefInput {
    /// 可解析定位（形状合法即可，不要求实体存在）。
    pub locator: WorkflowEvidenceLocatorInput,
    pub kind: WorkflowEvidenceKindInput,
}

/// 节点出口决定。
///
/// 意图由 [`WorkflowSuccessorTargetInput`] 的 `action` 显式声明，不再按
/// `node_id` 是否存在推断；旧格式（顶层 `node_id` / `kind` / `role`）不被接受。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowSuccessorInput {
    pub target: WorkflowSuccessorTargetInput,
    /// 为何进入该后继；必填非空。
    pub reason: String,
}

/// 出口目标：选择既有直接后继，或创建新节点。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WorkflowSuccessorTargetInput {
    /// 选择当前节点已有的直接后继。
    Select {
        /// 既有直接后继的真实 `wnd_` id（取自 workflow_query，原样复制）。
        node_id: String,
    },
    /// 创建一个新节点，并把它接到 `next_node_id`（同一原子提交）。
    Create {
        node: WorkflowNewNodeInput,
        /// 新节点之后的既有直接后继；必须在本次调用前已存在，且能到达 done。
        next_node_id: String,
    },
}

/// `create` 分支的新节点定义；真实 `wnd_` id 由系统生成。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowNewNodeInput {
    /// 仅允许 `work` / `confirm`；done 由系统唯一持有。
    pub node_kind: WorkflowNodeKindInput,
    /// `node_kind=work` 必填（六选一）；`confirm` 禁止传。
    #[serde(default)]
    pub role: Option<WorkflowRoleInput>,
    /// 节点要做什么 / 确认什么，必填非空。
    pub description: String,
    /// 完成判定标准，必填非空。
    pub completion_criteria: String,
}

/// 节点定义。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowNodeInput {
    /// 节点序号（0 基，即 nodes 数组下标）；真正的 node id 由 Workflow 自动生成。
    #[serde(default)]
    pub index: usize,
    pub kind: WorkflowNodeKindInput,
    /// kind = work 时必填；confirm / complete 禁止。
    #[serde(default)]
    pub role: Option<WorkflowRoleInput>,
    /// 节点要做什么 / 确认什么 / 完成定义。
    pub description: String,
    #[serde(default)]
    pub completion_criteria: Option<String>,
}

/// 静态 Edge；不含业务条件。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowEdgeInput {
    /// 起点在 nodes 数组中的下标（LLM 不填 node id，由系统映射）。
    pub from_index: usize,
    /// 终点在 nodes 数组中的下标。
    pub to_index: usize,
}

/// Replan 的历史边界。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowReplanBoundaryInput {
    /// 触发 Replanning 的 Failed Node。
    pub trigger_node_id: String,
    /// 同一提交中被转为 Stopped 的其他并行 Active Node。
    #[serde(default)]
    pub stopped_node_ids: Vec<String>,
    #[serde(default)]
    pub frozen_fact_refs: Vec<WorkflowEvidenceRefInput>,
}

/// continuation 的重入边。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowRejoinEdgeInput {
    /// continuation 出口在 new_nodes 中的下标（新节点 id 由系统生成）。
    pub from_index: usize,
    /// 既有 Pending 非 CompleteNode，不得是本轮新建节点或 CompleteNode。
    pub target_node_id: String,
}

/// 尚未生效结构的字段更新。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowPendingNodeUpdateInput {
    pub node_id: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub role: Option<WorkflowRoleInput>,
    #[serde(default)]
    pub completion_criteria: Option<String>,
}

/// 尚未生效结构的重组声明。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowPendingRewritesInput {
    pub update: Vec<WorkflowPendingNodeUpdateInput>,
    pub remove: Vec<String>,
}

/// `workflow_create` 输入。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowCreateInput {
    /// 本次调用意图（仅用于 TUI 卡片标题语义化展示，不参与校验）。
    #[serde(default)]
    pub goal: Option<String>,
    /// 简短名称。
    pub name: String,
    /// 完成目标。
    pub objective: String,
    /// root 在 nodes 数组中的下标（node id 由系统自动生成，LLM 不填 id）。
    pub root_index: usize,
    /// 完整 DAG 的节点集合。
    pub nodes: Vec<WorkflowNodeInput>,
    /// 完整 DAG 的边集合。
    pub edges: Vec<WorkflowEdgeInput>,
    /// S5：原子取代旧 Workflow；旧图必须已有失败证据且处于 Replanning。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_workflow_id: Option<String>,
}

/// `workflow_list` 输入。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowListInput {
    /// 本次调用意图（仅用于 TUI 卡片标题语义化展示，不参与校验）。
    #[serde(default)]
    pub goal: Option<String>,
    /// 按状态过滤；省略返回全部。
    pub status: Option<WorkflowStatusInput>,
    /// 分页大小，默认 20，上限 100。
    pub limit: Option<usize>,
    /// 分页起点，默认 0。
    pub offset: Option<usize>,
}

/// `workflow_query` 输入。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowQueryInput {
    /// 本次调用意图（仅用于 TUI 卡片标题语义化展示，不参与校验）。
    #[serde(default)]
    pub goal: Option<String>,
    /// 目标 Workflow 的 wfl_ id；省略时由系统解析当前唯一 Active Workflow。
    #[serde(default)]
    pub workflow_id: String,
    /// 是否附带执行事实摘要；默认 false。
    #[serde(default)]
    pub include_facts: Option<bool>,
}

/// `workflow_update` 输入。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowUpdateInput {
    /// 本次调用意图（仅用于 TUI 卡片标题语义化展示，不参与校验）。
    #[serde(default)]
    pub goal: Option<String>,
    /// 目标 Workflow 的 wfl_ id；省略时由系统解析当前唯一 Active Workflow。
    #[serde(default)]
    pub workflow_id: String,
    pub action: WorkflowLifecycleActionInput,
    /// complete 必填交付摘要；fail 必填失败原因；cancel 必填理由；其他动作禁止。
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub evidence_refs: Option<Vec<WorkflowEvidenceRefInput>>,
    /// revise 必填：新的当前目标；其他动作禁止。
    #[serde(default)]
    pub objective: Option<String>,
    /// complete 必填：本次收口对应的当前目标 revision（初始 0，从 workflow_query 读取）。
    #[serde(default)]
    pub resolved_revision: Option<u64>,
    /// cancel 可选：新 Workflow 取代本图时填写其 wfl_ id。
    #[serde(default)]
    pub superseded_by: Option<String>,
}

/// `workflow_update_node` 输入。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowNodeUpdateInput {
    /// 本次调用意图（仅用于 TUI 卡片标题语义化展示，不参与校验）。
    #[serde(default)]
    pub goal: Option<String>,
    /// 目标 Workflow 的 wfl_ id；省略时由系统解析当前唯一 Active Workflow。
    #[serde(default)]
    pub workflow_id: String,
    /// 当前服务节点的 wnd_ id；省略时要求恰有一个 Active work 节点。
    #[serde(default)]
    pub node_id: String,
    pub action: WorkflowNodeActionInput,
    /// 仅 action=complete 有效：`node`（默认）只完成节点；`workflow` 显式确认整个
    /// 用户目标完成，并仅对未拆分的最小图执行 D2 原子收口。
    #[serde(default)]
    pub completion_scope: Option<WorkflowCompletionScopeInput>,
    #[serde(default)]
    pub conclusion: String,
    #[serde(default)]
    pub evidence_refs: Option<Vec<WorkflowEvidenceRefInput>>,
    /// complete 且非 CompleteNode 时必填、至少一个；fail 与 CompleteNode 完成时禁止。
    #[serde(default)]
    pub successors: Option<Vec<WorkflowSuccessorInput>>,
    /// completion_scope=workflow 必填：收口对应的当前目标 revision（初始 0，从 workflow_query 读取）。
    #[serde(default)]
    pub resolved_revision: Option<u64>,
    /// 本次产出取代的同图已完成旧节点 id；空或省略表示不取代。
    #[serde(default)]
    pub supersedes: Option<Vec<String>>,
}

/// `workflow_replan` 输入。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WorkflowReplanInput {
    /// 本次调用意图（仅用于 TUI 卡片标题语义化展示，不参与校验）。
    #[serde(default)]
    pub goal: Option<String>,
    /// 目标 Workflow 的 wfl_ id；省略时由系统解析当前唯一 Active Workflow。
    #[serde(default)]
    pub workflow_id: String,
    pub boundary: WorkflowReplanBoundaryInput,
    /// continuation 新增节点；仅重组 Pending 时可为空。
    #[serde(default)]
    pub new_nodes: Option<Vec<WorkflowNodeInput>>,
    #[serde(default)]
    pub new_edges: Option<Vec<WorkflowEdgeInput>>,
    /// continuation 入口在 new_nodes 中的下标，至少一个（id 由系统生成）。
    pub entry_indexes: Vec<usize>,
    /// 汇入原 Graph 的重入边，至少一条。
    pub rejoin_edges: Vec<WorkflowRejoinEdgeInput>,
    #[serde(default)]
    pub pending_rewrites: Option<WorkflowPendingRewritesInput>,
}

/// 节点计数摘要。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowNodeSummaryResult {
    pub pending: usize,
    pub active: usize,
    pub completed: usize,
    pub failed: usize,
    pub stopped: usize,
}

/// Workflow 列表摘要项。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowSummaryResult {
    pub workflow_id: String,
    pub name: String,
    pub status: String,
    pub active_mode: Option<String>,
    pub pending_mode: Option<String>,
    pub node_summary: WorkflowNodeSummaryResult,
    pub updated_at: String,
}

/// `workflow_create` 结果。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowCreateResult {
    #[serde(default)]
    pub workflow_id: String,
    /// 节点 index → 系统生成的真实 node id（LLM 后续引用的唯一来源）。
    #[serde(default)]
    pub node_ids: Vec<String>,
    pub status: String,
    pub active_mode: Option<String>,
    pub root_node_id: String,
    pub complete_node_id: String,
    pub node_count: usize,
}

/// `workflow_list` 结果。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowListResult {
    pub workflows: Vec<WorkflowSummaryResult>,
    /// 满足过滤条件的总数，不受分页影响。
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
}

/// 节点视图。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowNodeViewResult {
    pub node_id: String,
    pub kind: String,
    pub role: Option<String>,
    pub status: String,
    pub description: String,
    pub completion_criteria: Option<String>,
    pub conclusion: Option<String>,
    pub evidence_refs: Vec<WorkflowEvidenceRefInput>,
    pub successors: Vec<WorkflowSuccessorInput>,
}

/// 边视图。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowEdgeResult {
    pub from_node_id: String,
    pub to_node_id: String,
}

/// 执行事实摘要。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowFactSummaryResult {
    pub locator: WorkflowEvidenceLocatorInput,
    pub kind: String,
    pub source: String,
    pub related_node_ids: Vec<String>,
    pub at: String,
}

/// `workflow_locate_trace` 输入（#2160 §15.9）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowLocateTraceInput {
    /// 精确定位模式必填；关键词检索模式可留空（跨 workflow 检索）。
    pub workflow_id: Option<String>,
    /// 节点 id（`wnd_` 形态）；关键词检索模式下可留空。
    pub node_id: Option<String>,
    /// attempt 序号；缺省取最新。
    pub attempt: Option<u32>,
    /// 关键词检索（#2160 D5）：在结论与产物路径上跨 workflow 匹配。
    /// 提供时走检索分支，`workflow_id` / `node_id` 可留空。
    pub keyword: Option<String>,
    /// 检索返回上限（search 缺省 10/上限 50；overview 缺省 20/上限 100）。
    pub limit: Option<u32>,
    /// overview 起始条目下标；缺省 0。
    pub offset: Option<u32>,
}

/// 跨 workflow 检索的命中项（只含元数据与分数）。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowTraceSearchHitResult {
    #[serde(default)]
    pub workflow_id: String,
    pub node_id: String,
    pub attempt: u32,
    pub conclusion: Option<String>,
    pub spans: u32,
    pub score: f32,
}

/// 轨迹里的一个 Step 区间。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowTraceStepSpan {
    pub session_id: String,
    pub run_id: String,
    pub step_id: String,
    pub message_count: Option<u32>,
}

/// overview 条目：节点 attempt 的定位元数据，不含过程正文。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowTraceOverviewEntryResult {
    pub node_id: String,
    pub attempt: u32,
    pub state: String,
    pub spans: u32,
    pub sub_run_ids: u32,
    pub artifact_paths: u32,
    pub conclusion: Option<String>,
    pub opened_at: String,
    pub closed_at: Option<String>,
}

/// `workflow_locate_trace` 结果：只返回元数据，**不含任何正文**。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowLocateTraceResult {
    /// locate / search
    pub mode: String,
    /// 检索命中的节点段（locate / overview 模式为空）。
    pub hits: Vec<WorkflowTraceSearchHitResult>,
    /// overview 返回的节点段（其他模式为空）。
    pub entries: Vec<WorkflowTraceOverviewEntryResult>,
    /// overview 条目总数。
    pub total: u32,
    pub truncated: bool,
    pub next_offset: Option<u32>,
    #[serde(default)]
    pub workflow_id: String,
    pub node_id: String,
    pub attempt: u32,
    /// opened / completed / failed / abandoned
    pub state: String,
    pub spans: Vec<WorkflowTraceStepSpan>,
    pub sub_run_ids: Vec<String>,
    pub artifact_paths: Vec<String>,
    /// main 提交的结论终稿（过程正文仍需 `workflow_fetch_trace`）。
    pub conclusion: Option<String>,
    pub opened_at: String,
    pub closed_at: Option<String>,
}

/// `workflow_fetch_trace` 输入（#2160 §15.9）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowFetchTraceInput {
    /// 定位四元组（与 evidence locator 同形）。
    pub locator: WorkflowEvidenceLocatorInput,
    /// 单条消息模式：取该 index（单条上限 8KB）。
    pub index: Option<u32>,
    /// 分页模式：从该**消息下标**开始（不是页码；单页上限 16KB）。
    pub page: Option<u32>,
    /// 统一续读游标：绑定 locator、消息下标、消息内偏移与存档总数。
    /// 与 index/page 互斥；超长单条被裁剪时用它取回同条剩余字节。
    pub cursor: Option<String>,
}

/// 一条 canonical 消息原文。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowTraceMessageResult {
    pub index: u32,
    pub role: String,
    pub text: String,
}

/// `workflow_fetch_trace` 结果。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowFetchTraceResult {
    pub session_id: String,
    pub run_id: String,
    pub step_id: String,
    pub messages: Vec<WorkflowTraceMessageResult>,
    /// 该 step 的消息总数。
    pub total: u32,
    /// 存在因预算未返回的内容（**不静默截断**）。
    pub truncated: bool,
    pub next_page: Option<u32>,
    /// 统一续读游标；旧 index/page 字段继续兼容。
    pub next_cursor: Option<String>,
}

/// `workflow_query` 结果。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowQueryResult {
    #[serde(default)]
    pub workflow_id: String,
    pub name: String,
    pub objective: String,
    pub status: String,
    pub active_mode: Option<String>,
    pub pending_mode: Option<String>,
    pub root_node_id: String,
    pub complete_node_id: String,
    pub nodes: Vec<WorkflowNodeViewResult>,
    pub edges: Vec<WorkflowEdgeResult>,
    pub facts: Vec<WorkflowFactSummaryResult>,
    /// 当前合法操作提示；仅为建议，不构成授权。
    pub allowed_actions: Vec<String>,
}

/// `workflow_update` 结果。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowUpdateResult {
    #[serde(default)]
    pub workflow_id: String,
    pub status: String,
    pub objective_revision: u64,
    pub active_mode: Option<String>,
    pub pending_mode: Option<String>,
}

/// `workflow_update_node` 结果。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowNodeUpdateResult {
    #[serde(default)]
    pub workflow_id: String,
    pub node_id: String,
    pub node_status: String,
    pub status: String,
    pub active_mode: Option<String>,
    pub activated_node_ids: Vec<String>,
    pub stopped_node_ids: Vec<String>,
    pub replan_boundary: Option<WorkflowReplanBoundaryInput>,
}

/// `workflow_replan` 结果。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct WorkflowReplanResult {
    #[serde(default)]
    pub workflow_id: String,
    pub status: String,
    pub active_mode: Option<String>,
    pub activated_node_ids: Vec<String>,
    pub applied_node_ids: Vec<String>,
    pub retired_pending_node_ids: Vec<String>,
}
