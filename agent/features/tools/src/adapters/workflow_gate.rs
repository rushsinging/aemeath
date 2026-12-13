//! Selecting 状态约束 gate（#2160 D1 / Selecting）。
//!
//! `SessionWorkflowMode = Selecting` 表示「Session 无 Active Workflow，但存在
//! Inactive 候选，必须先选择」。它是**状态硬约束**而非提示约束：工具分发层
//! 只放行四件事——`workflow_create` / `workflow_list` / `workflow_query` /
//! `workflow_update(action=activate)`，其余一律拒绝，并在错误文本里给出候选
//! 列表，让模型能直接做出选择。
//!
//! 实现方式是包在 [`ToolExecutionPort`] 外面的装饰器：它位于唯一执行入口，
//! 因此天然覆盖 main / sub / streaming 全部调用路径，且不改变任何既有函数
//! 签名。`workflow.enabled=false` 或 gate 未装配时完全直通。

use std::sync::Arc;

use async_trait::async_trait;

use crate::domain::published_language::{ToolCall, ToolErrorKind, ToolInvocation, ToolOutcome};
use crate::domain::{ToolExecutionContext, ToolExecutionPort};

use crate::constants::{
    LOG_TARGET, WORKFLOW_SELECTING_ACTION_GATED_TOOL, WORKFLOW_SELECTING_ALLOWED_ACTION,
    WORKFLOW_SELECTING_ALLOWED_TOOLS,
};

/// 判定一次调用是否被 Selecting 约束拒绝。
///
/// 返回 `None` = 放行；`Some(reason)` = 拒绝理由（已含候选列表）。
pub(crate) fn evaluate(
    call: &ToolCall,
    mode: workflow::SessionWorkflowMode,
    candidates: &[String],
) -> Option<String> {
    if mode != workflow::SessionWorkflowMode::Selecting {
        return None;
    }
    let tool = call.tool_name.as_str();
    if WORKFLOW_SELECTING_ALLOWED_TOOLS.contains(&tool) {
        return None;
    }
    if tool == WORKFLOW_SELECTING_ACTION_GATED_TOOL {
        let action = call.input.get("action").and_then(|value| value.as_str());
        if action == Some(WORKFLOW_SELECTING_ALLOWED_ACTION) {
            return None;
        }
        return Some(format!(
            "当前处于 Selecting：`{WORKFLOW_SELECTING_ACTION_GATED_TOOL}` 只允许 action=activate。{}",
            candidates_hint(candidates)
        ));
    }
    Some(format!(
        "当前处于 Selecting：必须先确定要执行的 Workflow，暂不允许调用 `{tool}`。{}",
        candidates_hint(candidates)
    ))
}

fn candidates_hint(candidates: &[String]) -> String {
    if candidates.is_empty() {
        "没有任何候选：请用 workflow_create 新建 Workflow。".to_owned()
    } else {
        format!(
            "候选（均为 Inactive）：{}。请调用 workflow_update(action=activate, workflow_id=...) 选择其一，或用 workflow_create 新建。",
            candidates.join(", ")
        )
    }
}

fn evaluate_agent_dispatch(serving: Option<workflow::ServingNodeHint>) -> Option<String> {
    let Some(serving) = serving else {
        return Some("没有唯一可服务的 Active work 节点，禁止匿名派发 Agent。请 workflow_query：并行 work 先 workflow_update_node(action=serve)；Confirm 等待用户输入；仅 done Active 时先收口旧 workflow，再为追问创建新图。".to_owned());
    };
    if serving.role == workflow::Role::Planner {
        return Some(format!(
            "plan 节点 {} 只负责规划，禁止派发业务 Agent。请先 workflow_update_node(action=complete, completion_scope=node)，在 successors 中创建 research/work 节点；每个业务节点一次派发。",
            serving.node_id
        ));
    }
    if serving.draft_pending {
        return Some(format!(
            "节点 {} 已有未提交的 Agent 结论草稿。请先 workflow_update_node(action=complete) 提交节点；确需重做同一工作时使用 action=redispatch，不能在同一 attempt 继续叠加不同任务。",
            serving.node_id
        ));
    }
    None
}

/// 在真实执行端口外叠加 Selecting 约束。
///
/// 只在 `Selecting` 生效；`Executing` 与未装配（开关关闭）时零开销直通。
pub struct WorkflowGateExecution {
    inner: Arc<dyn ToolExecutionPort>,
    context: Arc<dyn workflow::WorkflowSessionContextPort>,
}

impl WorkflowGateExecution {
    pub fn new(
        inner: Arc<dyn ToolExecutionPort>,
        context: Arc<dyn workflow::WorkflowSessionContextPort>,
    ) -> Self {
        Self { inner, context }
    }
}

#[async_trait]
impl ToolExecutionPort for WorkflowGateExecution {
    async fn execute(
        &self,
        invocation: ToolInvocation,
        context: &ToolExecutionContext,
    ) -> ToolOutcome {
        let session = self.context.session_context();
        if let Some(reason) = evaluate(
            &invocation,
            session.mode(),
            &self.context.selecting_candidates(),
        ) {
            log::debug!(
                target: LOG_TARGET,
                "selecting_gate_blocked tool={} mode={}",
                invocation.tool_name.as_str(),
                session.mode().as_str(),
            );
            return ToolOutcome::failure(ToolErrorKind::BlockedByState, reason);
        }
        if invocation.tool_name.as_str() == "Agent" {
            if let Some(reason) = evaluate_agent_dispatch(self.context.serving_node()) {
                return ToolOutcome::failure(ToolErrorKind::BlockedByState, reason);
            }
        }
        self.inner.execute(invocation, context).await
    }

    fn goal_text(&self, call: &ToolCall) -> String {
        self.inner.goal_text(call)
    }
}

#[cfg(test)]
#[path = "workflow_gate_tests.rs"]
mod tests;
