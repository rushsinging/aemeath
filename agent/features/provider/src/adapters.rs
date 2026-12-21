//! LLM Providers

mod anthropic;
pub(crate) mod client;
mod constants;
pub(crate) mod endpoint;
#[cfg(test)]
#[path = "adapters/endpoint_transport_tests.rs"]
mod endpoint_transport_tests;
pub(crate) mod error_log;
pub(crate) mod http_attempt;
pub(crate) mod json_recovery;
mod ollama;
pub(crate) mod openai_compatible;
pub(crate) mod pool;
pub(crate) mod probe;
pub(crate) mod stream;
mod stream_api_error;
#[cfg(test)]
pub(crate) mod test_log_capture;
pub(crate) mod text_invoke;
pub(crate) mod tool_result_images;
pub(crate) mod transport;
pub(crate) mod wire;

pub(crate) use anthropic::AnthropicProvider;
pub(crate) use ollama::OllamaProvider;
pub(crate) use openai_compatible::OpenAICompatibleProvider;
