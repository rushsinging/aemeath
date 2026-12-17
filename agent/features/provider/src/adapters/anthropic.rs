//! Anthropic Claude provider implementation

mod message_conversion;

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE, USER_AGENT};
use share::message::Message;
use tokio_util::sync::CancellationToken;

use crate::adapters::endpoint::{self, ProviderEndpoint};
use crate::adapters::http_attempt::{
    AttemptDisposition, HttpAttemptContext, HttpAttemptExecutor, HttpAttemptFailure,
};
use crate::adapters::stream::parse_invocation_stream;
use crate::adapters::wire::{CreateMessageRequest, SystemBlockData};
use crate::ports::LlmProvider;

use message_conversion::{apply_message_cache_breakpoint, convert_messages, sanitize_tool_schemas};

pub struct AnthropicProvider {
    api_key: String,
    endpoint: ProviderEndpoint,
    model: String,
    user_agent: String,
    http: reqwest::Client,
    diagnostics_enabled: bool,
}

impl AnthropicProvider {
    // 装配走 `from_shared_http`（client.rs）；本构造器仅测试用，收窄到 test 目标（#1995）。
    #[cfg(test)]
    pub fn new(
        api_key: String,
        base_url: Option<String>,
        model: Option<String>,
        max_tokens: u32,
        reasoning_level: crate::domain::capability::ReasoningLevel,
    ) -> Self {
        Self::new_with_user_agent(
            api_key,
            base_url,
            model,
            max_tokens,
            reasoning_level,
            share::config::Config::default().api.user_agent,
        )
    }

    #[cfg(test)]
    pub fn new_with_user_agent(
        api_key: String,
        base_url: Option<String>,
        model: Option<String>,
        _max_tokens: u32,
        _reasoning_level: crate::domain::capability::ReasoningLevel,
        user_agent: String,
    ) -> Self {
        let base_url = base_url.expect("Provider construction 必须传入已解析 base URL");
        let model = model.expect("Provider construction 必须传入已解析模型");
        let http = crate::adapters::transport::build_http_client_for_endpoint(Some(&base_url));
        Self::from_shared_http(
            api_key,
            ProviderEndpoint::base_url(base_url),
            Some(model),
            user_agent,
            http,
            true,
        )
    }

    /// 基于共享（pool 复用的）HTTP client 构造 driver；连接事实由
    /// `ProviderTransport` 持有，本结构只保存引用与展示字段。
    pub(crate) fn from_shared_http(
        api_key: String,
        endpoint: ProviderEndpoint,
        model: Option<String>,
        user_agent: String,
        http: reqwest::Client,
        diagnostics_enabled: bool,
    ) -> Self {
        Self {
            api_key,
            endpoint,
            model: model.expect("Provider construction 必须传入已解析模型"),
            user_agent,
            http,
            diagnostics_enabled,
        }
    }

    /// 最终请求 URL：`finalUrl` 原样直连；base URL 按 Anthropic 约定拼接，
    /// 已有 `/v1/messages`（主链 finalUrl 合并到 base_url）或 `/v1` 时不重复拼接。
    pub(crate) fn messages_url(&self) -> String {
        match &self.endpoint {
            ProviderEndpoint::FinalUrl(url) => url.clone(),
            ProviderEndpoint::BaseUrl(base_url) => {
                if endpoint::path_ends_with(base_url, "/messages") {
                    endpoint::trim_path_trailing_slashes(base_url)
                } else if endpoint::path_ends_with(base_url, "/v1") {
                    endpoint::join_url(base_url, "messages")
                } else {
                    endpoint::join_url(base_url, "v1/messages")
                }
            }
        }
    }

    fn build_headers(&self) -> Result<HeaderMap, crate::LlmError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            "x-api-key",
            HeaderValue::from_str(&self.api_key)
                .map_err(|e| crate::LlmError::Config(e.to_string()))?,
        );
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        headers.insert(
            "anthropic-beta",
            HeaderValue::from_static("prompt-caching-2024-07-31"),
        );
        headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&self.user_agent)
                .map_err(|e| crate::LlmError::Config(e.to_string()))?,
        );
        Ok(headers)
    }

    pub(crate) async fn invoke_stream(
        &self,
        resolved: &crate::ports::ResolvedInvocation,
        system: &str,
        static_prefix_len: usize,
        messages: &[Message],
        tool_schemas: &[serde_json::Value],
        cancel: &CancellationToken,
    ) -> Result<crate::ProviderResponseStream, crate::ProviderError> {
        if cancel.is_cancelled() {
            return Err(crate::ProviderError::cancelled());
        }
        let mut api_messages = convert_messages(messages);
        apply_message_cache_breakpoint(&mut api_messages);
        let mut cached_tools = sanitize_tool_schemas(tool_schemas);
        if let Some(last_tool) = cached_tools.last_mut() {
            if let Some(object) = last_tool.as_object_mut() {
                object.insert(
                    "cache_control".to_string(),
                    serde_json::json!({"type": "ephemeral"}),
                );
            }
        }
        let effort = match resolved.effective_reasoning {
            crate::domain::capability::ReasoningLevel::Off => None,
            level => Some(level.as_str().to_string()),
        };
        let request = CreateMessageRequest::new(
            resolved.model.clone(),
            resolved.max_tokens,
            effort,
            SystemBlockData::from_prompt(system, static_prefix_len),
            api_messages,
            cached_tools,
            true,
        );
        let request_json = request.into_json();
        let endpoint = self.messages_url();
        let request_bytes = serde_json::to_string(&request_json)
            .map(|value| value.len())
            .unwrap_or(0);
        let context = HttpAttemptContext {
            driver: "anthropic",
            api: "messages_stream",
            provider: "anthropic",
            model: &resolved.model,
            method: "POST",
            endpoint: &endpoint,
            attempt: 1,
            max_attempts: 1,
            message_count: messages.len(),
            tool_count: tool_schemas.len(),
            request_bytes,
        };
        let response = HttpAttemptExecutor::execute(
            self.http
                .post(&endpoint)
                .headers(
                    self.build_headers()
                        .map_err(<crate::ProviderError as From<crate::LlmError>>::from)?,
                )
                .json(&request_json),
            &context,
            cancel,
        )
        .await
        .map_err(|failure| {
            if self.diagnostics_enabled {
                failure.log(AttemptDisposition::FinalFailure);
            }
            provider_error_from_attempt(failure)
        })?
        .response;
        Ok(parse_invocation_stream(
            response,
            resolved.effective_reasoning,
            cancel.child_token(),
            self.diagnostics_enabled,
        ))
    }
}

/// Pull-stream failures share the single typed classification maintained by
/// [`HttpAttemptFailure::into_provider_error`], so every driver maps the same
/// `HttpFailureKind` (including the newer `Authentication` / `PermissionDenied`
/// / `ModelUnavailable`) to the same `ProviderErrorKind` and retryability.
/// The caller logs `FinalFailure` before handing the failure here, so this
/// consumes the (already-logged) failure into the port error.
fn provider_error_from_attempt(failure: HttpAttemptFailure) -> crate::ProviderError {
    failure.into_provider_error()
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    async fn invocation_stream(
        &self,
        resolved: &crate::ports::ResolvedInvocation,
        system: &str,
        static_prefix_len: usize,
        messages: &[Message],
        tool_schemas: &[serde_json::Value],
        cancel: &CancellationToken,
    ) -> Result<crate::ProviderResponseStream, crate::ProviderError> {
        self.invoke_stream(
            resolved,
            system,
            static_prefix_len,
            messages,
            tool_schemas,
            cancel,
        )
        .await
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn provider_name(&self) -> &str {
        "anthropic"
    }

    fn max_reasoning_level(&self) -> crate::domain::capability::ReasoningLevel {
        crate::domain::capability::ReasoningLevel::Max
    }
}

#[cfg(test)]
#[path = "anthropic_tests.rs"]
mod tests;
