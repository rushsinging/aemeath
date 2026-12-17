use crate::application::constants::TASK_REQUEST_WINDOW;
use parking_lot::Mutex;
use sdk::task::{TaskAnalysisReason as Reason, TaskAnalysisView};
use share::config::task::TaskConfig;
use std::collections::VecDeque;
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct Usage {
    requests: u64,
    last_backend: Option<sdk::task::TaskBackend>,
    last_elapsed_ms: Option<u64>,
    pub(super) last_failure: Option<Reason>,
    input: u64,
    output: u64,
    in_flight: u64,
    reserved: u64,
    unreported: u64,
    starts: VecDeque<Instant>,
    // 服务故障按会话退避，配置变化或一个频率窗口后允许新输入重新尝试。
    paused: Option<(
        Instant,
        Reason,
        tokio::sync::watch::Receiver<share::config::domain::snapshot::ConfigSnapshot>,
    )>,
}

impl Usage {
    pub(super) fn fill(&self, view: &mut TaskAnalysisView) {
        view.requests = self.requests;
        view.last_backend = self.last_backend;
        view.last_elapsed_ms = self.last_elapsed_ms;
        view.last_failure = self.last_failure;
        view.input_tokens = self.input;
        view.output_tokens = self.output;
        view.in_flight = self.in_flight;
        view.unreported_token_reserve = self.unreported;
    }

    pub(super) fn check(
        &mut self,
        policy: &TaskConfig,
        input: u32,
        output: u32,
    ) -> Result<(), Reason> {
        if input == 0 || input > policy.max_input_tokens {
            return Err(Reason::InputLimit);
        }
        if output == 0 {
            return Err(Reason::OutputLimit);
        }
        if policy.timeout_ms == 0 {
            return Err(Reason::Timeout);
        }
        // 暂停期间优先解释请求失败。恢复后仍需满足原有的频率和会话预算。
        if let Some((start, reason, config)) = &self.paused {
            if start.elapsed() < TASK_REQUEST_WINDOW && !config.has_changed().unwrap_or(true) {
                return Err(*reason);
            }
            self.paused = None;
        }
        if !self.fits_budget(policy, input, output) {
            return Err(Reason::SessionLimit);
        }
        if policy.max_concurrency == 0 || self.in_flight != 0 {
            return Err(Reason::ConcurrencyLimit);
        }
        while self
            .starts
            .front()
            .is_some_and(|start| start.elapsed() >= TASK_REQUEST_WINDOW)
        {
            self.starts.pop_front();
        }
        if self.starts.len() >= policy.requests_per_minute as usize {
            return Err(Reason::RateLimit);
        }
        Ok(())
    }

    pub(super) fn fits_budget(&self, policy: &TaskConfig, input: u32, output: u32) -> bool {
        let remaining = policy
            .session_token_budget
            .saturating_sub(self.input)
            .saturating_sub(self.output)
            .saturating_sub(self.unreported)
            .saturating_sub(self.reserved);
        u64::from(input) + u64::from(output) <= remaining
    }
}

/// 计数、额度和并发在同一会话锁内预留。请求被取消时 Drop 同样归还并发槽。
pub(super) struct Reservation<'a> {
    usage: &'a Mutex<Usage>,
    tokens: u64,
    reported: Option<(u64, u64)>,
    started: Instant,
    pub(super) failure: Option<Reason>,
}

impl<'a> Reservation<'a> {
    pub(super) fn start(
        usage: &'a Mutex<Usage>,
        policy: &TaskConfig,
        input: u32,
        output: u32,
        backend: sdk::task::TaskBackend,
    ) -> Result<Self, Reason> {
        let mut counters = usage.lock();
        counters.check(policy, input, output)?;
        counters.last_backend = Some(backend);
        let tokens = u64::from(input) + u64::from(output);
        counters.reserved += tokens;
        counters.in_flight += 1;
        counters.requests = counters.requests.saturating_add(1);
        counters.starts.push_back(Instant::now());
        Ok(Self {
            usage,
            tokens,
            reported: None,
            started: Instant::now(),
            failure: Some(Reason::Stale),
        })
    }

    pub(super) fn pause(
        self,
        reason: Reason,
        config: tokio::sync::watch::Receiver<share::config::domain::snapshot::ConfigSnapshot>,
    ) {
        self.usage.lock().paused = Some((Instant::now(), reason, config));
    }

    pub(super) fn report_usage(&mut self, input: u64, output: u64) {
        self.reported = Some((input, output));
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut counters = self.usage.lock();
        counters.in_flight -= 1;
        counters.last_elapsed_ms = Some(
            self.started
                .elapsed()
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX),
        );
        counters.last_failure = self.failure;
        counters.reserved -= self.tokens;
        if let Some((input, output)) = self.reported.filter(|usage| {
            // ScoringPort returns probabilities only. A zero pair on that
            // backend carries no measured usage, so keep its full reservation.
            *usage != (0, 0) || counters.last_backend != Some(sdk::task::TaskBackend::SystemOne)
        }) {
            counters.input = counters.input.saturating_add(input);
            counters.output = counters.output.saturating_add(output);
        } else {
            // 服务端可能已执行。无 usage 的超时或取消只占预算，不伪造实测用量。
            counters.unreported = counters.unreported.saturating_add(self.tokens);
        }
    }
}
