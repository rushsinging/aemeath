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
        let mut retried_generation = None;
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
            let window = {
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
                let Some(window) = state.window(capture) else {
                    state.working = false;
                    return;
                };
                window
            };
            let generation = window.generation;
            let end = window.entries.last().expect("nonempty window").seq;
            let outcome = tokio::select! {
                biased;
                _ = self.closed.cancelled() => return,
                outcome = self.analyze(window) => outcome,
            };
            let delay = match outcome {
                Outcome::Consumed => {
                    retried_generation = None;
                    continue;
                }
                Outcome::Rebase | Outcome::Failed(Reason::Stale) => continue,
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
            if let Some(delay) = delay.filter(|_| retried_generation != Some(generation)) {
                retried_generation = Some(generation);
                tokio::select! {
                    _ = self.closed.cancelled() => return,
                    _ = tokio::time::sleep(delay) => (),
                }
            } else {
                let mut state = self.state.lock();
                if state.next > end && state.urgent {
                    state.urgent = false;
                    continue;
                }
                state.working = false;
                return;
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
        let Ok(install) = persist.stage(&TaskCommit {
            session: &self.session,
            binding: self.binding,
            through,
            consumed: &consumed,
            snapshot: &snapshot,
            events: candidate.events(),
        }) else {
            return Outcome::Rejected(Reject::Persistence);
        };
        let _commit = self.commit_gate.lock();
        window
            .capture
            .guarded(|| {
                let mut state = self.state.lock();
                state.observe_cancel();
                if self.closed.is_cancelled()
                    || state.generation != window.generation
                    || state.incomplete
                    || state.through >= through
                {
                    return Outcome::Rebase;
                }
                let events = match candidate.confirm_after(|_, _| install()) {
                    Ok(events) => events,
                    Err(Reject::Stale) => return Outcome::Rebase,
                    Err(other) => return Outcome::Rejected(other),
                };
                state.consume(window.entries.len(), through);
                state.through = through;
                drop(state);
                if !events.is_empty() {
                    persist.published(&TaskCommit {
                        session: &self.session,
                        binding: self.binding,
                        through,
                        consumed: &consumed,
                        snapshot: &snapshot,
                        events: &events,
                    });
                }
                Outcome::Consumed
            })
            .unwrap_or_else(Outcome::Failed)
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

    fn window(&mut self, capture: TaskCapture) -> Option<Window> {
        if self.incomplete {
            return None;
        }
        self.observe_cancel();
        loop {
            let Ok(mut entries) = self.queue.prefix(TASK_BATCH_SIZE) else {
                self.fail_closed();
                return None;
            };
            if entries.is_empty() {
                return None;
            }
            let cancelled = entries.iter().take_while(|item| !self.active(item)).count();
            if cancelled != 0 {
                self.consume(cancelled, entries[cancelled - 1].seq);
                continue;
            }
            entries.truncate(entries.iter().take_while(|item| self.active(item)).count());
            self.urgent = false;
            return Some(Window {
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
            });
        }
    }
}
