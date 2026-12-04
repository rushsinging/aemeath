use share::config::models::ModelEntryConfig;

pub struct ModelRuntimeSettingsData {
    pub max_tokens: u32,
    pub reasoning: bool,
    /// 模型配置的固定推理档位（"off".."max"）。None 时沿用 reasoning bool 映射。
    pub reasoning_effort: Option<String>,
}

/// 解析模型运行期设置。
///
/// 档位真相源：模型配置（`reasoning` bool + `reasoning_effort`）与会话内
/// `/think` 调节（#2206：CLI 不再提供 `--no-think` / `--max-reasoning`，
/// 档位改由 TUI 配置并落 session metadata）。
pub fn resolve_model_runtime_settings(
    resolved_max_tokens: u32,
    model: &ModelEntryConfig,
) -> ModelRuntimeSettingsData {
    // 模型未显式配置 reasoning 时默认开启思考。
    let reasoning = model.reasoning.unwrap_or(true);

    ModelRuntimeSettingsData {
        max_tokens: resolved_max_tokens,
        reasoning,
        reasoning_effort: model.reasoning_effort.clone(),
    }
}

#[cfg(test)]
#[path = "model_runtime_tests.rs"]
mod tests;
