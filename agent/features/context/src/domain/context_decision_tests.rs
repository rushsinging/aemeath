use share::ids::InteractionRequestId;
use std::collections::HashMap;

use sdk::{RunId, RunStepId};
use share::config::domain::snapshot::ConfigSnapshot;
use share::config::Config;
use share::message::Message;
use share::reasoning::ReasoningLevel;

use super::{context_decision, ContextRequestData, DecisionReason, Language, SessionId};

fn request(last_api_total_tokens: Option<u64>) -> ContextRequestData {
    ContextRequestData {
        session_id: SessionId::new("session"),
        request_id: InteractionRequestId::new("request"),
        run_id: RunId::new("run"),
        step_id: RunStepId::new("step"),
        pending_messages: vec![Message::user("pending")],
        workspace_root: std::path::PathBuf::from("/tmp/workspace"),
        workspace_is_git: false,
        model_id: "fake/model".to_string(),
        effective_reasoning: ReasoningLevel::Off,
        language: Language::Zh,
        agent_roles: HashMap::new(),
        config_snapshot: ConfigSnapshot::new(Config::default()),
        context_size: 2_000,
        max_output_tokens: 100,
        last_api_total_tokens,
        heuristic_calibration: None,
        tool_schemas: vec![],
        tool_schema_tokens: 0,
        sub_agent: None,
    }
}

#[test]
fn provider_total_is_used_without_projected_delta() {
    let decision = context_decision::calculate(
        &request(Some(700)),
        &vec![Message::user("x".repeat(4_000))].into(),
        &[],
    );

    assert_eq!(decision.decision_token_count, 700);
    assert!(!decision.needed);
    assert_eq!(decision.reason, DecisionReason::ActualProviderUsage);
}

#[test]
fn provider_total_above_threshold_triggers_compaction() {
    let decision = context_decision::calculate(&request(Some(1_500)), &Vec::new().into(), &[]);

    assert!(decision.needed);
    assert_eq!(decision.reason, DecisionReason::ActualProviderUsage);
}

#[test]
fn custom_output_limit_changes_actual_usage_threshold() {
    let mut smaller_output_budget = request(Some(1_400));
    smaller_output_budget.max_output_tokens = 10;
    let smaller_output_decision =
        context_decision::calculate(&smaller_output_budget, &Vec::new().into(), &[]);

    let mut larger_output_budget = request(Some(1_400));
    larger_output_budget.max_output_tokens = 1_500;
    let larger_output_decision =
        context_decision::calculate(&larger_output_budget, &Vec::new().into(), &[]);

    assert!(!smaller_output_decision.needed);
    assert!(larger_output_decision.needed);
    // 2_000 窗口（#1773 后摘要预留 100）：smaller(10) effective=1_890 →
    // threshold 1_512；larger(1_500) clamp 到窗口 25%（500）→ effective=1_400
    // → threshold 1_120。
    assert_eq!(smaller_output_decision.threshold, 1_512);
    assert_eq!(larger_output_decision.threshold, 1_120);
}

/// 配置的 `auto_compact_threshold_ratio` 经 request 携带的 config_snapshot
/// 进入决策：0.9 时 2_000 窗口（effective 1_800）threshold 从 1_440 升到
/// 1_620——默认 0.8 下会触发的 1_600 total 变为不触发（更晚压缩）。
#[test]
fn configured_threshold_ratio_from_config_snapshot_defers_trigger() {
    let mut configured = request(Some(1_600));
    configured.config_snapshot = ConfigSnapshot::new(Config {
        context: share::config::context::ContextConfig {
            auto_compact_threshold_ratio: 0.9,
            ..Default::default()
        },
        ..Config::default()
    });
    let decision = context_decision::calculate(&configured, &Vec::new().into(), &[]);

    assert_eq!(decision.threshold, 1_620);
    assert!(!decision.needed);
}

/// 越界配置在 snapshot 读取时归一化：0.99 按 0.95 生效（缓冲不归零）。
#[test]
fn out_of_range_threshold_ratio_is_clamped_by_config_snapshot() {
    let mut out_of_range = request(None);
    out_of_range.config_snapshot = ConfigSnapshot::new(Config {
        context: share::config::context::ContextConfig {
            auto_compact_threshold_ratio: 0.99,
            ..Default::default()
        },
        ..Config::default()
    });
    let decision = context_decision::calculate(&out_of_range, &Vec::new().into(), &[]);

    // 2_000 窗口（effective 1_800）：0.95 → 1_710；若未 clamp（0.99）会是 1_782。
    assert_eq!(decision.threshold, 1_710);
}

#[test]
fn missing_provider_total_falls_back_to_complete_candidate_estimate() {
    let decision = context_decision::calculate(
        &request(None),
        &vec![Message::user("x".repeat(8_000))].into(),
        &[],
    );

    assert!(decision.needed);
    assert!(decision.decision_token_count > decision.threshold);
    assert_eq!(decision.reason, DecisionReason::HeuristicFallback);
}

/// 复现 #1500：session `019fc5e4` 实测 API input=119,524（44% of 272,000）
/// 却触发 compact——heuristic 估算（CJK×2 + 1.33x margin + JSON 2B/token）
/// 高达 ~216K，超过 threshold 200,141。校准后同一内容的估算应显著下降
/// 且低于 threshold，不再误触发。
#[test]
fn heuristic_estimate_with_realistic_mix_no_longer_triggers_at_43_percent() {
    use super::{SystemBlock, Urgency};

    let context_size = 272_000usize;
    let max_output_tokens = 16_384usize;

    // 与实测比例相近的内容组成：中文为主的 system prompt + 中文/英文混合
    // messages + JSON tool schemas。规模经核算：旧估算（CJK×2 + 1.33x margin
    // + JSON 2B/token）≈ 242K > threshold 200,141 必触发，新估算 ≈ 104K 不触发。
    let system_prompt = "你是一个 AI 编程助手，负责阅读代码、定位问题并实施修复。\
                         所有操作必须遵守仓库规范与安全约束。"
        .repeat(500); // ~22K CJK 字符
    let chinese_message = "请查看 src/runtime.rs 并分析 compact 进度条卡在 50% 的根因，\
                           然后给出修复方案并实施。"
        .repeat(1400); // ~53K CJK 字符
    let english_message =
        "the quick brown fox jumps over the lazy dog and inspects the token budget logic. "
            .repeat(1200); // ~100K ASCII
    let tool_schema_json = r#"{"name":"Bash","description":"run a shell command","input_schema":{"type":"object","properties":{"command":{"type":"string"}}}}"#;
    let tool_schemas: Vec<tools::ToolDefinition> = (0..80)
        .map(|_| {
            tools::ToolDefinition::from_wire(&serde_json::from_str(tool_schema_json).unwrap())
                .unwrap()
        })
        .collect();

    let candidate = ContextRequestData {
        context_size,
        max_output_tokens,
        last_api_total_tokens: None,
        tool_schema_tokens: super::estimate_tool_schemas_tokens(&tool_schemas),
        sub_agent: None,
        ..request(None)
    };
    let messages = vec![
        Message::user(chinese_message),
        Message::user(english_message),
    ]
    .into();
    let system_blocks = vec![SystemBlock {
        kind: "guidance".to_string(),
        content: system_prompt,
        cacheable: true,
        cache_break: false,
    }];

    let decision = context_decision::calculate(&candidate, &messages, &system_blocks);

    // 校准后估算不再超过 threshold（43% 实际用量场景不应触发 compact）
    assert_eq!(decision.reason, DecisionReason::HeuristicFallback);
    assert!(
        !decision.needed,
        "heuristic 估算 {} 仍超过 threshold {}，43% 场景误触发复现",
        decision.decision_token_count, decision.threshold,
    );
    assert!(
        decision.decision_token_count < decision.threshold,
        "估算 {} 应低于 threshold {}",
        decision.decision_token_count,
        decision.threshold,
    );
    // urgency 不应达到 Should/Must（80%+ 才需要压缩）
    assert_ne!(decision.urgency, Urgency::Should);
    assert_ne!(decision.urgency, Urgency::Must);
}

/// #1626 复现：窗口本身过小（clamp 后 effective 仍低于死区下限）时，
/// auto-compact 恒触发形成 compact 风暴直至熔断。死区护栏生效后：
/// needed=false、reason=MisconfiguredWindow，不再每步触发压缩。
#[test]
fn misconfigured_tiny_window_disables_autocompact() {
    let mut tiny_window = request(None);
    tiny_window.context_size = 512;
    tiny_window.max_output_tokens = 8_192;

    let decision = context_decision::calculate(&tiny_window, &Vec::new().into(), &[]);

    assert!(!decision.needed, "死区窗口不应触发 auto-compact");
    assert_eq!(decision.reason, DecisionReason::MisconfiguredWindow);
}

/// #1626：clamp 后仍有意义的短窗口正常判定，不落入死区。
/// 2_000 窗口：effective = 2_000 - 40 - 500 = 1_460 ≥ 死区下限。
#[test]
fn small_but_viable_window_still_evaluates_normally() {
    let mut small_window = request(Some(1_500));
    small_window.context_size = 2_000;
    small_window.max_output_tokens = 2_000;

    let decision = context_decision::calculate(&small_window, &Vec::new().into(), &[]);

    assert_eq!(decision.reason, DecisionReason::ActualProviderUsage);
    assert!(decision.needed, "1_500 tokens 应超过 threshold 1_168");
}

/// #1626：heuristic 估算引入滑动校准系数（provider usage 比值纠偏）。
/// 校准系数只作用于 HeuristicFallback 路径，provider 上报值不被缩放。
#[test]
fn heuristic_calibration_scales_fallback_estimate_only() {
    let mut calibrated = request(None);
    calibrated.context_size = 32_768;
    calibrated.max_output_tokens = 8_192;
    calibrated.heuristic_calibration = Some(0.5);
    let messages = vec![Message::user("x".repeat(4_000))].into();

    let uncalibrated = {
        let mut uncalibrated = calibrated.clone();
        uncalibrated.heuristic_calibration = None;
        context_decision::calculate(&uncalibrated, &messages, &[])
    };
    let calibrated_decision = context_decision::calculate(&calibrated, &messages, &[]);

    assert_eq!(
        calibrated_decision.reason,
        DecisionReason::HeuristicFallback
    );
    assert_eq!(
        calibrated_decision.decision_token_count,
        (uncalibrated.decision_token_count as f64 * 0.5) as usize
    );

    // 可信区间内的 provider usage 不被校准系数缩放
    let mut with_usage = calibrated;
    with_usage.last_api_total_tokens = Some(700);
    with_usage.heuristic_calibration = Some(0.5);
    let usage_decision = context_decision::calculate(&with_usage, &messages, &[]);
    assert_eq!(usage_decision.decision_token_count, 700);
    assert_eq!(usage_decision.reason, DecisionReason::ActualProviderUsage);
}

/// API 相对本地估算超出可信区间 [0.5, 2.0] 时丢弃 API，改用本地预判，
/// 避免脏 usage（如 4.4×）误触发 auto compact。
#[test]
fn outlier_provider_usage_falls_back_to_heuristic_for_precheck() {
    let mut request = request(None);
    request.context_size = 500_000;
    request.max_output_tokens = 20_000;
    let messages = vec![Message::user("x".repeat(4_000))].into();

    let heuristic = context_decision::calculate(&request, &messages, &[]);
    let heuristic_tokens = heuristic.decision_token_count;
    assert!(heuristic_tokens > 0);
    assert!(!heuristic.needed);

    request.last_api_total_tokens = Some((heuristic_tokens as u64).saturating_mul(5));
    let decision = context_decision::calculate(&request, &messages, &[]);

    assert_eq!(decision.decision_token_count, heuristic_tokens);
    assert_eq!(decision.reason, DecisionReason::HeuristicPreferred);
    assert!(!decision.needed);
}

/// API / 本地落在可信闭区间边界（含 0.5 与 2.0）时仍采信 API。
#[test]
fn provider_usage_at_trust_bounds_is_accepted() {
    let mut request = request(None);
    request.context_size = 32_768;
    request.max_output_tokens = 8_192;
    let messages = vec![Message::user("x".repeat(4_000))].into();
    let heuristic_tokens =
        context_decision::calculate(&request, &messages, &[]).decision_token_count;

    request.last_api_total_tokens = Some((heuristic_tokens as f64 * 0.5).round() as u64);
    let low = context_decision::calculate(&request, &messages, &[]);
    assert_eq!(low.reason, DecisionReason::ActualProviderUsage);
    assert_eq!(
        low.decision_token_count,
        request.last_api_total_tokens.unwrap() as usize
    );

    request.last_api_total_tokens = Some((heuristic_tokens as f64 * 2.0).round() as u64);
    let high = context_decision::calculate(&request, &messages, &[]);
    assert_eq!(high.reason, DecisionReason::ActualProviderUsage);
    assert_eq!(
        high.decision_token_count,
        request.last_api_total_tokens.unwrap() as usize
    );
}
