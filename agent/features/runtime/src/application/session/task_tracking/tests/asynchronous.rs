use super::*;

#[tokio::test]
async fn collecting_a_burst_defers_spill_until_the_worker_runs() {
    let mut harness = setup();
    let total = 3 * TASK_BATCH_SIZE;
    harness.lane.collect(|| {
        (0..total)
            .map(|index| fact(&format!("receipt-{index}"), false))
            .collect()
    });
    // The current-thread runtime has not yet polled the worker.
    assert!(!harness.lane.state.lock().queue.spilled());
    for start in (0..total).step_by(TASK_BATCH_SIZE) {
        let call = tokio::time::timeout(Duration::from_secs(5), harness.calls.recv())
            .await
            .unwrap()
            .unwrap();
        if start == 0 {
            assert!(harness.lane.state.lock().queue.spilled());
        }
        assert_eq!(call.batch.first, start as u64 + 1);
        assert_eq!(call.batch.facts.len(), TASK_BATCH_SIZE);
        for (offset, received) in call.batch.facts.iter().enumerate() {
            assert_eq!(received.source.event, format!("receipt-{}", start + offset));
        }
        assert!(call.respond.send(Decision::NoChange).is_ok());
    }
    wait_for_commit(&harness.lane, total as u64).await;
}

#[test]
fn blocked_spill_allows_collection_and_cannot_restore_a_revoked_window() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut harness = setup();
        // Occupy the only blocking thread before the worker detaches the file.
        let (entered, ready) = oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let holder = tokio::task::spawn_blocking(move || {
            entered.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        ready.await.unwrap();
        let file = tempfile::tempfile().unwrap();
        harness.lane.state.lock().queue.set_empty_spill(file);
        harness.lane.collect(|| vec![fact("old", true)]);
        tokio::time::timeout(Duration::from_secs(2), async {
            while harness.lane.state.lock().queue.spilled() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("worker did not detach the spill file");
        harness.lane.collect(|| vec![fact("during", false)]);
        harness.lane.flush();
        assert_eq!(harness.lane.state.lock().queue.len(), 2);
        assert!(harness.calls.try_recv().is_err());
        let disabled =
            ConfigSnapshot::new(Config::default()).following_task_policy(&harness.tx.borrow());
        let enabled = config().following_task_policy(&disabled);
        harness.tx.send(disabled).unwrap();
        harness
            .lane
            .collect(|| panic!("disabled input was projected"));
        harness.tx.send(enabled).unwrap();
        harness.lane.collect(|| vec![fact("fresh", true)]);
        assert_eq!(harness.lane.state.lock().queue.len(), 1);
        release.send(()).unwrap();
        holder.await.unwrap();
        let call = tokio::time::timeout(Duration::from_secs(2), harness.calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.batch.facts, [fact("fresh", true)]);
        assert_eq!(call.batch.first, 3);
        assert!(call.respond.send(Decision::NoChange).is_ok());
        wait_for_commit(&harness.lane, 3).await;
        assert_eq!(*harness.checkpoint.saved.lock(), [("one".into(), 3, 0)]);
    });
}

#[tokio::test]
async fn spill_write_failure_preserves_the_prefix_and_new_arrivals_until_recovery() {
    let mut h = setup();
    let file = tempfile::NamedTempFile::new().unwrap();
    let readonly = std::fs::File::open(file.path()).unwrap();
    h.lane.state.lock().queue.set_empty_spill(readonly);
    h.lane.collect(|| vec![fact("first", true)]);
    tokio::time::timeout(Duration::from_secs(2), async {
        while h.analysis.status("one").last_failure.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("queue I/O failure was not reported");
    {
        let mut state = h.lane.state.lock();
        assert_eq!(state.through, 0);
        assert_eq!(state.queue.len(), 1);
        assert!(!state.incomplete);
        state.queue.set_empty_spill(file.reopen().unwrap());
    }
    h.lane.collect(|| vec![fact("second", true)]);
    let call = tokio::time::timeout(Duration::from_secs(3), h.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        call.batch.facts,
        [fact("first", true), fact("second", true)]
    );
    assert!(call.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&h.lane, 2).await;
}

#[tokio::test]
async fn run_end_during_analysis_retries_an_unconsumed_window_only_once() {
    let mut h = setup();
    h.lane.collect(|| vec![fact("head", true)]);
    let first = h.calls.recv().await.unwrap();
    h.lane.flush();
    h.lane.flush();
    assert!(first
        .respond
        .send(Decision::Rejected(Reason::InvalidProposal))
        .is_ok());
    let retry = tokio::time::timeout(Duration::from_secs(2), h.calls.recv())
        .await
        .expect("run end was lost")
        .unwrap();
    assert_eq!(retry.batch.first, 1);
    assert_eq!(retry.batch.facts, [fact("head", true)]);
    h.lane.flush();
    assert!(retry
        .respond
        .send(Decision::Rejected(Reason::InvalidProposal))
        .is_ok());
    wait_for_idle(&h.lane).await;
    assert!(h.calls.try_recv().is_err());
    assert_eq!(h.lane.state.lock().through, 0);
    assert!(h.checkpoint.saved.lock().is_empty());
}

#[tokio::test]
async fn retry_position_keeps_a_terminal_receipt_arriving_during_a_stale_retry() {
    let mut harness = setup();
    harness.checkpoint.stale.store(true, Ordering::Relaxed);
    harness.lane.collect(|| vec![fact("head", true)]);
    for attempt in 0..2 {
        let call = tokio::time::timeout(Duration::from_secs(2), harness.calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.batch.facts, [fact("head", true)]);
        if attempt == 1 {
            harness
                .lane
                .terminal("run1".into(), "call".into(), "job".into(), false, "success");
            harness.lane.flush();
        }
        assert!(call.respond.send(Decision::NoChange).is_ok());
    }
    let next = tokio::time::timeout(Duration::from_secs(2), harness.calls.recv())
        .await
        .expect("the second conflict stranded a new terminal receipt")
        .unwrap();
    assert_eq!(next.batch.first, 1);
    assert_eq!(next.batch.through, 2);
    assert_eq!(next.batch.facts[1].source.event, "terminal:run1:job");
    harness.checkpoint.stale.store(false, Ordering::Relaxed);
    assert!(next.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&harness.lane, 2).await;
    assert_eq!(*harness.checkpoint.saved.lock(), [("one".into(), 2, 0)]);
}

#[tokio::test]
async fn retry_position_does_not_treat_an_existing_backlog_as_new_input() {
    let mut harness = setup();
    harness.lane.collect(|| {
        (0..=TASK_BATCH_SIZE)
            .map(|index| fact(&format!("report-{index}"), false))
            .collect()
    });
    for _ in 0..2 {
        let call = tokio::time::timeout(Duration::from_secs(2), harness.calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.batch.through, TASK_BATCH_SIZE as u64);
        harness.lane.flush();
        assert!(call
            .respond
            .send(Decision::Rejected(Reason::InvalidProposal))
            .is_ok());
    }
    tokio::select! {
        _ = wait_for_idle(&harness.lane) => (),
        _ = harness.calls.recv() => panic!("flush retried an unchanged prefix twice"),
    }
    assert_eq!(harness.lane.state.lock().queue.len(), TASK_BATCH_SIZE + 1);
    assert!(harness.checkpoint.saved.lock().is_empty());
}

#[tokio::test]
async fn repeated_stale_checkpoints_stop_until_the_next_flush() {
    let mut h = setup();
    h.checkpoint.stale.store(true, Ordering::Relaxed);
    h.lane.collect(|| vec![fact("first", true)]);
    for _ in 0..2 {
        let call = tokio::time::timeout(Duration::from_secs(2), h.calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.batch.first, 1);
        assert!(call.respond.send(Decision::NoChange).is_ok());
    }
    wait_for_idle(&h.lane).await;
    assert!(h.calls.try_recv().is_err());
    assert_eq!(h.analysis.status("one").last_failure, Some(Reason::Stale));
    assert_eq!(h.lane.state.lock().through, 0);
    h.checkpoint.stale.store(false, Ordering::Relaxed);
    h.lane.flush();
    let call = tokio::time::timeout(Duration::from_secs(2), h.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.batch.first, 1);
    assert!(call.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&h.lane, 1).await;
}

#[tokio::test]
async fn new_input_and_run_end_do_not_wait_for_checkpoint_install() {
    let mut harness = setup();
    let (entered, wait) = oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    *harness.checkpoint.install_block.lock() = Some((entered, blocked));
    harness.lane.collect(|| vec![fact("head", true)]);
    let first = harness.calls.recv().await.unwrap();
    assert!(first.respond.send(propose("head")).is_ok());
    wait.await.unwrap();
    let lane = harness.lane.clone();
    let enqueue = tokio::task::spawn_blocking(move || {
        lane.collect(|| vec![fact("tail", true)]);
        lane.flush();
        assert_eq!(lane.task.tracking_snapshot().revision().get(), 0);
    });
    let result = tokio::time::timeout(Duration::from_secs(1), enqueue).await;
    assert!(harness.checkpoint.notified.lock().is_empty());
    release.send(()).unwrap();
    result
        .expect("collection waited for the checkpoint writer")
        .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(5), harness.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.batch.first, 2);
    assert_eq!(next.batch.facts, [fact("tail", true)]);
    assert_eq!(next.batch.base.get(), 1);
    assert!(next.respond.send(Decision::NoChange).is_ok());
    wait_for_commit(&harness.lane, 2).await;
    assert_eq!(*harness.checkpoint.notified.lock(), [("one".into(), 1, 1)]);
}
