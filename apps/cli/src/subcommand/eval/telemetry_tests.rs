use super::*;

fn line(ts: &str, session: &str, msg: &str) -> String {
    serde_json::json!({ "ts": ts, "session": session, "msg": msg }).to_string()
}

#[test]
fn legacy_log_pairs_start_and_done_and_infers_duration() {
    let lines = vec![
        line(
            "2026-10-01T01:43:55.000000+08:00",
            "s1",
            "[compact] 开始：messages=313 early=290 early_tokens=215623 previous_summary=0 chars mode=llm",
        ),
        line(
            "2026-10-01T01:43:56.000000+08:00",
            "s1",
            "[compact] map-reduce：26 chunks，3136 messages，1004355 tokens，单块目标 40000，并发上限 5",
        ),
        line(
            "2026-10-01T01:44:20.000000+08:00",
            "s1",
            "[compact] map 完成：total_chunks=26 successful_chunks=24 degraded_chunks=2",
        ),
        line(
            "2026-10-01T01:44:21.000000+08:00",
            "s1",
            "[compact] 完成：summary=48514 chars recent_messages=42",
        ),
    ]
    .into_iter();
    let (records, unmatched) = parse_log(lines, None);
    assert_eq!(unmatched.unmatched_sessions, 0);
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.early_tokens, 215623);
    assert_eq!(record.chunks, Some(26));
    assert_eq!(record.degraded_chunks, Some(2));
    assert_eq!(record.duration_ms(), Some(26_000));
    assert!(record.model.is_none());
    assert!(record.quality.is_none());
}

#[test]
fn new_log_reads_model_quality_and_elapsed() {
    let lines = vec![
        line(
            "2026-10-28T14:01:32.000000+08:00",
            "s2",
            "[compact] 开始：messages=3229 early=3136 early_tokens=1004355 previous_summary=47988 chars mode=llm model=DeepSeek/deepseek-v4.1-flash compact_window=Some(1048576) max_output=20000",
        ),
        line(
            "2026-10-28T14:01:32.100000+08:00",
            "s2",
            "[compact] map-reduce：26 chunks，3136 messages，1004355 tokens，单块目标 40000，并发上限 5，波次 6 model=DeepSeek/deepseek-v4.1-flash",
        ),
        line(
            "2026-10-28T14:08:16.000000+08:00",
            "s2",
            "[compact] map 完成：total_chunks=26 successful_chunks=26 degraded_chunks=0 waves=6 chunk_ms_p50=77000 chunk_ms_p95=90000 chunk_ms_max=120000 elapsed_ms=403800 model=DeepSeek/deepseek-v4.1-flash",
        ),
        line(
            "2026-10-28T14:08:16.200000+08:00",
            "s2",
            "[compact] reduce 合并完成：129017 chars（预算 52428 tokens）facts=128 elapsed_ms=900",
        ),
        line(
            "2026-10-28T14:08:16.300000+08:00",
            "s2",
            "[compact] 完成：summary=129017 chars recent_messages=93 quality=Llm model=DeepSeek/deepseek-v4.1-flash elapsed_ms=404400",
        ),
    ]
    .into_iter();
    let (records, _) = parse_log(lines, None);
    let record = &records[0];
    assert_eq!(
        record.model.as_deref(),
        Some("DeepSeek/deepseek-v4.1-flash")
    );
    assert_eq!(record.quality.as_deref(), Some("Llm"));
    assert_eq!(record.elapsed_ms, Some(404_400));
    assert_eq!(record.duration_ms(), Some(404_400));
    assert_eq!(record.waves, Some(6));
    assert_eq!(record.chunk_ms_p50, Some(77_000));
    assert_eq!(record.map_ms, Some(403_800));
    assert_eq!(record.reduce_ms, Some(900));
}

#[test]
fn generation_without_commit_and_cancelled_attempt_are_distinct() {
    let messages = [
        "[compact] 开始：messages=15 early=11 early_tokens=500 previous_summary=0 chars mode=llm",
        "[compact] 完成：summary=20 chars recent_messages=4 quality=Llm model=demo elapsed_ms=38",
        "[compact] terminal trigger=automatic outcome=failed reason=durable_commit quality=unknown",
        "[compact] 开始：messages=15 early=11 early_tokens=500 previous_summary=0 chars mode=llm",
        "[compact] terminal trigger=automatic outcome=skipped reason=cancelled quality=unknown",
        "[compact] terminal trigger=automatic outcome=skipped reason=circuit_breaker_open quality=unknown",
        "[compact] terminal trigger=manual outcome=committed reason=none quality=LocalFallback",
    ];
    let rows = messages
        .into_iter()
        .map(|m| line("2026-10-01T00:00:00+08:00", "s", m));
    let (records, notes) = parse_log(rows, None);
    assert_eq!(notes.unmatched_sessions, 0);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].quality.as_deref(), Some("LocalFallback"));
    assert_eq!(notes.outcomes.get("failed"), Some(&1));
    assert_eq!(notes.outcomes.get("skipped"), Some(&2));
    assert_eq!(notes.reasons.get("cancelled"), Some(&1));
    assert_eq!(notes.reasons.get("circuit_breaker_open"), Some(&1));
    assert_eq!(notes.triggers.get("automatic"), Some(&3));
    assert_eq!(summarize(&records).model_successes, 0);
}

#[test]
fn terminal_reason_filter_drops_unknown_values() {
    let rows = [
        "private",
        "memory_materialization",
        "prompt_materialization",
    ]
    .into_iter()
    .map(|reason| {
        line(
            "2026-10-01T00:00:00+08:00",
            "s",
            &format!(
                "[compact] terminal trigger=manual outcome=failed reason={reason} quality=unknown"
            ),
        )
    });
    let (_, notes) = parse_log(rows, None);
    assert_eq!(notes.reasons.get("unknown"), Some(&1));
    assert_eq!(notes.reasons.get("memory_materialization"), Some(&1));
    assert_eq!(notes.reasons.get("prompt_materialization"), Some(&1));
    assert!(!serde_json::to_string(&notes).unwrap().contains("private"));
}

#[test]
fn degraded_terminals_keep_reason_counts_but_no_model_latency_or_raw_details() {
    let row = line(
        "2026-10-01T00:00:00+08:00",
        "s",
        r#"[compact] terminal trigger=automatic outcome=committed reason=none quality=PartialMapFallback elapsed_ms=49 metrics={"degraded_chunks":2,"degradation_reasons":{"RateLimited":1,"private":1}}"#,
    );
    let (records, _) = parse_log(std::iter::once(row), None);
    let report = summarize(&records);
    assert_eq!(report.degraded_cases, 1);
    assert_eq!(report.model_success_duration_ms.max, None);
    assert_eq!(report.degradation_reasons.get("RateLimited"), Some(&1));
    assert_eq!(report.degradation_reasons.get("unknown"), Some(&1));
    assert!(!serde_json::to_string(&report).unwrap().contains("private"));
}

#[test]
fn provider_retries_are_separate_for_generations_and_commits() {
    let metrics = r#"{"provider_calls":6,"provider_retries":4,"rate_limits":3,"retry_wait_ms":9750,"shared_wait_ms":500,"retry_limit_exhausted":1,"retry_budget_exhausted":2,"other":"private"}"#;
    let rows = [
        format!("[compact] generated quality=PartialMapFallback metrics={metrics}"),
        format!("[compact] terminal trigger=automatic outcome=committed quality=PartialMapFallback metrics={metrics}"),
        "[compact] generated quality=Llm metrics={\"provider_calls\":1}".to_owned(),
        "[compact] terminal trigger=manual outcome=committed quality=Llm metrics={}".to_owned(),
    ].into_iter().map(|message| line("2026-10-01T00:00:00+08:00", "s", &message));
    let (records, notes) = parse_log(rows, None);
    let generated = serde_json::to_value(notes).unwrap();
    let committed = serde_json::to_value(summarize(&records)).unwrap();
    assert_eq!(generated["generated_provider"]["provider_calls"], 7);
    assert_eq!(committed["committed_provider"]["provider_calls"], 6);
    for counts in [
        &generated["generated_provider"],
        &committed["committed_provider"],
    ] {
        assert_eq!(counts["provider_retries"], 4);
        assert_eq!(counts["rate_limits"], 3);
        assert_eq!(counts["retry_wait_ms"], 9750);
        assert_eq!(counts["shared_wait_ms"], 500);
        assert_eq!(counts["retry_limit_exhausted"], 1);
        assert_eq!(counts["retry_budget_exhausted"], 2);
        assert!(!counts.to_string().contains("private"));
    }
}

#[test]
fn malformed_terminal_metrics_do_not_prove_a_model_success() {
    let rows = ["null", "{", "{}", r#"{"degraded_chunks":"unknown"}"#].into_iter().map(|metrics| {
        line("2026-10-01T00:00:00+08:00", "s", &format!("[compact] terminal trigger=automatic outcome=committed reason=none quality=Llm elapsed_ms=40 metrics={metrics}"))
    });
    let (records, notes) = parse_log(rows, None);
    assert_eq!(notes.outcomes.get("committed"), Some(&4));
    let report = summarize(&records);
    assert_eq!(report.model_successes, 0);
    assert_eq!(report.model_success_duration_ms.max, None);
}

#[test]
fn active_constraints_distinguish_zero_from_unobserved_and_candidate_matches() {
    let metrics = [
        r#"{"matched_user_constraints":2,"active_user_constraints":0}"#,
        r#"{"matched_user_constraints":2,"active_user_constraints":1}"#,
        r#"{"matched_user_constraints":2}"#,
        r#"{"active_user_constraints":0}"#,
    ];
    let rows = metrics.into_iter().map(|value| line(
        "2026-10-01T00:00:00+08:00", "s",
        &format!("[compact] terminal trigger=automatic outcome=committed quality=Llm metrics={value}"),
    ));
    let (records, _) = parse_log(rows, None);
    let counts = serde_json::to_value(summarize(&records).semantic).unwrap();
    assert_eq!(counts["matched_user_constraints"], 6);
    assert_eq!(counts["active_user_constraints"], 1);
    assert_eq!(counts["constraint_sets_observed"], 3);
    assert_eq!(counts["matched_without_active"], 1);
}

#[test]
fn generated_only_is_not_a_commit_and_semantics_come_from_terminal() {
    let messages = [
        "[compact] 开始：messages=15 early=11 early_tokens=500 previous_summary=0 chars mode=llm",
        "[compact] generated summary_chars=44 recent_messages=4 quality=Llm model=demo elapsed_ms=38",
        r#"[compact] terminal trigger=manual outcome=committed reason=none quality=Llm elapsed_ms=50 metrics={"model":"demo","early_tokens":500,"chunk_count":2,"degraded_chunks":0,"objective_restored":true,"source_rejected":3,"constraint_conflicts":2,"matched_user_constraints":1}"#,
        "[compact] 开始：messages=15 early=11 early_tokens=500 previous_summary=0 chars mode=llm",
        "[compact] generated summary_chars=44 recent_messages=4 quality=Llm model=demo elapsed_ms=38",
    ];
    let (records, notes) = parse_log(
        messages
            .into_iter()
            .map(|m| line("2026-10-01T00:00:00+08:00", "s", m)),
        None,
    );
    let report = summarize(&records);
    assert_eq!(notes.unmatched_sessions, 1);
    assert_eq!(notes.generated, 2);
    assert_eq!(report.total_compactions, 1);
    assert_eq!(report.model_successes, 1);
    assert_eq!(report.duration_ms.max, Some(50));
    assert_eq!(report.semantic.source_rejected, 3);
    assert_eq!(report.semantic.matched_user_constraints, 1);
    assert_eq!(report.semantic.constraint_conflicts, 2);
    assert_eq!(report.semantic.objective_restored, 1);
    assert_eq!(report.semantic.objective_matched, 0);
}

#[test]
fn since_filter_excludes_older_events() {
    let lines = vec![
        line(
            "2026-09-30T23:00:00.000000+08:00",
            "old",
            "[compact] 开始：messages=10 early=9 early_tokens=100 previous_summary=0 chars mode=llm",
        ),
        line(
            "2026-09-30T23:00:10.000000+08:00",
            "old",
            "[compact] 完成：summary=10 chars recent_messages=2 elapsed_ms=10000",
        ),
        line(
            "2026-10-01T00:00:00.000000+08:00",
            "new",
            "[compact] 开始：messages=10 early=9 early_tokens=200 previous_summary=0 chars mode=llm",
        ),
        line(
            "2026-10-01T00:00:05.000000+08:00",
            "new",
            "[compact] 完成：summary=10 chars recent_messages=2 elapsed_ms=5000",
        ),
    ]
    .into_iter();
    let (records, _) = parse_log(lines, Some("2026-10-01"));
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].early_tokens, 200);
}

#[test]
fn unmatched_sessions_are_reported_not_counted() {
    let lines = vec![line(
        "2026-10-01T00:00:00.000000+08:00",
        "s1",
        "[compact] 开始：messages=10 early=9 early_tokens=100 previous_summary=0 chars mode=llm",
    )]
    .into_iter();
    let (records, unmatched) = parse_log(lines, None);
    assert!(records.is_empty());
    assert_eq!(unmatched.unmatched_sessions, 1);
}

#[test]
fn percentile_handles_empty_single_and_boundaries() {
    assert_eq!(percentile(&[], 0.5), None);
    assert_eq!(percentile(&[42], 0.95), Some(42));
    let values = [10, 20, 30, 40, 50];
    assert_eq!(percentile(&values, 0.0), Some(10));
    assert_eq!(percentile(&values, 0.5), Some(30));
    assert_eq!(percentile(&values, 1.0), Some(50));
}

#[test]
fn summarize_buckets_unknown_model_and_quality_for_legacy_records() {
    let records = vec![
        CompactionRecord {
            started_at: chrono::DateTime::parse_from_rfc3339("2026-10-01T00:00:00+08:00").ok(),
            finished_at: chrono::DateTime::parse_from_rfc3339("2026-10-01T00:00:20+08:00").ok(),
            early_tokens: 1000,
            chunks: Some(6),
            degraded_chunks: Some(1),
            ..Default::default()
        },
        CompactionRecord {
            started_at: chrono::DateTime::parse_from_rfc3339("2026-10-02T00:00:00+08:00").ok(),
            finished_at: chrono::DateTime::parse_from_rfc3339("2026-10-02T00:00:10+08:00").ok(),
            early_tokens: 2000,
            model: Some("M/m1".to_string()),
            quality: Some("Llm".to_string()),
            ..Default::default()
        },
    ];
    let report = summarize(&records);
    assert_eq!(report.total_compactions, 2);
    assert_eq!(report.per_day.get("2026-10-01"), Some(&1));
    assert_eq!(report.duration_ms.max, Some(20_000));
    assert_eq!(report.by_model.len(), 2);
    assert_eq!(
        report.by_model.get("M/m1").map(|stats| stats.count),
        Some(1)
    );
    assert_eq!(report.quality.get("unknown"), Some(&1));
    assert_eq!(report.chunk_shape.compactions_with_map, 1);
    assert_eq!(report.degraded_chunks_total, 1);
}
