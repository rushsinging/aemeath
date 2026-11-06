//! Context 语义端口族（Window / Compact / Append / ReminderControl）——对 Runtime 的类型化 OHS。

use std::sync::Arc;

use async_trait::async_trait;

use crate::domain::reminder::{ReminderEventSource, ReminderFactData, ReminderKind};
pub use crate::domain::*;

/// Context Management 对 Agent Runtime 开放的唯一端口。
///
/// Runtime 每个 RunStep 开始时构建 window；需要时执行 compact；普通完成、
/// CancelRunStep 或 TerminateRun 经 StepFinalizer 收口后提交唯一 ContextAppendData。
#[async_trait]
/// Window 构建端口：组装本轮上下文（注入内容 + 预算分配）。
#[async_trait]
pub trait ContextWindowPort: Send + Sync {
    async fn build_window(
        &self,
        request: &ContextRequestData,
    ) -> Result<ContextWindowData, ContextPortError>;
}

/// 压缩端口：L1–L5 压缩决策与执行。
#[async_trait]
pub trait ContextCompactPort: Send + Sync {
    async fn needs_compaction(
        &self,
        request: &ContextRequestData,
    ) -> Result<CompactionDecisionData, ContextPortError>;

    async fn compact(
        &self,
        request: &CompactRequestData,
    ) -> Result<CompactOutcome, ContextPortError>;
}

/// 回写端口：历史 append、回执推进与查询。
#[async_trait]
pub trait ContextAppendPort: Send + Sync {
    async fn clear_session(&self, session_id: &SessionId) -> Result<(), ContextPortError>;

    /// 会话当前提交修订号：Step 收口提交的 CAS 基准。
    ///
    /// Runtime 持有的是构建窗口时的旧快照，而本 step 自身的 accepted-input
    /// 与工具回执推进都会递增修订号；收口前取一次当前值，避免把自己的写入
    /// 误判成并发冲突。`None` 表示该实现不暴露修订号（沿用调用方快照值）。
    async fn current_revision(
        &self,
        _session_id: &SessionId,
    ) -> Result<Option<SessionRevision>, ContextPortError> {
        Ok(None)
    }

    async fn append_accepted_input(
        &self,
        _append: &AcceptedInputAppendData,
    ) -> Result<SessionAppendReceiptData, AcceptedInputError> {
        Err(AcceptedInputError::Storage(
            "此 ContextPort 未实现已接受输入持久化".to_string(),
        ))
    }

    async fn advance_tool_receipt(
        &self,
        _mutation: ToolReceiptMutationData,
    ) -> Result<ToolReceiptMutationReceiptData, ToolReceiptMutationError> {
        Err(ToolReceiptMutationError::Storage(
            "此 ContextPort 未实现 Tool receipt 持久化".to_string(),
        ))
    }

    async fn step_receipts(
        &self,
        _session_id: &SessionId,
        _run_id: &sdk::RunId,
        _step_id: &sdk::RunStepId,
    ) -> Result<Vec<RunStepReceiptData>, ToolReceiptMutationError> {
        Err(ToolReceiptMutationError::Storage(
            "此 ContextPort 未实现 Step receipt 查询".to_string(),
        ))
    }

    async fn compare_and_record_skill_load(
        &self,
        _mutation: tools::published::skill::SkillLoadMutation,
    ) -> Result<
        tools::published::skill::SkillLoadDecision,
        tools::published::skill::SkillLoadStateError,
    > {
        Err(tools::published::skill::SkillLoadStateError::Storage(
            "此 ContextPort 未实现 Skill 加载状态持久化".to_string(),
        ))
    }

    async fn append_and_persist(
        &self,
        append: &ContextAppendData,
    ) -> Result<SessionAppendReceiptData, ContextAppendError>;
}

/// 节点 summary 来源（#2160 D5）。
///
/// 由 composition 实现并注入（context 不依赖 workflow crate）：返回**已完成节点**
/// 的 summary 投影，窗口组装时置于 summaries 区（system prompt 之后、当前节点段之前）。
/// 实现 MUST 只返回携带 `(workflow_id, node_id, attempt)` 的条目。
pub trait WorkflowSummarySourcePort: crate::sealed::Sealed + Send + Sync {
    fn head_summaries(&self) -> Vec<crate::domain::compact::node_summary::NodeSummaryData>;
}

/// 闭包实现：composition 读 workflow 状态后按需投影，不必让 context 依赖 workflow crate。
pub struct WorkflowSummaryFn(
    std::sync::Arc<
        dyn Fn() -> Vec<crate::domain::compact::node_summary::NodeSummaryData> + Send + Sync,
    >,
);

impl WorkflowSummaryFn {
    pub fn new(
        source: impl Fn() -> Vec<crate::domain::compact::node_summary::NodeSummaryData>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self(std::sync::Arc::new(source))
    }
}

impl crate::sealed::Sealed for WorkflowSummaryFn {}

impl WorkflowSummarySourcePort for WorkflowSummaryFn {
    fn head_summaries(&self) -> Vec<crate::domain::compact::node_summary::NodeSummaryData> {
        (self.0)()
    }
}

/// Reminder 管线控制面（07-reminder-pipeline.md）：Run 生命周期句柄与
/// typed 事件推送。注入决策在 build_window 内部按 policy 自动完成，
/// Runtime 不感知 placement / dedup / 预算。
pub trait ReminderControlPort: Send + Sync {
    /// Run 启动：为该 Run 创建 reminder 管线（同 RunId 重复创建替换旧管线）。
    fn create_reminder_pipeline(&self, _run_id: RunId, _allowed: Vec<ReminderKind>) {}

    /// Runtime 推送一条提醒事实（#2146 数据化接口：只接受数据类型，
    /// 无 trait 多态；渲染模板由 Context 按 kind 内置）。
    fn push_reminder_fact(&self, _run_id: &RunId, _fact: ReminderFactData) {}

    /// 显式失效：生产者「无内容」时清除该 kind 的驻留事实
    /// （不得靠不推送隐式保留旧值；#2146 方案 A 失效契约）。
    fn remove_reminder_fact(&self, _kind: &ReminderKind) {}

    /// Run 收口前查询：仍未注入的 `OneShot` 回滚标识
    /// （宿主凭此撤销「已交付」标记，下个 Run 重新补注入）。
    fn drain_uninjected_oneshot_keys(&self, _run_id: &RunId) -> Vec<String> {
        Vec::new()
    }

    /// Run 结束：销毁该 Run 的 reminder 管线（事实数据留在 store，跨 Run 存活）。
    fn drop_reminder_pipeline(&self, _run_id: &RunId) {}

    /// Run 启动事件：`OnRunStart` 类 source 入队。
    fn reminder_run_started(&self, _run_id: &RunId) {}

    /// 业务事件推送：`OnEvent(source)` 匹配的 source 入队。
    fn reminder_handle_event(&self, _run_id: &RunId, _event_source: &ReminderEventSource) {}

    /// task store 变更事件：`OnTaskMutation` 类 source 入队。
    fn reminder_task_mutated(&self, _run_id: &RunId) {}

    /// step 边界事件：`OnStepInterval(n)` 在步数为 n 的倍数时重建入队。
    fn reminder_step_advanced(&self, _run_id: &RunId, _step: u64) {}

    /// 用户消息到达事件：`OnUserMessage` 类 source 重建入队。
    fn reminder_user_message_received(&self, _run_id: &RunId) {}
}

/// 四个语义端口的聚合视图（factory 产出形态；消费方按字段取所需 port）。
#[derive(Clone)]
pub struct ContextPorts {
    pub window: Arc<dyn ContextWindowPort>,
    pub compact: Arc<dyn ContextCompactPort>,
    pub append: Arc<dyn ContextAppendPort>,
    pub reminders: Arc<dyn ReminderControlPort>,
}

impl ContextPorts {
    /// 单一服务实例的四端口视图（同一 `Arc`，方法分派到同一实现）。
    pub fn from_service<T>(service: Arc<T>) -> Self
    where
        T: ContextWindowPort
            + ContextCompactPort
            + ContextAppendPort
            + ReminderControlPort
            + 'static,
    {
        Self {
            window: service.clone(),
            compact: service.clone(),
            append: service.clone(),
            reminders: service,
        }
    }
}
