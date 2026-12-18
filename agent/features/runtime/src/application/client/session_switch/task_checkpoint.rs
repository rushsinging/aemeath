//! Task proposals share the active Session generation, including its disk CAS.
//! A lane never owns the coordinator that owns its binding.
use super::SessionSwitchCoordinator;
use crate::application::session::task_analysis::TaskAnalysis;
use crate::application::session::task_tracking::{InstallCheckpoint, TaskCheckpoint, TaskCommit};
use std::collections::HashSet;
use std::sync::{Arc, Weak};
use task::tracking::Reject;

struct SessionCheckpoint(Weak<SessionSwitchCoordinator>);

impl SessionSwitchCoordinator {
    pub(crate) fn bind_task_checkpoint(self: &Arc<Self>, analysis: TaskAnalysis) -> TaskAnalysis {
        analysis.with_session_checkpoint(Arc::new(SessionCheckpoint(Arc::downgrade(self))))
    }

    /// Acknowledge a delivered prefix of this exact generation. A late callback
    /// after clear or a session switch cannot acknowledge a newer notice.
    pub async fn acknowledge_task_notices(
        &self,
        delivered: &Arc<context::session::CanonicalSession>,
        through: u64,
    ) -> Result<bool, String> {
        let _guard = self.mutation_gate.lock().await;
        let before = self.committed_session();
        // A → B → A can restore identical IDs and revisions, but never the
        // same published Arc. The consumer keeps the generation it delivered.
        if !Arc::ptr_eq(&before, delivered) {
            return Err("stale task notification generation".into());
        }
        let mut progress = before.task_progress.clone();
        if !progress.acknowledge(through)? {
            return Ok(false);
        }
        let committed = self
            .context_factory
            .stage_task_checkpoint(&before, None, progress)?
            .await?;
        *self
            .committed_session
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(committed);
        Ok(true)
    }
}

impl TaskCheckpoint for SessionCheckpoint {
    fn position(&self, session: &str) -> (u64, HashSet<String>) {
        let Some(owner) = self.0.upgrade() else {
            return Default::default();
        };
        let current = owner.committed_session();
        if current.id != session {
            return Default::default();
        }
        let progress = &current.task_progress;
        (
            progress.through,
            progress.consumed.iter().cloned().collect(),
        )
    }

    fn stage(&self, commit: &TaskCommit<'_>) -> Result<InstallCheckpoint<'_>, Reject> {
        let owner = self.0.upgrade().ok_or(Reject::Stale)?;
        // Called on the dedicated blocking worker. Reserve the Session before
        // taking any lane, config or TaskStore lock, as in resume and append.
        let guard = owner.mutation_gate.clone().blocking_lock_owned();
        let before = owner.committed_session();
        if before.id != commit.session || before.task_progress.through >= commit.through {
            return Err(Reject::Stale);
        }
        let mut progress = before.task_progress.clone();
        progress
            .record(
                commit.through,
                commit.consumed,
                commit.snapshot.revision().get(),
                commit.events,
            )
            .map_err(|_| Reject::Stale)?;
        let staged = owner
            .context_factory
            .stage_task_checkpoint(&before, Some(commit.snapshot), progress)
            .map_err(|_| Reject::Persistence)?;
        Ok(Box::new(move || {
            let _guard = guard;
            let committed = tokio::runtime::Handle::current().block_on(staged).map_err(
                |error| {
                    log::warn!(target: crate::LOG_TARGET, "Task checkpoint commit failed: {error}");
                    Reject::Persistence
                },
            )?;
            *owner
                .committed_session
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(committed);
            Ok(())
        }))
    }

    // The durable pending queue is the notification source. Only its consumer
    // may acknowledge delivery, never the worker that produced the change.
    fn published(&self, _commit: &TaskCommit<'_>) {}
}
