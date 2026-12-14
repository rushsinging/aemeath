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
        api_input_tokens: tokens,
        trace_tools_available: None,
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
    assert_eq!(feedback.summary_trace_rate, None);
    assert_eq!(feedback.tail_reads_total, 0, "Compact 专属字段不可测");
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
        feedback.repeated_read_paths, 0,
        "read 在 run_a / run_b 是不同 Run 首读，不跨 Run 计重复"
    );
    assert_eq!(feedback.tool_calls_early, 1);
    assert_eq!(feedback.tool_errors_early, 1);
    assert_eq!(feedback.tool_calls_tail, 1);
    assert_eq!(feedback.tool_errors_tail, 0);
    assert_eq!(feedback.interrupted_steps_tail, 1);
    assert_eq!(feedback.dissatisfaction_signals, 1);
    assert_eq!(feedback.api_input_tokens_early, 100);
    assert_eq!(feedback.api_input_tokens_tail, 200);
}

#[test]
fn summary_uses_weighted_error_rates_and_ignores_empty_denominators() {
    let items = vec![
        SessionFeedback {
            has_compact: true,
            requery_rate: None,
            tool_calls_early: 2,
            tool_errors_early: 1,
            tool_calls_tail: 4,
            tool_errors_tail: 1,
            ..Default::default()
        },
        SessionFeedback {
            has_compact: true,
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

fn assistant_tool(name: &str) -> Value {
    serde_json::json!({
        "role": "assistant",
        "content": [{ "type": "tool_use", "id": "c1", "name": name, "input": {} }]
    })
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
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("feedback");
    assert_eq!(feedback.tail_reads_total, 10);
    assert_eq!(feedback.tail_reads_unique, 3);
    assert_eq!(feedback.extra_reads_total, 7);
    assert_eq!(feedback.repeated_read_paths, 0, "压缩前未读过这些路径");
}

/// R3/R10：摘要回查按调用计，零分母为 None；总数可复算。
#[test]
fn summary_trace_calls_and_zero_denominator() {
    let session = SessionSnapshot {
        session_id: "s_trace".to_string(),
        compact_start: Some(("run_b".to_string(), "stp_b".to_string())),
        compacted_message_count: 1,
        messages: vec![
            user("压缩前请求"),
            assistant_tool("workflow_locate_trace"),
            tool_result(false),
            assistant_tool("workflow_fetch_trace"),
            tool_result(false),
            assistant_tool("Read"),
            tool_result(false),
        ],
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("feedback");
    assert_eq!(feedback.summary_trace_calls, 2);
    assert_eq!(feedback.summary_trace_rate, Some(2.0 / 3.0));

    let report = summarize(
        &[SessionFeedback {
            summary_trace_calls: 1,
            tool_calls_tail: 0,
            ..Default::default()
        }],
        1,
    );
    assert_eq!(report.summary_trace_rate, None, "零分母不可测");
}

/// RR2：回查率分母是同一窗口全部 tool_use，结果数不影响调用比例上限。
#[test]
fn summary_trace_rate_uses_call_denominator() {
    let session = SessionSnapshot {
        session_id: "s_rr2".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_tail".to_string())),
        compacted_message_count: 1,
        messages: vec![
            user("压缩前请求"),
            assistant_tool("workflow_locate_trace"),
            assistant_tool("workflow_fetch_trace"),
            tool_result(false),
        ],
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("feedback");
    assert_eq!(feedback.summary_trace_calls, 2);
    assert_eq!(feedback.summary_trace_tool_uses, 2);
    assert_eq!(feedback.summary_trace_rate, Some(1.0), "2/2，不得为 2/1");

    // 只有结果没有调用：零调用分母，不可测。
    let result_only = SessionSnapshot {
        session_id: "s_result_only".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_tail".to_string())),
        compacted_message_count: 1,
        messages: vec![user("压缩前请求"), tool_result(false)],
        ..Default::default()
    };
    let feedback = evaluate(&result_only).expect("feedback");
    assert_eq!(feedback.summary_trace_rate, None);
    assert_eq!(
        feedback.summary_trace_unmeasurable_reason.as_deref(),
        Some("no tail tool calls")
    );

    // 只有调用没有结果：分母仍是调用数。
    let call_only = SessionSnapshot {
        session_id: "s_call_only".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_tail".to_string())),
        compacted_message_count: 1,
        messages: vec![
            user("压缩前请求"),
            assistant_tool("workflow_locate_trace"),
            assistant_tool("workflow_fetch_trace"),
        ],
        ..Default::default()
    };
    let feedback = evaluate(&call_only).expect("feedback");
    assert_eq!(feedback.summary_trace_rate, Some(1.0));
}

/// RR5：Trace 工具能力可用 0%、不可用/未知为 null 且原因不同。
#[test]
fn summary_trace_zero_hit_requires_observable_capability() {
    let make = |available: Option<bool>| SessionSnapshot {
        session_id: "s_cap".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_tail".to_string())),
        compacted_message_count: 1,
        messages: {
            let mut messages = vec![user("压缩前请求")];
            for _ in 0..100 {
                messages.push(assistant_tool("Read"));
            }
            messages
        },
        trace_tools_available: available,
        ..Default::default()
    };
    let available = evaluate(&make(Some(true))).expect("feedback");
    assert_eq!(available.summary_trace_tool_uses, 100);
    assert_eq!(available.summary_trace_rate, Some(0.0));
    let unavailable = evaluate(&make(Some(false))).expect("feedback");
    assert_eq!(unavailable.summary_trace_rate, None);
    assert_eq!(
        unavailable.summary_trace_unmeasurable_reason.as_deref(),
        Some("trace tools unavailable")
    );
    let unknown = evaluate(&make(None)).expect("feedback");
    assert_eq!(unknown.summary_trace_rate, None);
    assert_eq!(
        unknown.summary_trace_unmeasurable_reason.as_deref(),
        Some("trace tool capability unknown")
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
        feedback.repeated_read_paths, 1,
        "tail 的 A 命中同 Run early"
    );
    assert_eq!(feedback.tail_reads_total, 2);
    assert_eq!(feedback.tail_reads_unique, 2);
    assert_eq!(feedback.extra_reads_total, 0);
    assert_eq!(feedback.tail_within_run_repeated, 0);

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

/// RRR3：10 会话 5/1000 有效覆盖；9 份能力证据缺失时显式报告覆盖下降。
#[test]
fn capability_coverage_is_reported_for_weighted_summary() {
    let mut sessions: Vec<SessionFeedback> = (0..10)
        .map(|index| SessionFeedback {
            summary_trace_calls: usize::from(index < 5),
            summary_trace_tool_uses: 100,
            summary_trace_rate: Some(if index < 5 { 0.01 } else { 0.0 }),
            ..Default::default()
        })
        .collect();
    let report = summarize(&sessions, 10);
    assert_eq!(report.summary_trace_calls_total, 5);
    assert_eq!(report.summary_trace_tool_uses_total, 1000);
    assert_eq!(report.summary_trace_rate, Some(5.0 / 1000.0));
    assert_eq!(report.summary_trace_valid_sessions, 10);
    assert_eq!(report.summary_trace_excluded_sessions, 0);

    for session in sessions.iter_mut().skip(1) {
        session.summary_trace_rate = None;
        session.summary_trace_unmeasurable_reason =
            Some("trace tool capability unknown".to_owned());
    }
    let partial = summarize(&sessions, 10);
    assert_eq!(partial.summary_trace_valid_sessions, 1);
    assert_eq!(partial.summary_trace_excluded_sessions, 9);
    assert_eq!(partial.summary_trace_tool_uses_total, 100);
    assert_eq!(partial.summary_trace_rate, Some(1.0 / 100.0));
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
    assert_eq!(b.repeated_read_paths, 1, "历史重读 1/2");
    assert_eq!(b.tail_within_run_repeated, 0, "tail 内重复 0/2");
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

/// F5：回查能力按 compact 后 step 归属；不可用/混合不污染主比例。
#[test]
fn trace_capability_is_scoped_to_compact_tail_steps() {
    // 压缩前有能力、压缩后无能力：不是 0/40，是不可测 unavailable。
    let mut messages = vec![user("压缩前请求")];
    messages.extend((0..20).map(|_| assistant_tool("Read")));
    messages.extend((0..40).map(|_| assistant_tool("Read")));
    let mut steps = vec![
        step("run_a", "stp_e1", "Completed", 10, 1),
        step("run_a", "stp_e2", "Completed", 10, 1),
        step("run_a", "stp_t1", "Completed", 20, 1),
        step("run_a", "stp_t2", "Completed", 20, 1),
    ];
    steps[0].trace_tools_available = Some(true);
    steps[1].trace_tools_available = Some(true);
    steps[2].trace_tools_available = Some(false);
    steps[3].trace_tools_available = Some(false);
    let session = SessionSnapshot {
        session_id: "s_f5".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_t1".to_string())),
        compacted_message_count: 20,
        messages,
        steps,
        ..Default::default()
    };
    let feedback = evaluate(&session).expect("feedback");
    assert_eq!(feedback.summary_trace_rate, None);
    assert_eq!(
        feedback.summary_trace_unmeasurable_reason.as_deref(),
        Some("trace tools unavailable")
    );

    // 反向：压缩前不可用、压缩后可用且零回查 → 有效 0%。
    let mut reverse_messages = vec![user("压缩前请求")];
    reverse_messages.extend((0..100).map(|_| assistant_tool("Read")));
    let mut reverse_steps = vec![
        step("run_a", "stp_e", "Completed", 1, 1),
        step("run_a", "stp_t", "Completed", 100, 1),
    ];
    reverse_steps[1].trace_tools_available = Some(true);
    let reverse = SessionSnapshot {
        session_id: "s_reverse".to_string(),
        compact_start: Some(("run_a".to_string(), "stp_t".to_string())),
        compacted_message_count: 1,
        messages: reverse_messages,
        steps: reverse_steps,
        ..Default::default()
    };
    let reverse_feedback = evaluate(&reverse).expect("reverse feedback");
    assert_eq!(reverse_feedback.summary_trace_rate, Some(0.0));

    // 混合：A tail 可用 5/100，B tail 不可用 0/100 → 汇总 5/100，有效 1、排除 1。
    let make_session = |id: &str, capability: bool, trace_calls: usize| {
        let mut messages = vec![user("压缩前请求")];
        for index in 0..100 {
            messages.push(assistant_tool(if index < trace_calls {
                "workflow_locate_trace"
            } else {
                "Read"
            }));
        }
        let mut steps = vec![
            step("run_a", "stp_e", "Completed", 1, 1),
            step("run_a", "stp_t", "Completed", 100, 1),
        ];
        steps[1].trace_tools_available = Some(capability);
        SessionSnapshot {
            session_id: id.to_string(),
            compact_start: Some(("run_a".to_string(), "stp_t".to_string())),
            compacted_message_count: 1,
            messages,
            steps,
            ..Default::default()
        }
    };
    let a = evaluate(&make_session("s_a", true, 5)).expect("a");
    let b = evaluate(&make_session("s_b", false, 0)).expect("b");
    assert_eq!(a.summary_trace_rate, Some(5.0 / 100.0));
    assert_eq!(b.summary_trace_rate, None);
    let report = summarize(&[a, b], 2);
    assert_eq!(report.summary_trace_calls_total, 5);
    assert_eq!(report.summary_trace_tool_uses_total, 100);
    assert_eq!(report.summary_trace_rate, Some(5.0 / 100.0));
    assert_eq!(report.summary_trace_valid_sessions, 1);
    assert_eq!(report.summary_trace_excluded_sessions, 1);
}

/// F5：locate/fetch 子集都按同一 trace 工具族计；无调用为 0%。
#[test]
fn trace_tool_subsets_count_locate_and_fetch_consistently() {
    for (names, expected) in [
        (vec!["workflow_locate_trace"], 1.0 / 4.0),
        (vec!["workflow_fetch_trace"], 1.0 / 4.0),
        (
            vec!["workflow_locate_trace", "workflow_fetch_trace"],
            2.0 / 4.0,
        ),
        (vec!["Read"], 0.0),
    ] {
        let mut messages = vec![user("压缩前请求")];
        for index in 0..4 {
            messages.push(assistant_tool(names.get(index).copied().unwrap_or("Read")));
        }
        let mut steps = vec![
            step("run_a", "stp_e", "Completed", 1, 1),
            step("run_a", "stp_t", "Completed", 5, 1),
        ];
        steps[1].trace_tools_available = Some(true);
        let session = SessionSnapshot {
            session_id: "s_subset".to_string(),
            compact_start: Some(("run_a".to_string(), "stp_t".to_string())),
            compacted_message_count: 1,
            messages,
            steps,
            ..Default::default()
        };
        let feedback = evaluate(&session).expect("feedback");
        assert_eq!(feedback.summary_trace_rate, Some(expected), "{names:?}");
    }
}

/// F7：无 Compact 会话不进入压缩后错误率/中断/Token；A+B 保持 A 的指标。
#[test]
fn compact_tail_aggregates_exclude_uncompressed_sessions() {
    let a = SessionFeedback {
        has_compact: true,
        tool_calls_tail: 10,
        tool_errors_tail: 1,
        interrupted_steps_tail: 1,
        api_input_tokens_tail: 100,
        ..Default::default()
    };
    let b = SessionFeedback {
        has_compact: false,
        tool_calls_tail: 20,
        tool_errors_tail: 5,
        interrupted_steps_tail: 2,
        api_input_tokens_tail: 200,
        run_attribution_available: true,
        full_reads_total: 3,
        full_first_reads: 2,
        full_extra_reads: 1,
        ..Default::default()
    };
    let report = summarize(&[a.clone(), b.clone()], 2);
    assert_eq!(report.sessions_with_compaction, 1);
    assert_eq!(report.error_rate_tail, Some(0.1));
    assert_eq!(report.interrupted_steps_total, 1);
    assert_eq!(report.api_input_tokens_tail_total, 100);
    assert_eq!(report.full_reads_total, 3, "全程成本包含无 Compact B");
    let b_only = summarize(&[b], 1);
    assert_eq!(b_only.error_rate_tail, None);
    assert_eq!(b_only.interrupted_steps_total, 0);
    assert_eq!(b_only.api_input_tokens_tail_total, 0);
    let json = serde_json::to_value(&b_only).expect("json");
    assert_eq!(json["error_rate_tail"], serde_json::Value::Null);
    assert_eq!(json["api_input_tokens_tail_total"], serde_json::json!(0));
    // 有压缩但 tail 零调用：有 compact 标记、错误率 null。
    let zero_tail = SessionFeedback {
        has_compact: true,
        tool_calls_tail: 0,
        tool_errors_tail: 0,
        ..Default::default()
    };
    let report = summarize(&[zero_tail], 1);
    assert_eq!(report.sessions_with_compaction, 1);
    assert_eq!(report.error_rate_tail, None);
}
