use super::*;
use crate::config::domain::scoring::ScoringBackend;
use crate::config::domain::snapshot::ConfigSnapshot;
use crate::config::ui::MarkdownSpacingMode;

#[test]
fn storage_worktrees_dir_patch_overrides_lower_layer_value() {
    let global: ConfigPatch =
        serde_json::from_str(r#"{"storage":{"worktrees_dir":"/global/wt"}}"#).unwrap();
    let env_layer = ConfigPatch {
        storage: Some(StorageConfigPatch {
            worktrees_dir: Some(PathBuf::from("/env/wt")),
            ..Default::default()
        }),
        ..Default::default()
    };

    let config = apply_patch(apply_patch(Config::default(), global), env_layer);
    let snapshot = ConfigSnapshot::new(config);

    assert_eq!(
        snapshot.worktrees_dir(),
        Some(PathBuf::from("/env/wt").as_path())
    );
}

#[test]
fn scoring_patch_overrides_only_set_fields_and_reaches_snapshot() {
    // 退役 HTTP 键（url）在旧配置文件残留时必须被忽略而非报错（设计 §4.3）。
    let global: ConfigPatch =
        serde_json::from_str(r#"{"scoring":{"url":"http://global:8009","memoryRerank":true}}"#)
            .unwrap();
    let env_layer = ConfigPatch {
        scoring: Some(ScoringConfigPatch {
            skill_match: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };

    let config = apply_patch(apply_patch(Config::default(), global), env_layer);
    let snapshot = ConfigSnapshot::new(config);

    let scoring = snapshot.scoring();
    assert!(scoring.memory_rerank, "低层开关应保留");
    assert!(scoring.skill_match, "高层字段应覆盖低层缺省");
    assert!(!scoring.policy_triage);
    assert!(!scoring.memory_recall);

    let value = serde_json::to_value(scoring).expect("ScoringConfig 应可序列化");
    let mut keys: Vec<&str> = value
        .as_object()
        .expect("对象")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "backend",
            "bailian",
            "connect_timeout_secs",
            "enabled",
            "event_retention_days",
            "http_endpoint",
            "http_listen",
            "infer_timeout_secs",
            "memory_recall",
            "memory_rerank",
            "policy_triage",
            "skill_match",
            "volcengine",
        ],
        "合并结果不得出现退役 HTTP 顶层字段；backend 驱动配置正常出现在合并面",
    );
}

// ── backend 驱动 patch（#2095：bailian 云端 backend）──

#[test]
fn scoring_backend_patch_overrides_lower_layer() {
    let global: ConfigPatch =
        serde_json::from_str(r#"{"scoring":{"backend":"bailian"}}"#).expect("低层解析");
    let env_layer = ConfigPatch {
        scoring: Some(ScoringConfigPatch {
            backend: Some(ScoringBackend::Local),
            ..Default::default()
        }),
        ..Default::default()
    };
    let config = apply_patch(apply_patch(Config::default(), global), env_layer);
    assert_eq!(
        ConfigSnapshot::new(config).scoring().backend,
        ScoringBackend::Local,
        "高层 env 应覆盖低层文件配置"
    );
}

#[test]
fn scoring_bailian_patch_overrides_set_fields_only() {
    let global: ConfigPatch = serde_json::from_str(
        r#"{"scoring":{"bailian":{"api_key":"sk-low","base_url":"https://low.example.com/v1"}}}"#,
    )
    .expect("低层解析");
    let env_layer = ConfigPatch {
        scoring: Some(ScoringConfigPatch {
            bailian: Some(BailianScoringConfigPatch {
                api_key: Some("sk-high".into()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let scoring = ConfigSnapshot::new(apply_patch(
        apply_patch(Config::default(), global),
        env_layer,
    ))
    .scoring()
    .clone();
    assert_eq!(scoring.bailian.api_key.as_deref(), Some("sk-high"));
    assert_eq!(
        scoring.bailian.base_url.as_deref(),
        Some("https://low.example.com/v1"),
        "未设置的字段保留低层值"
    );
}

#[test]
fn scoring_event_retention_patch_overrides_lower_layer_zero_wins() {
    // 分层合并语义：低层 7、高层显式 0 → 0 生效（0=禁用 GC，是合法覆盖值）。
    let global: ConfigPatch =
        serde_json::from_str(r#"{"scoring":{"event_retention_days":7}}"#).expect("低层解析");
    let env_layer = ConfigPatch {
        scoring: Some(ScoringConfigPatch {
            event_retention_days: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };

    let config = apply_patch(apply_patch(Config::default(), global), env_layer);

    assert_eq!(
        ConfigSnapshot::new(config).scoring().event_retention_days,
        0,
        "高层显式 0 必须覆盖低层 7（0 是合法配置而非缺省哨兵）"
    );
}

#[test]
fn scoring_event_retention_inherits_lower_layer_when_higher_unset() {
    // 分层合并语义：低层 7、高层未设 → 7 保留（None 不得覆盖）。
    let global: ConfigPatch =
        serde_json::from_str(r#"{"scoring":{"event_retention_days":7}}"#).expect("低层解析");
    let env_layer = ConfigPatch {
        scoring: Some(ScoringConfigPatch::default()),
        ..Default::default()
    };

    let config = apply_patch(apply_patch(Config::default(), global), env_layer);

    assert_eq!(
        ConfigSnapshot::new(config).scoring().event_retention_days,
        7,
        "高层未设时必须保留低层值"
    );
}

#[test]
fn scoring_explicit_env_false_overrides_lower_layer_true() {
    let global: ConfigPatch = serde_json::from_str(r#"{"scoring":{"policyTriage":true}}"#).unwrap();
    let env_layer = ConfigPatch {
        scoring: Some(ScoringConfigPatch {
            policy_triage: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    };

    let config = apply_patch(apply_patch(Config::default(), global), env_layer);

    assert!(
        !ConfigSnapshot::new(config).scoring().policy_triage,
        "显式 false 必须覆盖低层 true"
    );
}

#[test]
fn storage_worktrees_dir_defaults_to_none_without_patch() {
    let snapshot = ConfigSnapshot::new(Config::default());

    assert_eq!(snapshot.worktrees_dir(), None);
}

#[test]
fn hook_env_passthrough_patch_overrides_and_inherits_when_unset() {
    let global: ConfigPatch =
        serde_json::from_str(r#"{"hooks": {"env_passthrough": ["CMUX_*"]}}"#).unwrap();
    let project_override: ConfigPatch =
        serde_json::from_str(r#"{"hooks": {"env_passthrough": ["SSH_AUTH_SOCK"]}}"#).unwrap();
    let project_unset: ConfigPatch =
        serde_json::from_str(r#"{"hooks": {"max_attempts": 3}}"#).unwrap();

    let merged_global_only = apply_patch(Config::default(), global.clone());
    assert_eq!(
        merged_global_only.hooks.env_passthrough,
        vec!["CMUX_*".to_string()]
    );

    // overlay 设置了透传模式：整体覆盖（不做列表拼接合并）
    let merged_override = apply_patch(
        apply_patch(Config::default(), global.clone()),
        project_override,
    );
    assert_eq!(
        merged_override.hooks.env_passthrough,
        vec!["SSH_AUTH_SOCK".to_string()]
    );

    // overlay 未设置（空）：继承全局层
    let merged_inherit = apply_patch(apply_patch(Config::default(), global), project_unset);
    assert_eq!(
        merged_inherit.hooks.env_passthrough,
        vec!["CMUX_*".to_string()]
    );
}

#[test]
fn hook_runtime_limit_patch_preserves_unspecified_lower_layer_values() {
    let global: ConfigPatch = serde_json::from_str(
        r#"{
                "hooks": {
                    "max_attempts": 2,
                    "max_stop_hook_blocks": 4
                }
            }"#,
    )
    .unwrap();
    let project: ConfigPatch = serde_json::from_str(
        r#"{
                "hooks": {
                    "max_attempts": 5,
                    "PreToolUse": []
                }
            }"#,
    )
    .unwrap();

    let config = apply_patch(apply_patch(Config::default(), global), project);
    let snapshot = ConfigSnapshot::new(config);

    assert_eq!(snapshot.hook_execution_policy().max_attempts(), 5);
    assert_eq!(snapshot.stop_hook_policy().max_blocks(), 4);
    assert!(snapshot
        .hooks()
        .events
        .contains_key(&crate::config::hooks::HookEvent::PreToolUse));
}

#[test]
fn test_config_patch_snake_case_concurrency_reaches_snapshot() {
    let patch: ConfigPatch = serde_json::from_str(
        r#"{
                "tools": { "max_concurrency": 9 },
                "agents": {
                    "max_concurrency": 6,
                    "default_model": "snake/model",
                    "names": {
                        "coder-fast": {
                            "role": "coder",
                            "model": "snake/model",
                            "enabled": false,
                            "system_suffix": "snake"
                        }
                    }
                }
            }"#,
    )
    .unwrap();

    let snapshot = ConfigSnapshot::new(apply_patch(Config::default(), patch));

    assert!(!snapshot.agents().names["coder-fast"].enabled);
    assert_eq!(snapshot.max_tool_concurrency(), 9);
    assert_eq!(snapshot.max_agent_concurrency(), 6);
    assert_eq!(snapshot.agents().default_model, "snake/model");
    assert_eq!(
        snapshot.agents().names["coder-fast"]
            .system_suffix
            .as_deref(),
        Some("snake")
    );
}

#[test]
fn test_config_patch_accepts_legacy_agent_and_tool_aliases() {
    let patch: ConfigPatch = serde_json::from_str(
        r#"{
                "tools": { "maxConcurrency": 8 },
                "agents": { "maxConcurrency": 5, "defaultModel": "legacy/model" }
            }"#,
    )
    .unwrap();

    let snapshot = ConfigSnapshot::new(apply_patch(Config::default(), patch));

    assert_eq!(snapshot.max_tool_concurrency(), 8);
    assert_eq!(snapshot.max_agent_concurrency(), 5);
    assert_eq!(snapshot.agents().default_model, "legacy/model");
}

#[test]
fn tool_result_partial_patch_preserves_unspecified_policy_fields() {
    let patch: ConfigPatch = serde_json::from_str(
        r#"{
                "tools": {
                    "tool_result": { "threshold_chars": 9000 }
                }
            }"#,
    )
    .unwrap();

    let snapshot = ConfigSnapshot::new(apply_patch(Config::default(), patch));
    // 窗口未知（0）不按比例收紧：验证的就是 patch 后的原始策略值，
    // 若改用大窗口，比例收紧结果会掩盖「未指定字段保留默认值」的失效。
    let policy = snapshot.tool_result_policy(0);

    assert_eq!(policy.threshold_chars(), 9_000);
    assert_eq!(policy.preview_head_chars(), 2_000);
    assert_eq!(policy.preview_tail_chars(), 500);
}

#[test]
fn auto_compact_failure_limit_patch_preserves_unspecified_context_values() {
    let base = Config {
        context: ContextConfig {
            snip_enabled: false,
            auto_compact_failure_limit: 7,
            ..ContextConfig::default()
        },
        ..Config::default()
    };
    let merged = apply_patch(
        base,
        ConfigPatch {
            context: Some(ContextConfigPatch {
                auto_compact_failure_limit: Some(2),
                ..ContextConfigPatch::default()
            }),
            ..ConfigPatch::default()
        },
    );

    assert!(!merged.context.snip_enabled);
    assert_eq!(merged.context.auto_compact_failure_limit, 2);
}

#[test]
fn markdown_spacing_patch_merges_element_edges_sparsely() {
    let global: ConfigPatch = serde_json::from_str(
        r#"{
                "ui": {
                    "markdown_spacing": "compact",
                    "markdown_spacing_overrides": {
                        "heading": { "before": 1, "after": 2 },
                        "paragraph": { "after": 1 }
                    }
                }
            }"#,
    )
    .unwrap();
    let local: ConfigPatch = serde_json::from_str(
        r#"{
                "ui": {
                    "markdown_spacing_overrides": {
                        "heading": { "after": 0 }
                    }
                }
            }"#,
    )
    .unwrap();

    let mut chain = PriorityChain::new();
    chain.push(global);
    chain.push(local);
    let snapshot = ConfigSnapshot::new(chain.merge(Config::default()));
    let overrides = snapshot.markdown_spacing_overrides();

    assert_eq!(
        snapshot.markdown_spacing_mode(),
        MarkdownSpacingMode::Compact
    );
    assert_eq!(overrides.heading.unwrap().before.unwrap().get(), 1);
    assert_eq!(overrides.heading.unwrap().after.unwrap().get(), 0);
    assert_eq!(overrides.paragraph.unwrap().after.unwrap().get(), 1);
}

#[test]
fn runtime_patch_overrides_threshold_and_reaches_snapshot() {
    let global: ConfigPatch =
        serde_json::from_str(r#"{"runtime":{"tool_background_threshold_secs":30}}"#).unwrap();
    let env_layer = ConfigPatch {
        runtime: Some(RuntimeConfigPatch {
            tool_background_threshold_secs: Some(45),
        }),
        ..Default::default()
    };

    let config = apply_patch(apply_patch(Config::default(), global), env_layer);
    let snapshot = ConfigSnapshot::new(config);

    assert_eq!(
        snapshot.tool_background_threshold_secs(),
        45,
        "高层字段应覆盖"
    );
}

#[test]
fn runtime_patch_zero_disables_backgrounding() {
    let layer: ConfigPatch =
        serde_json::from_str(r#"{"runtime":{"tool_background_threshold_secs":0}}"#).unwrap();

    let config = apply_patch(Config::default(), layer);
    let snapshot = ConfigSnapshot::new(config);

    assert_eq!(
        snapshot.tool_background_threshold_secs(),
        0,
        "显式 0 表示禁用后台化，不得回退默认值"
    );
}

#[test]
fn runtime_patch_some_makes_config_patch_non_empty() {
    let layer = ConfigPatch {
        runtime: Some(RuntimeConfigPatch {
            tool_background_threshold_secs: Some(10),
        }),
        ..Default::default()
    };
    assert!(!layer.is_empty(), "runtime Some 时 is_empty 必须为 false");
}

#[test]
fn reflection_reasoning_patch_overrides_and_preserves_unspecified_fields() {
    let global: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"reasoning":"max","timeout_secs":300}}}"#)
            .unwrap();
    let overlay: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"reasoning":"high"}}}"#).unwrap();
    let config = apply_patch(apply_patch(Config::default(), global), overlay);
    assert_eq!(
        config.memory.reflection.reasoning,
        Some(crate::reasoning::ReasoningLevel::High)
    );
    assert_eq!(config.memory.reflection.timeout_secs, 300);

    let sparse: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"interval_runs":3}}}"#).unwrap();
    let config = apply_patch(config, sparse);
    assert_eq!(
        config.memory.reflection.reasoning,
        Some(crate::reasoning::ReasoningLevel::High)
    );
    assert_eq!(config.memory.reflection.interval_runs, 3);

    let off: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"reasoning":"off"}}}"#).unwrap();
    let config = apply_patch(config, off);
    assert_eq!(
        config.memory.reflection.reasoning,
        Some(crate::reasoning::ReasoningLevel::Off)
    );
}

#[test]
fn reflection_max_tokens_patch_overrides_and_preserves_unspecified_fields() {
    let global: ConfigPatch = serde_json::from_str(
        r#"{"memory":{"reflection":{"max_tokens":20000,"reasoning":"high"}}}"#,
    )
    .unwrap();
    let overlay: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"max_tokens":64000}}}"#).unwrap();
    let config = apply_patch(apply_patch(Config::default(), global), overlay);
    assert_eq!(config.memory.reflection.max_tokens, Some(64_000));
    assert_eq!(
        config.memory.reflection.reasoning,
        Some(crate::reasoning::ReasoningLevel::High)
    );

    let sparse: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"interval_runs":3}}}"#).unwrap();
    let config = apply_patch(config, sparse);
    assert_eq!(config.memory.reflection.max_tokens, Some(64_000));
    assert_eq!(config.memory.reflection.interval_runs, 3);
}

#[test]
fn reflection_timeout_secs_patch_overrides_and_reaches_config() {
    let layer: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"timeout_secs":600}}}"#).unwrap();

    let config = apply_patch(Config::default(), layer);

    assert_eq!(
        config.memory.reflection.timeout_secs, 600,
        "高层 patch 的 timeout_secs 必须覆盖缺省 240"
    );
    assert_eq!(
        config.memory.reflection.interval_runs, 10,
        "未设置字段保持缺省，不受本 patch 影响"
    );
}

#[test]
fn reflection_timeout_secs_unspecified_in_patch_preserves_lower_layer() {
    let global: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"timeout_secs":600}}}"#).unwrap();
    let overlay: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"interval_runs":3}}}"#).unwrap();

    let config = apply_patch(apply_patch(Config::default(), global), overlay);

    assert_eq!(
        config.memory.reflection.timeout_secs, 600,
        "overlay 未触碰 timeout_secs，必须保留低层值"
    );
    assert_eq!(config.memory.reflection.interval_runs, 3);
}

#[test]
fn reflection_target_active_entries_patch_overrides_and_reaches_config() {
    let layer: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"reflection":{"target_active_entries":120}}}"#).unwrap();

    let config = apply_patch(Config::default(), layer);

    assert_eq!(
        config.memory.reflection.target_active_entries, 120,
        "高层 patch 的 target_active_entries 必须覆盖缺省 150"
    );
    assert_eq!(
        config.memory.max_entries, 200,
        "未设置字段保持缺省，不受本 patch 影响"
    );
}

#[test]
fn event_retention_days_patch_overrides_and_defaults_to_30() {
    // 缺省 30 天；patch 显式覆盖必须到达最终 Config。
    assert_eq!(Config::default().memory.event_retention_days, 30);

    let layer: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"event_retention_days":7}}"#).unwrap();
    let config = apply_patch(Config::default(), layer);

    assert_eq!(
        config.memory.event_retention_days, 7,
        "高层 patch 的 event_retention_days 必须覆盖缺省 30"
    );
    assert_eq!(
        config.memory.max_entries, 200,
        "未设置字段保持缺省，不受本 patch 影响"
    );
}

#[test]
fn memory_default_ttl_secs_patch_overrides_and_defaults_to_30_days() {
    // #2007 D2：缺省 30 天；patch 覆盖与 0（禁用）都必须到达最终 Config。
    assert_eq!(Config::default().memory.default_ttl_secs, 2_592_000);

    let layer: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"default_ttl_secs":86400}}"#).unwrap();
    let config = apply_patch(Config::default(), layer);
    assert_eq!(
        config.memory.default_ttl_secs, 86_400,
        "patch 的 default_ttl_secs 必须覆盖缺省 30 天"
    );

    let disabled: ConfigPatch =
        serde_json::from_str(r#"{"memory":{"default_ttl_secs":0}}"#).unwrap();
    let config = apply_patch(Config::default(), disabled);
    assert_eq!(config.memory.default_ttl_secs, 0, "0 = 显式禁用 TTL");
}

// ── harness.rsi.* 配置节（#2016）──

#[test]
fn harness_rsi_defaults() {
    let config = Config::default();
    assert!(config.harness.rsi.enabled);
    assert_eq!(
        config.harness.rsi.execution_mode,
        crate::config::RsiExecutionMode::TwoPhase
    );
    assert_eq!(config.harness.rsi.interval_secs, 28_800);
    assert_eq!(config.harness.rsi.chunk_max_components, 8);
    assert_eq!(config.harness.rsi.evidence_max_runs_per_cycle, 50);
    assert_eq!(config.harness.rsi.evidence_block_runs, 5);
    assert_eq!(
        config.harness.rsi.reasoning,
        crate::reasoning::ReasoningLevel::Low
    );
    assert_eq!(config.harness.rsi.max_tokens, 65_536);
}

#[test]
fn harness_rsi_run_step_patch_accepts_legacy_session_aliases() {
    let patch: ConfigPatch = serde_json::from_str(
        r#"{"harness":{"rsi":{
            "evidence_max_sessions_per_cycle": 11,
            "evidence_block_sessions": 2
        }}}"#,
    )
    .expect("旧 sessions 键 MUST 兼容");
    let merged = apply_patch(Config::default(), patch);
    assert_eq!(merged.harness.rsi.evidence_max_runs_per_cycle, 11);
    assert_eq!(merged.harness.rsi.evidence_block_runs, 2);
}

#[test]
fn harness_rsi_patch_merges_fields() {
    let base = Config::default();
    let patch = ConfigPatch {
        harness: Some(HarnessConfigPatch {
            rsi: Some(RsiConfigPatch {
                enabled: Some(false),
                model: Some("DeepSeek/deepseek-flash".to_string()),
                interval_secs: Some(60),
                chunk_max_components: Some(4),
                evidence_initial_window_days: Some(7),
                evidence_max_runs_per_cycle: Some(10),
                evidence_block_runs: Some(3),
                execution_mode: Some(crate::config::RsiExecutionMode::DiagnoseOnly),
                reasoning: Some(crate::reasoning::ReasoningLevel::Minimal),
                max_tokens: Some(8_192),
            }),
        }),
        ..Default::default()
    };
    let mut chain = PriorityChain::new();
    chain.push(patch);
    let merged = chain.merge(base);
    assert!(!merged.harness.rsi.enabled);
    assert_eq!(merged.harness.rsi.model, "DeepSeek/deepseek-flash");
    assert_eq!(merged.harness.rsi.interval_secs, 60);
    assert_eq!(merged.harness.rsi.chunk_max_components, 4);
    assert_eq!(merged.harness.rsi.evidence_initial_window_days, 7);
    assert_eq!(merged.harness.rsi.evidence_max_runs_per_cycle, 10);
    assert_eq!(merged.harness.rsi.evidence_block_runs, 3);
    assert_eq!(
        merged.harness.rsi.execution_mode,
        crate::config::RsiExecutionMode::DiagnoseOnly
    );
    assert_eq!(
        merged.harness.rsi.reasoning,
        crate::reasoning::ReasoningLevel::Minimal
    );
    assert_eq!(merged.harness.rsi.max_tokens, 8_192);
}

#[test]
fn language_patch_overrides_default_and_reaches_config() {
    let patch: ConfigPatch = serde_json::from_str(r#"{"language":"zh"}"#).unwrap();
    let config = apply_patch(Config::default(), patch);
    assert_eq!(config.language, "zh");
    assert_eq!(ConfigSnapshot::new(config).language(), "zh");
}

#[test]
fn language_unspecified_in_patch_keeps_lower_layer_value() {
    let base = apply_patch(
        Config::default(),
        serde_json::from_str::<ConfigPatch>(r#"{"language":"zh"}"#).unwrap(),
    );
    let config = apply_patch(base, ConfigPatch::default());
    assert_eq!(config.language, "zh");
}

#[test]
fn scoring_volcengine_patch_overrides_set_fields_only() {
    let global: ConfigPatch = serde_json::from_str(
        r#"{"scoring":{"backend":"volcengine","volcengine":{"base_url":"https://low.example.com/api/v1"}}}"#,
    )
    .expect("低层解析");
    let env_layer = ConfigPatch {
        scoring: Some(ScoringConfigPatch {
            volcengine: Some(SystemOneCloudScoringConfigPatch {
                api_key: Some("ark-high".into()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let scoring = ConfigSnapshot::new(apply_patch(
        apply_patch(Config::default(), global),
        env_layer,
    ))
    .scoring()
    .clone();
    assert_eq!(scoring.backend, ScoringBackend::Volcengine);
    assert_eq!(scoring.volcengine.api_key.as_deref(), Some("ark-high"));
    assert_eq!(
        scoring.volcengine.base_url.as_deref(),
        Some("https://low.example.com/api/v1"),
        "未设置的字段保留低层值"
    );
}

#[test]
fn hook_events_append_lower_layer_before_upper_layer_by_default() {
    let global: ConfigPatch = serde_json::from_str(
        r#"{"hooks": {
                "Stop": [{ "matcher": "", "command": "global-stop" }],
                "PreToolUse": [{ "matcher": "Edit", "command": "global-edit" }]
            }}"#,
    )
    .unwrap();
    let project: ConfigPatch = serde_json::from_str(
        r#"{"hooks": {
                "Stop": [{ "matcher": "", "command": "project-stop" }]
            }}"#,
    )
    .unwrap();

    let config = apply_patch(apply_patch(Config::default(), global), project);

    let stop = config
        .hooks
        .events
        .get(&crate::config::hooks::HookEvent::Stop)
        .unwrap();
    assert_eq!(
        stop.iter()
            .map(|entry| entry.command.as_str())
            .collect::<Vec<_>>(),
        vec!["global-stop", "project-stop"],
        "默认叠加：全局在前、项目在后"
    );

    // 未被上层声明的事件保留全局定义
    let pre = config
        .hooks
        .events
        .get(&crate::config::hooks::HookEvent::PreToolUse)
        .unwrap();
    assert_eq!(pre.len(), 1);
    assert_eq!(pre[0].command, "global-edit");
    assert!(config.hooks.replace_events.is_empty());
}

#[test]
fn hook_replace_events_switches_matching_event_to_override() {
    let global: ConfigPatch = serde_json::from_str(
        r#"{"hooks": {
                "Stop": [{ "matcher": "", "command": "global-stop" }]
            }}"#,
    )
    .unwrap();
    let project: ConfigPatch = serde_json::from_str(
        r#"{"hooks": {
                "replace_events": ["Stop"],
                "Stop": [{ "matcher": "", "command": "project-stop" }]
            }}"#,
    )
    .unwrap();

    let config = apply_patch(apply_patch(Config::default(), global), project);

    let stop = config
        .hooks
        .events
        .get(&crate::config::hooks::HookEvent::Stop)
        .unwrap();
    assert_eq!(
        stop.iter()
            .map(|entry| entry.command.as_str())
            .collect::<Vec<_>>(),
        vec!["project-stop"],
        "replace_events 命中的事件整体覆盖"
    );
    assert_eq!(
        config.hooks.replace_events,
        vec![crate::config::hooks::HookEvent::Stop]
    );
}
