use super::{TaskStore, TaskStoreState};
use crate::domain::tracking::{
    PreparedTracking, Proposal, Reject, Source, TrackingEvent, TrackingPublisher,
};

impl TrackingPublisher for TaskStore {
    fn publish(
        &self,
        baseline: &TaskStoreState,
        next: Option<TaskStoreState>,
    ) -> Result<(), Reject> {
        let mut live = self.lock();
        // A restore may install different content at the same revision.
        if *live != *baseline {
            return Err(Reject::Stale);
        }
        if let Some(state) = next {
            *live = state;
        }
        Ok(())
    }

    fn publish_after_save(
        &self,
        baseline: &TaskStoreState,
        next: Option<TaskStoreState>,
        events: &[TrackingEvent],
        save: &mut crate::domain::tracking::SaveTracking<'_>,
    ) -> Result<(), Reject> {
        let mut live = self.lock();
        // A restore may install different content at the same revision.
        if *live != *baseline {
            return Err(Reject::Stale);
        }
        let snapshot = next.as_ref().unwrap_or(baseline).capture_snapshot();
        save(&snapshot, events).map_err(|_| Reject::Persistence)?;
        // Publishing after a successful save is a single infallible assignment.
        if let Some(state) = next {
            *live = state;
        }
        Ok(())
    }
}

impl TaskStore {
    pub(super) fn prepare_proposal(
        &self,
        proposal: &Proposal,
        catalog: &[Source],
        now: u64,
        correction: bool,
    ) -> Result<PreparedTracking<'_>, Reject> {
        let baseline = self.lock().clone();
        let candidate = baseline.propose(proposal, catalog, correction, now)?;
        let (next, events) = match candidate {
            Some(candidate) => (Some(candidate.state), candidate.events),
            None => (None, Vec::new()),
        };
        Ok(PreparedTracking {
            store: self,
            baseline,
            next,
            events,
        })
    }
}
