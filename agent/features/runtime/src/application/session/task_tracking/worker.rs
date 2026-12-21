use super::*;
use crate::application::constants::{TASK_MERGE_WINDOW, TASK_REQUEST_WINDOW};
use std::time::Duration;
use task::tracking::{Proposal, Reject};
use task::TaskRevisionData;

struct Window {
    capture: TaskCapture,
    generation: u64,
    entries: Vec<Entry>,
    base: TaskRevisionData,
    pending_users: Vec<Entry>,
}

struct Publication {
    window: Window,
    catalog: Vec<Source>,
    decision: Decision,
}

enum Outcome {
    Consumed,
    Rebase,
    Failed(Reason),
    Rejected(Reject),
}

impl Lane {
    /// Acquire/release worker ownership under the enqueue lock. A final receipt
    /// cannot be stranded between observing empty and exiting.
    pub(super) async fn drain(self: Arc<Self>) {
        let mut retried_position = None;
        let mut retried_io = None;
        loop {
            let immediate = {
                let mut state = self.state.lock();
                if state.queue.len() == 0 || state.incomplete || self.closed.is_cancelled() {
                    state.working = false;
                    return;
                }
                std::mem::take(&mut state.urgent)
            };
            if !immediate {
                tokio::select! {
                    _ = self.closed.cancelled() => return,
                    _ = self.wake.notified() => (),
                    _ = tokio::time::sleep(TASK_MERGE_WINDOW) => (),
                }
            }
            // Re-authorize pending inputs against the latest configuration.
            // An unrelated config reload invalidates the request, not its facts.
            let admitted = self.admission();
            let (capture, epoch, position, queue, incoming) = {
                let mut state = self.state.lock();
                let capture = match state.apply_admission(admitted) {
                    Ok(capture) => capture,
                    Err(Reason::Stale) => continue,
                    Err(_) => {
                        state.working = false;
                        return;
                    }
                };
                if capture.stale() {
                    continue;
                }
                // A flush that woke the merge timer is covered by this attempt.
                // A later flush remains pending until this attempt settles.
                state.urgent = false;
                // Compare against all accepted input, including the backlog beyond
                // this batch. Arrivals during spill I/O belong to the next attempt.
                let position = state.position();
                let (queue, incoming) = state.queue.detach();
                (capture, state.queue_epoch, position, queue, incoming)
            };
            // File access never takes the producer lock or runs on the async
            // executor. New arrivals retain their position behind this prefix.
            let prepared = if queue.requires_io(incoming.len()) {
                tokio::task::spawn_blocking(move || queue.prepare(incoming, TASK_BATCH_SIZE)).await
            } else {
                Ok(queue.prepare(incoming, TASK_BATCH_SIZE))
            };
            let window = {
                let mut state = self.state.lock();
                if self.closed.is_cancelled() || state.queue_epoch != epoch {
                    continue;
                }
                let Ok(batch) = prepared else {
                    // A panicked worker, unlike a file error, lost the batch.
                    state.fail_closed();
                    continue;
                };
                let entries = state.queue.restore(batch);
                if capture.stale() || state.incomplete {
                    continue;
                }
                match entries {
                    Ok(entries) => {
                        retried_io = None;
                        let Some(window) = state.window(capture, entries) else {
                            continue;
                        };
                        Some(window)
                    }
                    Err(error) => {
                        log::warn!(target: crate::LOG_TARGET, "Task queue I/O deferred: {}", error.kind());
                        self.analysis
                            .note_rejection(&self.session, Reason::Unavailable);
                        if retried_io == Some(position) && state.position() == position {
                            state.working = false;
                            return;
                        }
                        retried_io = Some(position);
                        None
                    }
                }
            };
            let Some(window) = window else {
                tokio::select! {
                    _ = self.closed.cancelled() => return,
                    _ = tokio::time::sleep(TASK_MERGE_WINDOW) => continue,
                }
            };
            let outcome = tokio::select! {
                biased;
                _ = self.closed.cancelled() => return,
                outcome = self.analyze(window) => outcome,
            };
            let stale = matches!(outcome, Outcome::Rebase | Outcome::Failed(Reason::Stale));
            let delay = match outcome {
                Outcome::Consumed => {
                    retried_position = None;
                    continue;
                }
                Outcome::Rebase | Outcome::Failed(Reason::Stale) => None,
                Outcome::Failed(reason) => {
                    self.analysis.note_rejection(&self.session, reason);
                    log::warn!(target: crate::LOG_TARGET, "Task analysis deferred: {reason:?}");
                    match reason {
                        Reason::Unavailable | Reason::Timeout | Reason::RateLimit => {
                            Some(TASK_REQUEST_WINDOW)
                        }
                        Reason::ConcurrencyLimit => Some(TASK_MERGE_WINDOW),
                        _ => None,
                    }
                }
                Outcome::Rejected(reason) => {
                    self.analysis.note_rejection(
                        &self.session,
                        match reason {
                            Reject::Reference | Reject::Ownership => Reason::InvalidReference,
                            Reject::Evidence | Reject::Protected => Reason::InsufficientEvidence,
                            Reject::Persistence => Reason::Unavailable,
                            _ => Reason::InvalidProposal,
                        },
                    );
                    log::warn!(target: crate::LOG_TARGET, "Task update rejected: {reason:?}");
                    (reason == Reject::Persistence).then_some(Duration::from_secs(1))
                }
            };
            {
                let mut state = self.state.lock();
                // A flush alone can request one retry. Only a changed input
                // position or a successful commit renews that budget.
                let retry = retried_position != Some(position)
                    && (stale || state.urgent || delay.is_some());
                if state.position() == position && !retry {
                    state.working = false;
                    drop(state);
                    if stale {
                        self.analysis.note_rejection(&self.session, Reason::Stale);
                    }
                    return;
                }
                retried_position = Some(position);
            }
            if let Some(delay) = delay {
                tokio::select! {
                    _ = self.closed.cancelled() => return,
                    _ = tokio::time::sleep(delay) => (),
                }
            }
        }
    }

    async fn analyze(self: &Arc<Self>, mut window: Window) -> Outcome {
        if window.capture.wait_for_scoring().await {
            // Re-authorize the unchanged queue after the factory completes or
            // the configuration changes. Only the worker waits, never chat.
            return Outcome::Rebase;
        }
        let snapshot = self.task.tracking_snapshot();
        window.base = snapshot.revision();
        let analyzer = &self.ports.analyzer;
        let measure = |batch: &AnalysisBatch| {
            window.capture.measure(
                &self.analysis,
                analyzer.input_tokens(batch),
                analyzer.scoring_tokens(batch),
            )
        };
        let mut batch = AnalysisBatch::new(
            &snapshot,
            window
                .entries
                .iter()
                .map(|entry| entry.fact.clone())
                .collect(),
        );
        batch.first = window.entries[0].seq;
        let (tokens, candidates) = 'measure: loop {
            batch.through = window.entries.last().expect("nonempty window").seq;
            batch.later_requests = window
                .pending_users
                .iter()
                .filter(|entry| entry.seq > batch.through)
                .map(|entry| entry.fact.source.summary.clone())
                .collect();
            match measure(&batch) {
                Ok(measured) => break measured,
                Err(Reason::ScoringOnly)
                    if batch
                        .facts
                        .iter()
                        .all(|f| f.source.kind != SourceKind::UserRequest) =>
                {
                    // Plain tool reports have no scoring target. Do not invent
                    // a successful model decision or hold up the next user turn.
                    let mut state = self.state.lock();
                    if state.generation != window.generation || window.capture.stale() {
                        return Outcome::Rebase;
                    }
                    state.consume(window.entries.len(), batch.through);
                    return Outcome::Consumed;
                }
                Err(Reason::ScoringOnly)
                    if batch
                        .facts
                        .iter()
                        .filter(|f| f.source.kind == SourceKind::UserRequest)
                        .count()
                        > 1 => {}
                Err(Reason::InputLimit) => (),
                Err(reason) => return Outcome::Failed(reason),
            }
            if window.entries.len() == 1 {
                // Keep the newest context that fits. Missing context cannot
                // authorize a state change, even after a route change.
                batch.later_requests_omitted = true;
                loop {
                    if batch.later_requests.is_empty() {
                        return Outcome::Failed(Reason::InputLimit);
                    }
                    batch
                        .later_requests
                        .drain(..batch.later_requests.len().div_ceil(2));
                    match measure(&batch) {
                        Ok(measured) => break 'measure measured,
                        Err(Reason::InputLimit) => (),
                        Err(reason) => return Outcome::Failed(reason),
                    }
                }
            }
            window.entries.pop();
            batch.facts.pop();
        };
        let incomplete_context = batch.later_requests_omitted;
        let catalog = batch.facts.iter().map(|fact| fact.source.clone()).collect();
        let decision = match self
            .analysis
            .execute(
                window.capture.for_batch(candidates),
                tokens,
                |request| analyzer.analyze(request, batch),
                std::convert::identity,
            )
            .await
        {
            Ok(Decision::Changes(_)) if incomplete_context => {
                return Outcome::Rejected(Reject::Content)
            }
            Ok(decision) => decision,
            Err(reason) => return Outcome::Failed(reason),
        };
        let lane = self.clone();
        let publication = Publication {
            window,
            catalog,
            decision,
        };
        tokio::task::spawn_blocking(move || lane.commit(publication))
            .await
            .unwrap_or(Outcome::Rejected(Reject::Persistence))
    }

    fn commit(&self, publication: Publication) -> Outcome {
        let Publication {
            window,
            catalog,
            decision,
        } = publication;
        let changes = match decision {
            Decision::Rejected(reason) => return Outcome::Failed(reason),
            Decision::NoChange => Vec::new(),
            Decision::Changes(changes) if changes.is_empty() => {
                return Outcome::Rejected(Reject::Content)
            }
            Decision::Changes(changes) => changes,
        };
        let through = window.entries.last().expect("nonempty window").seq;
        let proposal = Proposal {
            base: window.base,
            key: format!("{}:{through}", self.binding),
            changes,
        };
        let persist = &self.ports.checkpoint;
        if self.closed.is_cancelled() || window.capture.stale() {
            return Outcome::Failed(Reason::Stale);
        }
        let candidate = match self.task.prepare_tracking(
            &proposal,
            &catalog,
            chrono::Utc::now().timestamp_millis() as u64,
        ) {
            Ok(candidate) => candidate,
            Err(Reject::Stale) => return Outcome::Rebase,
            Err(other) => return Outcome::Rejected(other),
        };
        let snapshot = candidate.snapshot();
        let consumed: Vec<_> = window
            .entries
            .iter()
            .map(|entry| entry.fact.identity())
            .collect();
        // Encoding and file writes can be slow. Only the final atomic install
        // belongs in the critical section, after rechecking every baseline.
        let install = match persist.stage(&TaskCommit {
            session: &self.session,
            binding: self.binding,
            task_epoch: window.capture.task_epoch(),
            through,
            consumed: &consumed,
            snapshot: &snapshot,
            events: candidate.events(),
        }) {
            Ok(install) => install,
            Err(Reject::Stale) => return Outcome::Rebase,
            Err(reason) => return Outcome::Rejected(reason),
        };
        let events = {
            let _commit = self.commit_gate.lock();
            match window.capture.guarded(|| {
                let mut state = self.state.lock();
                state.observe_cancel();
                if self.closed.is_cancelled()
                    || state.generation != window.generation
                    || state.incomplete
                    || state.through >= through
                {
                    return Err(Reject::Stale);
                }
                // The prefix is reserved here. Later inputs and cancellations
                // belong to the following window. Only this worker can advance
                // the cursor, and close still serializes on the commit gate.
                let epoch = state.queue_epoch;
                drop(state);
                let events = candidate.confirm_after(|_, _| install())?;
                let mut state = self.state.lock();
                if state.queue_epoch == epoch {
                    state.consume(window.entries.len(), through);
                }
                state.through = through;
                Ok(events)
            }) {
                Ok(Ok(events)) => events,
                Ok(Err(Reject::Stale)) => return Outcome::Rebase,
                Ok(Err(other)) => return Outcome::Rejected(other),
                Err(reason) => return Outcome::Failed(reason),
            }
        };
        // Publication can release the last Binding or race a session switch.
        // Both paths take the commit gate again when closing this lane.
        if !events.is_empty() {
            persist.published(&TaskCommit {
                session: &self.session,
                binding: self.binding,
                task_epoch: window.capture.task_epoch(),
                through,
                consumed: &consumed,
                snapshot: &snapshot,
                events: &events,
            });
        }
        Outcome::Consumed
    }
}

impl State {
    fn consume(&mut self, count: usize, through: u64) {
        self.queue.consume(count);
        while self
            .pending_users
            .front()
            .is_some_and(|entry| entry.seq <= through)
        {
            self.pending_users.pop_front();
        }
    }

    fn active(&self, item: &Entry) -> bool {
        !self.cancelled.contains(&item.fact.run)
            && !self
                .cancelled_steps
                .iter()
                .any(|prefix| item.fact.source.event.starts_with(prefix))
    }

    fn window(&mut self, capture: TaskCapture, mut entries: Vec<Entry>) -> Option<Window> {
        self.observe_cancel();
        let cancelled = entries.iter().take_while(|item| !self.active(item)).count();
        if cancelled != 0 {
            self.consume(cancelled, entries[cancelled - 1].seq);
            entries.drain(..cancelled);
        }
        if entries.is_empty() {
            self.urgent = self.queue.len() > 0;
            return None;
        }
        entries.truncate(entries.iter().take_while(|item| self.active(item)).count());
        Some(Window {
            entries,
            capture,
            generation: self.generation,
            pending_users: self
                .pending_users
                .iter()
                .filter(|item| self.active(item))
                .cloned()
                .collect(),
            base: TaskRevisionData::new(0),
        })
    }
}
