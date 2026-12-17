//! Task 自动分析的授权、请求额度与结果发布边界。此层不持有主模型或对话历史。
mod budget;
mod scoring;
mod selection;

use budget::{Reservation, Usage};
use parking_lot::Mutex;
use sdk::task::{
    TaskAnalysisReason as Reason, TaskAnalysisStatus as Status, TaskAnalysisView, TaskBackend,
};
pub use selection::task_scoring_enabled;
use share::config::{domain::snapshot::ConfigSnapshot, models::ResolvedModel, ScoringConfig};
use std::{collections::HashMap, future::Future, sync::Arc, time::Duration};
use tokio::sync::watch;

pub enum AnalysisBackend {
    Llm(Box<ResolvedModel>),
    SystemOne(Arc<dyn systemone::ScoringPort>),
}

impl AnalysisBackend {
    fn kind(&self) -> TaskBackend {
        match self {
            Self::Llm(_) => TaskBackend::Llm,
            Self::SystemOne(_) => TaskBackend::SystemOne,
        }
    }

    fn limits(&self, config: &ConfigSnapshot) -> (u32, u32) {
        let policy = config.task();
        let mut input = policy.max_input_tokens;
        let mut output = policy.max_output_tokens;
        if let Self::Llm(model) = self {
            if model.model.max_tokens != 0 {
                output = output.min(model.model.max_tokens);
            }
            if model.model.context_window != 0 {
                let window = u32::try_from(model.model.context_window).unwrap_or(u32::MAX);
                input = input.min(window.saturating_sub(output));
            }
        }
        (input, output)
    }
}

/// 一次性凭据。保留 watch 版本而不复制模型密钥或原始事件。
pub struct TaskCapture {
    session: String,
    config: watch::Receiver<ConfigSnapshot>,
    candidates: bool,
}

pub struct AnalysisRequest {
    pub backend: AnalysisBackend,
    pub reasoning: share::reasoning::ReasoningLevel,
    pub max_input_tokens: u32,
    pub max_output_tokens: u32,
}

pub struct AnalysisOutput<T> {
    pub value: T,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

pub struct TaskAnalysis {
    config: watch::Receiver<ConfigSnapshot>,
    scoring_binding: scoring::Binding,
    sessions: Mutex<HashMap<String, Arc<Mutex<Usage>>>>,
}

impl TaskAnalysis {
    pub fn new(
        config: watch::Receiver<ConfigSnapshot>,
        bound_scoring: ScoringConfig,
        port: Option<Arc<dyn systemone::ScoringPort>>,
    ) -> Self {
        let attempted = task_scoring_enabled(&config.borrow());
        Self {
            config,
            scoring_binding: scoring::Binding::new(bound_scoring, port, attempted),
            sessions: Mutex::default(),
        }
    }

    pub fn status(&self, session: &str) -> TaskAnalysisView {
        self.refresh_scoring();
        let config = self.config.borrow();
        let mut view = TaskAnalysisView {
            status: Status::Unavailable,
            backend: None,
            last_backend: None,
            reason: Reason::Unavailable,
            requests: 0,
            input_tokens: 0,
            output_tokens: 0,
            unreported_token_reserve: 0,
            in_flight: 0,
        };
        let usage = self
            .sessions
            .lock()
            .get(session)
            .cloned()
            .unwrap_or_default();
        let mut counters = usage.lock();
        counters.fill(&mut view);
        match self.select(&config, false, &counters, 1) {
            Err(reason) => {
                view.reason = reason;
                if reason == Reason::Disabled {
                    view.status = Status::Off;
                }
            }
            Ok(backend) => {
                view.backend = Some(backend.kind());
                let (input, output) = backend.limits(&config);
                (view.status, view.reason) =
                    match counters.check(config.task(), input.min(1), output) {
                        Err(reason @ (Reason::Timeout | Reason::Unavailable)) => {
                            (Status::Unavailable, reason)
                        }
                        Err(reason) => (Status::BudgetExhausted, reason),
                        Ok(()) if matches!(backend, AnalysisBackend::SystemOne(_)) => {
                            (Status::Limited, Reason::ScoringOnly)
                        }
                        Ok(()) => (Status::Available, Reason::Ready),
                    };
            }
        }
        view
    }

    /// 在采集内容前调用。只有已有候选的工作才能交给评分端口。
    pub fn capture(&self, session: &str, candidates: bool) -> Result<TaskCapture, Reason> {
        self.refresh_scoring();
        let mut config = self.config.clone();
        {
            let snapshot = config.borrow_and_update();
            let usage = self
                .sessions
                .lock()
                .get(session)
                .cloned()
                .unwrap_or_default();
            let mut counters = usage.lock();
            let backend = self.for_input(&snapshot, candidates, &counters, 1)?;
            let (input, output) = backend.limits(&snapshot);
            counters.check(snapshot.task(), input.min(1), output)?;
        }
        Ok(TaskCapture {
            session: session.to_owned(),
            config,
            candidates,
        })
    }

    /// 派发和发布分别与配置提交互斥。两个同步回调不得写配置或阻塞，异步 I/O 在锁外执行。
    pub async fn execute<T, R, F: Future<Output = Result<AnalysisOutput<T>, Reason>>>(
        &self,
        capture: TaskCapture,
        input_tokens: u32,
        dispatch: impl FnOnce(AnalysisRequest) -> F,
        publish: impl FnOnce(T) -> R,
    ) -> Result<R, Reason> {
        if !capture.config.same_channel(&self.config) {
            return Err(Reason::Stale);
        }
        let usage;
        let (future, mut reservation, started, timeout, max_output_tokens) = {
            let snapshot = self.config.borrow();
            if capture.config.has_changed().unwrap_or(true) {
                return Err(Reason::Stale);
            }
            usage = self
                .sessions
                .lock()
                .entry(capture.session)
                .or_default()
                .clone();
            let backend =
                self.for_input(&snapshot, capture.candidates, &usage.lock(), input_tokens)?;
            let (max_input_tokens, max_output_tokens) = backend.limits(&snapshot);
            if input_tokens > max_input_tokens {
                return Err(Reason::InputLimit);
            }
            let reservation = Reservation::start(
                &usage,
                snapshot.task(),
                input_tokens,
                max_output_tokens,
                backend.kind(),
            )?;
            let request = AnalysisRequest {
                backend,
                reasoning: snapshot.task().reasoning,
                max_input_tokens,
                max_output_tokens,
            };
            let started = tokio::time::Instant::now();
            (
                dispatch(request),
                reservation,
                started,
                Duration::from_millis(snapshot.task().timeout_ms),
                max_output_tokens,
            )
        };
        let mut changes = capture.config.clone();
        let remaining = timeout.saturating_sub(started.elapsed());
        let result = tokio::select! {
            biased;
            _ = changes.changed() => return Err(Reason::Stale),
            response = tokio::time::timeout(remaining, future) => response.unwrap_or(Err(Reason::Timeout)),
        };
        if let Ok(response) = &result {
            reservation.report_usage(response.input_tokens, response.output_tokens);
        }
        let _snapshot = self.config.borrow();
        if capture.config.has_changed().unwrap_or(true) {
            return Err(Reason::Stale);
        }
        // 响应与计时器同轮就绪时，Tokio 可能先返回响应。发布前按派发时刻复核。
        if started.elapsed() >= timeout {
            reservation.pause(Reason::Timeout, capture.config);
            return Err(Reason::Timeout);
        }
        let result = match result {
            Ok(result) => result,
            Err(reason) => {
                if matches!(reason, Reason::Unavailable | Reason::Timeout) {
                    reservation.pause(reason, capture.config);
                }
                return Err(reason);
            }
        };
        if result.input_tokens > u64::from(input_tokens) {
            return Err(Reason::InputLimit);
        }
        if result.output_tokens > u64::from(max_output_tokens) {
            return Err(Reason::OutputLimit);
        }
        Ok(publish(result.value))
    }
}
