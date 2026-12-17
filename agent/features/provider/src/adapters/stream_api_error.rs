//! HTTP 已成功建立流后，上游仍可能用错误事件报告请求失败。
use super::http_attempt::{classify_http_status, indicates_context_exceeded, HttpFailureKind};
use super::wire::ApiError;
use crate::{ProviderError, ProviderErrorKind};
use reqwest::StatusCode;
use serde_json::Value;

impl From<Value> for ApiError {
    fn from(value: Value) -> Self {
        Self::from_payload(&value)
    }
}

impl ApiError {
    pub(crate) fn new(error_type: &str, message: &str) -> Self {
        Self {
            error_type: error_type.to_owned(),
            message: message.to_owned(),
            code: None,
            status: None,
        }
    }

    fn from_payload(payload: &Value) -> Self {
        let mut error = Self::new(
            payload
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("api_error"),
            payload
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| payload.as_str())
                .unwrap_or("Unknown error"),
        );
        error.code = payload
            .get("code")
            .and_then(Value::as_str)
            .map(str::to_owned);
        error.status = status_field(payload).or_else(|| payload.get("code").and_then(error_status));
        error
    }

    /// Chat 使用 error 对象，Responses 还支持顶层 error 事件和 response.failed。
    pub(super) fn from_openai_event(event: &Value) -> Option<Self> {
        let nested = event.get("error").filter(|error| !error.is_null());
        let payload = match event.get("type").and_then(Value::as_str) {
            Some("response.failed") => event
                .pointer("/response/error")
                .filter(|error| !error.is_null())
                .or(nested)
                .unwrap_or(event),
            Some("error") => nested.unwrap_or(event),
            _ => nested?,
        };
        let mut error = Self::from_payload(payload);
        error.status = error.status.or_else(|| status_field(event));
        Some(error)
    }

    pub(super) fn into_stream_error(self) -> ProviderError {
        let message = self.message.to_ascii_lowercase();
        let code = self.code.as_deref().map(str::to_ascii_lowercase);
        let error_type = self.error_type.to_ascii_lowercase();
        let mut status = self.status;
        let kind = if (status.is_none() || status == Some(StatusCode::BAD_REQUEST))
            && (indicates_context_exceeded(code.as_deref(), &message)
                || error_type == "context_length_exceeded")
        {
            HttpFailureKind::ContextTooLong
        } else if let Some(status) = status {
            classify_http_status(status)
        } else if let Some(kind) = code
            .as_deref()
            .and_then(named_failure)
            .or_else(|| named_failure(&error_type))
        {
            kind
        } else if [
            "invalid api key",
            "incorrect api key",
            "invalid request",
            "authentication failed",
            "permission denied",
        ]
        .iter()
        .any(|signal| message.contains(signal))
        {
            HttpFailureKind::Client
        } else {
            status = gateway_status(&message);
            status
                .map(classify_http_status)
                .or_else(|| message_failure(&message))
                .unwrap_or(HttpFailureKind::Client)
        };

        // 无状态码的普通 API 错误沿用原诊断，不推断它必定是 HTTP 400。
        if kind == HttpFailureKind::Client && status.is_none() {
            return ProviderError::fatal(ProviderErrorKind::UpstreamUnavailable, self.to_string());
        }
        let mut error = kind.into_provider_error();
        error.safe_message = self.to_string();
        error.provider_code = status.map(|status| status.as_str().to_owned());
        error
    }
}

fn status_field(value: &Value) -> Option<StatusCode> {
    ["status", "status_code", "http_status"]
        .into_iter()
        .find_map(|field| value.get(field).and_then(error_status))
}

fn error_status(value: &Value) -> Option<StatusCode> {
    let status = match value {
        Value::Number(number) => StatusCode::from_u16(number.as_u64()?.try_into().ok()?).ok()?,
        Value::String(text) => text.parse().ok()?,
        _ => return None,
    };
    (status.is_client_error() || status.is_server_error()).then_some(status)
}

fn named_failure(name: &str) -> Option<HttpFailureKind> {
    match name {
        "server_error"
        | "internal_server_error"
        | "overloaded_error"
        | "service_unavailable"
        | "bad_gateway"
        | "gateway_timeout" => Some(HttpFailureKind::Server),
        "authentication_error"
        | "invalid_api_key"
        | "permission_error"
        | "invalid_request_error"
        | "invalid_request"
        | "not_found_error" => Some(HttpFailureKind::Client),
        name if name.contains("rate_limit") || name.contains("rate-limit") => {
            Some(HttpFailureKind::RateLimited)
        }
        _ => None,
    }
}

/// 仅识别网关状态标记，不把 token 数量、请求 ID 等裸数字当作 HTTP 状态。
fn gateway_status(message: &str) -> Option<StatusCode> {
    let http_codes = message
        .split("http ")
        .skip(1)
        .filter_map(|suffix| suffix.split([':', ')', ' ', '.']).next());
    let wrapped_codes = message
        .split('(')
        .skip(1)
        .filter_map(|suffix| suffix.split_once([':', ')']).map(|(code, _)| code));
    http_codes
        .chain(wrapped_codes)
        .filter_map(|code| code.parse::<StatusCode>().ok())
        .find(|status| status.is_client_error() || status.is_server_error())
}

fn message_failure(message: &str) -> Option<HttpFailureKind> {
    if [
        "rate limit",
        "rate_limit",
        "empty turn",
        "quota exhausted",
        "usage/quota",
        "too many requests",
    ]
    .iter()
    .any(|signal| message.contains(signal))
    {
        return Some(HttpFailureKind::RateLimited);
    }
    let message = message.trim_end_matches(['.', ' ']);
    if matches!(message, "eof" | "unexpected eof")
        || message.ends_with(": eof")
        || message.ends_with(": unexpected eof")
        || [
            "connection reset by peer",
            "connection lost mid-reply",
            "upstream request timeout",
            "upstream timeout",
            "upstream timed out",
            "i/o timeout",
            "you can retry your request",
        ]
        .iter()
        .any(|signal| message.contains(signal))
    {
        return Some(HttpFailureKind::Server);
    }
    None
}
