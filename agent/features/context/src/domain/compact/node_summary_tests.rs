//! #2160 D5：节点 summary 消息往返与 summaries 区本地合并。

use super::*;

fn summary(node: &str, attempt: u32, conclusion: &str, evidence: &[&str]) -> NodeSummaryData {
    NodeSummaryData {
        workflow_id: "wfl_1".to_owned(),
        node_id: node.to_owned(),
        attempt,
        conclusion: conclusion.to_owned(),
        evidence_ptrs: evidence.iter().map(|ptr| (*ptr).to_owned()).collect(),
        ..Default::default()
    }
}

#[test]
fn summary_message_roundtrip_keeps_locator() {
    let data = summary("wnd_a", 2, "shipped", &["ses_1/run_1/stp_1#0"]);
    let message = data.to_message(3);
    assert!(is_node_summary(&message));
    let parsed = NodeSummaryData::from_message(&message).expect("parse");
    assert_eq!(parsed, data);
}

#[test]
fn multiline_conclusion_is_flattened() {
    let data = summary("wnd_a", 1, "line1\nline2", &[]);
    let parsed = NodeSummaryData::from_message(&data.to_message(0)).expect("parse");
    assert_eq!(parsed.conclusion, "line1 line2");
}

#[test]
fn message_without_locator_is_not_a_summary() {
    let message = Message {
        role: Role::User,
        content: vec![ContentBlock::Reminder {
            kind: NODE_SUMMARY_KIND.to_owned(),
            version: 1,
            at: "t".to_owned(),
            seq: 0,
            body: "conclusion: no pointer".to_owned(),
        }],
        metadata: None,
    };
    assert!(!is_node_summary(&message));
}

#[test]
fn plain_text_message_is_not_a_summary() {
    let message = Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: "workflow: wfl_1".to_owned(),
        }],
        metadata: None,
    };
    assert!(!is_node_summary(&message));
}

#[test]
fn merge_is_noop_below_threshold() {
    let messages: Vec<Message> = (0..3)
        .map(|i| summary(&format!("wnd_{i}"), 1, "done", &[]).to_message(i))
        .collect();
    assert_eq!(summary_region_len(&messages), 3);
    assert!(merge_oldest_summaries(&messages, 3).is_none());
    assert!(merge_oldest_summaries(&messages, 5).is_none());
}

#[test]
fn merge_oldest_replaces_only_prefix_region() {
    let mut messages: Vec<Message> = (0..5)
        .map(|i| summary(&format!("wnd_{i}"), 1, &format!("c{i}"), &["p1", "p2"]).to_message(i))
        .collect();
    // 尾部是当前节点段，不得被合并动到。
    messages.push(Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text {
            text: "current node work".to_owned(),
        }],
        metadata: None,
    });

    let merged = merge_oldest_summaries(&messages, 2).expect("merge");
    // 1 条 digest + 保留 2 条 summary + 1 条尾部消息。
    assert_eq!(merged.len(), 4);
    assert!(matches!(
        merged[0].content.first(),
        Some(ContentBlock::Reminder { kind, .. }) if kind == NODE_SUMMARY_DIGEST_KIND
    ));
    assert!(is_node_summary(&merged[1]));
    assert!(is_node_summary(&merged[2]));
    // 尾部原样保留（Message 未实现 PartialEq，按文本比对）。
    let tail_text = |message: &Message| -> String {
        message
            .content
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                ContentBlock::Reminder { body, .. } => Some(body.clone()),
                _ => None,
            })
            .unwrap_or_default()
    };
    assert_eq!(tail_text(&merged[3]), tail_text(&messages[5]));
    // digest 携带被合并的 3 个节点指针。
    let body = merged[0]
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Reminder { body, .. } => Some(body.clone()),
            _ => None,
        })
        .expect("body");
    assert!(body.contains("merged: 3"), "body: {body}");
    assert!(body.contains("wnd_0#1"), "body: {body}");
    assert!(body.contains("wnd_2#1"), "body: {body}");
    assert!(!body.contains("wnd_3#1"), "body: {body}");
    // evidence 去重合并。
    assert_eq!(body.matches("p1").count(), 1, "body: {body}");
}

#[test]
fn merge_does_not_touch_current_node_segment() {
    let mut messages: Vec<Message> = vec![summary("wnd_a", 1, "done", &[]).to_message(0)];
    messages.push(Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text {
            text: "segment".to_owned(),
        }],
        metadata: None,
    });
    // summaries 区只有 1 条 → 不足阈值，不动。
    assert_eq!(summary_region_len(&messages), 1);
    assert!(merge_oldest_summaries(&messages, 1).is_none());
}

// ── 窗口前缀（summaries 区）─────────────────────────────────────────

#[test]
fn window_prefix_is_placed_before_committed_and_pending() {
    use crate::domain::{ContextMessage, ContextMessages};

    let committed = vec![
        ContextMessage::user("old-1".to_owned()),
        ContextMessage {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "old-2".to_owned(),
            }],
            metadata: None,
        },
    ];
    let base = ContextMessages::from_committed_steps(
        vec![committed.into()],
        vec![ContextMessage::user("pending".to_owned())],
    );
    let prefix = vec![summary("wnd_a", 1, "done", &[]).to_message(0)];
    let with_prefix = base.with_prefix(prefix.clone());

    assert_eq!(with_prefix.prefix_len(), 1);
    assert_eq!(with_prefix.len(), 4);
    let texts: Vec<String> = with_prefix
        .iter()
        .filter_map(|message| match message.content.first() {
            Some(ContentBlock::Text { text }) => Some(text.clone()),
            Some(ContentBlock::Reminder { body, .. }) => Some(body.clone()),
            _ => None,
        })
        .collect();
    // summaries 区在最前，其余顺序不变。
    assert!(texts[0].contains("node: wnd_a#1"), "texts: {texts:?}");
    assert_eq!(&texts[1..], &["old-1", "old-2", "pending"]);

    // 幂等：重复设置替换而非叠加。
    let replaced = with_prefix.with_prefix(Vec::new());
    assert_eq!(replaced.prefix_len(), 0);
    assert_eq!(replaced.len(), 3);
}

// ── 扩展指针（#2160 D5：已完成节点退休）────────────────────────────

#[test]
fn summary_roundtrip_preserves_retired_seq_and_supersedes() {
    let data = NodeSummaryData {
        workflow_id: "wfl_1".to_owned(),
        node_id: "wnd_b".to_owned(),
        attempt: 2,
        conclusion: "done".to_owned(),
        evidence_ptrs: vec!["ses_1/run_1/stp_1#0".to_owned()],
        retired_step_ids: vec!["stp_old".to_owned(), "stp_older".to_owned()],
        completion_seq: 7,
        completed_at: String::new(),
        supersedes: vec!["wnd_a#1".to_owned()],
    };
    let parsed = NodeSummaryData::from_message(&data.to_message(3)).expect("parse");
    assert_eq!(parsed, data);
}

#[test]
fn legacy_summary_body_defaults_extension_fields() {
    let body = "workflow: wfl_1\nnode: wnd_a#1\nconclusion: shipped";
    let parsed = NodeSummaryData::parse_body(body).expect("legacy parse");
    assert!(parsed.retired_step_ids.is_empty());
    assert_eq!(parsed.completion_seq, 0);
    assert!(parsed.supersedes.is_empty());
}

#[test]
fn digest_merge_preserves_retired_and_supersedes_pointers() {
    let mut first = summary("wnd_a", 1, "a done", &[]);
    first.retired_step_ids = vec!["stp_a".to_owned()];
    first.completion_seq = 3;
    first.supersedes = vec!["wnd_prev#1".to_owned()];
    let mut second = summary("wnd_b", 1, "b done", &[]);
    second.retired_step_ids = vec!["stp_b".to_owned(), "stp_a".to_owned()];
    second.supersedes = vec!["wnd_a#1".to_owned()];
    let messages: Vec<Message> = vec![
        first.to_message(0),
        second.to_message(1),
        summary("wnd_c", 1, "c done", &[]).to_message(2),
        summary("wnd_d", 1, "d done", &[]).to_message(3),
    ];

    let merged = merge_oldest_summaries(&messages, 2).expect("merge");
    let body = merged[0]
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Reminder { body, .. } => Some(body.clone()),
            _ => None,
        })
        .expect("body");
    assert!(body.contains("stp_a"), "body: {body}");
    assert!(body.contains("stp_b"), "body: {body}");
    assert!(body.contains("wnd_prev#1"), "body: {body}");
    assert!(body.contains("wnd_a#1"), "body: {body}");
    assert_eq!(body.matches("stp_a").count(), 1, "body: {body}");
}

#[test]
fn bounded_summary_enforces_item_budgets() {
    let long = "结".repeat(5_000);
    let mut data = summary("wnd_budget", 1, &long, &["p"; 20]);
    data.retired_step_ids = (0..20).map(|i| format!("stp_{i}")).collect();
    let bounded = data.bounded();
    assert_eq!(
        bounded.conclusion.chars().count(),
        crate::domain::compact::constants::SUMMARY_CONCLUSION_CHAR_LIMIT
    );
    assert_eq!(
        bounded.evidence_ptrs.len(),
        crate::domain::compact::constants::SUMMARY_EVIDENCE_LIMIT
    );
    assert_eq!(
        bounded.retired_step_ids.len(),
        crate::domain::compact::constants::SUMMARY_RETIRED_STEP_LIMIT
    );
    assert!(bounded.conclusion.ends_with('…'));
}

#[test]
fn summary_without_completed_at_falls_back_to_stable_sequence_timestamp() {
    let data = summary("wnd_stable", 1, "done", &[]);
    let first = data.to_message(4);
    let second = data.to_message(4);
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&second).unwrap()
    );
}
