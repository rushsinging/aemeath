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

/// 构造最小 dataset：metadata + session-state + 一个 committed step。
fn build_dataset(root: &Path) -> PathBuf {
    let dataset = root.join("proj").join("sess-1.dataset");
    let members = dataset.join("members");
    std::fs::create_dir_all(&members).expect("members");

    let step_name = step_member_name("run_abc", "stp_def");
    let members_payload = [
        (
            "metadata.json",
            serde_json::json!({
                "id": "sess-1",
                "metadata": { "model": "Zhipu/glm-5.3" }
            }),
        ),
        (
            "session-state.json",
            serde_json::json!({
                "id": "sess-1",
                "compact": {
                    "summary": "之前的摘要",
                    "start_at": { "run_id": "run_abc", "step_id": "stp_def" }
                },
                "committed_steps": [
                    { "run_id": "run_abc", "step_id": "stp_def" },
                    { "run_id": "run_missing", "step_id": "stp_missing" }
                ]
            }),
        ),
        (
            "step-placeholder",
            serde_json::json!({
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
            }),
        ),
    ];

    let evidence = vec![
        serde_json::json!({ "名称": "manifest.json", "内容摘要": "manifest" }),
        serde_json::json!({ "名称": "metadata.json", "内容摘要": "metadata" }),
        serde_json::json!({ "名称": "session-state.json", "内容摘要": "state" }),
        serde_json::json!({ "名称": step_name, "内容摘要": "step" }),
    ];
    for (name, payload) in members_payload {
        let digest = match name {
            "metadata.json" => "metadata",
            "session-state.json" => "state",
            _ => "step",
        };
        write_json(&members.join(digest), &payload);
    }
    let manifest = serde_json::json!({ "成员证据": evidence });
    write_json(&dataset.join("primary/manifest.json"), &manifest);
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
fn iter_datasets_finds_only_directories_with_manifest() {
    let root = temp_root("iter");
    build_dataset(&root);
    let datasets = iter_datasets(&root);
    assert_eq!(datasets.len(), 1);
    assert!(datasets[0].ends_with("sess-1.dataset"));
    let _ = std::fs::remove_dir_all(&root);
}

/// RRR3：真实 dataset 文本格式 → load_session → evaluate → summarize → JSON 贯通能力证据。
#[test]
fn loader_capability_marker_flows_to_feedback_report() {
    use crate::subcommand::eval::feedback::{evaluate, summarize};
    for (flag, expect_rate, expect_reason) in [
        (Some(true), Some(0.0), None),
        (Some(false), None, Some("trace tools unavailable")),
        (None, None, Some("trace tool capability unknown")),
    ] {
        let root = temp_root(&format!("cap-{flag:?}"));
        let dataset = build_dataset(&root);
        let step_path = dataset.join("members/step");
        let mut step: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&step_path).unwrap()).unwrap();
        match flag {
            Some(value) => {
                step["step"]["outcome"]["trace_tools_available"] = serde_json::json!(value)
            }
            None => {
                step["step"]["outcome"]
                    .as_object_mut()
                    .unwrap()
                    .remove("trace_tools_available");
            }
        }
        write_json(&step_path, &step);
        let session = load_session(&dataset).expect("load");
        assert_eq!(session.trace_tools_available, flag, "loader capability");
        let feedback = evaluate(&session).expect("compacted feedback");
        let feedback_json = serde_json::to_value(&feedback).expect("feedback json");
        assert_eq!(
            feedback_json["summary_trace_unmeasurable_reason"],
            serde_json::json!(expect_reason),
            "flag={flag:?}"
        );
        let report = summarize(&[feedback], 1);
        let report_json = serde_json::to_value(&report).expect("report json");
        assert_eq!(
            report_json["summary_trace_rate"],
            serde_json::json!(expect_rate),
            "flag={flag:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

fn write_step_dataset(
    root: &Path,
    name: &str,
    committed: &[(&str, &str)],
    blobs: &[(&str, &str, serde_json::Value)],
    compact_start: Option<(&str, &str)>,
) -> PathBuf {
    let dataset = root.join("proj").join(format!("{name}.dataset"));
    let members = dataset.join("members");
    std::fs::create_dir_all(&members).expect("members");
    write_json(
        &members.join("metadata"),
        &serde_json::json!({ "id": name, "metadata": { "model": "m" } }),
    );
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
    write_json(&members.join("state"), &state);
    let mut evidence = vec![
        serde_json::json!({ "名称": "metadata.json", "内容摘要": "metadata" }),
        serde_json::json!({ "名称": "session-state.json", "内容摘要": "state" }),
    ];
    for (run, step, blob) in blobs {
        let digest = format!("blob-{step}");
        write_json(&members.join(&digest), blob);
        evidence.push(serde_json::json!({
            "名称": step_member_name(run, step),
            "内容摘要": digest
        }));
    }
    write_json(
        &dataset.join("primary/manifest.json"),
        &serde_json::json!({ "成员证据": evidence }),
    );
    dataset
}

fn read_message(path: &str) -> serde_json::Value {
    serde_json::json!({
        "role": "assistant",
        "content": [{ "type": "tool_use", "id": "c", "name": "Read", "input": { "file_path": path } }]
    })
}

fn step_blob(step: &str, messages: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({
        "cursor": { "run_id": "run_a", "step_id": step },
        "step": {
            "step_id": step,
            "outcome": {
                "finalize_cause": "Completed",
                "messages": messages,
                "trace_tools_available": true
            }
        }
    })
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
    let members = dataset.join("members");
    std::fs::create_dir_all(&members).unwrap();
    write_json(
        &members.join("metadata"),
        &serde_json::json!({"id":"malformed"}),
    );
    write_json(
        &members.join("state"),
        &serde_json::json!({
            "id":"malformed",
            "compact":{"summary":"s","start_at":{"run_id":"run_a","step_id":"stp_missing"}},
            "committed_steps":[{"step_id":"stp_1"},{"run_id":"run_a","step_id":"stp_1"}]
        }),
    );
    write_json(&members.join("blob-stp_1"), &blob);
    write_json(
        &dataset.join("primary/manifest.json"),
        &serde_json::json!({"成员证据":[
            {"名称":"metadata.json","内容摘要":"metadata"},
            {"名称":"session-state.json","内容摘要":"state"},
            {"名称":step_member_name("run_a","stp_1"),"内容摘要":"blob-stp_1"}
        ]}),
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
