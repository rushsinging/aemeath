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

/// 六个 Workflow Tool 的共享执行端口。
#[async_trait]
pub trait WorkflowToolBackend: Send + Sync {
    /// 一次提交完整 DAG；成功即 Active，root 成为唯一初始 Active Node。
    async fn create(
        &self,
        spec: CreateWorkflowSpec,
    ) -> Result<WorkflowSummaryData, WorkflowToolError>;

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
}

/// Step 归属（反向索引：step → node attempt）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepOwner {
    pub workflow_id: String,
    pub node_id: crate::domain::NodeId,
    pub attempt: u32,
}

/// 节点工作索引端口（#2160 §15.9）。
///
/// 写入 **fail-open**：调用方必须容忍失败（记 warn，不阻断 Run）；索引不是真相源。
/// 读取只返回索引元数据，**NEVER** 返回消息正文。
pub trait WorkflowTracePort: Send + Sync {
    /// append 一条轨迹事件。
    fn record(&self, event: crate::domain::TraceEvent) -> Result<(), TraceError>;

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
}

/// 当前 Active Workflow 的状态快照（#2088 提示注入用；只读、无 IO）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStateHint {
    pub workflow_id: String,
    pub active_mode: crate::domain::ActiveMode,
}

/// Workflow 状态查询端口：供 reminder source 同步读取当前状态。
///
/// 不暴露 Graph 内容——提示只需 `workflow_id` 与模式，节点详情一律
/// 走 `workflow_query`。
pub trait WorkflowStateProbe: Send + Sync {
    /// 当前 Session 的 Active Workflow 状态；无 Active 返回 `None`。
    fn active_state(&self) -> Option<WorkflowStateHint>;
}

/// Session reset 端口（#2089）：`/clear` 时清空本 Session 的 Workflow 可见性。
///
/// 语义：清空内存表 + 持久化索引与 active 指针；实体文件保留，由统一
/// 清理能力（`cleanup_orphan_entities`）在后续单独回收。
pub trait WorkflowSessionReset: Send + Sync {
    fn reset_session(&self, session_id: &str) -> Result<(), PersistenceError>;
}
