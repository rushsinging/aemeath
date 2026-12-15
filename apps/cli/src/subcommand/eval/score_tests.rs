use super::*;

fn case(id: &str, must_keep: &[&str], estimated_tokens: u64) -> CaseInput {
    CaseInput {
        case_id: id.to_string(),
        message_count: 100,
        estimated_tokens,
        must_keep: must_keep.iter().map(|item| item.to_string()).collect(),
        structure_health: None,
    }
}

#[test]
fn empty_gold_is_not_zero_score() {
    let (recall, missed) = must_keep_recall(&[], "anything");
    assert!(recall.is_none());
    assert!(missed.is_empty());
    let empty = evaluate_case(&case("no-metrics", &[], 0), Some("summary"));
    assert_eq!(empty.skipped_reason.as_deref(), Some("no_scoring_inputs"));
    let ratio_only = evaluate_case(&case("ratio", &[], 100), Some("summary"));
    assert!(ratio_only.skipped_reason.is_none());
    assert!(ratio_only.compression_ratio.is_some());
}

#[test]
fn recall_reports_missing_items() {
    let gold = vec!["mem_abc123".to_string(), "a.rs".to_string()];
    let (recall, missed) = must_keep_recall(&gold, "这里只有 mem_abc123");
    assert_eq!(recall, Some(0.5));
    assert_eq!(missed, vec!["a.rs"]);
}

#[test]
fn compression_ratio_of_zero_input_is_undefined() {
    assert!(compression_ratio(0, 100).is_none());
    assert_eq!(compression_ratio(1000, 0), Some(0.0));
}

#[test]
fn missing_summary_is_skipped_not_scored() {
    let result = evaluate_case(&case("c1", &["mem_abc123"], 1000), None);
    assert!(result.recall.is_none());
    assert_eq!(result.skipped_reason.as_deref(), Some("no_summary"));
}

#[test]
fn scored_case_keeps_recall_and_ratio() {
    let result = evaluate_case(&case("c1", &["mem_abc123"], 1000), Some("mem_abc123"));
    assert_eq!(result.recall, Some(1.0));
    assert!(result.compression_ratio.is_some());
    assert_eq!(result.summary_chars, Some(10));
}

#[test]
fn skipped_cases_do_not_pollute_denominator() {
    let mut health_case = case("c1", &["mem_abc123"], 1000);
    health_case.structure_health = Some(StructureInput {
        quality: Some("Llm".to_string()),
        degraded_chunks: 0,
        repair_attempts: 1,
    });
    let results = vec![
        evaluate_case(&health_case, Some("mem_abc123")),
        evaluate_case(&case("c2", &["mem_xyz"], 1000), None),
    ];
    let report = summarize(&results);
    assert_eq!(report.total, 2);
    assert_eq!(report.evaluated, 1);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.must_keep_recall_mean, Some(1.0));
    assert_eq!(report.repair_attempts_total, 1);
    assert_eq!(report.quality.get("Llm"), Some(&1));
}

#[test]
fn degraded_chunks_mark_case_as_degraded() {
    let mut input = case("c1", &["mem_abc123"], 1000);
    input.structure_health = Some(StructureInput {
        quality: Some("PartialMapFallback".to_string()),
        degraded_chunks: 2,
        repair_attempts: 0,
    });
    let report = summarize(&[evaluate_case(&input, Some("mem_abc123"))]);
    assert_eq!(report.degraded_cases, 1);
    assert_eq!(report.evaluated, 0);
    assert_eq!(report.must_keep_recall_mean, None);
}

#[test]
fn current_run_overrides_dataset_health_and_ignores_stale_summaries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("cases.jsonl"),
        r#"{"case_id":"ok","must_keep":["hit"]}
{"case_id":"old","must_keep":["hit"],"structure_health":{"quality":"Llm"}}
{"case_id":"bad","must_keep":["hit"]}
{"case_id":"lost","must_keep":["hit"]}"#,
    )
    .unwrap();
    for id in ["ok", "old", "bad", "lost"] {
        std::fs::write(root.join(format!("{id}.summary.txt")), "hit").unwrap();
    }
    std::fs::write(
        root.join("run_summary.json"),
        r#"{"cases":[
        {"case_id":"ok","status":"succeeded","quality":"Llm","metrics":{"degraded_chunks":0}},
        {"case_id":"old","status":"succeeded","quality":"Llm"},
        {"case_id":"bad","status":"succeeded","quality":"LocalFallback(private)"},
        {"case_id":"lost","status":"failed","quality":"Llm"}]}"#,
    )
    .unwrap();
    let output = root.join("report.json");
    run(root.to_owned(), Some(root.to_owned()), Some(output.clone())).unwrap();
    let report = std::fs::read_to_string(output).unwrap();
    assert!(!report.contains("private"));
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert_eq!(report["evaluated"], 1);
    assert_eq!(report["skipped"], 3);
    assert_eq!(report["degraded_cases"], 1);
    assert_eq!(report["cases"][3]["skipped_reason"], "failed");
}

#[test]
fn zero_degraded_chunks_do_not_prove_model_success() {
    let results: Vec<_> = [
        Some("Llm"),
        Some("LocalOnly"),
        Some("LocalFallback(\"provider\")"),
        Some("LlmWithLocalBudgetDegradation"),
        None,
    ]
    .into_iter()
    .map(|quality| {
        let mut input = case("sample", &["target"], 1000);
        input.structure_health = Some(StructureInput {
            quality: quality.map(str::to_owned),
            ..Default::default()
        });
        evaluate_case(
            &input,
            Some(if quality == Some("Llm") {
                "miss"
            } else {
                "target"
            }),
        )
    })
    .collect();
    let report = summarize(&results);
    assert_eq!(report.evaluated, 1);
    assert_eq!(report.must_keep_recall_mean, Some(0.0));
    assert_eq!(report.degraded_cases, 3);
}
