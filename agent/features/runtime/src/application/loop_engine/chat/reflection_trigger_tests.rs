use super::reflection::{covered_prefix, session_increment, should_run_turn_reflection};
use memory::api::reflection::{ReflectionRecord, ReflectionStatus, ReflectionTrigger};
use memory::api::ReflectionHistoryStore;
use share::message::{Message, MessagePosition};
use std::sync::Arc;

fn enabled_config(interval_runs: usize) -> share::config::MemoryConfig {
    let mut config = share::config::MemoryConfig::default();
    config.reflection.interval_runs = interval_runs;
    config
}

#[test]
fn turn_reflection_requires_enabled_interval_finish_boundary() {
    let config = enabled_config(2);
    assert!(should_run_turn_reflection(&config, 2));
    assert!(!should_run_turn_reflection(&config, 1));
    let mut memory_disabled = config.clone();
    memory_disabled.enabled = false;
    assert!(!should_run_turn_reflection(&memory_disabled, 2));
    let mut reflection_disabled = config.clone();
    reflection_disabled.reflection.enabled = false;
    assert!(!should_run_turn_reflection(&reflection_disabled, 2));
    assert!(!should_run_turn_reflection(&enabled_config(0), 2));
}

fn history() -> Arc<dyn ReflectionHistoryStore> {
    Arc::new(crate::application::reflection::fakes::RecordingHistory::default())
}

fn position(step: &str, index: usize) -> MessagePosition {
    MessagePosition {
        session_id: "a".into(),
        run_id: "r".into(),
        step_id: step.into(),
        index,
    }
}

async fn record(
    store: &Arc<dyn ReflectionHistoryStore>,
    id: &str,
    end: Option<MessagePosition>,
    status: ReflectionStatus,
) {
    let mut record = ReflectionRecord::running(id, 1, ReflectionTrigger::Interval);
    record.status = status;
    // 与新窗口内位置刻意不同，确保判定完全独立于旧计数。
    record.coverage_end = Some(97);
    record.coverage_position = end;
    store.upsert(&record).await.unwrap();
}

#[tokio::test]
async fn only_matching_success_in_this_window_advances_coverage() {
    let store = history();
    let window = [position("s", 0), position("s", 1), position("s", 2)];
    use ReflectionStatus::{Failed, Succeeded};
    record(&store, "legacy", None, Succeeded).await;
    record(&store, "old", Some(position("old", 2)), Succeeded).await;
    record(&store, "failed", Some(position("s", 2)), Failed).await;
    record(&store, "unknown", Some(position("s", 3)), Succeeded).await;
    assert_eq!(covered_prefix(&store, &window).await, 0);
    record(&store, "far", Some(position("s", 1)), Succeeded).await;
    record(&store, "late", Some(position("s", 0)), Succeeded).await;
    record(
        &store,
        "another-session",
        Some(MessagePosition {
            session_id: "b".into(),
            ..position("s", 2)
        }),
        Succeeded,
    )
    .await;
    record(
        &store,
        "another-run",
        Some(MessagePosition {
            run_id: "r2".into(),
            ..position("s", 2)
        }),
        Succeeded,
    )
    .await;
    assert_eq!(covered_prefix(&store, &window).await, 2);
    assert_eq!(covered_prefix(&store, &window[1..]).await, 1);
    assert_eq!(covered_prefix(&store, &window[2..]).await, 0);
    assert_eq!(covered_prefix(&store, &[]).await, 0);
}

pub(super) fn append_messages(session: &mut context::CanonicalSession, step: &str, texts: &[&str]) {
    let messages: Vec<_> = texts.iter().map(|text| Message::user(*text)).collect();
    session.append_accepted_input(
        "r",
        step,
        serde_json::from_value(serde_json::json!({
            "messages": messages, "fingerprint":"fixture", "committed_revision":1
        }))
        .unwrap(),
    );
}

#[tokio::test]
async fn repeated_compaction_keeps_only_current_increment_even_for_identical_text() {
    let store = history();
    let mut session = context::CanonicalSession::empty("a");
    for n in 0..10 {
        let step = format!("step-{n}");
        append_messages(&mut session, &step, &["same", "same"]);
        // 保留全部原始 Step，只移动 marker。刷新窗口后旧计数比当前消息数大。
        session.compact = Some(
            serde_json::from_value(serde_json::json!({
                "summary":"checkpoint", "source_revision":n,
                "start_at":{"run_id":"r", "step_id":step}
            }))
            .unwrap(),
        );
        let (fresh, end) = session_increment(&session, &store).await;
        assert_eq!(fresh.len(), 2);
        let end = end.unwrap();
        assert_eq!(end.position, position(&step, 1));
        record(
            &store,
            &step,
            Some(end.position),
            ReflectionStatus::Succeeded,
        )
        .await;
        assert!(session_increment(&session, &store).await.0.is_empty());
        let tail = format!("tail-{n}");
        append_messages(&mut session, &tail, &["same"]);
        let (delta, newer) = session_increment(&session, &store).await;
        assert_eq!(delta, [Message::user("same")]);
        assert_eq!(newer.unwrap().position, position(&tail, 0));
    }
    assert_eq!(session.all_persisted_steps().len(), 20);
}
