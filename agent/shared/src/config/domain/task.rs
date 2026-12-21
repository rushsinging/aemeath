//! Task 分析策略和独立额度。模型只允许显式引用 models.providers 条目。
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskMode {
    #[default]
    Off,
    Llm,
    SystemOne,
    Auto,
}

/// `allow_llm` 和 `allow_systemone` 是 auto 的候选白名单。
/// 所有模式另须通过 `allow_cloud` 才能使用非回环端点。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskConfig {
    pub mode: TaskMode,
    pub model: Option<String>,
    pub reasoning: crate::reasoning::ReasoningLevel,
    pub allow_llm: bool,
    pub allow_systemone: bool,
    pub allow_cloud: bool,
    pub max_input_tokens: u32,
    pub max_output_tokens: u32,
    pub session_token_budget: u64,
    pub requests_per_minute: u32,
    pub timeout_ms: u64,
    /// 0 禁止派发。正值仍受每个 Session 最多一个在途请求的限制。
    pub max_concurrency: u32,
}

impl Default for TaskConfig {
    fn default() -> Self {
        Self {
            mode: TaskMode::Off,
            model: None,
            reasoning: crate::reasoning::ReasoningLevel::Low,
            allow_llm: false,
            allow_systemone: false,
            allow_cloud: false,
            max_input_tokens: 2048,
            max_output_tokens: 256,
            session_token_budget: 32_768,
            requests_per_minute: 6,
            timeout_ms: 10_000,
            max_concurrency: 1,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskConfigPatch {
    pub mode: Option<TaskMode>,
    #[serde(
        deserialize_with = "explicit_model",
        skip_serializing_if = "Option::is_none"
    )]
    pub model: Option<Option<String>>,
    pub reasoning: Option<crate::reasoning::ReasoningLevel>,
    pub allow_llm: Option<bool>,
    pub allow_systemone: Option<bool>,
    pub allow_cloud: Option<bool>,
    pub max_input_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub session_token_budget: Option<u64>,
    pub requests_per_minute: Option<u32>,
    pub timeout_ms: Option<u64>,
    pub max_concurrency: Option<u32>,
}

// 未指定时继承上层，显式 null 清除上层指定的分析模型。
fn explicit_model<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(de).map(Some)
}

impl TaskConfigPatch {
    pub(super) fn apply(self, base: TaskConfig) -> TaskConfig {
        TaskConfig {
            mode: self.mode.unwrap_or(base.mode),
            model: self.model.unwrap_or(base.model),
            reasoning: self.reasoning.unwrap_or(base.reasoning),
            allow_llm: self.allow_llm.unwrap_or(base.allow_llm),
            allow_systemone: self.allow_systemone.unwrap_or(base.allow_systemone),
            allow_cloud: self.allow_cloud.unwrap_or(base.allow_cloud),
            max_input_tokens: self.max_input_tokens.unwrap_or(base.max_input_tokens),
            max_output_tokens: self.max_output_tokens.unwrap_or(base.max_output_tokens),
            session_token_budget: self
                .session_token_budget
                .unwrap_or(base.session_token_budget),
            requests_per_minute: self.requests_per_minute.unwrap_or(base.requests_per_minute),
            timeout_ms: self.timeout_ms.unwrap_or(base.timeout_ms),
            max_concurrency: self.max_concurrency.unwrap_or(base.max_concurrency),
        }
    }
}

#[cfg(test)]
#[path = "task_tests.rs"]
mod tests;
