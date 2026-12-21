//! ReasoningConfig + per-driver `apply_reasoning_fields` contract tests.
//!
//! 锁定 #1393 的契约：
//! - `ReasoningConfig::ThinkingBudget` 不再生成 `reasoning` / `reasoning_effort`；
//! - `for_scope(level, driver)` 对 `ThinkingBudget` 保留原值；
//! - `clamped(driver)` 对 `ThinkingBudget` 保留原值；
//! - Volcengine / Minimax / Mimo / Agnes 的 toggle 语义未因 #1393 误删。

use super::super::super::client::OpenAIProviderConfig;
use super::super::driver::{
    ChatApiDriver, LiteLlmDriver, MinimaxDriver, OpenAiDriver, VolcengineDriver, ZhipuDriver,
};
use super::super::{OpenAICompatibleProvider, ReasoningConfig};
use super::common::{assert_no_reasoning_fields, base_body};

use crate::domain::capability::ReasoningLevel;
use crate::ports::ResolvedInvocation;
use crate::ProviderDriverKind;

fn openai_provider_with_reasoning_config(
    driver_kind: ProviderDriverKind,
    source_key: &str,
    reasoning_config: Option<ReasoningConfig>,
) -> OpenAICompatibleProvider {
    let config = OpenAIProviderConfig::from_driver(driver_kind, source_key);
    OpenAICompatibleProvider::new(
        config,
        "test-key".to_string(),
        Some("https://api.openai.com".to_string()),
        Some("test-model".to_string()),
        8192,
        false,
        reasoning_config,
        30,
    )
}

fn scope_with_effective_reasoning(effective: ReasoningLevel) -> ResolvedInvocation {
    ResolvedInvocation::new("test-model", 8192, effective, effective).expect("valid scope")
}

#[test]
fn openai_object_reasoning_sends_top_level_reasoning_effort() {
    let config = ReasoningConfig::Object(serde_json::json!({"effort":"medium"}));
    let mut body = base_body();

    OpenAiDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_eq!(
        body.get("reasoning_effort"),
        Some(&serde_json::json!("medium"))
    );
    assert!(body.get("reasoning").is_none());
    assert!(body.get("thinking").is_none());
    assert!(body.get("enable_thinking").is_none());
}

/// OpenAI Chat Completions 正式协议只有顶层 `reasoning_effort`（#973）：
/// Object 携带 effort 之外的 Responses 风格字段（如 summary）时，
/// 只提取 effort 编码为顶层字段，NEVER 双发嵌套 `reasoning`。
#[test]
fn openai_object_reasoning_with_extra_fields_sends_effort_only() {
    let config = ReasoningConfig::Object(serde_json::json!({"effort":"high","summary":"auto"}));
    let mut body = base_body();

    OpenAiDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_eq!(
        body.get("reasoning_effort"),
        Some(&serde_json::json!("high"))
    );
    assert!(body.get("reasoning").is_none());
    assert!(body.get("summary").is_none());
}

#[test]
fn openai_bool_reasoning_sends_no_reasoning_fields() {
    let config = ReasoningConfig::Bool(true);
    let mut body = base_body();

    OpenAiDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_no_reasoning_fields(&body);
}

#[test]
fn zhipu_bool_true_sends_enabled_thinking() {
    let config = ReasoningConfig::Bool(true);
    let mut body = base_body();

    ZhipuDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"enabled"}))
    );
    assert!(body.get("reasoning").is_none());
}

#[test]
fn zhipu_bool_false_sends_disabled_thinking() {
    let config = ReasoningConfig::Bool(false);
    let mut body = base_body();

    ZhipuDriver.apply_reasoning_fields(&mut body, Some(&config), false);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"disabled"}))
    );
    assert!(body.get("reasoning").is_none());
}

#[test]
fn litellm_object_reasoning_sends_reasoning_effort() {
    let config = ReasoningConfig::Object(serde_json::json!({"effort":"high"}));
    let mut body = base_body();

    LiteLlmDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_eq!(
        body.get("reasoning_effort"),
        Some(&serde_json::json!("high"))
    );
    assert!(body.get("reasoning").is_none());
    assert!(body.get("thinking").is_none());
}

#[test]
fn litellm_bool_reasoning_sends_no_reasoning_fields() {
    let config = ReasoningConfig::Bool(true);
    let mut body = base_body();

    LiteLlmDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_no_reasoning_fields(&body);
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn openai_thinking_budget_does_not_generate_effort() {
    let config = ReasoningConfig::ThinkingBudget(4096);
    let mut body = base_body();

    OpenAiDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_no_reasoning_fields(&body);
}

#[test]
fn litellm_thinking_budget_does_not_generate_effort() {
    let config = ReasoningConfig::ThinkingBudget(40000);
    let mut body = base_body();

    LiteLlmDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("reasoning").is_none());
}

#[test]
fn volcengine_thinking_budget_sends_enabled_thinking() {
    let config = ReasoningConfig::ThinkingBudget(40000);
    let mut body = base_body();

    VolcengineDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    // Volcengine 使用 thinking.type 字段，ThinkingBudget 表示启用。
    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"enabled"}))
    );
    assert!(body.get("reasoning").is_none());
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn volcengine_bool_false_sends_disabled_thinking() {
    let config = ReasoningConfig::Bool(false);
    let mut body = base_body();

    VolcengineDriver.apply_reasoning_fields(&mut body, Some(&config), false);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"disabled"}))
    );
    assert!(body.get("reasoning").is_none());
}

#[test]
fn volcengine_bool_true_sends_enabled_thinking() {
    let config = ReasoningConfig::Bool(true);
    let mut body = base_body();

    VolcengineDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"enabled"}))
    );
    assert!(body.get("reasoning").is_none());
}

#[test]
fn volcengine_object_reasoning_sends_reasoning_only() {
    // #2032 修正后方舟与智谱同构：thinking 开关 + 顶层 reasoning_effort，
    // NEVER 嵌套 `reasoning` 对象透传。
    let config = ReasoningConfig::Object(serde_json::json!({"effort":"medium"}));
    let mut body = base_body();

    VolcengineDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_eq!(
        body.get("reasoning_effort"),
        Some(&serde_json::json!("medium"))
    );
    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type": "enabled"}))
    );
    assert!(body.get("reasoning").is_none());
}

#[test]
fn minimax_bool_true_sends_adaptive_thinking_and_reasoning_split() {
    let config = ReasoningConfig::Bool(true);
    let mut body = base_body();

    MinimaxDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"adaptive"}))
    );
    assert_eq!(body.get("reasoning_split"), Some(&serde_json::json!(true)));
    assert!(body.get("reasoning").is_none());
}

#[test]
fn minimax_bool_false_sends_disabled_thinking_and_keeps_reasoning_split() {
    let config = ReasoningConfig::Bool(false);
    let mut body = base_body();

    MinimaxDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"disabled"}))
    );
    assert_eq!(body.get("reasoning_split"), Some(&serde_json::json!(true)));
}

#[test]
fn minimax_object_type_wins_over_reasoning_enabled() {
    let config = ReasoningConfig::Object(serde_json::json!({"type":"disabled"}));
    let mut body = base_body();

    MinimaxDriver.apply_reasoning_fields(&mut body, Some(&config), true);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"disabled"}))
    );
    assert_eq!(body.get("reasoning_split"), Some(&serde_json::json!(true)));
}

#[test]
fn minimax_thinking_budget_uses_adaptive_thinking_without_budget_field() {
    let config = ReasoningConfig::ThinkingBudget(4096);
    let mut body = base_body();

    MinimaxDriver.apply_reasoning_fields(&mut body, Some(&config), false);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"adaptive"}))
    );
    assert_eq!(body.get("reasoning_split"), Some(&serde_json::json!(true)));
    assert!(body.get("thinking_max_tokens").is_none());
}

// ===== #1393 — ThinkingBudget 不再生成 effort =====

#[test]
fn thinking_budget_for_scope_preserves_budget_for_openai() {
    // for_scope 在 budget 路径上必须保持 ThinkingBudget，不再改写为 Object(effort)
    let config = ReasoningConfig::ThinkingBudget(4096);
    let scoped = config.for_scope(ReasoningLevel::High, &OpenAiDriver, "test-model");
    assert_eq!(scoped, ReasoningConfig::ThinkingBudget(4096));
}

#[test]
fn thinking_budget_for_scope_preserves_budget_for_litellm() {
    let config = ReasoningConfig::ThinkingBudget(40_000);
    let scoped = config.for_scope(ReasoningLevel::High, &LiteLlmDriver, "test-model");
    assert_eq!(scoped, ReasoningConfig::ThinkingBudget(40_000));
}

#[test]
fn thinking_budget_for_scope_preserves_budget_for_volcengine() {
    // 即使对 Volcengine 这种 Object 改写 thinking 的 driver，
    // for_scope 也必须保留 ThinkingBudget，由 driver 自行决定是否启动 toggle。
    let config = ReasoningConfig::ThinkingBudget(8192);
    let scoped = config.for_scope(ReasoningLevel::Medium, &VolcengineDriver, "test-model");
    assert_eq!(scoped, ReasoningConfig::ThinkingBudget(8192));
}

#[test]
fn thinking_budget_for_scope_off_returns_bool_false() {
    // 0 token / Off 语义保持不变
    let config = ReasoningConfig::ThinkingBudget(0);
    let scoped = config.for_scope(ReasoningLevel::Off, &OpenAiDriver, "test-model");
    assert_eq!(scoped, ReasoningConfig::Bool(false));
}

#[test]
fn openai_provider_thinking_budget_does_not_generate_reasoning_or_effort() {
    let provider = openai_provider_with_reasoning_config(
        ProviderDriverKind::OpenAI,
        "openai",
        Some(ReasoningConfig::ThinkingBudget(4096)),
    );
    let scope = scope_with_effective_reasoning(ReasoningLevel::High);
    let mut body = base_body();

    provider.apply_reasoning_fields(&mut body, &scope);

    assert!(
        body.get("reasoning").is_none(),
        "OpenAI provider must not emit `reasoning` from a ThinkingBudget scope, got {body}"
    );
    assert!(
        body.get("reasoning_effort").is_none(),
        "OpenAI provider must not emit `reasoning_effort` from a ThinkingBudget scope, got {body}"
    );
}

#[test]
fn litellm_provider_thinking_budget_does_not_generate_reasoning_effort() {
    let provider = openai_provider_with_reasoning_config(
        ProviderDriverKind::LiteLLM,
        "litellm",
        Some(ReasoningConfig::ThinkingBudget(40_000)),
    );
    let scope = scope_with_effective_reasoning(ReasoningLevel::High);
    let mut body = base_body();

    provider.apply_reasoning_fields(&mut body, &scope);

    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("reasoning").is_none());
}

#[test]
fn volcengine_provider_thinking_budget_sends_enabled_thinking() {
    // 锁定 toggle 行为：for_scope 不再改写 budget 后，Volcengine 应仅发出 `thinking`。
    let provider = openai_provider_with_reasoning_config(
        ProviderDriverKind::Volcengine,
        "volcengine",
        Some(ReasoningConfig::ThinkingBudget(40_000)),
    );
    let scope = scope_with_effective_reasoning(ReasoningLevel::Medium);
    let mut body = base_body();

    provider.apply_reasoning_fields(&mut body, &scope);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"enabled"}))
    );
    assert!(body.get("reasoning").is_none());
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn minimax_provider_thinking_budget_keeps_adaptive_thinking_no_effort() {
    let provider = openai_provider_with_reasoning_config(
        ProviderDriverKind::Minimax,
        "minimax",
        Some(ReasoningConfig::ThinkingBudget(4096)),
    );
    let scope = scope_with_effective_reasoning(ReasoningLevel::Medium);
    let mut body = base_body();

    provider.apply_reasoning_fields(&mut body, &scope);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"adaptive"}))
    );
    assert_eq!(body.get("reasoning_split"), Some(&serde_json::json!(true)));
    assert!(body.get("reasoning").is_none());
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn mimo_provider_thinking_budget_keeps_enabled_thinking_no_effort() {
    let provider = openai_provider_with_reasoning_config(
        ProviderDriverKind::Mimo,
        "mimo",
        Some(ReasoningConfig::ThinkingBudget(8192)),
    );
    let scope = scope_with_effective_reasoning(ReasoningLevel::Medium);
    let mut body = base_body();

    provider.apply_reasoning_fields(&mut body, &scope);

    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type":"enabled"}))
    );
    assert!(body.get("reasoning").is_none());
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn agnes_provider_thinking_budget_keeps_enable_thinking_true_no_effort() {
    let provider = openai_provider_with_reasoning_config(
        ProviderDriverKind::Agnes,
        "agnes",
        Some(ReasoningConfig::ThinkingBudget(2048)),
    );
    let scope = scope_with_effective_reasoning(ReasoningLevel::Medium);
    let mut body = base_body();

    provider.apply_reasoning_fields(&mut body, &scope);

    assert_eq!(
        body.get("chat_template_kwargs"),
        Some(&serde_json::json!({"enable_thinking": true}))
    );
    assert!(body.get("reasoning").is_none());
    assert!(body.get("reasoning_effort").is_none());
}

// ── #2032：会话档位 → wire effort 的统一归并口径（glm-5.3 官方 Coding Plan） ──

#[test]
fn zhipu_glm_53_scope_medium_sends_effort_high_and_never_disabled() {
    // provider 持 driver+model：effective_reasoning_for 是 clamp+服务端归并
    // 的单一计算点（invoke wire、回执与 UI 映射表同口径）。
    let config = OpenAIProviderConfig::from_driver(ProviderDriverKind::Zhipu, "Zhipu Coding Plan");
    let provider = OpenAICompatibleProvider::new(
        config,
        "test-key".to_string(),
        Some("https://open.bigmodel.cn/api/coding/paas".to_string()),
        Some("glm-5.3".to_string()),
        8192,
        false,
        None,
        30,
    );
    let client = crate::adapters::client::LlmClient::from_provider(std::sync::Arc::new(provider));

    // 选 medium → 服务端归并 high。
    assert_eq!(
        client.effective_reasoning_for(ReasoningLevel::Medium),
        ReasoningLevel::High
    );
    // glm-5.3 强制思考：选 off 实际 low（wire 不再发 disabled 的口径基础）。
    assert_eq!(
        client.effective_reasoning_for(ReasoningLevel::Off),
        ReasoningLevel::Low
    );
    // minimal → low。
    assert_eq!(
        client.effective_reasoning_for(ReasoningLevel::Minimal),
        ReasoningLevel::Low
    );

    // scope effective=High 时 wire 发 reasoning_effort=high、thinking enabled。
    let scoped = ReasoningConfig::from_scope(
        ReasoningLevel::High,
        &crate::adapters::openai_compatible::driver::ZhipuDriver,
        "test-model",
    );
    let mut body = base_body();
    ZhipuDriver.apply_reasoning_fields(&mut body, Some(&scoped), true);
    assert_eq!(
        body.get("reasoning_effort"),
        Some(&serde_json::json!("high"))
    );
    assert_eq!(
        body.get("thinking"),
        Some(&serde_json::json!({"type": "enabled"}))
    );
}

// ── #2206：MiniMax 思考深度档位 wire 契约 ──

#[test]
fn minimax_effort_depth_models_send_five_level_effort_and_never_disable_thinking() {
    for model in [
        "MiniMax-M4",
        "MiniMax-M3.1-Flash",
        "MiniMax-M3.1-Flash-Preview",
    ] {
        for level in ReasoningLevel::ALL {
            let effective = MinimaxDriver.server_effective_effort(model, level);
            let scoped = ReasoningConfig::from_scope(effective, &MinimaxDriver, model);
            let mut body = serde_json::json!({"model": model, "messages": []});
            MinimaxDriver.apply_reasoning_fields(
                &mut body,
                Some(&scoped),
                effective != ReasoningLevel::Off,
            );
            assert_ne!(
                body.get("thinking").and_then(|value| value.get("type")),
                Some(&serde_json::json!("disabled")),
                "model={model} level={level:?}：强制思考模型传 disabled 会 400"
            );
            assert_eq!(
                body.get("reasoning_split"),
                Some(&serde_json::json!(true)),
                "model={model} level={level:?}"
            );
            let effort = body
                .get("reasoning_effort")
                .and_then(|value| value.as_str())
                .unwrap_or_else(|| panic!("model={model} level={level:?} 必须下发思考深度档位"));
            assert!(
                ["low", "medium", "high", "xhigh", "max"].contains(&effort),
                "model={model} level={level:?} effort={effort}（官方不支持 none）"
            );
        }
    }
}

#[test]
fn minimax_toggle_models_never_send_reasoning_effort() {
    for model in ["MiniMax-M3", "MiniMax-M2.7", "test-model"] {
        for level in [ReasoningLevel::Off, ReasoningLevel::Medium] {
            let scoped = ReasoningConfig::from_scope(level, &MinimaxDriver, model);
            let mut body = serde_json::json!({"model": model, "messages": []});
            MinimaxDriver.apply_reasoning_fields(
                &mut body,
                Some(&scoped),
                level != ReasoningLevel::Off,
            );
            assert!(
                body.get("reasoning_effort").is_none(),
                "model={model} level={level:?}：不支持思考深度的模型不得下发 reasoning_effort"
            );
        }
        // Off 仍可跳过 thinking（MiniMax-M3 语义）。
        let mut off_body = serde_json::json!({"model": model, "messages": []});
        MinimaxDriver.apply_reasoning_fields(&mut off_body, None, false);
        assert_eq!(
            off_body.get("thinking"),
            Some(&serde_json::json!({"type": "disabled"})),
            "model={model}"
        );
    }
}

fn provider_with_isolation(
    driver_kind: ProviderDriverKind,
    isolated: bool,
) -> OpenAICompatibleProvider {
    let config =
        OpenAIProviderConfig::from_driver(driver_kind, "test").with_isolated_transport(isolated);
    OpenAICompatibleProvider::new(
        config,
        "test-key".to_string(),
        Some("https://api.openai.com".to_string()),
        Some("test-model".to_string()),
        8192,
        false,
        None,
        30,
    )
}

#[test]
fn isolated_openai_chat_off_sends_explicit_none() {
    let provider = provider_with_isolation(ProviderDriverKind::OpenAI, true);
    let off = scope_with_effective_reasoning(ReasoningLevel::Off);
    let mut body = base_body();

    provider.apply_reasoning_fields(&mut body, &off);

    assert_eq!(
        body.get("reasoning_effort"),
        Some(&serde_json::json!("none"))
    );
    assert!(body.get("reasoning").is_none());
    assert!(body.get("thinking").is_none());
}

#[test]
fn default_openai_chat_off_keeps_existing_omission() {
    let provider = provider_with_isolation(ProviderDriverKind::OpenAI, false);
    let off = scope_with_effective_reasoning(ReasoningLevel::Off);
    let mut body = base_body();

    provider.apply_reasoning_fields(&mut body, &off);

    assert_no_reasoning_fields(&body);
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn isolated_openai_chat_non_off_matches_default_wire_fields() {
    let scope = scope_with_effective_reasoning(ReasoningLevel::Medium);
    let mut isolated_body = base_body();
    provider_with_isolation(ProviderDriverKind::OpenAI, true)
        .apply_reasoning_fields(&mut isolated_body, &scope);
    let mut default_body = base_body();
    provider_with_isolation(ProviderDriverKind::OpenAI, false)
        .apply_reasoning_fields(&mut default_body, &scope);

    assert_eq!(isolated_body, default_body);
    assert_eq!(
        isolated_body.get("reasoning_effort"),
        Some(&serde_json::json!("medium"))
    );
}

#[test]
fn isolated_other_drivers_keep_existing_off_wire_fields() {
    for driver in [ProviderDriverKind::DeepSeek, ProviderDriverKind::Zhipu] {
        let off = scope_with_effective_reasoning(ReasoningLevel::Off);
        let mut isolated_body = base_body();
        provider_with_isolation(driver, true).apply_reasoning_fields(&mut isolated_body, &off);
        let mut default_body = base_body();
        provider_with_isolation(driver, false).apply_reasoning_fields(&mut default_body, &off);

        assert_eq!(isolated_body, default_body, "driver={driver:?}");
        assert!(
            isolated_body.get("reasoning_effort").is_none(),
            "driver={driver:?}"
        );
    }
}
