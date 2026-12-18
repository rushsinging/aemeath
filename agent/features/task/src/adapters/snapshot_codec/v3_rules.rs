//! Task-field rules split out of the snapshot codec: V3 phase/sequence
//! validation and deterministic V2 legacy sequence backfill.

use std::collections::{BTreeMap, BTreeSet};

use crate::domain::{TaskData, TaskStatusData};
use crate::tracking::Phase;

use super::TaskSnapshotCodecError;

/// V3 carries an authoritative phase. It must serialize the same four-state
/// projection as the compatibility `status` field, and legacy snapshots are the
/// only place where `status` may stand in for a missing phase.
pub(super) fn resolve_v3_phase(
    index: usize,
    status: TaskStatusData,
    phase: Phase,
) -> Result<Phase, TaskSnapshotCodecError> {
    let projected = TaskStatusData::from(phase);
    if projected != status {
        return Err(TaskSnapshotCodecError::InvalidTaskPhase {
            message: format!(
                "tasks[{index}] phase {phase:?} projects to {projected:?} but status is {status:?}"
            ),
        });
    }
    Ok(phase)
}

/// V3 requires every persisted task to carry a positive sequence that is unique
/// within its batch.
pub(super) fn validate_v3_sequences(tasks: &[TaskData]) -> Result<(), TaskSnapshotCodecError> {
    let mut seen = std::collections::HashSet::with_capacity(tasks.len());
    for task in tasks {
        if task.seq() == 0 {
            return Err(TaskSnapshotCodecError::InvalidTaskSeq {
                message: format!("task {} has zero sequence", task.id().get()),
            });
        }
        if !seen.insert((task.batch(), task.seq())) {
            return Err(TaskSnapshotCodecError::InvalidTaskSeq {
                message: format!(
                    "task {} duplicates sequence {} in batch {}",
                    task.id().get(),
                    task.seq(),
                    task.batch().get()
                ),
            });
        }
    }
    Ok(())
}

/// V2 backfills could reuse an existing sequence. In task ID order, reserve
/// each positive number for its first owner before filling any gaps.
pub(super) fn assign_missing_legacy_sequences(
    tasks: &mut [TaskData],
) -> Result<(), TaskSnapshotCodecError> {
    let mut used_by_batch = BTreeMap::new();
    for task in tasks.iter_mut() {
        if task.seq() != 0
            && !used_by_batch
                .entry(task.batch())
                .or_insert_with(BTreeSet::new)
                .insert(task.seq())
        {
            task.set_seq_for_restore(0);
        }
    }
    let mut next_by_batch = BTreeMap::new();
    for task in tasks.iter_mut() {
        if task.seq() != 0 {
            continue;
        }
        let used = used_by_batch.entry(task.batch()).or_default();
        let mut candidate = next_by_batch.get(&task.batch()).copied().unwrap_or(1);
        while used.contains(&candidate) {
            candidate =
                candidate
                    .checked_add(1)
                    .ok_or_else(|| TaskSnapshotCodecError::InvalidTaskSeq {
                        message: format!(
                            "batch {} has no available sequence for task {}",
                            task.batch().get(),
                            task.id().get()
                        ),
                    })?;
        }
        task.set_seq_for_restore(candidate);
        used.insert(candidate);
        next_by_batch.insert(task.batch(), candidate);
    }
    Ok(())
}
