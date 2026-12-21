use super::*;
use crate::application::constants::{TASK_MERGE_WINDOW, TASK_REQUEST_WINDOW};
use share::config::{
    domain::snapshot::ConfigSnapshot, task::TaskMode, Config, ModelEntryConfig,
    ProviderModelsConfig,
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use task::tracking::{Change, Operation, Proposal, Reject};
use tokio::sync::{mpsc, oneshot, watch};

struct Call {
    batch: AnalysisBatch,
    respond: oneshot::Sender<Decision>,
}

struct Analyzer(mpsc::UnboundedSender<Call>);

#[async_trait::async_trait]
impl TaskAnalyzer for Analyzer {
    fn input_tokens(&self, batch: &AnalysisBatch) -> u32 {
        10 + batch
            .facts
            .iter()
            .map(|fact| {
                if fact.source.summary.starts_with("wide-") {
                    700
                } else {
                    1
                }
            })
            .sum::<u32>()
            + batch.later_requests.len() as u32
    }
    fn scoring_tokens(&self, batch: &AnalysisBatch) -> Option<u32> {
        (batch
            .facts
            .iter()
            .filter(|f| f.source.kind == SourceKind::UserRequest)
            .count()
            == 1
            && !batch.goals.is_empty())
        .then_some(18)
    }
    async fn analyze(
        &self,
        _: AnalysisRequest,
        batch: AnalysisBatch,
    ) -> Result<AnalysisOutput<Decision>, Reason> {
        let (respond, wait) = oneshot::channel();
        self.0
            .send(Call { batch, respond })
            .map_err(|_| Reason::Unavailable)?;
        Ok(AnalysisOutput {
            value: wait.await.map_err(|_| Reason::Unavailable)?,
            input_tokens: 10,
            output_tokens: 1,
        })
    }
}

type SaveBarrier = (oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);

#[derive(Default)]
struct Checkpoint {
    fail: AtomicBool,
    stale: AtomicBool,
    block: Mutex<Option<SaveBarrier>>,
    install_block: Mutex<Option<SaveBarrier>>,
    staged_dropped: Mutex<Option<oneshot::Sender<()>>>,
    saved: Mutex<Vec<(String, u64, u64)>>,
    notified: Mutex<Vec<(String, u64, u64)>>,
    publication: tokio::sync::Notify,
    on_publish: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    positions: Mutex<std::collections::HashMap<String, (u64, HashSet<String>)>>,
}

fn record(commit: &TaskCommit<'_>) -> (String, u64, u64) {
    (
        commit.session.to_owned(),
        commit.through,
        commit.snapshot.revision().get(),
    )
}

impl TaskCheckpoint for Checkpoint {
    fn position(&self, session: &str) -> (u64, HashSet<String>) {
        self.positions
            .lock()
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    fn stage(&self, commit: &TaskCommit<'_>) -> Result<InstallCheckpoint<'_>, Reject> {
        if self.stale.load(Ordering::Relaxed) {
            return Err(Reject::Stale);
        }
        if let Some((entered, release)) = self.block.lock().take() {
            entered.send(()).unwrap();
            release
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| Reject::Persistence)?;
        }
        let record = record(commit);
        let consumed = commit.consumed.to_vec();
        let dropped = self.staged_dropped.lock().take();
        Ok(Box::new(move || {
            let _signal_on_drop = dropped;
            if let Some((entered, release)) = self.install_block.lock().take() {
                entered.send(()).unwrap();
                release
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|_| Reject::Persistence)?;
            }
            if self.fail.load(Ordering::Relaxed) {
                return Err(Reject::Persistence);
            }
            let mut positions = self.positions.lock();
            let position = positions.entry(record.0.clone()).or_default();
            position.0 = record.1;
            position.1.extend(consumed);
            self.saved.lock().push(record);
            Ok(())
        }))
    }
    fn published(&self, commit: &TaskCommit<'_>) {
        assert!(!commit.events.is_empty());
        self.notified.lock().push(record(commit));
        if let Some(callback) = self.on_publish.lock().take() {
            callback();
        }
        self.publication.notify_one();
    }
}

mod asynchronous;
mod recovery;

#[tokio::test]
async fn checkpoint_lifetime_publication_can_close_the_last_binding() {
    let mut harness = setup();
    let lane = harness.lane.clone();
    let binding = harness.binding;
    let (closed, result) = oneshot::channel();
    *harness.checkpoint.on_publish.lock() = Some(Box::new(move || {
        // Probe first so a regression fails without hanging runtime shutdown.
        if lane.commit_gate.try_lock().is_none() {
            // Return the binding to the test for safe teardown outside the lock.
            let _ = closed.send(Err(binding));
            return;
        }
        drop(binding);
        let _ = closed.send(Ok(lane.closed.is_cancelled()));
    }));
    harness.lane.collect(|| vec![fact("last", true)]);
    let call = harness.calls.recv().await.unwrap();
    assert!(call.respond.send(propose("last")).is_ok());
    let outcome = tokio::time::timeout(Duration::from_secs(5), result)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(outcome, Ok(true)),
        "publication must allow closing the binding after a successful commit"
    );
    assert_eq!(*harness.checkpoint.saved.lock(), [("one".into(), 1, 1)]);
    assert_eq!(*harness.checkpoint.notified.lock(), [("one".into(), 1, 1)]);
}

struct Harness {
    tx: watch::Sender<ConfigSnapshot>,
    analysis: Arc<TaskAnalysis>,
    calls: mpsc::UnboundedReceiver<Call>,
    checkpoint: Arc<Checkpoint>,
    binding: Arc<Binding>,
    lane: Arc<Lane>,
}

fn config() -> ConfigSnapshot {
    model_window(8192)
}

fn model_window(window: usize) -> ConfigSnapshot {
    let mut config = Config::default();
    config.task.mode = TaskMode::Llm;
    config.task.model = Some("analysis/small".into());
    config.models.providers.insert(
        "analysis".into(),
        ProviderModelsConfig {
            base_url: "http://127.0.0.1:9191/v1".into(),
            driver: "openai".into(),
            api_key: "test-only".into(),
            models: vec![ModelEntryConfig {
                id: "small".into(),
                max_tokens: 4096,
                context_window: window,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    ConfigSnapshot::new(config)
}

fn setup() -> Harness {
    let config = config();
    let (tx, rx) = watch::channel(config.clone());
    let (send, calls) = mpsc::unbounded_channel();
    let checkpoint = Arc::new(Checkpoint::default());
    let analysis = Arc::new(
        TaskAnalysis::new(rx, config.scoring().clone(), None)
            .with_tracking(Arc::new(Analyzer(send)), checkpoint.clone()),
    );
    let binding = Binding::new(analysis.clone(), task::wire_task().access(), "one");
    let lane = binding.current("one").unwrap();
    Harness {
        tx,
        analysis,
        calls,
        checkpoint,
        binding,
        lane,
    }
}

fn fact(id: &str, user: bool) -> Fact {
    Fact {
        source: Source {
            event: id.into(),
            kind: if user {
                SourceKind::UserRequest
            } else {
                SourceKind::ModelReport
            },
            summary: id.into(),
        },
        run: "run1".into(),
        execution: None,
        urgent: user,
    }
}

fn add_goal(source: &str) -> Operation {
    Operation {
        source: source.into(),
        change: Change::AddGoal {
            local: 1,
            description: "verify".into(),
            criteria: vec!["passed".into()],
        },
    }
}

fn propose(source: &str) -> Decision {
    Decision::Changes(vec![add_goal(source)])
}

async fn settle() {
    for _ in 0..3 {
        tokio::task::yield_now().await;
        tokio::task::spawn_blocking(|| ()).await.unwrap();
    }
}

async fn wait_for_idle(lane: &Lane) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while lane.state.lock().working {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("task worker did not become idle");
}

// NoChange advances the checkpoint without publishing a task event.
async fn wait_for_commit(lane: &Lane, expected: u64) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while lane.state.lock().through < expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("checkpoint did not advance");
    assert_eq!(lane.state.lock().through, expected);
}

#[tokio::test(start_paused = true)]
async fn coalesces_reads_and_consumes_receipts_once_while_other_sessions_progress() {
    let mut h = setup();
    for i in 0..10 {
        h.lane.collect(|| vec![fact(&format!("read-{i}"), false)]);
    }
    settle().await;
    assert!(h.calls.try_recv().is_err());
    tokio::time::advance(TASK_MERGE_WINDOW).await;
    let first = h.calls.recv().await.unwrap();
    assert_eq!(first.batch.facts.len(), 10);
    for id in ["late-2", "late-1", "late-2", "read-0"] {
        h.lane.collect(|| vec![fact(id, false)]);
    }
    h.lane.flush();
    let second = Binding::new(h.analysis.clone(), task::wire_task().access(), "two");
    second
        .current("two")
        .unwrap()
        .collect(|| vec![fact("other", true)]);
    let other = h.calls.recv().await.unwrap();
    assert_eq!(other.batch.facts[0].source.event, "other");
    assert_eq!(h.analysis.status("one").in_flight, 1);
    assert_eq!(h.analysis.status("two").in_flight, 1);
    assert!(other.respond.send(propose("other")).is_ok());
    tokio::time::timeout(Duration::from_secs(5), h.checkpoint.publication.notified())
        .await
        .expect("second session must publish while the first is still in flight");
    assert_eq!(second.task.revision().get(), 1);
    assert!(first.respond.send(Decision::NoChange).is_ok());
    let tail = h.calls.recv().await.unwrap();
    assert_eq!(
        tail.batch
            .facts
            .iter()
            .map(|f| f.source.event.as_str())
            .collect::<Vec<_>>(),
        ["late-2", "late-1"]
    );
    assert!(tail.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&h.lane, 12).await;
    assert_eq!(
        h.checkpoint.saved.lock().as_slice(),
        [
            ("two".into(), 1, 1),
            ("one".into(), 10, 0),
            ("one".into(), 12, 0)
        ]
    );
    assert_eq!(
        h.checkpoint.notified.lock().as_slice(),
        [("two".into(), 1, 1)]
    );
    h.lane.flush();
    tokio::time::advance(TASK_REQUEST_WINDOW).await;
    assert_eq!(h.analysis.status("one").requests, 2);
}

#[tokio::test(start_paused = true)]
async fn new_user_input_and_external_correction_invalidate_inflight_result() {
    let mut h = setup();
    h.lane.collect(|| vec![fact("old", true)]);
    let first = h.calls.recv().await.unwrap();
    h.lane.collect(|| vec![fact("withdraw", true)]);
    assert!(first.respond.send(propose("old")).is_ok());
    let second = h.calls.recv().await.unwrap();
    assert_eq!(second.batch.facts.len(), 2);
    assert!(h.checkpoint.saved.lock().is_empty());
    let proposal = Proposal {
        key: "manual".into(),
        base: h.lane.task.revision(),
        changes: vec![add_goal("manual")],
    };
    h.lane
        .task
        .prepare_correction(&proposal, &[fact("manual", true).source], 1)
        .unwrap()
        .confirm()
        .unwrap();
    assert!(second.respond.send(propose("old")).is_ok());
    let third = h.calls.recv().await.unwrap();
    assert_eq!(third.batch.goals.len(), 1);
    assert!(third.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&h.lane, 2).await;
    assert_eq!(h.checkpoint.saved.lock().as_slice(), [("one".into(), 2, 1)]);
    assert!(h.checkpoint.notified.lock().is_empty());
}

#[tokio::test(start_paused = true)]
async fn charged_rejection_keeps_unacknowledged_facts_and_reports_failure() {
    let mut h = setup();
    h.lane.collect(|| vec![fact("new", true)]);
    let call = h.calls.recv().await.unwrap();
    assert!(call
        .respond
        .send(Decision::Rejected(Reason::Truncated))
        .is_ok());
    wait_for_idle(&h.lane).await;
    let view = h.analysis.status("one");
    assert_eq!((view.input_tokens, view.output_tokens), (10, 1));
    assert_eq!(view.last_failure, Some(Reason::Truncated));
    assert!(view.last_elapsed_ms.is_some());
    assert_eq!(h.lane.state.lock().through, 0);
    assert!(h.checkpoint.saved.lock().is_empty());
}

#[tokio::test]
async fn scoring_reload_keeps_first_authorized_request_until_ready() {
    let initial = ConfigSnapshot::new(Config::default());
    let (tx, rx) = watch::channel(initial.clone());
    let (send, mut calls) = mpsc::unbounded_channel();
    let (release, wait) = std::sync::mpsc::channel();
    let wait = Mutex::new(wait);
    let analysis = Arc::new(
        TaskAnalysis::new(rx, initial.scoring().clone(), None)
            .with_scoring_factory(move |_| {
                wait.lock().recv_timeout(Duration::from_secs(3)).ok()?;
                Some(Arc::new(systemone::NullScoringAdapter::new()))
            })
            .with_tracking(Arc::new(Analyzer(send)), Arc::new(Checkpoint::default())),
    );
    let binding = Binding::new(analysis.clone(), task::wire_task().access(), "reload");
    let lane = binding.current("reload").unwrap();
    let proposal = Proposal {
        key: "seed".into(),
        base: lane.task.revision(),
        changes: vec![add_goal("seed")],
    };
    lane.task
        .prepare_tracking(&proposal, &[fact("seed", true).source], 1)
        .unwrap()
        .confirm()
        .unwrap();
    let mut config = Config::default();
    config.task.mode = TaskMode::SystemOne;
    config.scoring.enabled = true;
    tx.send(ConfigSnapshot::new(config)).unwrap();
    lane.collect(|| vec![fact("pause", true)]);
    tokio::task::yield_now().await;
    assert_eq!(analysis.status("reload").requests, 0);
    release.send(()).unwrap();
    let call = tokio::time::timeout(Duration::from_secs(2), calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.batch.facts, [fact("pause", true)]);
    assert!(call.respond.send(Decision::NoChange).is_ok());
    assert_eq!(analysis.status("reload").requests, 1);
}

#[tokio::test(start_paused = true)]
async fn scoring_only_skips_reports_and_splits_user_facts_with_lookahead() {
    let mut config = Config::default();
    config.task.mode = TaskMode::SystemOne;
    config.scoring.enabled = true;
    let snapshot = ConfigSnapshot::new(config);
    let (_tx, rx) = watch::channel(snapshot.clone());
    let (send, mut calls) = mpsc::unbounded_channel();
    let checkpoint = Arc::new(Checkpoint::default());
    let analysis = Arc::new(
        TaskAnalysis::new(
            rx,
            snapshot.scoring().clone(),
            Some(Arc::new(systemone::NullScoringAdapter::new())),
        )
        .with_tracking(Arc::new(Analyzer(send)), checkpoint.clone()),
    );
    let binding = Binding::new(analysis.clone(), task::wire_task().access(), "score");
    let lane = binding.current("score").unwrap();
    let proposal = Proposal {
        key: "seed".into(),
        base: lane.task.revision(),
        changes: vec![add_goal("seed")],
    };
    lane.task
        .prepare_tracking(&proposal, &[fact("seed", true).source], 1)
        .unwrap()
        .confirm()
        .unwrap();
    lane.collect(|| vec![fact("report", false)]);
    lane.flush();
    wait_for_idle(&lane).await;
    assert_eq!(lane.state.lock().queue.len(), 0);
    assert_eq!(lane.state.lock().through, 0);
    assert!(checkpoint.saved.lock().is_empty());
    assert_eq!(analysis.status("score").requests, 0);
    lane.collect(|| vec![fact("pause", true), fact("cancel", true)]);
    for (index, name) in ["pause", "cancel"].iter().enumerate() {
        let call = tokio::time::timeout(Duration::from_secs(3), calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.batch.facts.last().unwrap().source.event, *name);
        assert_eq!(call.batch.later_requests.len(), 1 - index);
        assert!(call.respond.send(Decision::NoChange).is_ok());
    }
    wait_for_commit(&lane, 3).await;
    assert_eq!(analysis.status("score").requests, 2);
}

#[tokio::test(start_paused = true)]
async fn failed_save_and_invalid_evidence_do_not_acknowledge_or_publish() {
    let mut h = setup();
    h.lane.collect(|| vec![fact("request", true)]);
    let first = h.calls.recv().await.unwrap();
    assert!(first.respond.send(propose("invented")).is_ok());
    // Flush only after the rejected generation has stopped draining.
    wait_for_idle(&h.lane).await;
    assert_eq!(h.lane.state.lock().through, 0);
    h.checkpoint.fail.store(true, Ordering::Relaxed);
    h.lane.flush();
    let retry = h.calls.recv().await.unwrap();
    assert!(retry.respond.send(propose("request")).is_ok());
    // The next attempt is scheduled only after the failed install.
    let success = tokio::time::timeout(Duration::from_secs(5), h.calls.recv())
        .await
        .expect("failed persistence must schedule one retry")
        .unwrap();
    assert_eq!(h.lane.task.revision().get(), 0);
    assert!(h.checkpoint.saved.lock().is_empty());
    assert!(h.checkpoint.notified.lock().is_empty());
    h.checkpoint.fail.store(false, Ordering::Relaxed);
    assert!(success.respond.send(propose("request")).is_ok());
    tokio::time::timeout(Duration::from_secs(5), h.checkpoint.publication.notified())
        .await
        .expect("successful retry must publish");
    assert_eq!(h.lane.task.revision().get(), 1);
    assert_eq!(h.checkpoint.saved.lock().as_slice(), [("one".into(), 1, 1)]);
    assert_eq!(*h.checkpoint.saved.lock(), *h.checkpoint.notified.lock());
}

#[tokio::test(start_paused = true)]
async fn successful_task_reset_replaces_the_lane_before_any_late_commit() {
    let mut h = setup();
    h.lane.collect(|| vec![fact("old", true)]);
    let first = h.calls.recv().await.unwrap();
    h.binding.rebind("one");
    let next = h.binding.current("one").unwrap();
    assert_ne!(next.binding, h.lane.binding);
    let _ = first.respond.send(propose("old"));
    h.lane.collect(|| panic!("reset lane captured input"));
    settle().await;
    assert!(h.checkpoint.saved.lock().is_empty());
    next.collect(|| vec![fact("after", true)]);
    let fresh = h.calls.recv().await.unwrap();
    assert_eq!(fresh.batch.facts, [fact("after", true)]);
    assert!(fresh.respond.send(propose("after")).is_ok());
    // Other blocking-pool jobs can finish before the actual checkpoint.
    // Wait for the publication itself, including when it already happened.
    tokio::time::timeout(Duration::from_secs(5), h.checkpoint.publication.notified())
        .await
        .expect("new lane did not publish its checkpoint");
    assert_eq!(
        h.checkpoint.notified.lock().as_slice(),
        [("one".into(), 1, 1)]
    );
}

#[tokio::test(start_paused = true)]
async fn clear_switch_shutdown_and_cancel_fence_late_responses() {
    let mut h = setup();
    for target in ["one", "two", "one"] {
        let lane = h
            .binding
            .current("one")
            .or_else(|| h.binding.current("two"))
            .unwrap();
        lane.collect(|| vec![fact("old", true)]);
        let first = h.calls.recv().await.unwrap();
        h.binding.rebind(target);
        let _ = first.respond.send(propose("old"));
        lane.collect(|| panic!("closed lane collected"));
        settle().await;
        assert!(h.checkpoint.saved.lock().is_empty());
    }
    let current = h.binding.current("one").unwrap();
    current.collect(|| vec![fact("cancel", true)]);
    let cancelled = h.calls.recv().await.unwrap();
    current.cancel("run1".into());
    let _ = cancelled.respond.send(propose("cancel"));
    settle().await;
    assert_eq!(current.task.revision().get(), 0);
    current.collect(|| {
        vec![Fact {
            run: "run2".into(),
            ..fact("next", true)
        }]
    });
    let last = h.calls.recv().await.unwrap();
    assert_eq!(last.batch.facts.len(), 1);
    drop(h.binding);
    let _ = last.respond.send(propose("next"));
    settle().await;
    assert!(h.checkpoint.saved.lock().is_empty());
}

#[tokio::test(start_paused = true)]
async fn stale_denial_cannot_discard_newly_authorized_corrections() {
    for worker in [false, true] {
        let mut harness = setup();
        if worker {
            harness.lane.collect(|| vec![fact("queued", true)]);
        }
        let disabled =
            ConfigSnapshot::new(Config::default()).following_task_policy(&harness.tx.borrow());
        let enabled = config().following_task_policy(&disabled);
        harness.tx.send(disabled).unwrap();
        let tx = harness.tx.clone();
        let lane = harness.lane.clone();
        *harness.lane.after_denial.lock() = Some(Box::new(move || {
            tx.send(enabled).unwrap();
            lane.collect(|| vec![fact("correction", true)]);
        }));
        if !worker {
            harness
                .lane
                .collect(|| panic!("disabled input must not be projected"));
        }
        let call = tokio::time::timeout(Duration::from_secs(2), harness.calls.recv())
            .await
            .expect("fresh correction must still be scheduled")
            .unwrap();
        assert_eq!(call.batch.facts, [fact("correction", true)]);
        assert!(call.respond.send(Decision::NoChange).is_ok());
    }
}

#[tokio::test(start_paused = true)]
async fn disabled_window_is_never_replayed_and_timeout_does_not_consume() {
    let mut h = setup();
    h.lane.collect(|| vec![fact("before", true)]);
    let first = h.calls.recv().await.unwrap();
    h.tx.send(ConfigSnapshot::new(Config::default())).unwrap();
    h.lane
        .collect(|| panic!("off must not project any content"));
    h.tx.send(config()).unwrap();
    h.lane.collect(|| vec![fact("after", true)]);
    let _ = first.respond.send(propose("before"));
    let last = h.calls.recv().await.unwrap();
    assert_eq!(last.batch.facts, [fact("after", true)]);
    h.lane.flush();
    tokio::time::advance(Duration::from_secs(11)).await;
    settle().await;
    assert!(last.respond.send(propose("after")).is_err());
    assert_eq!(h.analysis.status("one").reason, Reason::Timeout);
    assert!(h.checkpoint.saved.lock().is_empty());
    assert_eq!(h.lane.state.lock().queue.len(), 1);
    h.lane.collect(|| vec![fact("withdraw", true)]);
    assert!(h.calls.try_recv().is_err());
    tokio::time::advance(TASK_REQUEST_WINDOW).await;
    let retry = h.calls.recv().await.unwrap();
    assert_eq!(
        retry.batch.facts,
        [fact("after", true), fact("withdraw", true)]
    );
    tokio::time::advance(Duration::from_secs(11)).await;
    settle().await;
    assert!(retry.respond.send(propose("after")).is_err());
    tokio::time::advance(TASK_REQUEST_WINDOW).await;
    let correction_retry = tokio::time::timeout(Duration::from_secs(2), h.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        correction_retry.batch.facts,
        [fact("after", true), fact("withdraw", true)]
    );
    assert!(correction_retry.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&h.lane, 3).await;
    assert!(h.checkpoint.notified.lock().is_empty());
}

#[tokio::test(start_paused = true)]
async fn equivalent_refresh_during_projection_does_not_drop_a_correction() {
    let mut h = setup();
    h.lane.collect(|| {
        h.tx.send(config()).unwrap();
        vec![fact("withdraw", true)]
    });
    assert_eq!(h.lane.state.lock().queue.len(), 1);
    let call = h.calls.recv().await.unwrap();
    assert_eq!(call.batch.facts, [fact("withdraw", true)]);
    assert!(call.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&h.lane, 1).await;
    h.lane.collect(|| {
        h.tx.send(ConfigSnapshot::new(Config::default())).unwrap();
        vec![fact("disabled", true)]
    });
    assert_eq!(h.lane.state.lock().queue.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn coalesced_disable_and_reenable_starts_a_new_tracking_window() {
    use config::ports::ConfigReader;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    let enabled = r#"{
        "task":{"mode":"llm","model":"analysis/small"},
        "models":{"providers":{"analysis":{
            "baseUrl":"http://127.0.0.1:9191/v1","driver":"openai","apiKey":"test-only",
            "models":[{"id":"small","name":"Small","maxTokens":4096,"contextWindow":8192}]
        }}}
    }"#;
    std::fs::write(&path, enabled).unwrap();
    let service = config::ConfigAppService::with_global_path(None, path.clone());
    service.load().await.unwrap();
    let initial = service.committed_snapshot();
    std::fs::write(&path, r#"{"task":{"mode":"off"}}"#).unwrap();
    service.refresh_if_sources_changed().await.unwrap();
    let off = service.committed_snapshot();
    assert_eq!(off.task().mode, TaskMode::Off);
    std::fs::write(&path, enabled).unwrap();
    service.refresh_if_sources_changed().await.unwrap();
    let on = service.committed_snapshot();
    assert_eq!(on.task().mode, TaskMode::Llm);
    let mut harness = setup();
    harness.tx.send(initial).unwrap();
    harness.lane.collect(|| vec![fact("old", true)]);
    assert_eq!(harness.lane.state.lock().queue.len(), 1);
    harness.lane.collect(|| {
        harness.tx.send(off).unwrap();
        harness.tx.send(on).unwrap();
        vec![fact("during", true)]
    });
    harness.lane.collect(|| vec![fact("new", true)]);
    let call = tokio::time::timeout(Duration::from_secs(2), harness.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.batch.facts, [fact("new", true)]);
    assert!(call.respond.send(Decision::NoChange).is_ok());
}

#[tokio::test(start_paused = true)]
async fn refresh_preserves_facts_but_fences_the_previous_proposal() {
    let mut h = setup();
    h.lane.collect(|| vec![fact("old", true)]);
    let old = h.calls.recv().await.unwrap();
    h.tx.send(config()).unwrap();
    h.lane.collect(|| vec![fact("receipt", false)]);
    let _ = old.respond.send(propose("old"));
    let next = h.calls.recv().await.unwrap();
    assert_eq!(
        next.batch.facts,
        [fact("old", true), fact("receipt", false)]
    );
    assert!(h.checkpoint.saved.lock().is_empty());
    assert!(next.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&h.lane, 2).await;
    assert_eq!(h.lane.task.revision().get(), 0);
}

#[tokio::test(start_paused = true)]
async fn later_user_context_survives_count_and_actual_model_token_splits() {
    for wide in [false, true] {
        let mut h = setup();
        let count = if wide {
            h.tx.send(model_window(1280)).unwrap();
            1
        } else {
            TASK_BATCH_SIZE
        };
        let old = if wide { "wide-old" } else { "old" };
        h.lane.collect(|| {
            let mut facts = vec![fact(old, true)];
            facts.extend((1..count).map(|i| fact(&format!("read{i}"), false)));
            facts
        });
        let first = h.calls.recv().await.unwrap();
        h.lane
            .collect(|| vec![fact("wide-withdraw", true), fact("then", true)]);
        assert!(first.respond.send(propose(old)).is_ok());
        let fresh = h.calls.recv().await.unwrap();
        assert!(h.checkpoint.saved.lock().is_empty());
        assert_eq!(fresh.batch.first, 1);
        assert_eq!(fresh.batch.through, count as u64);
        assert_eq!(fresh.batch.later_requests, ["wide-withdraw", "then"]);
        assert!(fresh.respond.send(Decision::NoChange).is_ok());
        let tail = h.calls.recv().await.unwrap();
        assert_eq!(tail.batch.first, count as u64 + 1);
        assert_eq!(
            tail.batch.facts,
            [fact("wide-withdraw", true), fact("then", true)]
        );
        assert!(tail.batch.later_requests.is_empty());
        assert!(tail.respond.send(Decision::NoChange).is_ok());
        wait_for_commit(&h.lane, count as u64 + 2).await;
        assert!(h.checkpoint.notified.lock().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn oversized_lookahead_can_only_acknowledge_an_explicit_no_change() {
    let mut h = setup();
    h.tx.send(model_window(967)).unwrap();
    h.lane.collect(|| {
        vec![
            fact("wide-old", true),
            fact("withdraw", true),
            fact("other", true),
        ]
    });
    let initial = tokio::time::timeout(Duration::from_secs(2), h.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(initial.batch.later_requests_omitted);
    assert!(initial.respond.send(propose("wide-old")).is_ok());
    wait_for_idle(&h.lane).await;
    assert!(h.checkpoint.saved.lock().is_empty());
    assert_eq!(h.lane.state.lock().queue.len(), 3);
    h.lane.flush();
    let retry = h.calls.recv().await.unwrap();
    assert!(retry.respond.send(Decision::NoChange).is_ok());
    let next = h.calls.recv().await.unwrap();
    assert_eq!(
        next.batch.facts,
        [fact("withdraw", true), fact("other", true)]
    );
    assert!(!next.batch.later_requests_omitted);
    assert!(next.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&h.lane, 3).await;
    assert!(h.checkpoint.notified.lock().is_empty());
}

#[tokio::test]
async fn config_session_and_shutdown_fence_a_checkpoint_during_staging() {
    for action in ["disable", "switch", "shutdown"] {
        let mut h = setup();
        let (signal, dropped) = oneshot::channel();
        *h.checkpoint.staged_dropped.lock() = Some(signal);
        let (entered, wait) = oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        *h.checkpoint.block.lock() = Some((entered, blocked));
        h.lane.collect(|| vec![fact("before", true)]);
        assert!(h
            .calls
            .recv()
            .await
            .unwrap()
            .respond
            .send(propose("before"))
            .is_ok());
        wait.await.unwrap();
        let tx = h.tx.clone();
        let binding = h.binding.clone();
        let change = tokio::task::spawn_blocking(move || match action {
            "switch" => binding.rebind("two"),
            "shutdown" => binding.suspend(),
            _ => tx.send(ConfigSnapshot::new(Config::default())).unwrap(),
        });
        tokio::time::timeout(Duration::from_secs(2), change)
            .await
            .unwrap()
            .unwrap();
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), dropped)
            .await
            .expect("staged install still pending")
            .expect_err("sender is dropped with the staged install");
        assert!(h.checkpoint.saved.lock().is_empty());
        assert!(h.checkpoint.notified.lock().is_empty());
        assert_eq!(h.lane.task.revision().get(), 0);
    }
}

#[tokio::test]
async fn blocked_checkpoint_does_not_block_collection_or_run_end() {
    let mut h = setup();
    let (entered, wait) = oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    *h.checkpoint.block.lock() = Some((entered, blocked));
    h.lane.collect(|| vec![fact("head", true)]);
    assert!(h
        .calls
        .recv()
        .await
        .unwrap()
        .respond
        .send(propose("head"))
        .is_ok());
    wait.await.unwrap();
    let lane = h.lane.clone();
    let enqueue = tokio::task::spawn_blocking(move || {
        lane.collect(|| vec![fact("tail", false)]);
        lane.flush();
    });
    tokio::time::timeout(Duration::from_secs(2), enqueue)
        .await
        .unwrap()
        .unwrap();
    assert!(h.checkpoint.notified.lock().is_empty());
    release.send(()).unwrap();
    let tail = h.calls.recv().await.unwrap();
    assert_eq!(tail.batch.facts, [fact("tail", false)]);
    assert_eq!(tail.batch.base.get(), 1);
    assert!(tail.respond.send(Decision::NoChange).is_ok());
}

#[tokio::test(start_paused = true)]
async fn cancellation_before_finalize_discards_only_that_step_and_duplicate_exits() {
    let mut h = setup();
    let cancel = CancellationToken::new();
    h.lane.step_started("run1", "1", cancel.clone());
    let source = "run:run1:step:1:user:0:0";
    h.lane.collect(|| vec![fact(source, true)]);
    let stale = h.calls.recv().await.unwrap();
    cancel.cancel();
    h.lane
        .collect(|| vec![fact("run:run1:step:10:user:0:0", true)]);
    h.lane
        .terminal("run1".into(), "call".into(), "job".into(), true, "success");
    h.lane.collect(|| {
        vec![Fact {
            execution: Some("call".into()),
            ..fact("receipt", false)
        }]
    });
    assert!(stale.respond.send(propose(source)).is_ok());
    let tail = h.calls.recv().await.unwrap();
    assert_eq!(tail.batch.first, 2);
    assert_eq!(tail.batch.facts.len(), 2);
    assert_eq!(tail.batch.facts[1].source.kind, SourceKind::AgentExited);
    assert!(tail.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&h.lane, 3).await;
    assert_eq!(h.checkpoint.saved.lock().as_slice(), [("one".into(), 3, 0)]);
}
