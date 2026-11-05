//! D1 全程激活（#2160）：Session 无候选时自动建 `plan → done` 最小图。
//!
//! 触发点：main Run 启动前（`RunLauncher::launch`），且仅对对话类 Run 生效——
//! sub run（`parent_id` 存在）与非对话 Run（Interval / PreCompact 等后台
//! wakeup）不触发建图。
//!
//! 语义边界：
//! - 建图走既有 `workflow_create` 写入口（Runtime 写入口一），不是旁路；
//! - 有 Inactive 候选时不建图，交由 Selecting gate 强制选择；
//! - 全链 fail-open：建图失败只记 warn，**NEVER** 阻断主对话。

use std::sync::Arc;

use crate::application::run::context::RuntimeContext;
use workflow::{
    minimal_plan_spec, SessionWorkflowMode, WorkflowSessionContextPort, WorkflowToolBackend,
};

/// 判定本次 Run 是否允许自动建图。
///
/// 只有「main 对话 Run」建立初始图；其余来源不触发。
pub(crate) fn run_may_autostart(
    is_main_run: bool,
    intent: crate::domain::agent_run::RunIntent,
) -> bool {
    is_main_run && intent == crate::domain::agent_run::RunIntent::Conversation
}

/// 在 main 对话 Run 启动前确保 Session 处于可执行状态。
///
/// 返回 `Ok(None)` 表示无需动作（未装配 / 非对话 Run / 已有 Active / 已有候选）。
pub(crate) async fn ensure_session_workflow_state(
    context: &RuntimeContext,
) -> Option<Result<SessionWorkflowMode, String>> {
    let port: Arc<dyn WorkflowSessionContextPort> = context.workflow_session_context()?;
    let backend: Arc<dyn WorkflowToolBackend> = context.workflow_backend()?;

    let mode = port.reconcile_session_context();
    if mode != SessionWorkflowMode::Executing {
        // Selecting：不擅自建图，交给 gate 强制选择。
        return Some(Ok(mode));
    }
    if !port.session_context().should_autostart_minimal_graph() {
        return Some(Ok(mode));
    }

    let spec = minimal_plan_spec(
        "Session 计划",
        "当前会话默认计划（Runtime 自建最小图）",
        share::ids::new_typed_id("wnd"),
        share::ids::new_typed_id("wnd"),
    );
    let created = backend.create(spec).await;
    match created {
        Ok(summary) => {
            log::debug!(
                target: crate::LOG_TARGET,
                "workflow_autostart_minimal_graph workflow_id={}",
                summary.workflow_id
            );
            Some(Ok(port.reconcile_session_context()))
        }
        Err(error) => {
            log::warn!(
                target: crate::LOG_TARGET,
                "workflow_autostart_failed error={error}"
            );
            Some(Err(error.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::agent_run::RunIntent;

    #[test]
    fn only_main_conversation_runs_may_autostart() {
        assert!(run_may_autostart(true, RunIntent::Conversation));
        assert!(!run_may_autostart(false, RunIntent::Conversation));
        assert!(!run_may_autostart(true, RunIntent::ManualCompaction));
        assert!(!run_may_autostart(true, RunIntent::BackgroundProcessWakeup));
    }
}
