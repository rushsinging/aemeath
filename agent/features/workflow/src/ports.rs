//! Workflow BC 的入站端口（主端口）：六 Tool 的驱动接口。
//!
//! `tools` crate 的六个 adapter 只做协议解析与转发，业务校验（生命周期
//! 状态机、Kernel 不变量、Replan 校验）由实现本端口的 Application 层承担。
//! MVP 的 Application 实现随 #2085–#2087 交付；本文件只冻结契约。

use async_trait::async_trait;

use crate::domain::tool_data::{
    CreateWorkflowSpec, LifecycleResultData, ListWorkflowsData, ListWorkflowsQuery,
    NodeUpdateResultData, QueryWorkflowQuery, ReplanResultData, ReplanWorkflowCommand,
    UpdateNodeCommand, UpdateWorkflowCommand, WorkflowDetailData, WorkflowSummaryData,
};
use crate::domain::tool_error::WorkflowToolError;

/// 整个 workflow 完成前的在途执行检查。
///
/// 实现方返回尚未到达终态的 Agent task id；返回非空即拒绝 workflow 级完成。
/// 节点级完成不经过此检查，避免阻塞重派与拆图。
pub trait WorkflowCompletionGuard: Send + Sync {
    fn running_agent_task_ids(&self) -> Vec<String>;
}

/// 概览可见性判定（RR6）：区分真实可见空图、未知/跨项目与索引应存在但缺失。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceOverviewAccess {
    Visible { expects_trace: bool },
    NotFound,
    Unavailable,
}

/// 六个 Workflow Tool 的共享执行端口。
#[async_trait]
pub trait WorkflowToolBackend: Send + Sync {
    /// 一次提交完整 DAG；成功即 Active，root 成为唯一初始 Active Node。
    async fn create(
        &self,
        spec: CreateWorkflowSpec,
    ) -> Result<WorkflowSummaryData, WorkflowToolError>;

    /// 当前唯一 Active Workflow；用于省略 workflow_id 时由系统推断身份。
    fn active_workflow_id(&self) -> Option<String> {
        None
    }

    /// RR6：概览前确认 Workflow 是否在当前项目/会话可见，以及是否应有轨迹。
    fn trace_overview_access(&self, _workflow_id: &str) -> TraceOverviewAccess {
        TraceOverviewAccess::Unavailable
    }

    /// 当前唯一服务节点；用于省略 node_id 时由系统推断。
    fn serving_node_id(&self, _workflow_id: &str) -> Option<String> {
        None
    }

    /// S5：原子取代旧 Workflow 并创建新图；默认忽略 supersede，仅创建新图。
    async fn create_superseding(
        &self,
        spec: CreateWorkflowSpec,
        supersedes_workflow_id: Option<String>,
    ) -> Result<WorkflowSummaryData, WorkflowToolError> {
        let _ = supersedes_workflow_id;
        self.create(spec).await
    }

    /// 只读列举当前 Session 可见的 Workflow 摘要。
    async fn list(&self, query: ListWorkflowsQuery)
        -> Result<ListWorkflowsData, WorkflowToolError>;

    /// 只读查询指定 Workflow 详情。
    async fn query(
        &self,
        query: QueryWorkflowQuery,
    ) -> Result<WorkflowDetailData, WorkflowToolError>;

    /// 聚合生命周期：activate / deactivate / complete / cancel / fail。
    async fn update(
        &self,
        command: UpdateWorkflowCommand,
    ) -> Result<LifecycleResultData, WorkflowToolError>;

    /// 单节点：complete / fail。
    async fn node_update(
        &self,
        command: UpdateNodeCommand,
    ) -> Result<NodeUpdateResultData, WorkflowToolError>;

    /// Active(Replanning) 中的 continuation subgraph 提交。
    async fn replan(
        &self,
        command: ReplanWorkflowCommand,
    ) -> Result<ReplanResultData, WorkflowToolError>;
}

/// 持久化错误：IO 故障或损坏数据（fail-closed，不静默重置）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PersistenceError {
    #[error("persistence io error: {0}")]
    Io(String),
    #[error("persistence corrupt data at {0}")]
    Corrupt(String),
    #[error("persistence conflict: {0}")]
    Conflict(String),
}

/// Workflow 出站持久化端口（#2083）：Session 索引 + 实体快照。
///
/// 实现方（storage 文件系统 adapter）保证单文件原子写；损坏数据以
/// [`PersistenceError::Corrupt`] 拒绝加载。
pub trait WorkflowPersistence: Send + Sync {
    /// 保存聚合快照（write-through；temp+rename 原子）。
    fn save(
        &self,
        session_id: &str,
        snapshot: &crate::domain::snapshot::WorkflowSnapshotData,
    ) -> Result<(), PersistenceError>;

    /// 加载 Session 索引内的全部聚合快照（resume 用）。
    fn load_all(
        &self,
        session_id: &str,
    ) -> Result<Vec<crate::domain::snapshot::WorkflowSnapshotData>, PersistenceError>;

    /// 跨图 supersede 的原子提交；默认顺序保存（非事务实现），文件实现用 intent 日志。
    fn commit_superseding(
        &self,
        session_id: &str,
        old_snapshot: &crate::domain::snapshot::WorkflowSnapshotData,
        new_snapshot: &crate::domain::snapshot::WorkflowSnapshotData,
    ) -> Result<(), PersistenceError> {
        self.save(session_id, old_snapshot)?;
        self.save(session_id, new_snapshot)
    }

    /// 是否有持久化事务恢复能力。
    fn supports_supersede_transaction(&self) -> bool {
        false
    }

    /// RRR F3：在索引锁内只更新 project_dir，保留其他索引字段与最新 workflow 集合。
    fn set_project_dir(
        &self,
        _session_id: &str,
        _project_dir: &str,
    ) -> Result<(), PersistenceError> {
        Ok(())
    }

    /// RRR F2：当前 Session 是否有尚未恢复的 supersede intent。
    fn has_pending_supersede(&self, _session_id: &str) -> Result<bool, PersistenceError> {
        Ok(false)
    }

    /// RRR F8：按项目 + workflow_id 定向读取；未命中返回 None，目标实体错误向上传播。
    fn load_project_workflow(
        &self,
        _project_dir: &str,
        _workflow_id: &str,
    ) -> Result<Option<crate::domain::snapshot::WorkflowSnapshotData>, PersistenceError> {
        Ok(None)
    }

    /// RR1：启动/读取前完成未决跨图提交或保持可重试状态。
    fn recover_supersessions(&self, _session_id: &str) -> Result<(), PersistenceError> {
        Ok(())
    }

    /// 读取单个 Workflow 的已提交快照。
    fn load_one(
        &self,
        session_id: &str,
        workflow_id: &str,
    ) -> Result<Option<crate::domain::snapshot::WorkflowSnapshotData>, PersistenceError> {
        Ok(self
            .load_all(session_id)?
            .into_iter()
            .find(|snapshot| snapshot.workflow_id == workflow_id))
    }

    /// 读取 Session 级 Workflow 上下文（#2160 D1 / Selecting）：可见集合 + active 指针 + mode。
    ///
    /// 无索引文件时返回空上下文；索引指向悬空 id 时返回 `Corrupt`（fail-closed）。
    fn load_context(
        &self,
        session_id: &str,
    ) -> Result<crate::domain::SessionWorkflowContext, PersistenceError>;

    /// 写回 Session 级 Workflow 上下文（write-through，整份原子替换）。
    fn save_context(
        &self,
        context: &crate::domain::SessionWorkflowContext,
    ) -> Result<(), PersistenceError>;

    /// 清空 Session 索引与 active 指针；实体保留（/clear 语义）。
    fn clear_index(&self, session_id: &str) -> Result<(), PersistenceError>;
}

/// 执行轨迹索引错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TraceError {
    #[error("trace io error: {0}")]
    Io(String),
    #[error("trace corrupt data at {0}")]
    Corrupt(String),
    #[error("trace operation unsupported: {0}")]
    Unsupported(String),
}

/// Step 归属（反向索引：step → node attempt）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepOwner {
    pub workflow_id: String,
    pub node_id: crate::domain::NodeId,
    pub attempt: u32,
}

/// 已完成节点的结论投影（#2160 D5）：供窗口 summaries 区使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedNodeSummary {
    pub workflow_id: String,
    pub node_id: crate::domain::NodeId,
    pub attempt: u32,
    pub conclusion: String,
    /// evidence 指针（`session/run/step#index`）。
    pub evidence_ptrs: Vec<String>,
    pub completion_seq: u64,
    pub completed_at: String,
    pub supersedes: Vec<String>,
    pub retired_step_ids: Vec<String>,
}

/// 跨 workflow 检索请求（#2160 D5 最后一条）：在轨迹索引上按关键词找节点段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceSearchQuery {
    pub keyword: String,
    /// 最多返回条数（实现按分数降序截断）。
    pub limit: usize,
}

/// 检索命中：节点段元数据（**不含正文**）。
#[derive(Debug, Clone, PartialEq)]
pub struct TraceSearchHit {
    pub workflow_id: String,
    pub node_id: crate::domain::NodeId,
    pub attempt: u32,
    pub conclusion: Option<String>,
    pub spans: usize,
    /// 0.0–1.0 的相关度（关键词覆盖率）。
    pub score: f32,
}

/// 节点工作索引端口（#2160 §15.9）。
///
/// 写入 **fail-open**：调用方必须容忍失败（记 warn，不阻断 Run）；索引不是真相源。
/// 读取只返回索引元数据，**NEVER** 返回消息正文。
pub trait WorkflowTracePort: Send + Sync {
    /// append 一条轨迹事件。
    fn record(&self, event: crate::domain::TraceEvent) -> Result<(), TraceError>;

    /// 某 Workflow 全部节点 attempt 概览（稳定按 node_id、attempt 升序）。
    fn overview(
        &self,
        _workflow_id: &str,
    ) -> Result<Vec<crate::domain::NodeAttemptTrace>, TraceError> {
        Ok(Vec::new())
    }

    /// 某节点全部 attempt（按 attempt 升序）。
    fn attempts(
        &self,
        workflow_id: &str,
        node_id: &crate::domain::NodeId,
    ) -> Result<Vec<crate::domain::NodeAttemptTrace>, TraceError>;

    /// 某节点最新 attempt。
    fn latest(
        &self,
        workflow_id: &str,
        node_id: &crate::domain::NodeId,
    ) -> Result<Option<crate::domain::NodeAttemptTrace>, TraceError>;

    /// 反向：某 step 属于哪些节点 attempt。
    fn nodes_for_step(&self, step_id: &str) -> Result<Vec<StepOwner>, TraceError>;

    /// 用完整事件集原子替换某 workflow 的索引（索引删除后的重建入口）。
    fn replace(
        &self,
        _workflow_id: &str,
        _events: &[crate::domain::TraceEvent],
    ) -> Result<(), TraceError> {
        Err(TraceError::Unsupported(
            "trace replace is not implemented".to_owned(),
        ))
    }

    /// 跨 workflow 检索（#2160 D5）：按关键词在结论 / 产物路径上匹配。
    ///
    /// 只返回元数据与分数，正文仍走 `workflow_fetch_trace`。
    fn search(&self, _query: TraceSearchQuery) -> Result<Vec<TraceSearchHit>, TraceError> {
        Ok(Vec::new())
    }
}

/// `workflow_fetch_trace` 的读取请求（#2160 §15.9）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContentQuery {
    /// 目标消息定位（四元组）。
    pub locator: crate::domain::EvidenceLocator,
    /// 单条消息模式：取该 index。
    pub index: Option<u32>,
    /// 分页模式：取该 step 的第 page 页（从 0 计）。
    pub page: Option<u32>,
    /// 统一续读游标：从第一条返回消息的该 UTF-8 字节偏移开始（缺省 0）。
    pub message_offset: Option<u32>,
}

/// 一条 canonical 消息（原文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceMessageData {
    pub index: u32,
    /// user / assistant / tool 等角色标签。
    pub role: String,
    pub text: String,
}

/// 读取结果页。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContentPage {
    pub messages: Vec<TraceMessageData>,
    /// 该 step 的消息总数（用于提示还有多少）。
    pub total: u32,
    /// 是否存在因预算而未返回的内容（**不静默截断**，调用方必须提示）。
    pub truncated: bool,
    pub next_page: Option<u32>,
}

/// 原文读取错误：区分为「索引未覆盖」「内容已清理」两类。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TraceContentError {
    #[error("locator malformed: {0}")]
    LocatorMalformed(String),
    #[error("content unavailable: {0}")]
    Unavailable(String),
    #[error("content cleaned: {0}")]
    Cleaned(String),
    #[error("locator not found: {0}")]
    LocatorNotFound(String),
}

/// canonical 原文只读访问端口（#2160 §15.9 / 路线 1：跨 dataset 只读引用）。
///
/// 由 runtime 实现（按 locator 定位 `<project>/<session>.dataset` 的
/// `step-{run_id}-{step_id}.json` 成员并解码）。**NEVER** 导出明文到工作区。
#[async_trait::async_trait]
pub trait WorkflowTraceContentPort: Send + Sync {
    async fn fetch(&self, query: TraceContentQuery) -> Result<TraceContentPage, TraceContentError>;
}

/// agent 结论草稿写入口（#2160 D4 写入口二）。
///
/// 只写草稿位、**不改节点状态**：Completed 仍必须由 main 显式提交。
pub trait WorkflowDraftSink: Send + Sync {
    /// 原子占用捕获的 attempt；已占用、节点已关闭或 attempt 变化时拒绝。
    fn begin_dispatch(&self, binding: &ServingNodeHint) -> Result<(), PersistenceError> {
        self.write_draft(&binding.workflow_id, &binding.node_id, "")
    }

    /// 回写捕获的 attempt，证据归该节点；stale/orphan 必须显式报错。
    fn finish_dispatch(
        &self,
        binding: &ServingNodeHint,
        draft: &str,
        _evidence: &[crate::domain::tool_data::EvidenceRef],
        _terminal: crate::domain::AttemptTerminal,
    ) -> Result<(), PersistenceError> {
        self.write_draft(&binding.workflow_id, &binding.node_id, draft)
    }

    fn write_draft(
        &self,
        workflow_id: &str,
        node_id: &crate::domain::NodeId,
        draft: &str,
    ) -> Result<(), PersistenceError>;

    /// 本次派发收口后推进 attempt（重派即新 attempt，不触发 replan）。
    ///
    /// 默认 no-op：不支持 attempt 追踪的实现保持旧行为。
    fn advance_attempt(
        &self,
        _workflow_id: &str,
        _node_id: &crate::domain::NodeId,
    ) -> Result<(), PersistenceError> {
        Ok(())
    }
}

/// Session 级 Workflow 上下文端口（#2160 D1 / Selecting）：只读快照 +
/// 状态重算。Runtime 的 Selecting gate 只依赖本端口，不直接触碰存储。
///
/// 不暴露 Graph 内容——需要节点详情一律走 `workflow_query`。
pub trait WorkflowSessionContextPort: Send + Sync {
    /// 当前上下文快照（可见集合、active 指针、mode、候选）。
    fn session_context(&self) -> crate::domain::SessionWorkflowContext;

    /// 按各聚合真实状态重算并持久化上下文，返回新的 mode。
    fn reconcile_session_context(&self) -> crate::domain::SessionWorkflowMode;

    /// Selecting 候选：处于 Inactive 的可见 Workflow id（升序）。
    fn selecting_candidates(&self) -> Vec<String>;

    /// Agent 派发时的当前服务节点；无唯一 Active Work 节点时返回 None。
    fn serving_node(&self) -> Option<ServingNodeHint> {
        None
    }
}

/// 当前 Active Workflow 的状态快照（#2088 提示注入用；只读、无 IO）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStateHint {
    pub workflow_id: String,
    pub active_mode: crate::domain::ActiveMode,
}

/// main 当前服务节点（#2160 D4）：agent 派发时注入 sub run 归属。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServingNodeHint {
    pub workflow_id: String,
    pub node_id: crate::domain::NodeId,
    pub attempt: u32,
    pub role: crate::domain::Role,
    /// 是否有 Agent 已写入、main 尚未提交的结论草稿。
    pub draft_pending: bool,
}

/// Workflow 状态查询端口：供 reminder source 同步读取当前状态。
///
/// 不暴露 Graph 内容——提示只需 `workflow_id` 与模式，节点详情一律
/// 走 `workflow_query`。
/// 写工具准入失败：捕获的 `(workflow, node, attempt)` 已失效。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("stale workflow attempt: {workflow_id}/{node_id} attempt {attempt}: {reason}")]
pub struct AttemptInvalidated {
    pub workflow_id: String,
    pub node_id: String,
    pub attempt: u32,
    pub reason: String,
}

pub trait WorkflowStateProbe: Send + Sync {
    /// main RunStep 在请求边界记录当前服务区段；canonical 不变。
    fn bind_main_step(&self, _span: &crate::domain::StepSpan) {}

    /// 每次 main 请求前的最终收口检查，只提醒、不自动提交领域状态。
    fn finalization_advice(&self) -> Option<String> {
        None
    }

    /// 当前 Session 的 Active Workflow 状态；无 Active 返回 `None`。
    fn active_state(&self) -> Option<WorkflowStateHint>;

    /// 已完成节点（D5）：按完成顺序返回，最旧在前；只含带结论的节点。
    fn completed_node_summaries(&self) -> Vec<CompletedNodeSummary> {
        Vec::new()
    }

    /// main 当前服务的节点（D4）：Executing 模式下唯一的 Active Work 节点。
    ///
    /// Selecting / Replanning / 无 Active 节点时返回 `None`——此时不注入归属。
    fn serving_node(&self) -> Option<ServingNodeHint> {
        None
    }

    /// 写工具执行前资格校验（S4）：只允许仍 Active 且仍为 Running 的 attempt。
    fn validate_attempt(&self, _binding: &ServingNodeHint) -> Result<(), AttemptInvalidated> {
        Ok(())
    }
}

/// Session reset 端口（#2089）：`/clear` 时清空本 Session 的 Workflow 可见性。
///
/// 语义：清空内存表 + 持久化索引与 active 指针；实体文件保留，由统一
/// 清理能力（`cleanup_orphan_entities`）在后续单独回收。
pub trait WorkflowSessionReset: Send + Sync {
    fn reset_session(&self, session_id: &str) -> Result<(), PersistenceError>;
}
