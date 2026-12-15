//! 上下文配置的解析、别名、分层合并与快照语义。

use crate::config::domain::config::Config;
use crate::config::domain::merge::{apply_patch, ConfigPatch};
use crate::config::domain::snapshot::ConfigSnapshot;

fn snapshot_from_json(source: &str) -> ConfigSnapshot {
    let config: Config = serde_json::from_str(source).expect("config must parse");
    ConfigSnapshot::new(config)
}

#[test]
fn compact_settings_patch_accepts_every_serialized_context_field() {
    let mut expected = Config::default().context;
    expected.compact_concurrency = Some(2);
    expected.compact_reasoning = Some("medium".into());
    expected.compact_max_output_tokens = Some(2048);
    let context = serde_json::to_value(expected).unwrap();
    let patch: ConfigPatch =
        serde_json::from_value(serde_json::json!({"context":context})).unwrap();
    let merged = apply_patch(Config::default(), patch);
    assert_eq!(serde_json::to_value(merged.context).unwrap(), context);
}

#[test]
fn compact_settings_normalize_only_when_read_from_snapshot() {
    use crate::reasoning::ReasoningLevel;

    let defaults = ConfigSnapshot::new(Config::default());
    assert_eq!(defaults.context_compact_concurrency(), 5);
    assert_eq!(defaults.context_compact_reasoning(), ReasoningLevel::Low);
    assert_eq!(defaults.context_compact_max_output_tokens(), 65_536);
    for (raw, effective) in [(0, 1), (12, 10)] {
        let patch = serde_json::from_value(serde_json::json!({"context": {
            "compactConcurrency":raw, "compactReasoning":"invalid", "compactMaxOutputTokens":0
        }}))
        .unwrap();
        let merged = apply_patch(Config::default(), patch);
        assert_eq!(merged.context.compact_concurrency, Some(raw));
        assert_eq!(merged.context.compact_reasoning.as_deref(), Some("invalid"));
        assert_eq!(merged.context.compact_max_output_tokens, Some(0));
        let snapshot = ConfigSnapshot::new(merged);
        assert_eq!(snapshot.context_compact_concurrency(), effective);
        assert_eq!(snapshot.context_compact_reasoning(), ReasoningLevel::Low);
        assert_eq!(snapshot.context_compact_max_output_tokens(), 65_536);
    }
}

#[test]
fn compact_settings_patch_rejects_typos_and_invalid_types() {
    for context in [
        serde_json::json!({"compact_concurency":2}),
        serde_json::json!({"compact_concurrency":-1}),
        serde_json::json!({"compact_reasoning":true}),
        serde_json::json!({"compact_max_output_tokens":"2048"}),
    ] {
        assert!(
            serde_json::from_value::<ConfigPatch>(serde_json::json!({"context":context})).is_err()
        );
    }
}

#[test]
fn compact_model_defaults_to_unset() {
    let config = Config::default();

    assert!(config.context.compact_model.is_none());
    assert!(ConfigSnapshot::new(config)
        .context_compact_model()
        .is_none());
}

#[test]
fn compact_model_parses_snake_case_field() {
    let snapshot = snapshot_from_json(r#"{"context":{"compact_model":"Zhipu/glm-5.3"}}"#);

    assert_eq!(snapshot.context_compact_model(), Some("Zhipu/glm-5.3"));
}

#[test]
fn compact_model_accepts_camel_case_alias() {
    let snapshot = snapshot_from_json(r#"{"context":{"compactModel":"Zhipu/glm-5.3"}}"#);

    assert_eq!(snapshot.context_compact_model(), Some("Zhipu/glm-5.3"));
}

#[test]
fn compact_model_rejects_invalid_type() {
    let parsed = serde_json::from_str::<Config>(r#"{"context":{"compact_model":123}}"#);

    assert!(parsed.is_err(), "compact_model 必须是字符串 selection");
}

#[test]
fn compact_model_patch_overrides_without_touching_other_context_fields() {
    let base = Config {
        context: crate::config::context::ContextConfig {
            snip_enabled: false,
            microcompact_enabled: false,
            auto_compact_failure_limit: 7,
            compact_model: Some("Zhipu/glm-5.3".to_string()),
            compact_reasoning: None,
            compact_max_output_tokens: None,
            compact_concurrency: None,
            auto_compact_threshold_ratio: 0.8,
        },
        ..Config::default()
    };
    let patch: ConfigPatch = serde_json::from_str(
        r#"{"context":{"compact_model":"LiteLLM/anthropic/claude-opus-4-7"}}"#,
    )
    .expect("patch must parse");

    let merged = apply_patch(base, patch);

    assert_eq!(
        merged.context.compact_model.as_deref(),
        Some("LiteLLM/anthropic/claude-opus-4-7")
    );
    assert!(!merged.context.snip_enabled);
    assert!(!merged.context.microcompact_enabled);
    assert_eq!(merged.context.auto_compact_failure_limit, 7);
}

#[test]
fn compact_model_patch_without_value_preserves_existing_selection() {
    let base = Config {
        context: crate::config::context::ContextConfig {
            compact_model: Some("Zhipu/glm-5.3".to_string()),
            compact_reasoning: None,
            compact_max_output_tokens: None,
            compact_concurrency: None,
            ..Default::default()
        },
        ..Config::default()
    };
    let patch: ConfigPatch =
        serde_json::from_str(r#"{"context":{"snip_enabled":false}}"#).expect("patch must parse");

    let merged = apply_patch(base, patch);

    assert_eq!(
        merged.context.compact_model.as_deref(),
        Some("Zhipu/glm-5.3")
    );
}

#[test]
fn compact_model_patch_with_blank_value_clears_selection() {
    let base = Config {
        context: crate::config::context::ContextConfig {
            compact_model: Some("Zhipu/glm-5.3".to_string()),
            compact_reasoning: None,
            compact_max_output_tokens: None,
            compact_concurrency: None,
            ..Default::default()
        },
        ..Config::default()
    };
    let patch: ConfigPatch =
        serde_json::from_str(r#"{"context":{"compact_model":""}}"#).expect("patch must parse");

    let merged = apply_patch(base, patch);

    assert!(merged.context.compact_model.is_none());
    assert!(ConfigSnapshot::new(merged)
        .context_compact_model()
        .is_none());
}

#[test]
fn snapshot_normalizes_whitespace_only_compact_model_to_unset() {
    let snapshot = snapshot_from_json(r#"{"context":{"compact_model":"   "}}"#);

    assert!(snapshot.context_compact_model().is_none());
}

#[test]
fn snapshot_trims_surrounding_whitespace_in_compact_model() {
    let snapshot = snapshot_from_json(r#"{"context":{"compact_model":"  Zhipu/glm-5.3  "}}"#);

    assert_eq!(snapshot.context_compact_model(), Some("Zhipu/glm-5.3"));
}

#[test]
fn auto_compact_threshold_ratio_defaults_to_0_8() {
    let config = Config::default();

    assert_eq!(config.context.auto_compact_threshold_ratio, 0.8);
    assert_eq!(
        ConfigSnapshot::new(config).auto_compact_threshold_ratio(),
        0.8
    );
}

#[test]
fn auto_compact_threshold_ratio_parses_snake_case_field() {
    let snapshot = snapshot_from_json(r#"{"context":{"auto_compact_threshold_ratio":0.9}}"#);

    assert_eq!(snapshot.auto_compact_threshold_ratio(), 0.9);
}

#[test]
fn auto_compact_threshold_ratio_accepts_camel_case_alias() {
    let snapshot = snapshot_from_json(r#"{"context":{"autoCompactThresholdRatio":0.9}}"#);

    assert_eq!(snapshot.auto_compact_threshold_ratio(), 0.9);
}

#[test]
fn snapshot_clamps_threshold_ratio_into_safe_range() {
    let too_small = snapshot_from_json(r#"{"context":{"auto_compact_threshold_ratio":0.1}}"#);
    assert_eq!(too_small.auto_compact_threshold_ratio(), 0.5);

    let too_large = snapshot_from_json(r#"{"context":{"auto_compact_threshold_ratio":0.99}}"#);
    assert_eq!(too_large.auto_compact_threshold_ratio(), 0.95);
}

#[test]
fn threshold_ratio_patch_overrides_without_touching_other_context_fields() {
    let base = Config {
        context: crate::config::context::ContextConfig {
            snip_enabled: false,
            microcompact_enabled: false,
            auto_compact_failure_limit: 7,
            compact_model: Some("Zhipu/glm-5.3".to_string()),
            compact_reasoning: None,
            compact_max_output_tokens: None,
            compact_concurrency: None,
            auto_compact_threshold_ratio: 0.8,
        },
        ..Config::default()
    };
    let patch: ConfigPatch =
        serde_json::from_str(r#"{"context":{"auto_compact_threshold_ratio":0.85}}"#)
            .expect("patch must parse");

    let merged = apply_patch(base, patch);

    assert_eq!(merged.context.auto_compact_threshold_ratio, 0.85);
    assert!(!merged.context.snip_enabled);
    assert!(!merged.context.microcompact_enabled);
    assert_eq!(merged.context.auto_compact_failure_limit, 7);
    assert_eq!(
        merged.context.compact_model.as_deref(),
        Some("Zhipu/glm-5.3")
    );
}

#[test]
fn threshold_ratio_patch_without_value_preserves_existing_ratio() {
    let base = Config {
        context: crate::config::context::ContextConfig {
            auto_compact_threshold_ratio: 0.9,
            ..Default::default()
        },
        ..Config::default()
    };
    let patch: ConfigPatch =
        serde_json::from_str(r#"{"context":{"snip_enabled":false}}"#).expect("patch must parse");

    let merged = apply_patch(base, patch);

    assert_eq!(merged.context.auto_compact_threshold_ratio, 0.9);
}
