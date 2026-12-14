//! 轨迹索引存储测试（#2160 §15.9）：append / 重放 / 反向索引 / 损坏行容忍。

use super::*;

fn store() -> (tempfile::TempDir, FileWorkflowTraceStore) {
    let dir = tempfile::tempdir().expect("temp root");
    let store = FileWorkflowTraceStore::new(dir.path());
    (dir, store)
}

fn opened(node: &NodeId, attempt: u32) -> TraceEvent {
    TraceEvent::SegmentOpened {
        workflow_id: "wfl_1".to_owned(),
        node_id: node.clone(),
        attempt,
        run_id: Some(format!("run_{attempt}")),
        at: "t0".to_owned(),
        project_dir: Some("proj".to_owned()),
    }
}

#[test]
fn record_then_replay_roundtrip() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    store.record(opened(&node, 1)).expect("open");
    store
        .record(span_added("wfl_1", &node, 1, "ses_t", "run_t", "stp_a"))
        .expect("span");
    store
        .record(TraceEvent::AttemptClosed {
            workflow_id: "wfl_1".to_owned(),
            node_id: node.clone(),
            attempt: 1,
            state: crate::domain::AttemptState::Completed,
            at: "t1".to_owned(),
            conclusion: Some("ok".to_owned()),
            artifact_paths: vec![],
        })
        .expect("close");

    let latest = store.latest("wfl_1", &node).expect("latest").expect("some");
    assert_eq!(latest.state, crate::domain::AttemptState::Completed);
    assert_eq!(latest.spans.len(), 1);
    assert_eq!(latest.spans[0].step_id, "stp_a");
    assert_eq!(latest.project_dir.as_deref(), Some("proj"));
}

#[test]
fn attempts_are_ordered_and_keep_history() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    store.record(opened(&node, 2)).expect("open2");
    store.record(opened(&node, 1)).expect("open1");
    let attempts = store.attempts("wfl_1", &node).expect("attempts");
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].attempt, 1);
    assert_eq!(attempts[1].attempt, 2);
}

#[test]
fn nodes_for_step_resolves_reverse_index() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    store.record(opened(&node, 1)).expect("open");
    store
        .record(span_added("wfl_1", &node, 1, "ses_t", "run_t", "stp_a"))
        .expect("span");
    let owners = store.nodes_for_step("stp_a").expect("reverse");
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0].node_id, node);
    assert_eq!(owners[0].attempt, 1);
    assert!(store
        .nodes_for_step("stp_missing")
        .expect("empty")
        .is_empty());
}

#[test]
fn search_is_scoped_to_bound_project() {
    let (_dir, all) = store();
    let node_a = NodeId::new("n_a");
    let node_b = NodeId::new("n_b");
    for (workflow, node, project) in [("wfl_a", &node_a, "proj_a"), ("wfl_b", &node_b, "proj_b")] {
        all.record(TraceEvent::SegmentOpened {
            workflow_id: workflow.to_owned(),
            node_id: node.clone(),
            attempt: 1,
            run_id: None,
            at: "t0".to_owned(),
            project_dir: Some(project.to_owned()),
        })
        .expect("open");
        all.record(TraceEvent::AttemptClosed {
            workflow_id: workflow.to_owned(),
            node_id: node.clone(),
            attempt: 1,
            state: crate::domain::AttemptState::Completed,
            at: "t1".to_owned(),
            conclusion: Some("shared keyword".to_owned()),
            artifact_paths: Vec::new(),
        })
        .expect("close");
    }

    let scoped = FileWorkflowTraceStore::new(_dir.path()).with_project_dir("proj_a");
    let hits = scoped
        .search(crate::ports::TraceSearchQuery {
            keyword: "shared".to_owned(),
            limit: 10,
        })
        .expect("search");
    assert_eq!(hits.len(), 1, "hits: {hits:?}");
    assert_eq!(hits[0].workflow_id, "wfl_a");

    assert!(
        scoped.latest("wfl_b", &node_b).unwrap().is_none(),
        "直接按 ID/latest 也不得跨项目"
    );
    assert!(scoped.attempts("wfl_b", &node_b).unwrap().is_empty());
}

#[test]
fn reverse_step_lookup_is_scoped_to_project() {
    let dir = tempfile::tempdir().expect("temp root");
    let store = FileWorkflowTraceStore::new(dir.path());
    for (workflow, node, project) in [
        ("wfl_a", NodeId::new("n_a"), "proj_a"),
        ("wfl_b", NodeId::new("n_b"), "proj_b"),
    ] {
        store
            .record(TraceEvent::SegmentOpened {
                workflow_id: workflow.to_owned(),
                node_id: node.clone(),
                attempt: 1,
                run_id: None,
                at: "t0".to_owned(),
                project_dir: Some(project.to_owned()),
            })
            .unwrap();
        store
            .record(span_added(workflow, &node, 1, "ses", "run", "stp_shared"))
            .unwrap();
    }
    let scoped = FileWorkflowTraceStore::new(dir.path()).with_project_dir("proj_a");
    let owners = scoped.nodes_for_step("stp_shared").unwrap();
    assert_eq!(owners.len(), 1, "owners: {owners:?}");
    assert_eq!(owners[0].workflow_id, "wfl_a");
}

#[test]
fn rebuild_journal_replaces_index_and_caps_line_length() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    store.record(opened(&node, 1)).expect("seed");
    let long = format!("{}\"引号\"\n换行", "长结论".repeat(3_000));
    store
        .rebuild_journal(
            "wfl_1",
            &[
                opened(&node, 1),
                TraceEvent::AttemptClosed {
                    workflow_id: "wfl_1".to_owned(),
                    node_id: node.clone(),
                    attempt: 1,
                    state: crate::domain::AttemptState::Completed,
                    at: "t1".to_owned(),
                    conclusion: Some(long),
                    artifact_paths: Vec::new(),
                },
            ],
        )
        .expect("rebuild");
    let raw = std::fs::read_to_string(store.journal_path("wfl_1")).expect("journal");
    assert!(raw.lines().all(|line| line.len() <= 4 * 1024));
    let traces = store.attempts("wfl_1", &node).expect("attempts");
    assert_eq!(traces.len(), 1, "重建以传入事件集为准");
    assert_eq!(traces[0].state, crate::domain::AttemptState::Completed);
    assert!(traces[0].conclusion.as_deref().unwrap().ends_with('…'));
}

#[test]
fn concurrent_append_does_not_interleave_lines() {
    let dir = tempfile::tempdir().expect("temp root");
    let root = dir.path().to_path_buf();
    let mut handles = Vec::new();
    for worker in 0..4 {
        let root = root.clone();
        handles.push(std::thread::spawn(move || {
            let store = FileWorkflowTraceStore::new(root);
            for index in 0..25 {
                store
                    .record(span_added(
                        "wfl_conc",
                        &NodeId::new("n_conc"),
                        1,
                        "ses",
                        "run",
                        &format!("stp_{worker}_{index}"),
                    ))
                    .expect("append");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker");
    }
    let store = FileWorkflowTraceStore::new(dir.path());
    let events = store.read_events("wfl_conc").expect("read");
    assert_eq!(events.len(), 100, "并发追加不得丢行");
}

#[test]
fn missing_journal_reads_as_empty() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    assert!(store.attempts("wfl_none", &node).expect("ok").is_empty());
    assert!(store.latest("wfl_none", &node).expect("ok").is_none());
    assert!(store.all_attempts().expect("ok").is_empty());
}

#[test]
fn corrupt_line_is_skipped() {
    let (_dir, store) = store();
    let node = NodeId::new("n1");
    store.record(opened(&node, 1)).expect("open");
    let path = store.journal_path("wfl_1");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open journal");
    use std::io::Write as _;
    writeln!(file, "{{not json").expect("write corrupt");
    store
        .record(TraceEvent::AttemptClosed {
            workflow_id: "wfl_1".to_owned(),
            node_id: node.clone(),
            attempt: 1,
            state: crate::domain::AttemptState::Failed,
            at: "t1".to_owned(),
            conclusion: None,
            artifact_paths: vec![],
        })
        .expect("close");
    let latest = store.latest("wfl_1", &node).expect("latest").expect("some");
    assert_eq!(latest.state, crate::domain::AttemptState::Failed);
}

// ── 跨 workflow 检索（#2160 D5）──────────────────────────────────────

fn closed_trace(
    store: &FileWorkflowTraceStore,
    workflow_id: &str,
    node: &NodeId,
    conclusion: &str,
    artifacts: Vec<String>,
) {
    store
        .record(TraceEvent::SegmentOpened {
            workflow_id: workflow_id.to_owned(),
            node_id: node.clone(),
            attempt: 1,
            run_id: None,
            at: "t0".to_owned(),
            project_dir: None,
        })
        .expect("open");
    store
        .record(TraceEvent::AttemptClosed {
            workflow_id: workflow_id.to_owned(),
            node_id: node.clone(),
            attempt: 1,
            state: crate::domain::AttemptState::Completed,
            at: "t1".to_owned(),
            conclusion: Some(conclusion.to_owned()),
            artifact_paths: artifacts,
        })
        .expect("close");
}

#[test]
fn search_matches_conclusion_across_workflows() {
    let (_dir, store) = store();
    closed_trace(
        &store,
        "wfl_1",
        &NodeId::new("n1"),
        "修复登录超时",
        Vec::new(),
    );
    closed_trace(
        &store,
        "wfl_2",
        &NodeId::new("n2"),
        "重构存储层",
        Vec::new(),
    );

    let hits = store
        .search(crate::ports::TraceSearchQuery {
            keyword: "登录".to_owned(),
            limit: 10,
        })
        .expect("search");
    assert_eq!(hits.len(), 1, "hits: {hits:?}");
    assert_eq!(hits[0].workflow_id, "wfl_1");
    assert_eq!(hits[0].conclusion.as_deref(), Some("修复登录超时"));
    assert!((hits[0].score - 1.0).abs() < f32::EPSILON);
}

#[test]
fn search_matches_artifact_paths_and_respects_limit() {
    let (_dir, store) = store();
    closed_trace(
        &store,
        "wfl_1",
        &NodeId::new("n1"),
        "done",
        vec!["src/auth/login.rs".to_owned()],
    );
    closed_trace(
        &store,
        "wfl_2",
        &NodeId::new("n2"),
        "done",
        vec!["src/auth/session.rs".to_owned()],
    );

    let hits = store
        .search(crate::ports::TraceSearchQuery {
            keyword: "auth".to_owned(),
            limit: 1,
        })
        .expect("search");
    assert_eq!(hits.len(), 1);
}

#[test]
fn empty_keyword_returns_nothing() {
    let (_dir, store) = store();
    closed_trace(&store, "wfl_1", &NodeId::new("n1"), "anything", Vec::new());
    assert!(store
        .search(crate::ports::TraceSearchQuery {
            keyword: "   ".to_owned(),
            limit: 10,
        })
        .expect("search")
        .is_empty());
}

#[test]
fn cjk_keywords_use_character_bigrams() {
    // 纯中文句子在词法 tokenize 下只是单 token，必须靠字符 bigram 才不漏检。
    let grams = keyword_grams("登录超时");
    assert!(grams.contains(&"登录".to_owned()), "grams: {grams:?}");
    assert!(grams.contains(&"录超".to_owned()), "grams: {grams:?}");
    assert!(grams.contains(&"超时".to_owned()), "grams: {grams:?}");
    assert_eq!(coverage(&grams, "修复登录超时问题"), 1.0);
    assert!(coverage(&grams, "无关内容") < 1.0);
}

/// R2：workflow 概览按绑定项目隔离，且稳定按 node_id / attempt 排序。
#[test]
fn overview_is_project_scoped_and_stably_sorted() {
    let (dir, all) = store();
    let node_a = NodeId::new("n_a");
    let node_b = NodeId::new("n_b");
    for (workflow, node, attempt, project) in [
        ("wfl_o", &node_b, 1, "proj_a"),
        ("wfl_o", &node_a, 2, "proj_a"),
        ("wfl_o", &node_a, 1, "proj_a"),
        ("wfl_o", &node_a, 1, "proj_b"),
    ] {
        all.record(TraceEvent::SegmentOpened {
            workflow_id: workflow.to_owned(),
            node_id: node.clone(),
            attempt,
            run_id: None,
            at: "t0".to_owned(),
            project_dir: Some(project.to_owned()),
        })
        .expect("open");
    }
    let scoped = FileWorkflowTraceStore::new(dir.path()).with_project_dir("proj_a");
    let overview = scoped.overview("wfl_o").expect("overview");
    let actual: Vec<_> = overview
        .iter()
        .map(|trace| (trace.node_id.clone(), trace.attempt))
        .collect();
    let mut expected = vec![
        (node_a.clone(), 1),
        (node_a.clone(), 2),
        (node_b.clone(), 1),
    ];
    expected.sort_by(|left, right| {
        left.0
            .as_str()
            .cmp(right.0.as_str())
            .then(left.1.cmp(&right.1))
    });
    assert_eq!(
        actual, expected,
        "overview must be sorted and project scoped"
    );
}
