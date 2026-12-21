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
    epoch: u64,
    candidates: bool,
    loading: Option<watch::Receiver<()>>,
}

/// A denial can invalidate queued input only while its configuration is current.
pub(super) struct TaskDenial {
    pub(super) reason: Reason,
    config: watch::Receiver<ConfigSnapshot>,
}

impl TaskDenial {
    pub(super) fn superseded(&self) -> bool {
        self.config.has_changed().unwrap_or(false)
    }
}

impl TaskCapture {
    pub(super) fn stale(&self) -> bool {
        self.config.has_changed().unwrap_or(true)
    }

    pub(super) fn disconnected(&self) -> bool {
        self.config.has_changed().is_err()
    }

    pub(super) fn task_epoch(&self) -> u64 {
        self.epoch
    }

    pub(super) fn same_window(&self, other: &Self) -> bool {
        self.epoch == other.epoch
    }

    pub(super) fn for_batch(&self, candidates: bool) -> Self {
        Self {
            session: self.session.clone(),
            config: self.config.clone(),
            epoch: self.epoch,
            candidates,
            loading: self.loading.clone(),
        }
    }

    pub(super) async fn wait_for_scoring(&mut self) -> bool {
        let Some(mut loading) = self.loading.take() else {
            return false;
        };
        tokio::select! {
            _ = loading.changed() => (),
            _ = self.config.changed() => (),
        }
        true
    }

    pub(super) fn guarded<T>(&self, publish: impl FnOnce() -> T) -> Result<T, Reason> {
        let _committed = self.config.borrow();
        if self.stale() {
            return Err(Reason::Stale);
        }
        Ok(publish())
    }

    pub(super) fn measure(
        &self,
        analysis: &TaskAnalysis,
        llm: u32,
        scoring: Option<u32>,
    ) -> Result<(u32, bool), Reason> {
        let config = self.config.borrow();
        if self.stale() {
            return Err(Reason::Stale);
        }
        let usage = analysis
            .sessions
            .lock()
            .get(&self.session)
            .cloned()
            .unwrap_or_default();
        // A free-form user turn can combine a status change with new work.
        // If extraction is authorized, a scorer alone cannot acknowledge it.
        let usage = usage.lock();
        let backend = match analysis.for_input(&config, false, &usage, llm) {
            Err(Reason::ScoringOnly) => {
                analysis.for_input(&config, scoring.is_some(), &usage, scoring.unwrap_or(llm))?
            }
            result => result?,
        };
        let score = matches!(backend, AnalysisBackend::SystemOne(_));
        let size = if score {
            scoring.ok_or(Reason::ScoringOnly)?
        } else {
            llm
        };
        if size > backend.limits(&config).0 {
            return Err(Reason::InputLimit);
        }
        Ok((size, score))
    }
}

pub struct AnalysisRequest {
    pub backend: AnalysisBackend,
    pub user_agent: Option<String>,
    pub timeout: Duration,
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
    pub(super) analyzer: Option<Arc<dyn super::task_tracking::TaskAnalyzer>>,
    pub(super) checkpoint: Option<Arc<dyn super::task_tracking::TaskCheckpoint>>,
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
            analyzer: None,
            checkpoint: None,
        }
    }

    pub fn status(&self, session: &str) -> TaskAnalysisView {
        self.refresh_scoring();
        let config = self.config.borrow();
        let mut view = TaskAnalysisView {
            status: Status::Unavailable,
            backend: None,
            last_backend: None,
            last_elapsed_ms: None,
            last_failure: None,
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
        self.admit(session, candidates, false)
            .map_err(|denial| denial.reason)
    }

    // A busy slot or a rolling rate window delays dispatch. Neither closes
    // collection of later receipts in an already authorized session.
    pub(super) fn admit(
        &self,
        session: &str,
        candidates: bool,
        buffer: bool,
    ) -> Result<TaskCapture, TaskDenial> {
        self.refresh_scoring();
        let mut config = self.config.clone();
        let admission = {
            let snapshot = config.borrow_and_update();
            self.check_admission(&snapshot, session, candidates, buffer)
                .map(|loading| (snapshot.task_epoch(), loading))
        };
        match admission {
            Ok((epoch, loading)) => Ok(TaskCapture {
                session: session.to_owned(),
                config,
                epoch,
                candidates,
                loading,
            }),
            Err(reason) => Err(TaskDenial { reason, config }),
        }
    }

    fn check_admission(
        &self,
        snapshot: &ConfigSnapshot,
        session: &str,
        candidates: bool,
        buffer: bool,
    ) -> Result<Option<watch::Receiver<()>>, Reason> {
        let usage = self
            .sessions
            .lock()
            .get(session)
            .cloned()
            .unwrap_or_default();
        let mut counters = usage.lock();
        let policy = snapshot.task();
        // Subscribe before selection so a concurrent completion cannot be lost.
        // A loading port may buffer an authorized candidate, never dispatch it.
        let mut loading = None;
        let pending = (buffer && task_scoring_enabled(snapshot))
            .then(|| self.scoring_binding.pending(snapshot.scoring()))
            .flatten();
        let (input, output) = match self.for_input(snapshot, candidates, &counters, 1) {
            Ok(backend) => backend.limits(snapshot),
            Err(_) if pending.is_some() => {
                if !candidates {
                    return Err(Reason::ScoringOnly);
                }
                loading = pending;
                (policy.max_input_tokens, policy.max_output_tokens)
            }
            Err(reason) => return Err(reason),
        };
        match counters.check(policy, input.min(1), output) {
            Err(Reason::ConcurrencyLimit) if buffer && policy.max_concurrency > 0 => Ok(()),
            Err(Reason::RateLimit) if buffer && policy.requests_per_minute > 0 => Ok(()),
            Err(Reason::Timeout | Reason::Unavailable) if buffer && policy.timeout_ms > 0 => Ok(()),
            result => result,
        }
        .map(|()| loading)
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
            let user_agent = match &backend {
                AnalysisBackend::Llm(model) => {
                    Some(config::resolve_provider_runtime(&snapshot, model, None).user_agent)
                }
                AnalysisBackend::SystemOne(_) => None,
            };
            let request = AnalysisRequest {
                backend,
                user_agent,
                timeout: Duration::from_millis(snapshot.task().timeout_ms),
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
            reservation.failure = Some(Reason::Timeout);
            reservation.pause(Reason::Timeout, capture.config);
            return Err(Reason::Timeout);
        }
        let result = match result {
            Ok(result) => result,
            Err(reason) => {
                reservation.failure = Some(reason);
                if matches!(reason, Reason::Unavailable | Reason::Timeout) {
                    reservation.pause(reason, capture.config);
                }
                return Err(reason);
            }
        };
        if result.input_tokens > u64::from(input_tokens) {
            reservation.failure = Some(Reason::InputLimit);
            return Err(Reason::InputLimit);
        }
        if result.output_tokens > u64::from(max_output_tokens) {
            reservation.failure = Some(Reason::OutputLimit);
            return Err(Reason::OutputLimit);
        }
        reservation.failure = None;
        Ok(publish(result.value))
    }

    pub(super) fn note_rejection(&self, session: &str, reason: Reason) {
        // Queue I/O can fail before the first request creates usage counters.
        let usage = self
            .sessions
            .lock()
            .entry(session.to_owned())
            .or_default()
            .clone();
        usage.lock().last_failure = Some(reason);
    }
}
