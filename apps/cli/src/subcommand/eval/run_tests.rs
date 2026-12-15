use super::*;

fn write(dir: &std::path::Path, name: &str, content: &str) {
    std::fs::write(dir.join(name), content).expect("write fixture");
}

#[test]
fn loads_cases_index_and_skips_blank_lines() {
    let dir = tempfile_dir("run-index");
    write(
        &dir,
        "cases.jsonl",
        "{\"case_id\":\"c1\",\"messages_path\":\"c1/messages.jsonl\"}\n\n{\"case_id\":\"c2\",\"messages_path\":\"c2/messages.jsonl\"}\n",
    );
    let index = load_cases_index(&dir).expect("index");
    assert_eq!(index.len(), 2);
    assert_eq!(index[0]["case_id"], "c1");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn loads_message_jsonl_as_values() {
    let dir = tempfile_dir("run-messages");
    write(
        &dir,
        "messages.jsonl",
        "{\"role\":\"user\",\"content\":[]}\n{\"role\":\"assistant\",\"content\":[]}\n",
    );
    let messages = load_case_json_lines(&dir.join("messages.jsonl")).expect("messages");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "user");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_input_does_not_expose_paths_in_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let case = serde_json::json!({"messages_path": "private-value.jsonl"});
    assert_eq!(
        case_messages(&case, dir.path()).unwrap_err(),
        "messages_read_NotFound"
    );
}

#[test]
fn run_statistics_only_compare_full_model_results() {
    let mut report = RunReport::default();
    for (status, elapsed) in [("succeeded", 90), ("degraded", 1100), ("failed", 5000)] {
        report.cases.push(CaseRun {
            case_id: status.to_owned(),
            status: status.to_owned(),
            message_count: 10,
            quality: None,
            summary_chars: None,
            recent_messages: None,
            elapsed_ms: Some(elapsed),
            estimated_input_tokens: None,
            ms_per_1k_input_tokens: Some(elapsed as f64),
            metrics: None,
            error: None,
        });
    }
    report.summarize();
    assert_eq!(
        (report.succeeded, report.degraded, report.failed),
        (1, 1, 1)
    );
    assert_eq!(report.elapsed_ms_p95, Some(90));
    assert_eq!(report.ms_per_1k_input_tokens_mean, Some(90.0));
}

#[test]
fn report_counts_succeeded_and_failed() {
    let mut report = RunReport {
        cases_total: 2,
        succeeded: 1,
        failed: 1,
        ..Default::default()
    };
    report.cases.push(CaseRun {
        case_id: "c1".to_string(),
        status: "succeeded".to_string(),
        message_count: 10,
        summary_chars: Some(100),
        recent_messages: Some(5),
        quality: Some("Llm".to_string()),
        elapsed_ms: Some(1000),
        estimated_input_tokens: Some(10_000),
        ms_per_1k_input_tokens: Some(100.0),
        metrics: None,
        error: None,
    });
    assert_eq!(report.cases_total, 2);
    assert_eq!(report.cases.len(), 1);
}

fn tempfile_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("aemeath-eval-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn speed_metric_normalizes_by_input_tokens() {
    // 44.5 万 token、550s → 约 1236 ms / 1K token。
    let speed = ms_per_1k_input_tokens(550_120, 445_078).expect("speed");
    assert!((speed - 1236.0).abs() < 1.0, "speed={speed}");
    assert!(ms_per_1k_input_tokens(1000, 0).is_none());
}

#[test]
fn percentile_and_mean_ignore_empty() {
    assert_eq!(percentile_u64(&[], 0.5), None);
    assert_eq!(percentile_u64(&[10, 20, 30], 0.5), Some(20));
    assert_eq!(percentile_u64(&[10], 1.0), Some(10));
    assert!(mean(&[]).is_none());
    assert_eq!(mean(&[1.0, 3.0]), Some(2.0));
}
