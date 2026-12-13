use share::message::{ContentBlock, Message, Role};

use super::*;

fn msg(role: Role, content: Vec<ContentBlock>) -> Message {
    Message {
        role,
        content,
        metadata: None,
    }
}

#[test]
fn replay_stats_counts_text_and_thinking_chars() {
    let messages = vec![
        msg(
            Role::Assistant,
            vec![
                ContentBlock::Thinking {
                    thinking: "执行。".to_string(),
                    signature: None,
                },
                ContentBlock::Text {
                    text: "abc".to_string(),
                },
            ],
        ),
        msg(
            Role::Assistant,
            vec![ContentBlock::Thinking {
                thinking: "继续。".to_string(),
                signature: None,
            }],
        ),
    ];

    let stats = thinking_replay_stats(&messages);
    assert_eq!(stats.blocks, 2);
    assert_eq!(stats.thinking_chars, 6);
    assert_eq!(stats.text_chars, 3);
    assert_eq!(stats.share_pm(), 6_000 / 9);
}

#[test]
fn replay_stats_is_zero_for_empty_messages() {
    let stats = thinking_replay_stats(&[]);
    assert_eq!(
        stats,
        ThinkingReplayStats {
            blocks: 0,
            thinking_chars: 0,
            text_chars: 0,
        }
    );
    assert_eq!(stats.share_pm(), 0);
}

#[test]
fn imperative_hits_cross_delta_boundary_once() {
    let mut counter = ThinkingPatternCounter::default();
    counter.observe("执");
    counter.observe("行。执行");
    let snapshot = counter.take();
    assert_eq!(snapshot.chars, "执行。执行".chars().count());
    assert_eq!(snapshot.imperative_hits, 2);
}

#[test]
fn imperative_hits_do_not_repeat_from_tail() {
    let mut counter = ThinkingPatternCounter::default();
    counter.observe("执行");
    counter.observe("。");
    assert_eq!(counter.take().imperative_hits, 1);
}

#[test]
fn synthetic_counter_spans_delta_without_duplicate() {
    let mut counter = ThinkingPatternCounter::default();
    counter.observe("会话极长（>10");
    counter.observe("800）执行");
    let snapshot = counter.take();
    assert_eq!(snapshot.synthetic_counter_hits, 1);
}

#[test]
fn synthetic_counter_counts_terminated_value_once() {
    let mut counter = ThinkingPatternCounter::default();
    counter.observe("会话极长（>10800）。");
    assert_eq!(counter.take().synthetic_counter_hits, 1);
}

#[test]
fn synthetic_counter_without_terminator_is_flushed_on_take() {
    let mut counter = ThinkingPatternCounter::default();
    counter.observe(">11450");
    assert_eq!(counter.take().synthetic_counter_hits, 1);
}

#[test]
fn take_resets_counter() {
    let mut counter = ThinkingPatternCounter::default();
    counter.observe("执行 >10");
    let _ = counter.take();
    let snapshot = counter.take();
    assert_eq!(snapshot.chars, 0);
    assert_eq!(snapshot.imperative_hits, 0);
    assert_eq!(snapshot.synthetic_counter_hits, 0);
}
