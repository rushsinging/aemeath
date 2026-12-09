use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct RecordingReminders {
    facts: Mutex<Vec<context::ReminderFactData>>,
}

impl context::ReminderControlPort for RecordingReminders {
    fn push_reminder_fact(&self, _run_id: &sdk::RunId, fact: context::ReminderFactData) {
        self.facts.lock().expect("facts lock").push(fact);
    }
}

fn observer() -> (StuckReminderObserver, std::sync::Arc<RecordingReminders>) {
    let recorder = std::sync::Arc::new(RecordingReminders::default());
    let observer = StuckReminderObserver::new(
        std::sync::Arc::clone(&recorder) as std::sync::Arc<dyn context::ReminderControlPort>,
        sdk::RunId::new("run_test"),
    );
    (observer, recorder)
}

fn soft(reason: &str) -> StuckDecision {
    StuckDecision::SoftBlock {
        reason: reason.to_string(),
    }
}

#[tokio::test]
async fn soft_block_pushes_stuck_guard_reminder() {
    let (mut observer, recorder) = observer();
    observer
        .on_stuck(&RunExecutionState::default(), &soft("repeated tool call"))
        .await
        .expect("on_stuck");

    let facts = recorder.facts.lock().expect("facts lock");
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].kind.as_str(), "stuck_guard");
    assert!(facts[0].data.contains("repeated tool call"));
}

#[tokio::test]
async fn allow_decision_pushes_nothing() {
    let (mut observer, recorder) = observer();
    observer
        .on_stuck(&RunExecutionState::default(), &StuckDecision::Allow)
        .await
        .expect("on_stuck");
    assert!(recorder.facts.lock().expect("facts lock").is_empty());
}

#[tokio::test]
async fn fail_decision_pushes_nothing() {
    // Fail 会立即结束 Run，模型没有下一轮可读提醒。
    let (mut observer, recorder) = observer();
    observer
        .on_stuck(
            &RunExecutionState::default(),
            &StuckDecision::Fail {
                reason: "hard limit".to_string(),
            },
        )
        .await
        .expect("on_stuck");
    assert!(recorder.facts.lock().expect("facts lock").is_empty());
}

#[tokio::test]
async fn reminders_are_throttled_per_run() {
    let (mut observer, recorder) = observer();
    for index in 0..10 {
        observer
            .on_stuck(
                &RunExecutionState::default(),
                &soft(&format!("repeat {index}")),
            )
            .await
            .expect("on_stuck");
    }
    assert_eq!(
        recorder.facts.lock().expect("facts lock").len(),
        crate::application::constants::MAX_STUCK_REMINDERS_PER_RUN
    );
    assert_eq!(
        observer.emitted(),
        crate::application::constants::MAX_STUCK_REMINDERS_PER_RUN
    );
}
