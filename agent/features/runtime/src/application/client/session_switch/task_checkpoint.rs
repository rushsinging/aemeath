//! Task proposals share the active Session generation, including its disk CAS.
//! A lane never owns the coordinator that owns its binding.
use super::SessionSwitchCoordinator;
use crate::application::session::task_analysis::TaskAnalysis;
use crate::application::session::task_tracking::{InstallCheckpoint, TaskCheckpoint, TaskCommit};
use context::session::CanonicalSession;
use share::config::task::TaskMode;
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use task::tracking::Reject;

struct SessionCheckpoint {
    owner: Weak<SessionSwitchCoordinator>,
    watcher: Option<tokio::task::JoinHandle<()>>,
}

impl SessionCheckpoint {
    fn new(owner: &Arc<SessionSwitchCoordinator>) -> Self {
        Self {
            owner: Arc::downgrade(owner),
            watcher: spawn_task_shutdown_watcher(owner),
        }
    }
}

impl Drop for SessionCheckpoint {
    fn drop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
    }
}

/// Observe committed config changes (including coalesced updates preserving
/// the Task shutdown boundary in `task_epoch`) and revoke undelivered notices
/// only after the config commit becomes visible.
fn spawn_task_shutdown_watcher(
    owner: &Arc<SessionSwitchCoordinator>,
) -> Option<tokio::task::JoinHandle<()>> {
    let handle = tokio::runtime::Handle::try_current().ok()?;
    let weak = Arc::downgrade(owner);
    let mut config = owner.config_reader.subscribe_committed();
    Some(handle.spawn(async move {
        loop {
            config.borrow_and_update();
            let Some(owner) = weak.upgrade() else {
                return;
            };
            if let Err(error) = owner.sync_task_shutdown().await {
                log::warn!(target: crate::LOG_TARGET, "Task notice revocation failed: {error}");
            }
            drop(owner);
            if config.changed().await.is_err() {
                return;
            }
        }
    }))
}

impl SessionSwitchCoordinator {
    pub(crate) fn bind_task_checkpoint(self: &Arc<Self>, analysis: TaskAnalysis) -> TaskAnalysis {
        analysis.with_session_checkpoint(Arc::new(SessionCheckpoint::new(self)))
    }

    // The watcher, request builder and checkpoint writer share the same
    // shutdown boundary. Whichever runs first retires the old queue before
    // a re-enabled writer may append a notice. A late watcher is a no-op.
    pub(crate) async fn sync_task_shutdown(&self) -> Result<(), String> {
        if self.committed_config_snapshot().task_epoch()
            == self.task_shutdown_epoch.load(Ordering::Acquire)
            && !self.task_shutdown_on_bind.load(Ordering::Acquire)
        {
            return Ok(());
        }
        let _guard = self.mutation_gate.lock().await;
        self.sync_task_shutdown_locked().await
    }

    pub(super) async fn sync_task_shutdown_locked(&self) -> Result<(), String> {
        let epoch = self.committed_config_snapshot().task_epoch();
        if epoch != self.task_shutdown_epoch.load(Ordering::Acquire)
            || self.task_shutdown_on_bind.load(Ordering::Acquire)
        {
            self.revoke_observed_locked(self.committed_session())
                .await?;
            self.task_shutdown_epoch.store(epoch, Ordering::Release);
            self.task_shutdown_on_bind.store(false, Ordering::Release);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn revoke_observed_task_notices(
        &self,
        observed: Arc<CanonicalSession>,
    ) -> Result<bool, String> {
        let _guard = self.mutation_gate.lock().await;
        self.revoke_observed_locked(observed).await
    }

    async fn revoke_observed_locked(
        &self,
        observed: Arc<CanonicalSession>,
    ) -> Result<bool, String> {
        let before = self.committed_session();
        if before.id != observed.id || before.task_progress.pending.is_empty() {
            return Ok(false);
        }
        // A clear/reset restarts consumption from zero; never treat a new
        // generation that happens to share the same session ID as revocable.
        if before.cleared_after != observed.cleared_after
            || before.task_progress.through < observed.task_progress.through
            || !observed
                .task_progress
                .consumed
                .is_subset(&before.task_progress.consumed)
        {
            return Ok(false);
        }
        let Some(boundary) = observed
            .task_progress
            .pending
            .iter()
            .filter(|notice| {
                // Partial delivery changes the remaining fields, never the
                // identity of the original committed notification.
                before.task_progress.pending.iter().any(|pending| {
                    pending.through == notice.through && pending.revision == notice.revision
                })
            })
            .map(|notice| notice.through)
            .max()
        else {
            return Ok(false);
        };
        let mut progress = before.task_progress.clone();
        progress.pending.retain(|notice| notice.through > boundary);
        progress.acknowledged = progress.acknowledged.max(boundary);
        // An old receipt for the revoked boundary stays idempotent because
        // `acknowledged` now covers it; retained notices are strictly newer.
        progress.validate()?;
        let staged = self
            .context_factory
            .stage_task_checkpoint(&before, None, progress)?;
        let committed = staged.await?;
        *self
            .committed_session
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(committed);
        Ok(true)
    }

    fn schedule_task_notice_revocation(self: &Arc<Self>) {
        self.task_shutdown_on_bind.store(true, Ordering::Release);
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let owner = Arc::clone(self);
        handle.spawn(async move {
            if let Err(error) = owner.sync_task_shutdown().await {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "Task notice revocation failed: {error}"
                );
            }
        });
    }

    /// 将当前 chat 的 SDK 事件通道绑定到会话任务追踪器。追踪器只保留
    /// 弱引用，chat 结束时通道自然关闭。
    pub(crate) fn bind_chat_task_state_sender(
        &self,
        sender: &tokio::sync::mpsc::UnboundedSender<sdk::ChatEvent>,
    ) {
        if let Some(binding) = self.tracking.get() {
            binding.bind_chat_sender(sender);
        }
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
        let Some(owner) = self.owner.upgrade() else {
            return Default::default();
        };
        if owner.committed_config_snapshot().task().mode == TaskMode::Off {
            owner.schedule_task_notice_revocation();
        }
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
        let owner = self.owner.upgrade().ok_or(Reject::Stale)?;
        // Resolve any previous shutdown before preparing the next generation.
        // Build the snapshot and commit plan without reserving the session.
        tokio::runtime::Handle::current()
            .block_on(owner.sync_task_shutdown())
            .map_err(|_| Reject::Persistence)?;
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
        // Reserve in the same order as resume, before any lane or task lock.
        // Even a same-id clear may restart the cursor at zero. Only the exact
        // snapshot used to construct the plan is a valid baseline.
        let guard = owner.mutation_gate.clone().blocking_lock_owned();
        if !Arc::ptr_eq(&before, &owner.committed_session()) {
            return Err(Reject::Stale);
        }
        // The install runs under the lane's commit gate. Dropping the last
        // coordinator there would synchronously close the same lane.
        let committed_session = Arc::clone(&owner.committed_session);
        Ok(Box::new(move || {
            let _guard = guard;
            let committed = tokio::runtime::Handle::current().block_on(staged).map_err(
                |error| {
                    log::warn!(target: crate::LOG_TARGET, "Task checkpoint commit failed: {error}");
                    Reject::Persistence
                },
            )?;
            *committed_session
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(committed);
            Ok(())
        }))
    }

    // The durable pending queue is the notification source. Only its consumer
    // may acknowledge delivery, never the worker that produced the change.
    fn published(&self, commit: &TaskCommit<'_>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        // The blocking worker has released all commit locks. Serialize the
        // binding check and send with clear and resume, including the interval
        // between replacing the Session snapshot and rebinding the tracker.
        let _mutation = owner.mutation_gate.blocking_lock();
        let config = owner.committed_config_snapshot();
        if config.task_epoch() != commit.task_epoch
            || config.task().mode == TaskMode::Off
            || owner.committed_session().id.as_str() != commit.session
        {
            return;
        }
        let Some(binding) = owner.tracking.get() else {
            return;
        };
        binding.publish_task_state(commit);
    }
}
