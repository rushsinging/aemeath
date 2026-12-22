use crate::tui::app::App;
use crate::tui::effect::session::processing::{
    shutdown_and_save, ShutdownActivity, ShutdownBudget, ShutdownOutcome,
};
use crate::tui::effect::session::terminal_guard::TerminalGuard;
use futures::FutureExt;
use std::io;
use std::sync::Arc;

impl App {
    /// Run the TUI event loop.
    /// `agent_client` 是唯一的 runtime 注入点；`resume_id` 由 CLI 启动参数决定。
    pub async fn run(
        &mut self,
        agent_client: Arc<dyn sdk::AgentClient>,
        no_osc8: bool,
    ) -> io::Result<()> {
        // #567/#740：list_sessions / list_models 走事件流（ManageSession /
        // ListModels），启动时经 run_loop::cache_warmup_events 异步预热，
        // 不做同步拉取。

        // 进入 TUI：RAII guard 保证任何退出路径（正常 / ? / panic 展开）都恢复终端。
        let mut guard = TerminalGuard::enter(no_osc8)?;

        // catch_unwind 包裹主循环：panic 不再 abort 进程，捕获后仍可 auto-save。
        let loop_result = std::panic::AssertUnwindSafe(self.run_loop(guard.terminal_mut()))
            .catch_unwind()
            .await;

        // TUI 结束（正常 / 强退 / SIGTERM / panic 兜底）：run_loop 已 drop
        // input_event_tx 让常驻 loop 观察到 ingress EOF；活跃模型/工具由下面
        // 的 `shutdown_session` 经现有 cancel 机制显式停止，再等待 runtime
        // 完成清理与持久化收口（超时 abort 回收，不无限等待）。
        let shutdown_outcome = self.shutdown_session(agent_client.as_ref()).await;
        crate::tui::log_info!("session shutdown completed outcome={shutdown_outcome:?}");

        // guard 离开作用域 → Drop 恢复终端；此后 panic 可正常打印到 stderr。
        drop(guard);

        match loop_result {
            Ok(inner) => inner,
            Err(panic) => {
                let msg = crate::panic_hook::payload_message(panic.as_ref());
                crate::tui::log_error!("TUI 事件循环 panic，已优雅退出: {msg}");
                Ok(())
            }
        }
    }

    /// TUI 退出收口：判定活跃工具/模型与空闲退出，活跃时显式请求取消，
    /// 然后等待处理任务清理与回收。
    pub(crate) async fn shutdown_session(
        &mut self,
        agent_client: &dyn sdk::AgentClient,
    ) -> ShutdownOutcome {
        let activity = self.shutdown_activity();
        if activity.requires_cancellation() {
            let cancels_requested = agent_client.cancel_current_run(cancel_deadline());
            crate::tui::log_info!(
                "session shutdown requested run cancellation activity={} outcome={:?}",
                activity.label(),
                cancels_requested
            );
        }
        shutdown_and_save(
            self.chat.take_processing_handle(),
            activity,
            ShutdownBudget::default(),
        )
        .await
    }

    fn shutdown_activity(&self) -> ShutdownActivity {
        use crate::tui::adapter::tui_runtime_event::{TuiActivityKind, TuiActivityState};
        let activities = self.model.conversation.activity_observations().activities();
        let root = activities
            .iter()
            .filter(|activity| activity.is_live_main_root())
            .max_by_key(|activity| activity.revision);
        if root.is_some_and(|run| {
            activities.iter().any(|activity| {
                activity.run_id == run.run_id
                    && activity.kind == TuiActivityKind::ToolCall
                    && matches!(
                        activity.state,
                        TuiActivityState::Running | TuiActivityState::Waiting
                    )
            })
        }) {
            ShutdownActivity::ToolExecuting
        } else if self.chat.is_processing || root.is_some() {
            ShutdownActivity::ModelInvoking
        } else {
            ShutdownActivity::Idle
        }
    }
}

pub(in crate::tui::effect) fn cancel_deadline() -> sdk::ControlDeadline {
    sdk::ControlDeadline::from_unix_millis(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64 + 10_000)
            .unwrap_or(0),
    )
}

#[cfg(test)]
#[path = "session_lifecycle_tests.rs"]
mod tests;
