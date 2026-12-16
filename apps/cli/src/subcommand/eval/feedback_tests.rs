use super::*;

fn user(text: &str) -> Value {
    serde_json::json!({ "role": "user", "content": [{ "type": "text", "text": text }] })
}

fn assistant_read(path: &str) -> Value {
    serde_json::json!({
        "role": "assistant",
        "content": [{ "type": "tool_use", "id": "c1", "name": "Read", "input": { "file_path": path } }]
    })
}

fn tool_result(is_error: bool) -> Value {
    serde_json::json!({
        "role": "user",
        "content": [{ "type": "tool_result", "tool_use_id": "c1", "text": "x", "is_error": is_error }]
    })
}

fn step(run: &str, step: &str, cause: &str, messages: usize, tokens: u64) -> SessionStepMeta {
    SessionStepMeta {
        run_id: run.to_string(),
        step_id: step.to_string(),
        finalize_cause: Some(cause.to_string()),
        message_count: messages,
        api_input_tokens: Some(tokens),
        duration_ms: None,
    }
}

#[test]
fn jaccard_is_one_for_identical_and_zero_for_disjoint_or_empty() {
    assert!((jaccard("请实现登录功能", "请实现登录功能") - 1.0).abs() < f64::EPSILON);
    assert_eq!(jaccard("请实现登录功能", "另外看看部署"), 0.0);
    assert_eq!(jaccard("", "任意"), 0.0);
}

#[test]
fn user_text_skips_tool_result_only_messages() {
    assert_eq!(user_text(&user("你好")).as_deref(), Some("你好"));
    assert!(user_text(&tool_result(false)).is_none());
    assert!(user_text(&assistant_read("a.rs")).is_none());
}

#[test]
fn uncompressed_session_keeps_full_cost_metrics_only() {
    let session = SessionSnapshot {
        session_id: "s1".to_string(),
        messages: vec![
            user("请查看这三个文件"),
            assistant_read("X"),
            assistant_read("X"),
            assistant_read("Y"),
        ],
        steps: vec![step("run_a", "stp_a", "Completed", 4, 10)],
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("full cost feedback for uncompressed");
    assert!(!feedback.has_compact);
    assert_eq!(feedback.full_reads_total, 3);
    assert_eq!(feedback.full_first_reads, 2);
    assert_eq!(feedback.full_extra_reads, 1);
    assert_eq!(feedback.full_duplicate_read_rate, Some(1.0 / 3.0));
    assert_eq!(feedback.requery_rate, None);
    assert_eq!(
        feedback.requery_unmeasurable_reason.as_deref(),
        Some("no compact")
    );
    assert!(
        feedback.tail_reads_total.is_none(),
        "Compact 专属字段不可测"
    );
    assert!(feedback.api_input_tokens_early.is_none());
    assert!(feedback.api_input_tokens_tail.is_none());
    assert!(feedback.interrupted_steps_tail.is_none());
}

#[test]
fn requery_repeated_reads_errors_and_interruptions_are_counted() {
    let session = SessionSnapshot {
        session_id: "s1".to_string(),
        compact_start: Some(("run_b".to_string(), "stp_b".to_string())),
        compacted_message_count: 3,
        messages: vec![
            user("请实现登录功能并跑测试"),
            assistant_read("agent/features/auth.rs"),
            tool_result(true),
            // tail：重复请求 + 重复读取 + 一次成功工具结果 + 不满措辞
            user("请实现登录功能并跑测试"),
            assistant_read("agent/features/auth.rs"),
            tool_result(false),
            user("我不是说了要跑测试吗"),
        ],
        steps: vec![
            step("run_a", "stp_a", "Completed", 3, 100),
            step("run_b", "stp_b", "Cancelled", 4, 200),
        ],
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("compressed session");
    assert_eq!(feedback.compacted_messages, 3);
    assert_eq!(feedback.requery_candidates, 2);
    assert_eq!(feedback.requery_hits, 1);
    assert_eq!(feedback.requery_rate, Some(0.5));
    assert_eq!(
        feedback.repeated_read_paths,
        Some(0),
        "read 在 run_a / run_b 是不同 Run 首读，不跨 Run 计重复"
    );
    assert_eq!(feedback.tool_calls_early, 1);
    assert_eq!(feedback.tool_errors_early, 1);
    assert_eq!(feedback.tool_calls_tail, 1);
    assert_eq!(feedback.tool_errors_tail, 0);
    assert_eq!(feedback.interrupted_steps_tail, Some(1));
    assert_eq!(feedback.dissatisfaction_signals, Some(1));
    assert_eq!(feedback.api_input_tokens_early, Some(100));
    assert_eq!(feedback.api_input_tokens_tail, Some(200));
    assert_eq!(feedback.api_input_tokens_early_observed_steps, 1);
    assert_eq!(feedback.api_input_tokens_early_expected_steps, 1);
    assert_eq!(feedback.api_input_tokens_tail_observed_steps, 1);
    assert_eq!(feedback.api_input_tokens_tail_expected_steps, 1);
}

#[test]
fn summary_uses_weighted_error_rates_and_ignores_empty_denominators() {
    let items = vec![
        SessionFeedback {
            has_compact: true,
            compact_metrics_valid: true,
            requery_rate: None,
            tool_calls_early: 2,
            tool_errors_early: 1,
            tool_calls_tail: 4,
            tool_errors_tail: 1,
            ..Default::default()
        },
        SessionFeedback {
            has_compact: true,
            compact_metrics_valid: true,
            requery_rate: Some(0.5),
            ..Default::default()
        },
    ];
    let report = summarize(&items, 3);
    assert_eq!(report.sessions_considered, 3);
    assert_eq!(report.sessions_with_compaction, 2);
    assert_eq!(report.requery_rate_mean, Some(0.5));
    assert_eq!(report.error_rate_early, Some(0.5));
    assert_eq!(report.error_rate_tail, Some(0.25));
}

/// R4：A/B/C 分别读 6/3/1 次时，全程重复读取率 = 7/10，平均额外次数 = 7/3。
#[test]
fn repeated_read_metrics_are_path_based() {
    let mut tail = vec![
        assistant_read("A"),
        assistant_read("B"),
        assistant_read("C"),
    ];
    for _ in 0..5 {
        tail.push(assistant_read("A"));
    }
    for _ in 0..2 {
        tail.push(assistant_read("B"));
    }
    let mut messages = vec![user("压缩前请求")];
    messages.extend(tail);
    let session = SessionSnapshot {
        session_id: "s_reads".to_string(),
        compact_start: Some(("run_b".to_string(), "stp_b".to_string())),
        compacted_message_count: 1,
        messages,
        steps: vec![
            step("run_a", "stp_a", "Completed", 1, 1),
            step("run_b", "stp_b", "Completed", 10, 1),
        ],
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("feedback");
    assert_eq!(feedback.tail_reads_total, Some(10));
    assert_eq!(feedback.tail_reads_unique, Some(3));
    assert_eq!(feedback.extra_reads_total, Some(7));
    assert_eq!(feedback.tail_extra_reads_per_path, Some(7.0 / 3.0));
    assert_eq!(
        feedback.repeated_read_paths,
        Some(0),
        "压缩前未读过这些路径"
    );
}

/// RR3：跨 Session 主指标是加权总比，旧会话均值保留为辅助字段。
#[test]
fn requery_summary_is_weighted_and_order_independent() {
    let session_a = SessionFeedback {
        requery_hits: 1,
        requery_candidates: 1,
        requery_rate: Some(1.0),
        ..Default::default()
    };
    let session_b = SessionFeedback {
        requery_hits: 0,
        requery_candidates: 5,
        requery_rate: Some(0.0),
        ..Default::default()
    };
    let report = summarize(&[session_a.clone(), session_b.clone()], 2);
    assert_eq!(report.requery_rate_weighted, Some(1.0 / 6.0));
    assert_eq!(report.requery_rate_mean, Some(0.5));
    assert_eq!(report.requery_valid_sessions, 2);
    let reversed = summarize(&[session_b, session_a], 2);
    assert_eq!(reversed.requery_rate_weighted, report.requery_rate_weighted);
}

/// RR4：全程重复读取按 Run 归属，跨 Run 首读不算重复。
#[test]
fn full_read_metrics_are_run_scoped() {
    let session = SessionSnapshot {
        session_id: "s_runs".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_b".to_string())),
        compacted_message_count: 5,
        messages: vec![
            user("压缩前请求"),
            assistant_read("A"),
            assistant_read("A"),
            assistant_read("A"),
            assistant_read("B"),
            assistant_read("A"),
            assistant_read("C"),
        ],
        steps: vec![
            step("run_a", "stp_a", "Completed", 5, 100),
            step("run_a", "stp_b", "Completed", 2, 100),
        ],
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("feedback");
    assert!(feedback.run_attribution_available);
    assert_eq!(feedback.full_reads_total, 6);
    assert_eq!(feedback.full_first_reads, 3);
    assert_eq!(feedback.full_extra_reads, 3);
    assert_eq!(feedback.full_extra_reads_per_path, Some(1.0));
    assert_eq!(
        feedback.repeated_read_paths,
        Some(1),
        "tail 的 A 命中同 Run early"
    );
    assert_eq!(feedback.tail_reads_total, Some(2));
    assert_eq!(feedback.tail_reads_unique, Some(2));
    assert_eq!(feedback.extra_reads_total, Some(0));
    assert_eq!(feedback.tail_within_run_repeated, Some(0));
    assert_eq!(feedback.tail_history_reread_rate, Some(0.5));

    // 两个 Run 各自首次读 A：不是重复。
    let cross_run = SessionSnapshot {
        session_id: "s_cross_run".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_tail".to_string())),
        compacted_message_count: 2,
        messages: vec![user("请求"), assistant_read("A"), assistant_read("A")],
        steps: vec![
            step("run_a", "stp_a", "Completed", 2, 1),
            step("run_b", "stp_b", "Completed", 1, 1),
        ],
        ..Default::default()
    };
    let feedback = evaluate(&cross_run).expect("feedback");
    assert_eq!(feedback.full_reads_total, 2);
    assert_eq!(feedback.full_first_reads, 2);
    assert_eq!(feedback.full_extra_reads, 0);
    assert_eq!(feedback.repeated_read_paths, Some(0));
    assert_eq!(feedback.tail_history_reread_rate, Some(0.0));
}

/// 样本有效性：tail 内同路径跨 Run 各自首读，不计入重复/额外读取。
#[test]
fn cross_run_tail_paths_are_not_merged() {
    let session = SessionSnapshot {
        session_id: "s_cross_run_tail".to_owned(),
        compact_start: Some(("run_b".to_owned(), "stp_t1".to_owned())),
        compacted_message_count: 1,
        messages: vec![user("请求"), assistant_read("A"), assistant_read("A")],
        steps: vec![
            step("run_a", "stp_head", "Completed", 1, 1),
            step("run_b", "stp_t1", "Completed", 1, 1),
            step("run_c", "stp_t2", "Completed", 1, 1),
        ],
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("cross run tail feedback");
    assert_eq!(feedback.tail_reads_total, Some(2));
    assert_eq!(feedback.tail_reads_unique, Some(2));
    assert_eq!(feedback.extra_reads_total, Some(0));
    assert_eq!(feedback.tail_extra_reads_per_path, Some(0.0));
    assert_eq!(feedback.tail_within_run_repeated, Some(0));
    assert_eq!(feedback.repeated_read_paths, Some(0));
    assert_eq!(feedback.full_reads_total, 2);
    assert_eq!(feedback.full_first_reads, 2);
    assert_eq!(feedback.full_extra_reads, 0);
}

/// 样本有效性：无 Run 归属时不合并 tail 路径历史，读取指标为 null 并说明原因。
#[test]
fn tail_reads_without_run_attribution_are_null_with_reason() {
    let session = SessionSnapshot {
        session_id: "s_no_attribution".to_owned(),
        compact_start: Some(("run_a".to_owned(), "stp_tail".to_owned())),
        compacted_message_count: 1,
        messages: vec![user("请求"), assistant_read("A"), assistant_read("A")],
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("feedback");
    assert_eq!(feedback.tail_reads_total, None);
    assert_eq!(feedback.tail_reads_unique, None);
    assert_eq!(feedback.extra_reads_total, None);
    assert_eq!(feedback.repeated_read_paths, None);
    assert_eq!(
        feedback.repeated_read_unmeasurable_reason.as_deref(),
        Some("run attribution unavailable")
    );
    assert_eq!(
        feedback.tail_reads_unmeasurable_reason.as_deref(),
        Some("run attribution unavailable")
    );
}

/// RR5：没有早期实质请求或无合格候选时，重问率必须是 null 并给出原因。
#[test]
fn requery_is_null_without_comparison_objects() {
    let no_early = SessionSnapshot {
        session_id: "s_no_early".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_tail".to_string())),
        compacted_message_count: 1,
        messages: vec![
            user("好"),
            user("请实现登录功能并跑测试"),
            user("请实现登录功能并跑测试"),
        ],
        ..Default::default()
    };
    let feedback = evaluate(&no_early).expect("feedback");
    assert_eq!(feedback.requery_rate, None);
    assert_eq!(
        feedback.requery_unmeasurable_reason.as_deref(),
        Some("no early reference requests")
    );

    let no_candidate = SessionSnapshot {
        session_id: "s_no_candidate".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_tail".to_string())),
        compacted_message_count: 1,
        messages: vec![user("请实现登录功能并跑测试"), user("好")],
        ..Default::default()
    };
    let feedback = evaluate(&no_candidate).expect("feedback");
    assert_eq!(feedback.requery_rate, None);
    assert_eq!(
        feedback.requery_unmeasurable_reason.as_deref(),
        Some("no qualified tail requests")
    );
}

/// RRR2：不可测会话不能进入加权分子/分母，但原始诊断数仍在单会话记录中。
#[test]
fn weighted_requery_excludes_unmeasurable_sessions() {
    let valid_a = SessionFeedback {
        requery_hits: 1,
        requery_candidates: 1,
        requery_rate: Some(1.0),
        ..Default::default()
    };
    let invalid_b = SessionFeedback {
        requery_hits: 0,
        requery_candidates: 5,
        requery_rate: None,
        requery_unmeasurable_reason: Some("no early reference requests".to_owned()),
        ..Default::default()
    };
    let report = summarize(&[valid_a.clone(), invalid_b.clone()], 2);
    assert_eq!(report.requery_rate_weighted, Some(1.0), "只纳入有效会话");
    assert_eq!(report.requery_candidates_total, 1);
    assert_eq!(report.requery_valid_sessions, 1);
    assert_eq!(report.requery_excluded_sessions, 1);
    // 单会话原始诊断仍保留。
    assert_eq!(invalid_b.requery_candidates, 5);

    let only_invalid = summarize(&[invalid_b], 1);
    assert_eq!(only_invalid.requery_rate_weighted, None);
    assert_eq!(only_invalid.requery_valid_sessions, 0);
}

/// RRR6：无 Compact 1/3 + 压缩 3/6 全程合计 4/9；归属缺失会话不进入全程分母。
#[test]
fn full_cost_combines_uncompressed_and_compact_runs() {
    let uncompressed = SessionSnapshot {
        session_id: "s_uncompressed".to_string(),
        messages: vec![
            user("请查看文件"),
            assistant_read("X"),
            assistant_read("X"),
            assistant_read("Y"),
        ],
        steps: vec![step("run_a", "stp_a", "Completed", 4, 10)],
        ..Default::default()
    };
    let compressed = SessionSnapshot {
        session_id: "s_compressed".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_b".to_string())),
        compacted_message_count: 5,
        messages: vec![
            user("压缩前请求"),
            assistant_read("A"),
            assistant_read("A"),
            assistant_read("A"),
            assistant_read("B"),
            assistant_read("A"),
            assistant_read("C"),
        ],
        steps: vec![
            step("run_a", "stp_a", "Completed", 5, 10),
            step("run_a", "stp_b", "Completed", 2, 10),
        ],
        ..Default::default()
    };
    let a = evaluate(&uncompressed).expect("a");
    let b = evaluate(&compressed).expect("b");
    assert_eq!(a.full_duplicate_read_rate, Some(1.0 / 3.0));
    assert_eq!(b.full_duplicate_read_rate, Some(3.0 / 6.0));
    assert_eq!(b.repeated_read_paths, Some(1), "历史重读 1/2");
    assert_eq!(b.tail_within_run_repeated, Some(0), "tail 内重复 0/2");
    let report = summarize(&[a, b], 2);
    assert_eq!(report.full_read_sessions_valid, 2);
    assert_eq!(report.full_reads_total, 9);
    assert_eq!(report.full_extra_reads_total, 4);
    assert_eq!(report.full_duplicate_read_rate, Some(4.0 / 9.0));

    // steps 缺失或消息数量不一致：Run 归属不可恢复，不进入全程有效分母。
    let missing_steps = SessionSnapshot {
        session_id: "s_missing".to_string(),
        messages: vec![user("请求"), assistant_read("X"), assistant_read("X")],
        ..Default::default()
    };
    let invalid = evaluate(&missing_steps).expect("diagnostic feedback");
    assert!(!invalid.run_attribution_available);
    let report = summarize(&[invalid], 1);
    assert_eq!(report.full_read_sessions_valid, 0);
    assert_eq!(report.full_read_sessions_excluded, 1);
    assert_eq!(report.full_duplicate_read_rate, None);
}

/// F7：无 Compact 会话不进入压缩后错误率/中断/Token；A+B 保持 A 的指标。
#[test]
fn compact_tail_aggregates_exclude_uncompressed_sessions() {
    let a = SessionFeedback {
        has_compact: true,
        compact_metrics_valid: true,
        tool_calls_tail: 10,
        tool_errors_tail: 1,
        interrupted_steps_tail: Some(1),
        api_input_tokens_tail: Some(100),
        api_input_tokens_tail_observed_steps: 1,
        api_input_tokens_tail_expected_steps: 1,
        ..Default::default()
    };
    let b = SessionFeedback {
        has_compact: false,
        tool_calls_tail: 20,
        tool_errors_tail: 5,
        interrupted_steps_tail: Some(2),
        api_input_tokens_tail: Some(200),
        api_input_tokens_tail_observed_steps: 1,
        api_input_tokens_tail_expected_steps: 1,
        run_attribution_available: true,
        full_reads_total: 3,
        full_first_reads: 2,
        full_extra_reads: 1,
        ..Default::default()
    };
    let report = summarize(&[a.clone(), b.clone()], 2);
    assert_eq!(report.sessions_with_compaction, 1);
    assert_eq!(report.compact_sessions_valid, 1);
    assert_eq!(report.compact_sessions_excluded, 1);
    assert_eq!(report.error_rate_tail, Some(0.1));
    assert_eq!(report.interrupted_steps_total, Some(1));
    assert_eq!(report.api_input_tokens_tail_total, Some(100));
    assert_eq!(report.api_input_tokens_tail_coverage, Some(1.0));
    assert_eq!(report.full_reads_total, 3, "全程成本包含无 Compact B");
    let b_only = summarize(&[b], 1);
    assert_eq!(b_only.error_rate_tail, None);
    assert_eq!(b_only.interrupted_steps_total, None);
    assert_eq!(b_only.api_input_tokens_tail_total, None);
    let json = serde_json::to_value(&b_only).expect("json");
    assert_eq!(json["error_rate_tail"], serde_json::Value::Null);
    assert_eq!(json["interrupted_steps_total"], serde_json::Value::Null);
    assert_eq!(json["api_input_tokens_tail_total"], serde_json::Value::Null);
    // 有压缩但 tail 零调用：有 compact 标记、错误率 null。
    let zero_tail = SessionFeedback {
        has_compact: true,
        compact_metrics_valid: true,
        tool_calls_tail: 0,
        tool_errors_tail: 0,
        ..Default::default()
    };
    let report = summarize(&[zero_tail], 1);
    assert_eq!(report.sessions_with_compaction, 1);
    assert_eq!(report.error_rate_tail, None);
}

/// 样本有效性：手算分母样例 1/1、0/9、无早期请求 10 候选（排除）→ 加权 1/10，不能是 50% 或 5%。
#[test]
fn weighted_requery_matches_hand_denominator_sample() {
    let hit = SessionFeedback {
        requery_hits: 1,
        requery_candidates: 1,
        requery_rate: Some(1.0),
        ..Default::default()
    };
    let miss = SessionFeedback {
        requery_hits: 0,
        requery_candidates: 9,
        requery_rate: Some(0.0),
        ..Default::default()
    };
    let excluded = SessionFeedback {
        requery_hits: 0,
        requery_candidates: 10,
        requery_rate: None,
        requery_unmeasurable_reason: Some("no early reference requests".to_owned()),
        ..Default::default()
    };
    let report = summarize(&[hit, miss, excluded], 3);
    assert_eq!(report.requery_rate_weighted, Some(1.0 / 10.0));
    assert_eq!(report.requery_rate_mean, Some(0.5));
    assert_eq!(report.requery_valid_sessions, 2);
    assert_eq!(report.requery_excluded_sessions, 1);
    assert_eq!(report.requery_hits_total, 1);
    assert_eq!(report.requery_candidates_total, 10);
    assert_eq!(
        report
            .requery_excluded_reasons
            .get("no early reference requests"),
        Some(&1)
    );
}

/// 样本有效性：固定三会话端到端样本（命中 1/1、零命中 0/2、无早期请求排除）。
#[test]
fn fixed_requery_sample_keeps_weighted_denominator_across_sessions() {
    let make = |id: &str, early: Option<&str>, tail_users: Vec<&str>| {
        let mut messages = Vec::new();
        if let Some(text) = early {
            messages.push(user(text));
        }
        for text in tail_users {
            messages.push(user(text));
        }
        SessionSnapshot {
            session_id: id.to_owned(),
            compact_start: Some(("run_a".to_owned(), "stp_tail".to_owned())),
            compacted_message_count: usize::from(early.is_some()),
            messages,
            ..Default::default()
        }
    };
    let hit = evaluate(&make(
        "s_hit",
        Some("请实现登录功能并补充测试"),
        vec!["请实现登录功能并补充测试"],
    ))
    .expect("hit");
    let miss = evaluate(&make(
        "s_miss",
        Some("请实现登录功能并补充测试"),
        vec!["请重构缓存淘汰逻辑并补充测试", "请检查部署脚本权限边界"],
    ))
    .expect("miss");
    let excluded = evaluate(&make(
        "s_no_early",
        None,
        vec!["请实现登录功能并补充测试", "请检查部署脚本权限边界"],
    ))
    .expect("excluded");
    assert_eq!(hit.requery_hits, 1);
    assert_eq!(hit.requery_candidates, 1);
    assert_eq!(miss.requery_hits, 0);
    assert_eq!(miss.requery_candidates, 2);
    assert_eq!(excluded.requery_rate, None);
    assert_eq!(
        excluded.requery_unmeasurable_reason.as_deref(),
        Some("no early reference requests")
    );
    let report = summarize(&[hit, miss, excluded], 3);
    assert_eq!(report.requery_rate_weighted, Some(1.0 / 3.0));
    assert_eq!(report.requery_valid_sessions, 2);
    assert_eq!(report.requery_excluded_sessions, 1);
    assert_eq!(report.requery_candidates_total, 3);
}

/// 样本有效性：有效分母只纳入完整且可测的 Compact 会话，排除原因分别计数。
#[test]
fn compact_aggregates_use_measurable_denominator_and_reasons() {
    let valid = SessionFeedback {
        has_compact: true,
        compact_metrics_valid: true,
        tool_calls_tail: 4,
        tool_errors_tail: 1,
        interrupted_steps_tail: Some(1),
        api_input_tokens_tail: Some(40),
        api_input_tokens_tail_observed_steps: 1,
        api_input_tokens_tail_expected_steps: 1,
        ..Default::default()
    };
    let incomplete = SessionFeedback {
        has_compact: true,
        compact_metrics_valid: false,
        compact_metrics_unmeasurable_reason: Some("incomplete sample".to_owned()),
        tool_calls_tail: 100,
        tool_errors_tail: 90,
        interrupted_steps_tail: Some(5),
        api_input_tokens_tail: Some(900),
        api_input_tokens_tail_observed_steps: 1,
        api_input_tokens_tail_expected_steps: 1,
        ..Default::default()
    };
    let uncompressed = SessionFeedback {
        has_compact: false,
        compact_metrics_unmeasurable_reason: Some("no compact".to_owned()),
        tool_calls_tail: 10,
        tool_errors_tail: 10,
        ..Default::default()
    };
    let report = summarize(&[valid, incomplete, uncompressed], 3);
    assert_eq!(report.error_rate_tail, Some(0.25));
    assert_eq!(report.interrupted_steps_total, Some(1));
    assert_eq!(report.api_input_tokens_tail_total, Some(40));
    assert_eq!(report.api_input_tokens_tail_coverage, Some(1.0));
    assert_eq!(report.compact_sessions_valid, 1);
    assert_eq!(report.compact_sessions_excluded, 2);
    assert_eq!(
        report.compact_excluded_reasons.get("incomplete sample"),
        Some(&1)
    );
    assert_eq!(report.compact_excluded_reasons.get("no compact"), Some(&1));
}

/// 样本有效性：缺失 usage 保持 null 并给出覆盖率；部分缺失不补零。
#[test]
fn missing_usage_is_null_with_coverage_not_zero() {
    let mut total_step = step("run_a", "stp_tail", "Completed", 2, 10);
    total_step.api_input_tokens = None;
    let session = SessionSnapshot {
        session_id: "s_usage".to_owned(),
        compact_start: Some(("run_a".to_owned(), "stp_tail".to_owned())),
        compacted_message_count: 1,
        messages: vec![user("压缩前请求"), user("压缩后请求")],
        steps: vec![step("run_a", "stp_head", "Completed", 1, 5), total_step],
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("usage");
    assert_eq!(feedback.api_input_tokens_early, Some(5));
    assert_eq!(feedback.api_input_tokens_tail, None);
    assert_eq!(feedback.api_input_tokens_tail_observed_steps, 0);
    assert_eq!(feedback.api_input_tokens_tail_expected_steps, 1);
    assert_eq!(
        feedback
            .api_input_tokens_tail_unmeasurable_reason
            .as_deref(),
        Some("no usage records")
    );
    let report = summarize(&[feedback], 1);
    assert_eq!(report.api_input_tokens_early_total, Some(5));
    assert_eq!(report.api_input_tokens_tail_total, None);
    assert_eq!(report.api_input_tokens_tail_coverage, Some(0.0));
    assert_eq!(report.api_input_tokens_early_coverage, Some(1.0));
    let json = serde_json::to_value(&report).expect("json");
    assert_eq!(json["api_input_tokens_tail_total"], serde_json::Value::Null);

    // 部分缺失：只累计已观测值，覆盖率标明缺口。
    let mut partial = SessionSnapshot {
        session_id: "s_partial_usage".to_owned(),
        compact_start: Some(("run_a".to_owned(), "stp_t1".to_owned())),
        compacted_message_count: 1,
        messages: vec![user("压缩前请求"), user("t1"), user("t2")],
        steps: vec![
            step("run_a", "stp_head", "Completed", 1, 1),
            step("run_a", "stp_t1", "Completed", 1, 7),
            step("run_a", "stp_t2", "Completed", 1, 0),
        ],
        ..Default::default()
    };
    partial.steps[2].api_input_tokens = None;
    let feedback = evaluate(&partial).expect("partial usage");
    assert_eq!(feedback.api_input_tokens_tail, Some(7));
    assert_eq!(feedback.api_input_tokens_tail_observed_steps, 1);
    assert_eq!(feedback.api_input_tokens_tail_expected_steps, 2);
    assert_eq!(
        feedback
            .api_input_tokens_tail_unmeasurable_reason
            .as_deref(),
        Some("partial usage records")
    );
    let report = summarize(&[feedback], 1);
    assert_eq!(report.api_input_tokens_tail_total, Some(7));
    assert_eq!(report.api_input_tokens_tail_coverage, Some(0.5));
}

/// 样本有效性：延迟按 step 报均值与最近秩 p50/p95，缺 duration 显式不可测。
#[test]
fn latency_reports_mean_and_nearest_rank_percentiles() {
    let mut early_step = step("run_a", "stp_head", "Completed", 1, 1);
    early_step.duration_ms = None;
    let mut tail_steps = vec![
        step("run_a", "stp_t1", "Completed", 1, 1),
        step("run_a", "stp_t2", "Completed", 1, 1),
        step("run_a", "stp_t3", "Completed", 1, 1),
        step("run_a", "stp_t4", "Completed", 1, 1),
    ];
    tail_steps[0].duration_ms = Some(10);
    tail_steps[1].duration_ms = Some(30);
    tail_steps[2].duration_ms = Some(100);
    tail_steps[3].duration_ms = None;
    let session = SessionSnapshot {
        session_id: "s_latency".to_owned(),
        compact_start: Some(("run_a".to_owned(), "stp_t1".to_owned())),
        compacted_message_count: 1,
        messages: vec![
            user("压缩前请求"),
            user("压缩后请求"),
            user("压缩后请求二"),
            user("压缩后请求三"),
            user("压缩后请求四"),
        ],
        steps: {
            let mut steps = vec![early_step];
            steps.extend(tail_steps);
            steps
        },
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("latency");
    assert_eq!(feedback.latency_early.sample_count, 0);
    assert_eq!(feedback.latency_early.mean_ms, None);
    assert_eq!(
        feedback.latency_early.unmeasurable_reason.as_deref(),
        Some("no duration samples")
    );
    assert_eq!(feedback.latency_tail.sample_count, 3);
    assert_eq!(feedback.latency_tail.expected_steps, 4);
    let mean = feedback.latency_tail.mean_ms.expect("mean");
    assert!((mean - (10.0 + 30.0 + 100.0) / 3.0).abs() < 1e-9);
    assert_eq!(feedback.latency_tail.p50_ms, Some(30.0));
    assert_eq!(feedback.latency_tail.p95_ms, Some(100.0));
    let report = summarize(&[feedback], 1);
    assert_eq!(report.latency_tail.sample_count, 3);
    assert_eq!(report.latency_tail.p50_ms, Some(30.0));
}
