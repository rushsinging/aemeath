use std::collections::{BTreeMap, HashMap, HashSet};

use super::tracking::{validate_snapshot_tracking, GoalId, Phase, Tracking};
use thiserror::Error;

use super::{
    BatchData, BatchIdData, BatchStatusData, TaskData, TaskIdData, TaskRevisionData,
    TaskStatusData, TaskStoreState,
};

/// A TaskData-owned, typed persistence snapshot. Runtime entities deliberately do
/// not implement serde; conversion is confined to the wire DTOs in this file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSnapshotData {
    tracking: Tracking,
    revision: TaskRevisionData,
    tasks: Vec<TaskData>,
    next_task_id: TaskIdData,
    next_batch_id: BatchIdData,
    current_batch: Option<BatchIdData>,
    batches: Vec<BatchData>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum TaskSnapshotValidationError {
    #[error("zero task ID: {id}")]
    ZeroTaskId { id: TaskIdData },
    #[error("zero batch ID: {id}")]
    ZeroBatchId { id: BatchIdData },
    #[error("duplicate task ID: {id}")]
    DuplicateTaskId { id: TaskIdData },
    #[error("duplicate batch ID: {id}")]
    DuplicateBatchId { id: BatchIdData },
    #[error("persisted deleted task: {id}")]
    PersistedDeletedTask { id: TaskIdData },
    #[error("task {task_id} references missing batch {batch_id}")]
    InvalidBatchReference {
        task_id: TaskIdData,
        batch_id: BatchIdData,
    },
    #[error("task {task_id} references missing dependency {dependency_id}")]
    DanglingDependency {
        task_id: TaskIdData,
        dependency_id: TaskIdData,
    },
    #[error("task {task_id} depends on itself")]
    SelfDependency { task_id: TaskIdData },
    #[error("duplicate dependency {dependency_id} on task {task_id}")]
    DuplicateDependencyReference {
        task_id: TaskIdData,
        dependency_id: TaskIdData,
    },
    #[error("dependency graph contains a cycle")]
    DependencyCycle,
    #[error("cross-batch dependency: {task_id} -> {blocked_by_id}")]
    CrossBatchDependency {
        task_id: TaskIdData,
        blocked_by_id: TaskIdData,
    },
    #[error("multiple active batches: {first}, {second}")]
    MultipleActiveBatches {
        first: BatchIdData,
        second: BatchIdData,
    },
    #[error("invalid current batch: {batch_id}")]
    InvalidCurrentBatch { batch_id: BatchIdData },
    #[error("current batch {current:?} does not match active batch {active}")]
    CurrentBatchMismatch {
        current: Option<BatchIdData>,
        active: BatchIdData,
    },
    #[error("next task ID must exceed every persisted task ID")]
    InvalidNextTaskId,
    #[error("next batch ID must exceed every persisted batch ID")]
    InvalidNextBatchId,
    #[error("invalid timestamps for task {task_id}")]
    InvalidTaskTimestamps { task_id: TaskIdData },
    #[error("invalid tracking state: {reason}")]
    InvalidTracking { reason: String },
}

/// A validated restore candidate produced by the TaskData BC persistence port.
///
/// The type name is public so consumers can name the token that
/// [`crate::domain::TaskPersist::prepare_restore`] returns and
/// [`crate::domain::TaskPersist::commit_restore`] consumes, but it is deliberately
/// opaque: its single field is private, it exposes no accessors, and it
/// implements neither `Clone` nor serde. That keeps the wrapped aggregate state
/// inside the TaskData BC and makes a prepared token single-use — moving it into
/// `commit_restore` is the only way to install it.
pub struct PreparedTaskRestoreData {
    candidate: TaskStoreState,
}

impl std::fmt::Debug for PreparedTaskRestoreData {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let _candidate = &self.candidate;
        formatter.write_str("PreparedTaskRestoreData { .. }")
    }
}

impl PreparedTaskRestoreData {
    pub(crate) fn into_candidate(self) -> TaskStoreState {
        self.candidate
    }

    #[cfg(test)]
    pub(crate) fn candidate(&self) -> &TaskStoreState {
        &self.candidate
    }
}

impl TaskSnapshotData {
    pub(crate) fn from_state(state: &TaskStoreState) -> Self {
        let mut tasks: Vec<_> = state
            .tasks()
            .values()
            .filter(|task| task.status() != TaskStatusData::Deleted)
            .cloned()
            .map(|mut task| {
                task.restore_blocks(Vec::new());
                task
            })
            .collect();
        tasks.sort_unstable_by_key(TaskData::id);
        let mut batches: Vec<_> = state.batches().values().cloned().collect();
        batches.sort_unstable_by_key(BatchData::id);
        let tracking = compatibility_tracking(&state.tracking, &tasks, &batches, state.revision());
        Self {
            tracking,
            revision: state.revision(),
            tasks,
            next_task_id: state.next_task_id_for_snapshot(),
            next_batch_id: state.next_batch_id_for_snapshot(),
            current_batch: state.current_batch(),
            batches,
        }
    }

    pub fn empty() -> Self {
        Self {
            tracking: Tracking::default(),
            revision: TaskRevisionData::new(0),
            tasks: Vec::new(),
            next_task_id: TaskIdData::new(1),
            next_batch_id: BatchIdData::new(1),
            current_batch: None,
            batches: Vec::new(),
        }
    }

    pub(crate) fn from_decoded_parts(
        revision: TaskRevisionData,
        mut tasks: Vec<TaskData>,
        next_task_id: TaskIdData,
        next_batch_id: BatchIdData,
        current_batch: Option<BatchIdData>,
        mut batches: Vec<BatchData>,
    ) -> Self {
        tasks.sort_unstable_by_key(TaskData::id);
        batches.sort_unstable_by_key(BatchData::id);
        let tracking = Tracking::from_legacy_batches(&tasks, &batches, revision);
        Self {
            tracking,
            revision,
            tasks,
            next_task_id,
            next_batch_id,
            current_batch,
            batches,
        }
    }

    pub(crate) fn from_decoded_parts_v3(
        revision: TaskRevisionData,
        mut tasks: Vec<TaskData>,
        next_task_id: TaskIdData,
        next_batch_id: BatchIdData,
        current_batch: Option<BatchIdData>,
        mut batches: Vec<BatchData>,
        tracking: Tracking,
    ) -> Self {
        tasks.sort_unstable_by_key(TaskData::id);
        batches.sort_unstable_by_key(BatchData::id);
        Self {
            tracking,
            revision,
            tasks,
            next_task_id,
            next_batch_id,
            current_batch,
            batches,
        }
    }

    pub fn tracking(&self) -> &Tracking {
        &self.tracking
    }

    pub fn revision(&self) -> TaskRevisionData {
        self.revision
    }
    pub fn tasks(&self) -> &[TaskData] {
        &self.tasks
    }
    pub fn next_task_id(&self) -> TaskIdData {
        self.next_task_id
    }
    pub fn next_batch_id(&self) -> BatchIdData {
        self.next_batch_id
    }
    pub fn current_batch(&self) -> Option<BatchIdData> {
        self.current_batch
    }
    pub fn batches(&self) -> &[BatchData] {
        &self.batches
    }

    /// Validates all aggregate invariants without exposing an installation
    /// capability outside the crate.
    pub fn validate(self) -> Result<(), share::error::DomainError> {
        self.prepare().map(drop)
    }

    /// Validates aggregate invariants and, only after every check succeeds,
    /// builds a crate-private candidate store state. The reverse `blocks` index
    /// is derived from persisted `blocked_by` edges rather than persisted
    /// separately.
    pub(crate) fn prepare(self) -> Result<PreparedTaskRestoreData, share::error::DomainError> {
        let mut task_indexes = HashMap::with_capacity(self.tasks.len());
        for (index, task) in self.tasks.iter().enumerate() {
            let id = task.id();
            if id.get() == 0 {
                return Err(TaskSnapshotValidationError::ZeroTaskId { id }.into());
            }
            if task_indexes.insert(id, index).is_some() {
                return Err(TaskSnapshotValidationError::DuplicateTaskId { id }.into());
            }
        }

        let mut batch_indexes = HashMap::with_capacity(self.batches.len());
        let mut active_batch = None;
        for (index, batch) in self.batches.iter().enumerate() {
            let id = batch.id();
            if id.get() == 0 {
                return Err(TaskSnapshotValidationError::ZeroBatchId { id }.into());
            }
            if batch_indexes.insert(id, index).is_some() {
                return Err(TaskSnapshotValidationError::DuplicateBatchId { id }.into());
            }
            if batch.status() == BatchStatusData::Active {
                if let Some(first) = active_batch {
                    return Err(TaskSnapshotValidationError::MultipleActiveBatches {
                        first,
                        second: id,
                    }
                    .into());
                }
                active_batch = Some(id);
            }
        }

        for task in &self.tasks {
            let id = task.id();
            if task.status() == TaskStatusData::Deleted {
                return Err(TaskSnapshotValidationError::PersistedDeletedTask { id }.into());
            }
            if !batch_indexes.contains_key(&task.batch()) {
                return Err(TaskSnapshotValidationError::InvalidBatchReference {
                    task_id: id,
                    batch_id: task.batch(),
                }
                .into());
            }
            if !valid_task_timestamps(task, self.tracking.task(id).is_some()) {
                return Err(
                    TaskSnapshotValidationError::InvalidTaskTimestamps { task_id: id }.into(),
                );
            }

            let mut dependencies = HashSet::with_capacity(task.blocked_by().len());
            for &dependency_id in task.blocked_by() {
                if dependency_id == id {
                    return Err(TaskSnapshotValidationError::SelfDependency { task_id: id }.into());
                }
                if !dependencies.insert(dependency_id) {
                    return Err(TaskSnapshotValidationError::DuplicateDependencyReference {
                        task_id: id,
                        dependency_id,
                    }
                    .into());
                }
                let Some(&dependency_index) = task_indexes.get(&dependency_id) else {
                    return Err(TaskSnapshotValidationError::DanglingDependency {
                        task_id: id,
                        dependency_id,
                    }
                    .into());
                };
                if self.tasks[dependency_index].batch() != task.batch() {
                    return Err(TaskSnapshotValidationError::CrossBatchDependency {
                        task_id: id,
                        blocked_by_id: dependency_id,
                    }
                    .into());
                }
            }
        }

        if dependency_graph_has_cycle(&self.tasks, &task_indexes) {
            return Err(TaskSnapshotValidationError::DependencyCycle.into());
        }

        if let Some(current) = self.current_batch {
            let Some(&index) = batch_indexes.get(&current) else {
                return Err(
                    TaskSnapshotValidationError::InvalidCurrentBatch { batch_id: current }.into(),
                );
            };
            if self.batches[index].status() != BatchStatusData::Active {
                return Err(
                    TaskSnapshotValidationError::InvalidCurrentBatch { batch_id: current }.into(),
                );
            }
        }
        if let Some(active) = active_batch {
            if self.current_batch != Some(active) {
                return Err(TaskSnapshotValidationError::CurrentBatchMismatch {
                    current: self.current_batch,
                    active,
                }
                .into());
            }
        }

        if self.next_task_id.get() == 0
            || self.tasks.iter().any(|task| task.id() >= self.next_task_id)
        {
            return Err(TaskSnapshotValidationError::InvalidNextTaskId.into());
        }
        if self.next_batch_id.get() == 0
            || self
                .batches
                .iter()
                .any(|batch| batch.id() >= self.next_batch_id)
        {
            return Err(TaskSnapshotValidationError::InvalidNextBatchId.into());
        }
        validate_snapshot_tracking(&self.tracking, &self.tasks, &self.batches, self.revision)
            .map_err(|reason| {
                share::error::DomainError::from(TaskSnapshotValidationError::InvalidTracking {
                    reason,
                })
            })?;

        // All validation is complete. Build the candidate and its derived
        // reverse dependency index without altering persisted timestamps.
        let mut tasks: HashMap<_, _> = self
            .tasks
            .into_iter()
            .map(|task| (task.id(), task))
            .collect();
        let mut reverse: HashMap<TaskIdData, Vec<TaskIdData>> = HashMap::new();
        for task in tasks.values() {
            for &dependency in task.blocked_by() {
                reverse.entry(dependency).or_default().push(task.id());
            }
        }
        for (id, blocks) in reverse {
            tasks
                .get_mut(&id)
                .expect("validated dependency must exist")
                .restore_blocks(blocks);
        }
        let batches = self
            .batches
            .into_iter()
            .map(|batch| (batch.id(), batch))
            .collect();
        let mut candidate = TaskStoreState::from_snapshot(
            tasks,
            batches,
            self.next_task_id,
            self.next_batch_id,
            self.current_batch,
            self.revision,
        );
        candidate.tracking = if self.tracking.legacy {
            Tracking::default()
        } else {
            self.tracking
        };
        Ok(PreparedTaskRestoreData { candidate })
    }
}

/// Resolves the tracking aggregate used for snapshot publication and tracking
/// proposals. Authoritative tracking with goals is kept verbatim; legacy or
/// cleared states synthesize the deterministic per-batch compatibility goals.
/// When a cleared V3 state retained an explicit allocator, compatibility goals
/// are numbered above the retained high-water mark so goal IDs are never reused.
pub(crate) fn compatibility_tracking(
    base: &Tracking,
    tasks: &[TaskData],
    batches: &[BatchData],
    revision: TaskRevisionData,
) -> Tracking {
    if !base.legacy && !base.goals.is_empty() {
        return base.clone();
    }
    let rebuilt = Tracking::from_legacy_batches(tasks, batches, revision);
    if base.legacy || !base.explicit {
        return rebuilt;
    }
    if rebuilt.goals.is_empty() {
        return base.clone();
    }
    renumber_legacy_goals(rebuilt, base.last_goal)
        .map(|mut tracking| {
            tracking.explicit = true;
            tracking.legacy = false;
            tracking
        })
        .unwrap_or_else(|| base.clone())
}

fn renumber_legacy_goals(tracking: Tracking, last_goal: u64) -> Option<Tracking> {
    if last_goal == 0 {
        return Some(tracking);
    }
    let goals: Vec<_> = tracking.goals.into_iter().collect();
    let final_last_goal = last_goal.checked_add(u64::try_from(goals.len()).ok()?)?;
    let mut remap = HashMap::with_capacity(goals.len());
    let mut new_goals = BTreeMap::new();
    for (index, (old_id, mut goal)) in goals.into_iter().enumerate() {
        let offset = u64::try_from(index).ok()?.checked_add(1)?;
        let new_id = GoalId(last_goal.checked_add(offset)?);
        goal.id = new_id;
        new_goals.insert(new_id, goal);
        remap.insert(old_id, new_id);
    }
    let mut tracked_tasks = tracking.tasks;
    for tracked in tracked_tasks.values_mut() {
        if let Some(new_goal) = remap.get(&tracked.goal) {
            tracked.goal = *new_goal;
        }
    }
    Some(Tracking {
        goals: new_goals,
        tasks: tracked_tasks,
        focus: tracking.focus.and_then(|id| remap.get(&id).copied()),
        last_goal: final_last_goal,
        applied: tracking.applied,
        legacy: tracking.legacy,
        explicit: tracking.explicit,
    })
}

fn valid_task_timestamps(task: &TaskData, tracked: bool) -> bool {
    let created = task.created_at();
    let updated = task.updated_at();
    if updated < created
        || task
            .started_at()
            .is_some_and(|started| started < created || started > updated)
        || task
            .completed_at()
            .is_some_and(|completed| completed < created || completed > updated)
        || matches!((task.started_at(), task.completed_at()), (Some(started), Some(completed)) if completed < started)
    {
        return false;
    }
    match task.phase() {
        Phase::Pending => (tracked || task.started_at().is_none()) && task.completed_at().is_none(),
        Phase::Blocked | Phase::Paused | Phase::Cancelled => task.completed_at().is_none(),
        Phase::InProgress => task.started_at().is_some() && task.completed_at().is_none(),
        Phase::Completed => task.started_at().is_some() && task.completed_at().is_some(),
        Phase::Deleted => false,
    }
}

fn dependency_graph_has_cycle(tasks: &[TaskData], indexes: &HashMap<TaskIdData, usize>) -> bool {
    // Kahn's algorithm avoids making validation depth depend on the native
    // stack. Build adjacency by task-slice index so traversal is deterministic
    // and never depends on HashMap iteration order.
    let mut remaining_dependencies = vec![0usize; tasks.len()];
    let mut dependents = vec![Vec::new(); tasks.len()];
    for (task_index, task) in tasks.iter().enumerate() {
        remaining_dependencies[task_index] = task.blocked_by().len();
        for dependency_id in task.blocked_by() {
            dependents[indexes[dependency_id]].push(task_index);
        }
    }

    let mut ready: Vec<usize> = remaining_dependencies
        .iter()
        .enumerate()
        .filter_map(|(index, &count)| (count == 0).then_some(index))
        .collect();
    let mut visited = 0;
    while let Some(index) = ready.pop() {
        visited += 1;
        for &dependent in &dependents[index] {
            remaining_dependencies[dependent] -= 1;
            if remaining_dependencies[dependent] == 0 {
                ready.push(dependent);
            }
        }
    }

    visited != tasks.len()
}

impl From<TaskSnapshotValidationError> for share::error::DomainError {
    fn from(inner: TaskSnapshotValidationError) -> Self {
        let message = inner.to_string();
        share::error::DomainError::invalid("task", message).with_source(std::sync::Arc::new(inner))
    }
}
