//! Provider adapters 层共享生产常量（#1146 双轨归位）。

pub(crate) const LLM_API_ERROR_TARGET: &str = "aemeath:llm-api-error";
pub(crate) const PREVIEW_LIMIT: usize = 1_024;
pub(crate) const SOURCE_CHAIN_LIMIT: usize = 8;

pub(crate) const ERROR_BODY_LIMIT: usize = 16 * 1024;

/// OpenAI Responses API 的 `max_output_tokens` 最低值。
/// T4 请求门槛与 Connect 探测（按协议选最低合法值）共用同一真相源。
pub(crate) const RESPONSES_MIN_MAX_OUTPUT_TOKENS: u32 = 16;

pub(crate) const REQUEST_ID_HEADERS: [&str; 4] = [
    "request-id",
    "x-request-id",
    "anthropic-request-id",
    "openai-request-id",
];

pub(crate) const ANTHROPIC_TOOL_ALLOWED_KEYS: &[&str] = &[
    "name",
    "description",
    "input_schema",
    "cache_control",
    "type",
];
/// Stream idle timeout（单一真相源：`business::OLLAMA_STREAM_IDLE_TIMEOUT_SECS`）
/// Stream idle timeout（单一真相源：`business::OLLAMA_STREAM_IDLE_TIMEOUT_SECS`）
pub(crate) const STREAM_IDLE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(crate::OLLAMA_STREAM_IDLE_TIMEOUT_SECS);

pub(crate) const INVOCATION_STREAM_CAPACITY: usize = 1;

// ─── stream.rs ───

pub(crate) const ANTHROPIC_STREAM_IDLE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(crate::ANTHROPIC_STREAM_IDLE_TIMEOUT_SECS);
pub(crate) const STALL_THRESHOLD: std::time::Duration =
    std::time::Duration::from_secs(crate::STALL_THRESHOLD_SECS);
