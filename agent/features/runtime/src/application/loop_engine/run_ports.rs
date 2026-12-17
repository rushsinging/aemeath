use tokio_util::sync::CancellationToken;

use crate::application::loop_engine::{
    LoopEngineError, RunControlPort, RunLifecyclePort, StuckDecision, StuckHandlingPort,
};
use crate::application::run::execution_state::RunExecutionState;
use crate::domain::agent_run::ActiveRunPort;

pub(crate) struct ActiveRunControl<'a> {
    active_run: &'a dyn ActiveRunPort,
    run_id: &'a sdk::RunId,
}

impl<'a> ActiveRunControl<'a> {
    pub(crate) fn new(active_run: &'a dyn ActiveRunPort, run_id: &'a sdk::RunId) -> Self {
        Self { active_run, run_id }
    }
}

impl RunControlPort for ActiveRunControl<'_> {
    fn take_control(&self, run_id: &sdk::RunId) -> Option<crate::domain::agent_run::RunControl> {
        debug_assert_eq!(run_id, self.run_id);
        self.active_run.take_control(run_id)
    }
}

pub(crate) struct NoopRunControl;

impl RunControlPort for NoopRunControl {
    fn take_control(&self, _run_id: &sdk::RunId) -> Option<crate::domain::agent_run::RunControl> {
        None
    }
}

pub(crate) enum StepScopeRegistration<'a> {
    Active(&'a dyn ActiveRunPort),
    Disabled,
}

pub(crate) struct ActiveRunLifecycle<'a> {
    step_scope: StepScopeRegistration<'a>,
    tracking: Option<&'a crate::application::session::task_tracking::Lane>,
}

impl<'a> ActiveRunLifecycle<'a> {
    pub(crate) fn new(
        _active_run: &'a dyn ActiveRunPort,
        step_scope: StepScopeRegistration<'a>,
    ) -> Self {
        Self {
            step_scope,
            tracking: None,
        }
    }

    pub(crate) fn with_tracking(
        mut self,
        lane: Option<&'a crate::application::session::task_tracking::Lane>,
    ) -> Self {
        self.tracking = lane;
        self
    }
}

impl RunLifecyclePort for ActiveRunLifecycle<'_> {
    fn register_step_scope(
        &self,
        run_id: &sdk::RunId,
        step_id: sdk::RunStepId,
        cancel: CancellationToken,
    ) {
        if let StepScopeRegistration::Active(active_run) = self.step_scope {
            if let Some(lane) = self.tracking {
                lane.step_started(run_id.as_str(), step_id.as_str(), cancel.clone());
            }
            active_run.set_main_active_step(run_id, step_id, cancel);
        }
    }

    fn clear_step_scope(&self, run_id: &sdk::RunId, step_id: &sdk::RunStepId) {
        if let StepScopeRegistration::Active(active_run) = self.step_scope {
            active_run.clear_main_active_step(run_id, step_id);
            if let Some(lane) = self.tracking {
                lane.step_finished(run_id.as_str(), step_id.as_str());
            }
        }
    }
}

/// 把 StuckGuard 的重复检测结果作为 Reminder 推给模型（#2146 管线）。
///
/// `AllowAll` 模式下 `enforce_tool_fuse=false`，SoftBlock 只放行不拦截，
/// 模型侧没有任何反馈；本观察者补上这条通道，让模型能自行纠偏。
/// 注入次数按 Run 上限节流，避免持续重复时刷屏。
pub(crate) struct StuckReminderObserver {
    reminders: std::sync::Arc<dyn context::ReminderControlPort>,
    run_id: sdk::RunId,
    emitted: usize,
}

impl StuckReminderObserver {
    pub(crate) fn new(
        reminders: std::sync::Arc<dyn context::ReminderControlPort>,
        run_id: sdk::RunId,
    ) -> Self {
        Self {
            reminders,
            run_id,
            emitted: 0,
        }
    }

    /// 纯决策：只对 SoftBlock 产生事实（Fail 会直接结束 Run，提醒无意义），
    /// 且受 `MAX_STUCK_REMINDERS_PER_RUN` 节流。
    pub(crate) fn fact_for(
        &mut self,
        decision: &StuckDecision,
    ) -> Option<context::ReminderFactData> {
        let StuckDecision::SoftBlock { reason } = decision else {
            return None;
        };
        if self.emitted >= crate::application::constants::MAX_STUCK_REMINDERS_PER_RUN {
            return None;
        }
        self.emitted += 1;
        Some(
            crate::application::loop_engine::chat::reminder_sources::stuck_guard_fact(
                reason.clone(),
            ),
        )
    }

    #[cfg(test)]
    pub(crate) fn emitted(&self) -> usize {
        self.emitted
    }
}

#[async_trait::async_trait]
impl StuckHandlingPort for StuckReminderObserver {
    async fn on_stuck(
        &mut self,
        _execution: &RunExecutionState,
        decision: &StuckDecision,
    ) -> Result<(), LoopEngineError> {
        if let Some(fact) = self.fact_for(decision) {
            log::info!(
                target: crate::LOG_TARGET,
                "stuck_guard reminder pushed run_id={} emitted={}",
                self.run_id.as_str(),
                self.emitted,
            );
            self.reminders.push_reminder_fact(&self.run_id, fact);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "run_ports_tests.rs"]
mod tests;
