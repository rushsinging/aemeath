//! 压缩模型的传输重试、空响应重发与结构修复预算。
use crate::domain::compact::llm_error::CompactLlmError;
use crate::domain::compact::CompactProviderMetricsData;
use provider::{ProviderError, ProviderErrorKind};
use share::message::Message;
use std::sync::Mutex;
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::constants::{
    COMPACT_PROVIDER_RETRY_LIMIT, COMPACT_PROVIDER_WAIT_BUDGET, COMPACT_RATE_LIMIT_BASE_MS,
    COMPACT_TRANSIENT_BASE_MS,
};

/// 只在一次压缩内共享。用相对时间表示截止点，避免极大的 Retry-After 使 Instant 溢出。
pub(crate) struct CompactRetry<'a> {
    pub(crate) cancel: &'a CancellationToken,
    started: Instant,
    state: Mutex<RetryState>,
}

#[derive(Default)]
struct RetryState {
    cooldown_until: Duration,
    metrics: CompactProviderMetricsData,
}

impl<'a> CompactRetry<'a> {
    pub(crate) fn new(cancel: &'a CancellationToken) -> Self {
        Self {
            cancel,
            started: Instant::now(),
            state: Mutex::default(),
        }
    }

    pub(crate) fn record_usage(&self, usage: &provider::TokenUsageData) {
        fn add(total: &mut Option<u64>, value: Option<u32>) {
            if let Some(value) = value {
                *total.get_or_insert(0) += u64::from(value);
            }
        }
        let mut state = self.state();
        let metrics = &mut state.metrics;
        metrics.usage_calls +=
            u64::from(usage.input_tokens.is_some() && usage.output_tokens.is_some());
        add(&mut metrics.usage_input_tokens, usage.input_tokens);
        add(&mut metrics.usage_output_tokens, usage.output_tokens);
        add(&mut metrics.usage_reasoning_tokens, usage.reasoning_tokens);
        add(
            &mut metrics.usage_cache_read_tokens,
            usage.cache_read_tokens,
        );
        add(
            &mut metrics.usage_cache_write_tokens,
            usage.cache_write_tokens,
        );
    }

    pub(crate) fn into_metrics(self) -> CompactProviderMetricsData {
        self.state
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .metrics
    }

    /// 每次生成或修复有独立的传输重试计数，共用压缩级冷却与用量统计。
    pub(crate) async fn send<T, Fut>(
        &self,
        mut invoke: impl FnMut() -> Fut,
    ) -> Result<T, CompactLlmError>
    where
        Fut: std::future::Future<Output = Result<T, ProviderError>>,
    {
        let mut request = RequestRetry::default();
        loop {
            request.before_send(self).await?;
            match invoke().await {
                Ok(output) => return Ok(output),
                Err(error) => request.on_error(error, self)?,
            }
        }
    }

    pub(crate) async fn validate_or_repair<T, Fut>(
        &self,
        stage: &str,
        mut response: String,
        validate: impl Fn(&str) -> Result<T, CompactLlmError>,
        mut repair: impl FnMut(&str, &CompactLlmError) -> Fut,
    ) -> Result<T, CompactLlmError>
    where
        Fut: std::future::Future<Output = Result<provider::LlmTextOutputData, CompactLlmError>>,
    {
        let mut error = match validate(&response) {
            Ok(decoded) => return Ok(decoded),
            Err(error) => error,
        };
        for attempt in 1..=super::constants::MAX_TYPED_OUTPUT_REPAIR_ATTEMPTS {
            self.check_cancelled()?;
            log::warn!(target: crate::LOG_TARGET,
                "[compact] stage={stage} action=repair attempt={attempt} failure={:?}", error.kind_label());
            let started = std::time::Instant::now();
            response = repair(&response, &error).await?.text;
            let result = validate(&response);
            log::info!(target: crate::LOG_TARGET,
                "[compact] stage={stage} action=repair attempt={attempt} repair_ms={} valid={}",
                started.elapsed().as_millis(), result.is_ok());
            match result {
                Ok(decoded) => return Ok(decoded),
                Err(invalid) => error = invalid,
            }
        }
        Err(error)
    }

    /// 空响应只重发一次原请求；第二次仍失败时原样返回错误，交由调用方降级。
    pub(crate) async fn retry_empty_response<T, F, Fut>(
        &self,
        stage: &str,
        request: Vec<Message>,
        build_retry: impl FnOnce(Vec<Message>) -> Vec<Message> + Send,
        mut attempt: F,
    ) -> Result<T, CompactLlmError>
    where
        F: FnMut(Vec<Message>) -> Fut + Send,
        Fut: std::future::Future<Output = Result<T, CompactLlmError>> + Send,
    {
        match attempt(request.clone()).await {
            Ok(output) => Ok(output),
            Err(CompactLlmError::EmptyResponse) => {
                self.check_cancelled()?;
                log::debug!(
                    target: crate::LOG_TARGET,
                    "[compact] stage={stage} attempt=1 failure=invalid_summary action=retry_original_request input_messages={}",
                    request.len(),
                );
                let retry_result = attempt(build_retry(request)).await;
                if let Err(error) = &retry_result {
                    log::warn!(
                        target: crate::LOG_TARGET,
                        "[compact] stage={stage} attempt=2 failure={:?} action=retry_exhausted",
                        error.kind_label(),
                    );
                }
                retry_result
            }
            Err(error) => Err(error),
        }
    }

    fn check_cancelled(&self) -> Result<(), CompactLlmError> {
        if self.cancel.is_cancelled() {
            return Err(CompactLlmError::Provider(ProviderError::cancelled()));
        }
        Ok(())
    }

    fn state(&self) -> std::sync::MutexGuard<'_, RetryState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// 单个请求使用独立的重试次数和等待预算。同一段时间内的本地退避和共享冷却只等一次。
#[derive(Default)]
pub(crate) struct RequestRetry {
    retries: u32,
    waited: Duration,
    last_error: Option<ProviderError>,
    backoff_until: Duration,
    jitter_ms: u64,
}

impl RequestRetry {
    pub(crate) fn on_error(
        &mut self,
        error: ProviderError,
        retry: &CompactRetry<'_>,
    ) -> Result<(), CompactLlmError> {
        retry.check_cancelled()?;
        let limited = error.kind == ProviderErrorKind::RateLimited;
        if limited {
            retry.state().metrics.rate_limits += 1;
        }
        if !error.retryable || error.is_cancelled() {
            return Err(CompactLlmError::Provider(error));
        }
        let base_ms = if limited {
            COMPACT_RATE_LIMIT_BASE_MS
        } else {
            COMPACT_TRANSIENT_BASE_MS
        } << self.retries.min(COMPACT_PROVIDER_RETRY_LIMIT - 1);
        let floor = Duration::from_millis(base_ms).max(error.retry_after.unwrap_or_default());
        self.backoff_until = retry.started.elapsed().saturating_add(floor);
        if limited {
            // 即使本块已耗尽次数，其他块仍须遵守新收到的限流下限。
            let mut state = retry.state();
            state.cooldown_until = state.cooldown_until.max(self.backoff_until);
        }
        if self.retries >= COMPACT_PROVIDER_RETRY_LIMIT {
            retry.state().metrics.retry_limit_exhausted += 1;
            log::warn!(target: crate::LOG_TARGET, "[compact] provider exhausted=retry_limit kind={:?}", error.kind);
            return Err(CompactLlmError::Provider(error));
        }
        self.last_error = Some(error);
        self.jitter_ms = base_ms / 4;
        Ok(())
    }

    pub(crate) async fn before_send(
        &mut self,
        retry: &CompactRetry<'_>,
    ) -> Result<(), CompactLlmError> {
        loop {
            retry.check_cancelled()?;
            let shared = retry.state().cooldown_until;
            let now = retry.started.elapsed();
            let local = self.backoff_until.saturating_sub(now);
            let floor = shared.saturating_sub(now).max(local);
            if floor.is_zero() {
                break;
            }
            let remaining = COMPACT_PROVIDER_WAIT_BUDGET.saturating_sub(self.waited);
            if floor > remaining {
                retry.state().metrics.retry_budget_exhausted += 1;
                log::warn!(target: crate::LOG_TARGET,
                    "[compact] provider exhausted=wait_budget shared={} remaining_ms={}",
                    floor > local, remaining.as_millis());
                return Err(CompactLlmError::Provider(
                    self.last_error.take().unwrap_or_else(|| {
                        ProviderError::retryable(
                            ProviderErrorKind::RateLimited,
                            "压缩限流等待超过预算",
                        )
                    }),
                ));
            }
            // 各等待者独立错峰，只增加正向抖动。预算刚好用尽时允许等足下限。
            let jitter_ms = if shared > self.backoff_until {
                COMPACT_RATE_LIMIT_BASE_MS / 4
            } else {
                self.jitter_ms
            };
            let jitter =
                Duration::from_millis(1 + uuid::Uuid::new_v4().as_u128() as u64 % jitter_ms);
            let delay = floor + jitter.min(remaining - floor);
            log::debug!(target: crate::LOG_TARGET,
                "[compact] provider wait delay_ms={} shared={}", delay.as_millis(), shared > self.backoff_until);
            let started = Instant::now();
            tokio::select! {
                biased;
                _ = retry.cancel.cancelled() => return Err(CompactLlmError::Provider(ProviderError::cancelled())),
                _ = tokio::time::sleep(delay) => {}
            }
            let elapsed = started.elapsed();
            self.waited += elapsed;
            let mut state = retry.state();
            state.metrics.retry_wait_ms += elapsed.as_millis() as u64;
            if floor > local {
                state.metrics.shared_wait_ms += elapsed.saturating_sub(local).as_millis() as u64;
            }
            // 等待期间另一个在途请求可能延长了冷却，发送前重新检查。
        }
        retry.state().metrics.provider_calls += 1;
        if let Some(error) = self.last_error.take() {
            retry.state().metrics.provider_retries += 1;
            self.retries += 1;
            log::warn!(target: crate::LOG_TARGET,
                "[compact] provider retry={} waited_ms={} kind={:?}",
                self.retries, self.waited.as_millis(), error.kind);
        }
        Ok(())
    }
}
