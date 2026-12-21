//! Bind the session's tracker before restoring its background process ledger.
use super::BackgroundProcessAccessSlot;
use crate::application::client::accessors::SessionRuntime;
use crate::application::session::task_tracking::Binding;
use std::sync::Arc;

pub(super) async fn bind_session(
    shell: &SessionRuntime,
    coordinator: &crate::SessionSwitchCoordinator,
    session_id: String,
    slot: Option<BackgroundProcessAccessSlot>,
    blob: Option<Arc<dyn storage::AtomicBlobPort>>,
) {
    let tracking = coordinator.tracking.get_or_init(|| {
        Binding::new(
            shell.task_analysis.clone(),
            shell.runtime_context_factory.services().task.clone(),
            &session_id,
        )
    });
    let processes = &shell.background_processes;
    processes
        .supervisor()
        .bind_tracking(Arc::downgrade(tracking));
    if let Some(slot) = slot {
        slot.write()
            .unwrap_or_else(|error| error.into_inner())
            .replace(processes.clone());
    }
    let Some(blob) = blob else { return };
    if let Err(error) = processes
        .bind_persistence(blob.clone(), session_id.clone())
        .await
    {
        log::warn!(target: crate::LOG_TARGET, "background process ledger bind failed: {error}");
        return;
    }
    match processes.restore_from_snapshot(&blob, &session_id).await {
        Ok(restored) if restored > 0 => {
            log::info!(target: crate::LOG_TARGET,
                "background process ledger restored: session={session_id} tasks={restored}");
        }
        Ok(_) => {}
        Err(error) => {
            log::warn!(target: crate::LOG_TARGET, "background process ledger restore failed: {error}");
        }
    }
}
