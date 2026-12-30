//! Chat Completions ↔ Responses API reasoning effort 一致性测试。
//!
//! #1393 契约：
//! - Minimal / Low / Medium / High / Xhigh / Max 档位在 Chat 和 Responses 两种 API 上
//!   发送完全一致的 effort 值（#973 后 Chat 为顶层 `reasoning_effort`，
//!   Responses 保持嵌套 `reasoning.effort`）。
//! - Off 档位两种 API 都省略 reasoning 字段。
//! - Responses 使用 driver 的共享 effort 映射（`wire_effort`），不复制特例。

use super::super::driver::{ChatApiDriver, OpenAiDriver};
use super::super::OpenAICompatibleProvider;
use crate::adapters::client::OpenAIProviderConfig;
use crate::domain::capability::ReasoningLevel;
use crate::ports::ResolvedInvocation;
use crate::ProviderDriverKind;

fn openai_provider() -> OpenAICompatibleProvider {
    openai_provider_with_reasoning(ProviderDriverKind::OpenAI, false)
}

fn openai_provider_with_reasoning(
    driver: ProviderDriverKind,
    reasoning: bool,
) -> OpenAICompatibleProvider {
    let config = OpenAIProviderConfig::from_driver(driver, "openai");
    OpenAICompatibleProvider::new(
        config,
        "test-key".to_string(),
        Some("https://example.com".to_string()),
        Some("test-model".to_string()),
        8192,
        reasoning,
        None,
        60,
    )
}

fn scope_with_level(level: ReasoningLevel) -> ResolvedInvocation {
    ResolvedInvocation::new("test-model", 8192, level, level).expect("valid scope")
}

fn chat_reasoning_effort(
    provider: &OpenAICompatibleProvider,
    level: ReasoningLevel,
) -> Option<String> {
    let scope = scope_with_level(level);
    let mut body = super::common::base_body();
    provider.apply_reasoning_fields(&mut body, &scope);
    body.get("reasoning_effort")
        .and_then(|effort| effort.as_str())
        .map(ToOwned::to_owned)
}

fn responses_reasoning_effort(
    provider: &OpenAICompatibleProvider,
    level: ReasoningLevel,
) -> Option<String> {
    let scope = scope_with_level(level);
    let body = provider.build_responses_request_body(&scope, "", &[], &[], false);
    body.get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(|e| e.as_str())
        .map(ToOwned::to_owned)
}

// ── Off ──────────────────────────────────────────────

#[test]
fn off_chat_omits_reasoning_for_non_reasoning_model() {
    let provider = openai_provider();
    let scope = scope_with_level(ReasoningLevel::Off);
    let mut body = super::common::base_body();
    provider.apply_reasoning_fields(&mut body, &scope);
    assert!(
        body.get("reasoning").is_none(),
        "Chat Off must omit reasoning, got {:?}",
        body.get("reasoning")
    );
    assert!(
        body.get("reasoning_effort").is_none(),
        "Non-reasoning model Chat Off must omit reasoning_effort, got {:?}",
        body.get("reasoning_effort")
    );
}

#[test]
fn off_responses_omits_reasoning_for_non_reasoning_model() {
    let provider = openai_provider();
    let scope = scope_with_level(ReasoningLevel::Off);
    let body = provider.build_responses_request_body(&scope, "", &[], &[], false);
    assert!(
        body.get("reasoning").is_none(),
        "Non-reasoning model Responses Off must omit reasoning, got {:?}",
        body.get("reasoning")
    );
}

#[test]
fn off_chat_and_responses_send_none_effort_for_reasoning_enabled_effort_drivers() {
    for driver in [
        ProviderDriverKind::OpenAI,
        ProviderDriverKind::LiteLLM,
        ProviderDriverKind::OpencodeGo,
    ] {
        let provider = openai_provider_with_reasoning(driver, true);
        assert_eq!(
            chat_reasoning_effort(&provider, ReasoningLevel::Off).as_deref(),
            Some("none"),
            "driver={driver:?} 启用推理的模型在 Off 档必须显式发送 reasoning_effort=none，防止上游回退默认高思考"
        );
    }

    let openai = openai_provider_with_reasoning(ProviderDriverKind::OpenAI, true);
    assert_eq!(
        responses_reasoning_effort(&openai, ReasoningLevel::Off).as_deref(),
        Some("none"),
        "OpenAI Responses API 启用推理的模型在 Off 档必须与 Chat 一致发送 reasoning.effort=none"
    );
}

#[test]
fn off_toggle_drivers_keep_disabled_thinking_without_reasoning_effort() {
    for driver in [
        ProviderDriverKind::DeepSeek,
        ProviderDriverKind::Zhipu,
        ProviderDriverKind::Volcengine,
    ] {
        let provider = openai_provider_with_reasoning(driver, true);
        let scope = scope_with_level(ReasoningLevel::Off);
        let mut body = super::common::base_body();
        provider.apply_reasoning_fields(&mut body, &scope);
        assert_eq!(
            body.get("thinking"),
            Some(&serde_json::json!({"type": "disabled"})),
            "driver={driver:?}"
        );
        assert!(
            body.get("reasoning_effort").is_none(),
            "driver={driver:?} 在 Off 档应通过 thinking.disabled 关思考，不得附带 reasoning_effort"
        );
    }
}

// ── 档位一致性 ──────────────────────────────────────

#[test]
fn chat_and_responses_effort_match_for_minimal() {
    let provider = openai_provider();
    let chat = chat_reasoning_effort(&provider, ReasoningLevel::Minimal);
    let resp = responses_reasoning_effort(&provider, ReasoningLevel::Minimal);
    assert_eq!(chat, resp);
    assert_eq!(chat.as_deref(), Some("minimal"));
}

#[test]
fn chat_and_responses_effort_match_for_low() {
    let provider = openai_provider();
    let chat = chat_reasoning_effort(&provider, ReasoningLevel::Low);
    let resp = responses_reasoning_effort(&provider, ReasoningLevel::Low);
    assert_eq!(chat, resp);
    assert_eq!(chat.as_deref(), Some("low"));
}

#[test]
fn chat_and_responses_effort_match_for_medium() {
    let provider = openai_provider();
    let chat = chat_reasoning_effort(&provider, ReasoningLevel::Medium);
    let resp = responses_reasoning_effort(&provider, ReasoningLevel::Medium);
    assert_eq!(chat, resp);
    assert_eq!(chat.as_deref(), Some("medium"));
}

#[test]
fn chat_and_responses_effort_match_for_high() {
    let provider = openai_provider();
    let chat = chat_reasoning_effort(&provider, ReasoningLevel::High);
    let resp = responses_reasoning_effort(&provider, ReasoningLevel::High);
    assert_eq!(chat, resp);
    assert_eq!(chat.as_deref(), Some("high"));
}

#[test]
fn chat_and_responses_effort_match_for_xhigh() {
    let provider = openai_provider();
    let chat = chat_reasoning_effort(&provider, ReasoningLevel::Xhigh);
    let resp = responses_reasoning_effort(&provider, ReasoningLevel::Xhigh);
    assert_eq!(chat, resp);
    assert_eq!(chat.as_deref(), Some("xhigh"));
}

#[test]
fn chat_and_responses_effort_match_for_max() {
    let provider = openai_provider();
    let chat = chat_reasoning_effort(&provider, ReasoningLevel::Max);
    let resp = responses_reasoning_effort(&provider, ReasoningLevel::Max);
    assert_eq!(chat, resp);
    assert_eq!(chat.as_deref(), Some("max"));
}

// ── Responses 使用 driver wire_effort 映射（不复制特例） ──

#[test]
fn responses_effort_matches_driver_wire_effort_for_all_levels() {
    let provider = openai_provider();
    let driver = OpenAiDriver;

    for level in &[
        ReasoningLevel::Minimal,
        ReasoningLevel::Low,
        ReasoningLevel::Medium,
        ReasoningLevel::High,
        ReasoningLevel::Xhigh,
        ReasoningLevel::Max,
    ] {
        let resp = responses_reasoning_effort(&provider, *level);
        let expected = driver.resolve_effort("test-model", *level);
        assert_eq!(
            resp.as_deref(),
            Some(expected),
            "Responses effort for {level:?} must match driver.wire_effort(resolve({level:?}))"
        );
    }
}
