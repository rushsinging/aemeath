use super::*;

#[tokio::test]
async fn degraded_and_unknown_answers_skip_before_loading_messages() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let ids = ["partial", "budget", "failed", "unknown"];
    let mut index = String::new();
    let mut sets = Vec::new();
    for id in ids {
        index.push_str(&format!("{{\"case_id\":\"{id}\"}}\n"));
        sets.push(serde_json::json!({"case_id":id,"items":[]}));
        std::fs::write(root.join(format!("{id}.summary.txt")), "stale").unwrap();
    }
    std::fs::write(root.join("cases.jsonl"), index).unwrap();
    std::fs::write(
        root.join("questions.json"),
        serde_json::to_vec(&sets).unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("run_summary.json"),
        r#"{"cases":[
        {"case_id":"partial","status":"succeeded","quality":"Llm","metrics":{"degraded_chunks":1}},
        {"case_id":"budget","status":"succeeded","quality":"LlmWithLocalBudgetDegradation"},
        {"case_id":"failed","status":"failed","quality":"Llm"}] }"#,
    )
    .unwrap();
    let output = root.join("report.json");
    answer(
        root.into(),
        root.join("questions.json"),
        root.into(),
        "unused".into(),
        "unused".into(),
        "low".into(),
        None,
        4,
        Some(output.clone()),
    )
    .await
    .unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(report["evaluated"], 0);
    assert_eq!(report["excluded"], 4);
    assert_eq!(report["cases"][0]["status"], "degraded");
    assert_eq!(report["cases"][2]["status"], "failed");
    assert_eq!(report["cases"][3]["status"], "unknown");
    assert_eq!(report["usage"], serde_json::json!([]));
}

#[test]
fn parse_json_items_strips_markdown_fences() {
    let raw = "```json\n[{\"question\":\"目标是什么\",\"gold\":\"修复登录\"}]\n```";
    let items = parse_json_items(raw).expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].question, "目标是什么");
    assert_eq!(items[0].gold.as_deref(), Some("修复登录"));
}

#[test]
fn parse_json_items_rejects_prose() {
    assert!(parse_json_items("这是解释文字").is_none());
    assert!(parse_json_items("").is_none());
}

#[test]
fn truncate_by_tokens_respects_cjk_weight() {
    let cjk = "中".repeat(100);
    let truncated = truncate_by_tokens(&cjk, 6);
    // 每个中文字符 0.6 token → 6 token 预算约 10 字。
    assert_eq!(truncated.chars().count(), 10);

    let ascii = "a".repeat(100);
    let truncated = truncate_by_tokens(&ascii, 3);
    assert_eq!(truncated.chars().count(), 10);
}

#[test]
fn truncate_by_tokens_keeps_short_text_intact() {
    assert_eq!(truncate_by_tokens("短文本", 60_000), "短文本");
}

#[test]
fn question_count_floats_with_early_size() {
    // 每 5K token 一题，clamp [10, 60]
    assert_eq!(question_count_for(20_000), 10);
    assert_eq!(question_count_for(100_000), 20);
    assert_eq!(question_count_for(814_000), 60);
    assert_eq!(question_count_for(2_000_000), 60);
}
