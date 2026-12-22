use super::*;
use std::path::{Path, PathBuf};

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "aemeath-eval-dataset-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

fn write_json(path: &Path, value: &serde_json::Value) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("member dir");
    std::fs::write(path, serde_json::to_string(value).expect("json")).expect("write member");
}

/// 写一个 storage 可验证的已提交数据集，返回成员名 → 内容摘要索引。
fn write_committed_dataset(
    dataset: &Path,
    members: &[(String, Vec<u8>)],
) -> std::collections::BTreeMap<String, String> {
    composition::session_dataset::write_fixture(dataset, members)
}

/// 构造最小已提交 dataset：metadata + session-state + 一个 committed step。
fn build_dataset(root: &Path) -> PathBuf {
    let dataset = root.join("proj").join("sess-1.dataset");
    let step_name = step_member_name("run_abc", "stp_def");
    let metadata = serde_json::json!({
        "id": "sess-1",
        "metadata": { "model": "Zhipu/glm-5.3" }
    });
    let state = serde_json::json!({
        "id": "sess-1",
        "compact": {
            "summary": "之前的摘要",
            "start_at": { "run_id": "run_abc", "step_id": "stp_def" }
        },
        "committed_steps": [
            { "run_id": "run_abc", "step_id": "stp_def" },
            { "run_id": "run_missing", "step_id": "stp_missing" }
        ]
    });
    let step = serde_json::json!({
        "cursor": { "run_id": "run_abc", "step_id": "stp_def" },
        "step": {
            "step_id": "stp_def",
            "outcome": {
                "finalize_cause": "Completed",
                "messages": [
                    { "role": "user", "content": [{ "type": "text", "text": "第一问" }] },
                    { "role": "assistant", "content": [{ "type": "tool_use", "id": "c1", "name": "Grep", "input": { "pattern": "compact" } }] }
                ]
            }
        }
    });
    write_committed_dataset(
        &dataset,
        &[
            (
                "metadata.json".to_string(),
                serde_json::to_vec(&metadata).expect("json"),
            ),
            (
                "session-state.json".to_string(),
                serde_json::to_vec(&state).expect("json"),
            ),
            (step_name, serde_json::to_vec(&step).expect("json")),
        ],
    );
    dataset
}

#[test]
fn step_member_name_uses_hex_encoding() {
    assert_eq!(
        step_member_name("run_abc", "stp_def"),
        "step-72756e5f616263-7374705f646566.json"
    );
}

#[test]
fn estimate_tokens_uses_cjk_and_ascii_weights() {
    assert_eq!(estimate_tokens("中文"), 2);
    assert_eq!(estimate_tokens("abcd"), 2);
    assert_eq!(estimate_tokens(""), 0);
}

#[test]
fn message_text_flattens_text_thinking_tool_use_and_result() {
    let message = serde_json::json!({
        "role": "assistant",
        "content": [
            { "type": "thinking", "thinking": "想一下" },
            { "type": "text", "text": "回答" },
            { "type": "tool_use", "name": "Read", "input": { "file_path": "a.rs" } },
            { "type": "tool_result", "text": "文件内容" }
        ]
    });
    let text = message_text(&message);
    assert!(text.contains("想一下"));
    assert!(text.contains("回答"));
    assert!(text.contains("a.rs"));
    assert!(text.contains("文件内容"));
}

#[test]
fn load_session_reads_steps_in_committed_order_and_skips_missing() {
    let root = temp_root("load");
    let dataset = build_dataset(&root);
    let session = load_session(&dataset).expect("load session");
    assert_eq!(session.session_id, "sess-1");
    assert_eq!(session.model.as_deref(), Some("Zhipu/glm-5.3"));
    assert_eq!(session.previous_summary.as_deref(), Some("之前的摘要"));
    assert_eq!(session.committed_step_count, 2);
    // 缺失的 step 被跳过，只剩第一条的两条消息。
    assert_eq!(session.messages.len(), 2);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn feedback_counts_missing_manifest_against_scan_limit() {
    use crate::subcommand::eval::feedback::build_report;
    let root = temp_root("iter");
    let valid = build_dataset(&root);
    let missing = root.join("proj/absent.dataset");
    std::fs::create_dir_all(&missing).unwrap();
    write_json(&root.join("proj/file.dataset"), &serde_json::json!({}));
    assert_eq!(iter_datasets(&root), [missing, valid]);
    for limit in [1, 2] {
        let report = serde_json::to_value(build_report(root.clone(), limit)).unwrap();
        assert_eq!(report["sessions_considered"], limit - 1);
        assert_eq!(report["sessions_load_failed"], 1);
        let failure = &report["load_failures"][0];
        assert!(failure["dataset"]
            .as_str()
            .unwrap()
            .ends_with("absent.dataset"));
        assert!(failure["reason"]
            .as_str()
            .unwrap()
            .contains("manifest.json"));
    }
    let _ = std::fs::remove_dir_all(&root);
}

fn write_step_dataset(
    root: &Path,
    name: &str,
    committed: &[(&str, &str)],
    blobs: &[(&str, &str, serde_json::Value)],
    compact_start: Option<(&str, &str)>,
) -> PathBuf {
    let dataset = root.join("proj").join(format!("{name}.dataset"));
    let metadata = serde_json::json!({ "id": name, "metadata": { "model": "m" } });
    let compact = compact_start.map(|(run, step)| {
        serde_json::json!({
            "summary": "s",
            "start_at": { "run_id": run, "step_id": step }
        })
    });
    let state = serde_json::json!({
        "id": name,
        "compact": compact,
        "committed_steps": committed
            .iter()
            .map(|(run, step)| serde_json::json!({ "run_id": run, "step_id": step }))
            .collect::<Vec<_>>()
    });
    let mut members = vec![
        (
            "metadata.json".to_string(),
            serde_json::to_vec(&metadata).expect("json"),
        ),
        (
            "session-state.json".to_string(),
            serde_json::to_vec(&state).expect("json"),
        ),
    ];
    for (run, step, blob) in blobs {
        members.push((
            step_member_name(run, step),
            serde_json::to_vec(blob).expect("json"),
        ));
    }
    write_committed_dataset(&dataset, &members);
    dataset
}

fn read_message(path: &str) -> serde_json::Value {
    serde_json::json!({
        "role": "assistant",
        "content": [{ "type": "tool_use", "id": "c", "name": "Read", "input": { "file_path": path } }]
    })
}

fn step_blob(step: &str, messages: Vec<serde_json::Value>) -> serde_json::Value {
    step_for_run("run_a", step, messages)
}

fn step_for_run(run: &str, step: &str, messages: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({
        "cursor": { "run_id": run, "step_id": step },
        "step": {
            "step_id": step,
            "outcome": {
                "finalize_cause": "Completed",
                    "messages": messages
            }
        }
    })
}

#[test]
fn feedback_validates_reference_cursor_and_step_identity_before_counting() {
    use crate::subcommand::eval::feedback::build_report;
    let root = temp_root("references");
    let first = ("run_a", "stp_1");
    let second = ("run_b", "stp_1");
    let a = step_blob("stp_1", vec![read_message("A")]);
    let b = step_for_run("run_b", "stp_1", vec![read_message("A")]);
    let mut wrong_step = b.clone();
    wrong_step["step"]["step_id"] = serde_json::json!("stp_2");
    let mut wrong_cursor = b.clone();
    wrong_cursor["cursor"]["step_id"] = serde_json::json!("stp_2");
    for (name, reference, blob) in [
        ("duplicate", first, b.clone()),
        ("wrong-run", second, a.clone()),
        ("wrong-step", second, wrong_step),
        ("wrong-cursor", second, wrong_cursor),
        ("valid", second, b),
    ] {
        let dataset = write_step_dataset(
            &root,
            name,
            &[first, reference],
            &[(first.0, first.1, a.clone()), (second.0, second.1, blob)],
            Some(first),
        );
        let session = load_session(&dataset).unwrap();
        let counts = session.completeness.unwrap();
        let valid = name == "valid";
        assert_eq!(counts.complete(), valid, "{name}");
        assert_eq!(counts.malformed_references, usize::from(!valid));
        assert_eq!(counts.loaded_steps, 1 + usize::from(valid));
        assert_eq!(session.messages.len(), counts.loaded_steps);
    }
    let report = serde_json::to_value(build_report(root.clone(), 5)).unwrap();
    assert_eq!(report["full_read_sessions_valid"], 1);
    assert_eq!(report["compact_sessions_valid"], 1);
    assert_eq!(report["full_reads_total"], 2);
    assert_eq!(report["full_extra_reads_total"], 0);
    assert_eq!(report["malformed_references_total"], 4);
    std::fs::remove_dir_all(root).unwrap();
}

/// F6：缺中间 step blob 时完整性被标记，残样不进入全程指标；恢复后重复读取率 1/3。
#[test]
fn missing_step_blob_excludes_sample_until_restored() {
    use crate::subcommand::eval::feedback::{evaluate, summarize};
    let root = temp_root("missing-step");
    let committed = [("run_a", "stp_1"), ("run_a", "stp_2"), ("run_a", "stp_3")];
    let s1 = step_blob(
        "stp_1",
        vec![
            serde_json::json!({"role":"user","content":[{"type":"text","text":"请查看这三个文件"}]}),
            read_message("A"),
        ],
    );
    let s3 = step_blob("stp_3", vec![read_message("B")]);
    let dataset = write_step_dataset(
        &root,
        "missing",
        &committed,
        &[
            ("run_a", "stp_1", s1.clone()),
            ("run_a", "stp_3", s3.clone()),
        ],
        None,
    );
    let session = load_session(&dataset).expect("load");
    let completeness = session.completeness.as_ref().expect("completeness");
    assert_eq!(completeness.expected_steps, 3);
    assert_eq!(completeness.loaded_steps, 2);
    assert_eq!(completeness.missing_step_blobs, 1);
    assert!(!completeness.complete());
    let feedback = evaluate(&session).expect("diagnostic feedback");
    let feedback_json = serde_json::to_value(&feedback).expect("feedback json");
    assert_eq!(
        feedback_json["run_attribution_available"],
        serde_json::json!(false)
    );
    let report = summarize(&[feedback], 1);
    let report_json = serde_json::to_value(&report).expect("report json");
    assert_eq!(
        report_json["full_read_sessions_valid"],
        serde_json::json!(0)
    );
    assert_eq!(
        report_json["full_read_sessions_excluded"],
        serde_json::json!(1)
    );
    assert_eq!(report_json["full_reads_total"], serde_json::json!(0));
    assert_eq!(report_json["full_extra_reads_total"], serde_json::json!(0));

    // 恢复中间 S2 blob 后，完整 3 次读取（A、A、B）→ 重复率 1/3。
    let s2 = step_blob("stp_2", vec![read_message("A")]);
    let healed = write_step_dataset(
        &root,
        "healed",
        &committed,
        &[
            ("run_a", "stp_1", s1),
            ("run_a", "stp_2", s2),
            ("run_a", "stp_3", s3),
        ],
        None,
    );
    let session = load_session(&healed).expect("load healed");
    let feedback = evaluate(&session).expect("feedback");
    let feedback_json = serde_json::to_value(&feedback).expect("feedback json");
    assert_eq!(
        feedback_json["run_attribution_available"],
        serde_json::json!(true)
    );
    assert_eq!(feedback_json["full_reads_total"], serde_json::json!(3));
    assert_eq!(feedback_json["full_extra_reads"], serde_json::json!(1));
    let rate = feedback_json["full_duplicate_read_rate"]
        .as_f64()
        .expect("rate");
    assert!((rate - 1.0 / 3.0).abs() < 1e-9);
    let _ = std::fs::remove_dir_all(&root);
}

/// F6：缺 ID/malformed/缺 outcome/缺 Compact 游标分别计入诊断；合法零消息 Step 不误判。
#[test]
fn loader_completeness_covers_malformed_missing_outcome_and_zero_messages() {
    let root = temp_root("completeness");
    // 缺 outcome
    let no_outcome = serde_json::json!({
        "cursor": {"run_id":"run_a","step_id":"stp_2"},
        "step": { "step_id": "stp_2" }
    });
    let zero = step_blob("stp_1", vec![]);
    let dataset = write_step_dataset(
        &root,
        "no-outcome",
        &[("run_a", "stp_1"), ("run_a", "stp_2")],
        &[("run_a", "stp_1", zero), ("run_a", "stp_2", no_outcome)],
        None,
    );
    let session = load_session(&dataset).expect("load");
    let c = session.completeness.as_ref().unwrap();
    assert_eq!(c.loaded_steps, 1);
    assert_eq!(c.missing_outcomes, 1);

    // 合法零消息 Step：完整性为 true。
    let zero_only = step_blob("stp_1", vec![]);
    let dataset = write_step_dataset(
        &root,
        "zero-message",
        &[("run_a", "stp_1")],
        &[("run_a", "stp_1", zero_only)],
        None,
    );
    let session = load_session(&dataset).expect("load zero");
    let c = session.completeness.as_ref().unwrap();
    assert!(
        c.complete(),
        "zero-message legitimate step is complete: {c:?}"
    );

    // malformed reference（缺 run_id）计入 malformed；Compact 游标对应 step 缺失标记不可测。
    let blob = step_blob("stp_1", vec![read_message("A")]);
    let dataset = root.join("proj").join("malformed.dataset");
    let metadata = serde_json::json!({"id":"malformed"});
    let state = serde_json::json!({
        "id":"malformed",
        "compact":{"summary":"s","start_at":{"run_id":"run_a","step_id":"stp_missing"}},
        "committed_steps":[{"step_id":"stp_1"},{"run_id":"run_a","step_id":"stp_1"}]
    });
    write_committed_dataset(
        &dataset,
        &[
            (
                "metadata.json".to_string(),
                serde_json::to_vec(&metadata).expect("json"),
            ),
            (
                "session-state.json".to_string(),
                serde_json::to_vec(&state).expect("json"),
            ),
            (
                step_member_name("run_a", "stp_1"),
                serde_json::to_vec(&blob).expect("json"),
            ),
        ],
    );
    let session = load_session(&dataset).expect("load malformed");
    let c = session.completeness.as_ref().unwrap();
    assert_eq!(c.malformed_references, 1);
    assert!(!c.compact_cursor_loaded);
    let feedback = crate::subcommand::eval::feedback::evaluate(&session).expect("feedback");
    let feedback_json = serde_json::to_value(&feedback).expect("feedback json");
    assert_eq!(
        feedback_json["requery_unmeasurable_reason"],
        serde_json::json!("compact cursor step missing")
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 样本有效性：非游标 Step 缺失也让 Compact 专项指标不可测，而不是只看游标 Step 是否存在。
#[test]
fn missing_non_cursor_step_invalidates_compact_metrics() {
    use crate::subcommand::eval::feedback::{evaluate, summarize};
    let root = temp_root("missing-non-cursor");
    let committed = [("run_a", "stp_head"), ("run_a", "stp_tail")];
    let tail = step_blob(
        "stp_tail",
        vec![
            serde_json::json!({"role":"user","content":[{"type":"text","text":"请实现登录功能并跑测试"}]}),
            read_message("A"),
        ],
    );
    let dataset = write_step_dataset(
        &root,
        "missing-head",
        &committed,
        &[("run_a", "stp_tail", tail)],
        Some(("run_a", "stp_tail")),
    );
    let session = load_session(&dataset).expect("load");
    let completeness = session.completeness.as_ref().expect("completeness");
    assert_eq!(completeness.expected_steps, 2);
    assert_eq!(completeness.loaded_steps, 1);
    assert_eq!(completeness.missing_step_blobs, 1);
    assert!(completeness.compact_cursor_loaded);
    assert!(!completeness.complete());
    let feedback = evaluate(&session).expect("feedback");
    let feedback_json = serde_json::to_value(&feedback).expect("feedback json");
    assert_eq!(feedback_json["has_compact"], serde_json::json!(true));
    assert_eq!(
        feedback_json["compact_metrics_valid"],
        serde_json::json!(false)
    );
    assert_eq!(
        feedback_json["requery_unmeasurable_reason"],
        serde_json::json!("incomplete sample")
    );
    assert_eq!(feedback_json["requery_rate"], serde_json::Value::Null);
    assert_eq!(
        feedback_json["interrupted_steps_tail"],
        serde_json::Value::Null
    );
    assert_eq!(
        feedback_json["api_input_tokens_tail"],
        serde_json::Value::Null
    );
    assert_eq!(
        feedback_json["repeated_read_paths"],
        serde_json::Value::Null
    );
    assert_eq!(
        feedback_json["run_attribution_available"],
        serde_json::json!(false)
    );
    let report = summarize(&[feedback], 1);
    let report_json = serde_json::to_value(&report).expect("report json");
    assert_eq!(report_json["compact_sessions_valid"], serde_json::json!(0));
    assert_eq!(
        report_json["compact_sessions_excluded"],
        serde_json::json!(1)
    );
    assert_eq!(
        report_json["compact_excluded_reasons"]["incomplete sample"],
        serde_json::json!(1)
    );
    assert_eq!(
        report_json["full_read_sessions_valid"],
        serde_json::json!(0)
    );
    assert_eq!(
        report_json["full_read_sessions_excluded"],
        serde_json::json!(1)
    );
    assert_eq!(
        report_json["missing_step_blobs_total"],
        serde_json::json!(1)
    );
    assert_eq!(report_json["steps_expected_total"], serde_json::json!(2));
    assert_eq!(report_json["steps_loaded_total"], serde_json::json!(1));
    let _ = std::fs::remove_dir_all(&root);
}

/// 样本有效性：outcome 为 null/错误类型或内容类型异常时计入完整性缺口，不当作合法 Step。
#[test]
fn outcome_null_or_wrong_type_is_counted_as_incomplete() {
    let root = temp_root("bad-outcome");
    let null_outcome = serde_json::json!({
        "cursor": {"run_id":"run_a","step_id":"stp_1"},
        "step": {"step_id":"stp_1","outcome": null}
    });
    let string_outcome = serde_json::json!({
        "cursor": {"run_id":"run_a","step_id":"stp_2"},
        "step": {"step_id":"stp_2","outcome": "broken"}
    });
    let bad_messages = serde_json::json!({
        "cursor": {"run_id":"run_a","step_id":"stp_3"},
        "step": {"step_id":"stp_3","outcome":{"finalize_cause":"Completed","messages":"not-array"}}
    });
    let bad_token = serde_json::json!({
        "cursor": {"run_id":"run_a","step_id":"stp_4"},
        "step": {"step_id":"stp_4","outcome":{
            "finalize_cause":"Completed","messages":[],"api_input_tokens":"10"
        }}
    });
    let bad_duration = serde_json::json!({
        "cursor": {"run_id":"run_a","step_id":"stp_5"},
        "step": {"step_id":"stp_5","outcome":{
            "finalize_cause":"Completed","messages":[],"duration_ms":"yes"
        }}
    });
    let dataset = write_step_dataset(
        &root,
        "bad-outcomes",
        &[
            ("run_a", "stp_1"),
            ("run_a", "stp_2"),
            ("run_a", "stp_3"),
            ("run_a", "stp_4"),
            ("run_a", "stp_5"),
        ],
        &[
            ("run_a", "stp_1", null_outcome),
            ("run_a", "stp_2", string_outcome),
            ("run_a", "stp_3", bad_messages),
            ("run_a", "stp_4", bad_token),
            ("run_a", "stp_5", bad_duration),
        ],
        None,
    );
    let session = load_session(&dataset).expect("load");
    let completeness = session.completeness.as_ref().expect("completeness");
    assert_eq!(completeness.expected_steps, 5);
    assert_eq!(completeness.loaded_steps, 0);
    assert_eq!(completeness.missing_outcomes, 2);
    assert_eq!(completeness.malformed_step_contents, 3);
    assert!(session.steps.is_empty());
    let feedback = crate::subcommand::eval::feedback::evaluate(&session).expect("feedback");
    let feedback_json = serde_json::to_value(&feedback).expect("feedback json");
    assert_eq!(feedback_json["missing_outcomes"], serde_json::json!(2));
    assert_eq!(
        feedback_json["malformed_step_contents"],
        serde_json::json!(3)
    );
    assert_eq!(
        feedback_json["run_attribution_available"],
        serde_json::json!(false)
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 样本有效性：用户输入必须从 accepted_input 排到 outcome 消息之前；消息容器异常计入缺口。
#[test]
fn accepted_input_messages_precede_outcome_messages() {
    let root = temp_root("accepted-input");
    let blob = serde_json::json!({
        "cursor": {"run_id":"run_a","step_id":"stp_1"},
        "step": {
            "step_id": "stp_1",
            "accepted_input": {
                "messages": [
                    {"role":"user","content":[{"type":"text","text":"请实现登录功能并补充测试"}]}
                ],
                "fingerprint": "f",
                "committed_revision": 1
            },
            "outcome": {
                "finalize_cause": "Completed",
                "messages": [
                    {"role":"assistant","content":[{"type":"text","text":"收到"}]}
                ]
            }
        }
    });
    let dataset = write_step_dataset(
        &root,
        "accepted-input",
        &[("run_a", "stp_1")],
        &[("run_a", "stp_1", blob)],
        None,
    );
    let session = load_session(&dataset).expect("load");
    assert_eq!(session.messages.len(), 2);
    assert_eq!(session.messages[0]["role"], serde_json::json!("user"));
    assert_eq!(session.messages[1]["role"], serde_json::json!("assistant"));
    assert_eq!(session.steps[0].message_count, 2);
    assert!(session
        .completeness
        .as_ref()
        .expect("completeness")
        .complete());

    let malformed_input = serde_json::json!({
        "cursor": {"run_id":"run_a","step_id":"stp_2"},
        "step": {
            "step_id": "stp_2",
            "accepted_input": {"messages": "not-array"},
            "outcome": {"finalize_cause":"Completed","messages":[]}
        }
    });
    let dataset = write_step_dataset(
        &root,
        "malformed-input",
        &[("run_a", "stp_2")],
        &[("run_a", "stp_2", malformed_input)],
        None,
    );
    let session = load_session(&dataset).expect("load malformed accepted_input");
    let completeness = session.completeness.as_ref().expect("completeness");
    assert_eq!(completeness.loaded_steps, 0);
    assert_eq!(completeness.malformed_step_contents, 1);
    assert!(!completeness.complete());
    let _ = std::fs::remove_dir_all(&root);
}

/// 样本有效性：生产入口保留加载失败计数与原因，不再静默丢弃样本。
#[test]
fn feedback_run_reports_load_failures_with_reason() {
    use crate::subcommand::eval::feedback::run;
    let root = temp_root("load-failure");
    let dataset = write_step_dataset(
        &root,
        "valid",
        &[("run_a", "stp_1")],
        &[("run_a", "stp_1", step_blob("stp_1", vec![]))],
        None,
    );
    let _ = dataset;
    let broken = root.join("broken").join("broken.dataset");
    write_committed_dataset(
        &broken,
        &[(
            "metadata.json".to_string(),
            serde_json::to_vec(&serde_json::json!({ "id": "broken" })).expect("json"),
        )],
    );
    let output = root.join("report.json");
    run(root.clone(), 200, Some(output.clone())).expect("run feedback");
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&output).expect("report")).expect("json");
    assert_eq!(report["sessions_considered"], serde_json::json!(1));
    assert_eq!(report["sessions_load_failed"], serde_json::json!(1));
    let failures = report["load_failures"].as_array().expect("load failures");
    assert_eq!(failures.len(), 1);
    assert!(failures[0]["dataset"]
        .as_str()
        .expect("dataset path")
        .contains("broken.dataset"));
    assert!(failures[0]["reason"]
        .as_str()
        .expect("reason")
        .contains("session-state.json"));
    let _ = std::fs::remove_dir_all(&root);
}

/// 未提交正文与待恢复事务不可见：已提交清单之外的成员即使落在 members/ 也不读；
/// 有未决 journal 时加载失败而不是退化扫描目录。
#[test]
fn load_session_hides_uncommitted_members_and_pending_transactions() {
    let root = temp_root("uncommitted-members");
    let dataset = root.join("proj").join("uncommitted.dataset");
    let metadata = serde_json::json!({ "id": "uncommitted", "metadata": { "model": "m" } });
    let committed_state = serde_json::json!({
        "id": "uncommitted",
        "committed_steps": [{ "run_id": "run_a", "step_id": "stp_1" }]
    });
    let committed_step = step_for_run(
        "run_a",
        "stp_1",
        vec![serde_json::json!({
            "role": "assistant",
            "content": [{ "type": "text", "text": "已提交正文" }]
        })],
    );
    write_committed_dataset(
        &dataset,
        &[
            (
                "metadata.json".to_string(),
                serde_json::to_vec(&metadata).expect("json"),
            ),
            (
                "session-state.json".to_string(),
                serde_json::to_vec(&committed_state).expect("json"),
            ),
            (
                step_member_name("run_a", "stp_1"),
                serde_json::to_vec(&committed_step).expect("json"),
            ),
        ],
    );

    // 未提交的新 state（引用未提交 step）与未提交正文已落入 members/，但清单未更新。
    let uncommitted_step = step_for_run(
        "run_a",
        "stp_2",
        vec![serde_json::json!({
            "role": "assistant",
            "content": [{ "type": "text", "text": "未提交正文" }]
        })],
    );
    let uncommitted_state = serde_json::json!({
        "id": "uncommitted",
        "committed_steps": [
            { "run_id": "run_a", "step_id": "stp_1" },
            { "run_id": "run_a", "step_id": "stp_2" }
        ]
    });
    // 在独立路径按生产写入协议生成真实记录，再把未提交成员拷入目标 members/。
    let source = root.join("uncommitted-source.dataset");
    let source_members = [
        (
            "metadata.json".to_string(),
            serde_json::to_vec(&metadata).expect("json"),
        ),
        (
            "session-state.json".to_string(),
            serde_json::to_vec(&uncommitted_state).expect("json"),
        ),
        (
            step_member_name("run_a", "stp_2"),
            serde_json::to_vec(&uncommitted_step).expect("json"),
        ),
    ];
    let source_index = write_committed_dataset(&source, &source_members);
    let uncommitted_state_name = "session-state.json".to_string();
    let uncommitted_step_name = step_member_name("run_a", "stp_2");
    for name in [&uncommitted_state_name, &uncommitted_step_name] {
        let digest = source_index
            .get(name.as_str())
            .unwrap_or_else(|| panic!("fixture index missing {name}"));
        std::fs::copy(
            source.join("members").join(digest),
            dataset.join("members").join(digest),
        )
        .expect("copy uncommitted body");
    }
    let session = load_session(&dataset).expect("load committed view");
    assert_eq!(session.steps.len(), 1);
    assert!(session
        .messages
        .iter()
        .all(|message| !message_text(message).contains("未提交正文")));
    assert!(session
        .messages
        .iter()
        .any(|message| message_text(message).contains("已提交正文")));

    // 未决事务（journal 存在）：清单/WAL 校验失败，拒绝回退扫描 members/。
    write_json(
        &dataset.join("journal.json"),
        &serde_json::json!({ "阶段": "已准备" }),
    );
    assert!(
        load_session(&dataset).is_err(),
        "存在未提交事务时必须跳过数据集而不是扫描 members/"
    );
    std::fs::remove_file(dataset.join("journal.json")).expect("remove journal");

    // 只剩旧代（primary 清单缺失、previous 清单存在）：旧代不可见。
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dataset.join("primary/manifest.json")).expect("manifest"),
    )
    .expect("manifest json");
    std::fs::remove_file(dataset.join("primary/manifest.json")).expect("remove primary manifest");
    write_json(&dataset.join("previous/manifest.json"), &manifest);
    assert!(
        load_session(&dataset).is_err(),
        "旧代 previous 清单不得在 primary 缺失时作为回退"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 当前代正文与旧代正文同时在 members/ 时，只读取当前已提交清单指向的正文。
#[test]
fn load_session_reads_current_generation_not_previous_body() {
    let root = temp_root("old-generation");
    let dataset = root.join("proj").join("generation.dataset");
    let metadata = serde_json::json!({ "id": "generation", "metadata": { "model": "m" } });
    let state = serde_json::json!({
        "id": "generation",
        "committed_steps": [{ "run_id": "run_a", "step_id": "stp_1" }]
    });
    let current_step = step_for_run(
        "run_a",
        "stp_1",
        vec![serde_json::json!({
            "role": "assistant",
            "content": [{ "type": "text", "text": "当前代正文" }]
        })],
    );
    write_committed_dataset(
        &dataset,
        &[
            (
                "metadata.json".to_string(),
                serde_json::to_vec(&metadata).expect("json"),
            ),
            (
                "session-state.json".to_string(),
                serde_json::to_vec(&state).expect("json"),
            ),
            (
                step_member_name("run_a", "stp_1"),
                serde_json::to_vec(&current_step).expect("json"),
            ),
        ],
    );

    // 旧代正文同样留在不可变 members/ 中，并把完整旧代清单写入 previous/manifest.json。
    let old_step = step_for_run(
        "run_a",
        "stp_1",
        vec![serde_json::json!({
            "role": "assistant",
            "content": [{ "type": "text", "text": "旧代正文" }]
        })],
    );
    let old_source = root.join("old-generation-source.dataset");
    let old_index = write_committed_dataset(
        &old_source,
        &[
            (
                "metadata.json".to_string(),
                serde_json::to_vec(&metadata).expect("json"),
            ),
            (
                "session-state.json".to_string(),
                serde_json::to_vec(&state).expect("json"),
            ),
            (
                step_member_name("run_a", "stp_1"),
                serde_json::to_vec(&old_step).expect("json"),
            ),
        ],
    );
    let old_step_name = step_member_name("run_a", "stp_1");
    let old_digest = old_index
        .get(&old_step_name)
        .unwrap_or_else(|| panic!("fixture index missing {old_step_name}"));
    std::fs::copy(
        old_source.join("members").join(old_digest),
        dataset.join("members").join(old_digest),
    )
    .expect("copy old body");
    std::fs::create_dir_all(dataset.join("previous")).expect("previous dir");
    std::fs::copy(
        old_source.join("primary/manifest.json"),
        dataset.join("previous/manifest.json"),
    )
    .expect("copy previous manifest");

    let session = load_session(&dataset).expect("load current generation");
    assert!(session
        .messages
        .iter()
        .any(|message| message_text(message).contains("当前代正文")));
    assert!(session
        .messages
        .iter()
        .all(|message| !message_text(message).contains("旧代正文")));
    let _ = std::fs::remove_dir_all(&root);
}
