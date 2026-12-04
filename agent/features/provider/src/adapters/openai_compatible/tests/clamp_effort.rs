//! Per-driver `clamp_effort` + `ReasoningConfig::clamped` 契约测试。
//!
//! - 锁定 #1393 后 OpenAI 全档位（含 minimal/xhigh/max）的 wire 投影；
//! - 其他 driver 的 capability / clamp 快照保持不变；
//! - `ReasoningConfig::ThinkingBudget` 的 `clamped()` 保持原值，不被改写为 Object。

use super::super::driver::{
    AgnesDriver, ChatApiDriver, DeepSeekDriver, LiteLlmDriver, MimoDriver, MinimaxDriver,
    OpenAiDriver, VolcengineDriver, ZhipuDriver,
};
use super::super::ReasoningConfig;

use serde_json::json;

#[test]
fn test_clamp_effort_openai_wire_none_for_off() {
    let driver = OpenAiDriver;
    assert_eq!(driver.clamp_effort("test-model", "off"), "none");
    assert_eq!(driver.clamp_effort("test-model", "none"), "none");
}

#[test]
fn test_clamp_effort_openai_passthrough_all_levels() {
    let driver = OpenAiDriver;
    // OpenAI now supports all levels including Minimal and Max
    for level in &["minimal", "low", "medium", "high", "xhigh", "max"] {
        assert_eq!(driver.clamp_effort("test-model", level), *level);
    }
}

#[test]
fn test_clamp_effort_volcengine_downgrades_high_above() {
    // #2032 修正后方舟阶梯到 Max：全档直通（服务端归并由
    // server_effective_effort 层处理，NEVER 阶梯层提前截断）。
    let driver = VolcengineDriver;
    for level in &["low", "medium", "high", "xhigh", "max"] {
        assert_eq!(driver.clamp_effort("test-model", level), *level);
    }
}

#[test]
fn test_clamp_effort_zhipu_passthrough_all_levels() {
    let driver = ZhipuDriver;
    for level in &["low", "medium", "high", "xhigh", "max"] {
        assert_eq!(driver.clamp_effort("test-model", level), *level);
    }
}

#[test]
fn test_clamp_effort_deepseek_passthrough_all_levels() {
    let driver = DeepSeekDriver;
    for level in &["low", "medium", "high", "xhigh", "max"] {
        assert_eq!(driver.clamp_effort("test-model", level), *level);
    }
}

#[test]
fn test_clamp_effort_litellm_passthrough_all_levels() {
    let driver = LiteLlmDriver;
    for level in &["low", "medium", "high", "xhigh", "max"] {
        assert_eq!(driver.clamp_effort("test-model", level), *level);
    }
}

#[test]
fn test_clamp_effort_minimax_derives_toggle_level_from_capability() {
    // 不支持思考深度的模型（如 MiniMax-M3）保持 toggle 阶梯。
    let driver = MinimaxDriver;
    assert_eq!(driver.clamp_effort("MiniMax-M3", "high"), "medium");
}

#[test]
fn test_clamp_effort_minimax_effort_depth_models_pass_all_five_levels() {
    // #2206：MiniMax-M4 / M3.1-Flash 支持 low..max 五档深度。
    let driver = MinimaxDriver;
    for model in [
        "MiniMax-M4",
        "MiniMax-M3.1-Flash",
        "MiniMax-M3.1-Flash-Preview",
    ] {
        for level in &["low", "medium", "high", "xhigh", "max"] {
            assert_eq!(driver.clamp_effort(model, level), *level, "model={model}");
        }
    }
}

#[test]
fn test_clamp_effort_agnes_derives_toggle_level_from_capability() {
    let driver = AgnesDriver;
    assert_eq!(driver.clamp_effort("test-model", "max"), "medium");
}

// === ReasoningConfig::clamped ===

#[test]
fn test_clamped_object_passthrough_max_for_openai() {
    // OpenAI now supports all levels up to Max — no downgrade needed.
    let config = ReasoningConfig::Object(json!({"effort": "max"}));
    let clamped = config.clamped(&OpenAiDriver, "test-model");
    assert_eq!(clamped, config);
}

#[test]
fn test_clamped_object_unchanged_when_within_range() {
    let config = ReasoningConfig::Object(json!({"effort": "medium"}));
    let clamped = config.clamped(&OpenAiDriver, "test-model");
    assert_eq!(clamped, config);
}

#[test]
fn test_clamped_object_downgrades_effort_for_volcengine() {
    // #2032：阶梯全档后 high 直通（归并口径在 server_effective_effort）。
    let config = ReasoningConfig::Object(json!({"effort": "high"}));
    let clamped = config.clamped(&VolcengineDriver, "test-model");
    assert_eq!(clamped, ReasoningConfig::Object(json!({"effort": "high"})));
}

#[test]
fn test_clamped_thinking_budget_remains_independent_from_effort() {
    let config = ReasoningConfig::ThinkingBudget(40000);
    let clamped = config.clamped(&OpenAiDriver, "test-model");
    assert_eq!(clamped, config);
}

#[test]
fn test_clamped_thinking_budget_remains_for_all_drivers() {
    // #1393：ThinkingBudget 与 effort 正交，对任何 driver 都必须保留原值。
    let budget = ReasoningConfig::ThinkingBudget(8192);
    let drivers: &[&dyn ChatApiDriver] = &[
        &OpenAiDriver,
        &ZhipuDriver,
        &DeepSeekDriver,
        &LiteLlmDriver,
        &VolcengineDriver,
        &MinimaxDriver,
        &MimoDriver,
        &AgnesDriver,
    ];
    for driver in drivers {
        assert_eq!(
            budget.clamped(*driver, "test-model"),
            budget,
            "ThinkingBudget must survive clamp on every driver"
        );
    }
}

#[test]
fn test_clamped_bool_unchanged() {
    let config = ReasoningConfig::Bool(true);
    let clamped = config.clamped(&OpenAiDriver, "test-model");
    assert_eq!(clamped, config);
}

#[test]
fn test_clamped_object_without_effort_unchanged() {
    let config = ReasoningConfig::Object(json!({"type": "disabled"}));
    let clamped = config.clamped(&OpenAiDriver, "test-model");
    assert_eq!(clamped, config);
}
