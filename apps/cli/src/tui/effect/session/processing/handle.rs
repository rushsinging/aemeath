use crate::tui::adapter::tui_runtime_event::{TuiRunContext, TuiRuntimeEvent};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

use super::input_port::TuiInputEventPort;

pub(crate) struct SpawnContextRefs {
    pub agent_client: Option<Arc<dyn sdk::AgentClient>>,
}

pub(crate) struct SpawnContext {
    pub runtime_tx: mpsc::Sender<TuiRuntimeEvent>,
    pub input_event_port: TuiInputEventPort,
    pub agent_client: Arc<dyn sdk::AgentClient>,
    pub fallback_context: TuiRunContext,
}

pub(crate) struct ProcessingHandle {
    pub(super) join: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for ProcessingHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessingHandle")
            .finish_non_exhaustive()
    }
}

impl ProcessingHandle {
    pub(crate) fn abort(&self) {
        self.join.abort();
    }
}

/// TUI 退出时的会话活跃状态，用于决定是否需要经现有 cancel 机制停止执行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShutdownActivity {
    /// 无进行中的模型调用或工具，常驻 loop 只需等待 ingress EOF 收口。
    Idle,
    /// 模型调用进行中（或存在 live main root）。
    ModelInvoking,
    /// 工具执行进行中。
    ToolExecuting,
}

impl ShutdownActivity {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::ModelInvoking => "model_invoking",
            Self::ToolExecuting => "tool_executing",
        }
    }

    pub(crate) fn requires_cancellation(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// 退出收口结果：只报告已确认的事实，NEVER 假报清理完成。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShutdownOutcome {
    /// 没有可等待的处理任务。
    AlreadyStopped { activity: ShutdownActivity },
    /// 处理任务在宽限期内自行完成（清理与持久化收口已执行）。
    CleanedUp { activity: ShutdownActivity },
    /// 宽限期超时后已实际 abort 并回收任务；任务被强制中断，清理与保存结果未确认。
    AbortedAfterTimeout { activity: ShutdownActivity },
    /// 任务异常结束，或 abort 后在回收预算内仍未结束；清理结果未确认，且不无限等待。
    CleanupUnconfirmed { activity: ShutdownActivity },
}

/// `shutdown_and_save` 的等待预算：两个阶段都有限，确保退出不无限等待。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ShutdownBudget {
    /// 等待 runtime 完成收口（含取消清理与持久化）的宽限期。
    pub(crate) grace: Duration,
    /// 超时 abort 后等待任务回收的上限。
    pub(crate) abort_reclaim: Duration,
}

impl Default for ShutdownBudget {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(5),
            abort_reclaim: Duration::from_secs(1),
        }
    }
}

/// 退出收口：等待处理任务完成（含清理与持久化）；超时则实际 abort 并回收。
///
/// 活跃工具与空闲退出共用同一有限预算；空闲退出通常会在宽限期内自然完成，
/// 活跃运行则由调用方先经 `cancel_current_run` 停止执行再进入等待。
pub(crate) async fn shutdown_and_save(
    handle: Option<ProcessingHandle>,
    activity: ShutdownActivity,
    budget: ShutdownBudget,
) -> ShutdownOutcome {
    let Some(mut handle) = handle else {
        crate::tui::log_info!(
            "shutdown_and_save skipped: no processing task activity={}",
            activity.label()
        );
        return ShutdownOutcome::AlreadyStopped { activity };
    };
    match tokio::time::timeout(budget.grace, &mut handle.join).await {
        Ok(Ok(())) => {
            crate::tui::log_info!(
                "shutdown_and_save completed activity={} grace_ms={}",
                activity.label(),
                budget.grace.as_millis()
            );
            ShutdownOutcome::CleanedUp { activity }
        }
        Ok(Err(error)) => {
            // 任务 panic 或被其它路径中止：不得把异常结束报告为清理完成。
            crate::tui::log_error!(
                "shutdown_and_save task ended abnormally activity={} error={error}; cleanup unconfirmed",
                activity.label()
            );
            ShutdownOutcome::CleanupUnconfirmed { activity }
        }
        Err(_) => {
            crate::tui::log_warn!(
                "shutdown_and_save timed out activity={} grace_ms={}; aborting task (cleanup unconfirmed)",
                activity.label(),
                budget.grace.as_millis()
            );
            handle.join.abort();
            match tokio::time::timeout(budget.abort_reclaim, &mut handle.join).await {
                Ok(_) => {
                    crate::tui::log_warn!(
                        "shutdown_and_save task aborted and reclaimed activity={} reclaim_ms={}; cleanup and auto-save unconfirmed",
                        activity.label(),
                        budget.abort_reclaim.as_millis()
                    );
                    ShutdownOutcome::AbortedAfterTimeout { activity }
                }
                Err(_) => {
                    crate::tui::log_error!(
                        "shutdown_and_save abort not reclaimed activity={} reclaim_ms={}; cleanup unconfirmed",
                        activity.label(),
                        budget.abort_reclaim.as_millis()
                    );
                    ShutdownOutcome::CleanupUnconfirmed { activity }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "handle_tests.rs"]
mod tests;
