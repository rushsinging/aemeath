pub(crate) use super::constants::{READY_LIMIT, RECENT_LIMIT};
use super::tracking::{GoalId, GoalStatus};
use super::{
    detect_batch_all_completed, detect_interrupted_batch, detect_stale_batches, BatchData,
    BatchIdData, InterruptedBatchInfoData, StaleBatchInfoData, TaskData, TaskIdData,
    TaskPriorityData, TaskStatusData, TaskStoreState, TaskViewData,
};
use std::collections::HashMap;

/// Counts grouped by the closed TaskData priority vocabulary.
///
/// A fixed-field value keeps iteration and serialization deterministic and does
/// not expose the store's hash-based representation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskPriorityStatsData {
    pub low: usize,
    pub normal: usize,
    pub high: usize,
    pub urgent: usize,
}

impl TaskPriorityStatsData {
    fn increment(&mut self, priority: TaskPriorityData) {
        let count = match priority {
            TaskPriorityData::Low => &mut self.low,
            TaskPriorityData::Normal => &mut self.normal,
            TaskPriorityData::High => &mut self.high,
            TaskPriorityData::Urgent => &mut self.urgent,
        };
        *count += 1;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TaskMembershipData {
    goal_id: Option<GoalId>,
    goal_status: Option<GoalStatus>,
    counts_toward_progress: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskBatchSnapshotData {
    batch: BatchData,
    stats: TaskStoreStatsData,
    tasks: Vec<TaskData>,
    memberships: Vec<TaskMembershipData>,
    goals: Vec<(GoalId, GoalStatus)>,
}

impl TaskBatchSnapshotData {
    pub fn batch(&self) -> &BatchData {
        &self.batch
    }

    pub const fn stats(&self) -> TaskStoreStatsData {
        self.stats
    }

    pub fn tasks(&self) -> &[TaskData] {
        &self.tasks
    }

    /// Goals that own records in this batch, in ascending goal-ID order.
    pub fn goals(&self) -> Vec<(GoalId, GoalStatus)> {
        self.goals.clone()
    }

    /// Records counted toward this batch's progress totals.
    pub const fn progress_total(&self) -> usize {
        self.stats.total
    }

    /// All live records kept in this batch, including historical members that
    /// no longer count toward progress.
    pub fn record_total(&self) -> usize {
        self.tasks.len()
    }

    /// Live records kept for history but excluded from progress totals.
    pub fn excluded_total(&self) -> usize {
        self.tasks.len().saturating_sub(self.stats.total)
    }

    /// Consistent read-only views of all live records, ordered by typed ID.
    pub fn task_views(&self) -> Vec<TaskViewData> {
        let seq_by_id = self.seq_by_id();
        (0..self.tasks.len())
            .map(|index| self.view_at(index, &seq_by_id))
            .collect()
    }

    /// Read-only view of one live record in this batch.
    pub fn task_view(&self, id: TaskIdData) -> Option<TaskViewData> {
        let index = self.tasks.iter().position(|task| task.id() == id)?;
        let seq_by_id = self.seq_by_id();
        Some(self.view_at(index, &seq_by_id))
    }

    fn seq_by_id(&self) -> HashMap<TaskIdData, String> {
        self.tasks
            .iter()
            .filter(|task| task.is_blocking_prerequisite())
            .map(|task| (task.id(), task.seq().to_string()))
            .collect()
    }

    fn view_at(&self, index: usize, seq_by_id: &HashMap<TaskIdData, String>) -> TaskViewData {
        let task = &self.tasks[index];
        let membership = self.memberships[index];
        let blocked_by = task
            .blocked_by()
            .iter()
            .filter_map(|id| seq_by_id.get(id).cloned())
            .collect();
        TaskViewData::from_task_with_membership(
            task,
            blocked_by,
            membership.goal_id.map(|id| id.0),
            membership.goal_status.map(GoalStatus::as_str),
            membership.counts_toward_progress,
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskStoreStatsData {
    pub total: usize,
    pub pending: usize,
    pub blocked: usize,
    pub paused: usize,
    pub in_progress: usize,
    pub completed: usize,
    pub deleted: usize,
    /// Priority counts include live Tasks only.
    pub by_priority: TaskPriorityStatsData,
}

impl TaskStoreStatsData {
    /// 从单个 task 计数（读模型构造用）。
    fn increment(&mut self, task: &TaskData) {
        use super::tracking::Phase;
        match task.phase() {
            Phase::Cancelled => return,
            Phase::Pending => self.pending += 1,
            Phase::Paused => self.paused += 1,
            Phase::Blocked => self.blocked += 1,
            Phase::InProgress => self.in_progress += 1,
            Phase::Completed => self.completed += 1,
            Phase::Deleted => {
                self.total += 1;
                self.deleted += 1;
                return;
            }
        }
        self.total += 1;
        self.by_priority.increment(task.priority());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProgressItemData {
    pub id: TaskIdData,
    pub seq: u64,
    pub subject: String,
    pub status: TaskStatusData,
    pub completed_at: Option<u64>,
}

impl From<&TaskData> for TaskProgressItemData {
    fn from(task: &TaskData) -> Self {
        Self {
            id: task.id(),
            seq: task.seq(),
            subject: task.subject().to_owned(),
            status: task.status(),
            completed_at: task.completed_at(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProgressSnapshotData {
    pub task_list_id: BatchIdData,
    pub summary: Option<String>,
    pub task_list_status: super::BatchStatusData,
    pub updated: TaskProgressItemData,
    pub recently_completed: Vec<TaskProgressItemData>,
    pub in_progress: Vec<TaskProgressItemData>,
    pub ready: Vec<TaskProgressItemData>,
    pub ready_omitted: usize,
    pub blocked_count: usize,
    pub auto_closed: bool,
    pub auto_reopened: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskLifecycleSnapshotData {
    pub current_batch: Option<BatchIdData>,
    pub stale_after_silence_turns: u64,
    pub all_completed: Option<BatchIdData>,
    pub interrupted: Option<InterruptedBatchInfoData>,
    pub stale_batches: Vec<StaleBatchInfoData>,
}

// A user's explicit goal completion can leave unfinished members intact.
// Keep their recorded phases available to queries without treating them as
// outstanding work or inventing task-level completion evidence.
fn task_membership(tracking: &super::tracking::Tracking, task: &TaskData) -> TaskMembershipData {
    use super::tracking::Phase;
    let entry = tracking.task(task.id());
    let goal_id = entry.map(|entry| entry.goal);
    let goal_status = goal_id
        .and_then(|id| tracking.goal(id))
        .map(|goal| goal.status);
    let counts_toward_progress = task.phase() != Phase::Cancelled
        && entry.is_none_or(|entry| {
            entry.merged_into.is_none()
                && tracking
                    .goal(entry.goal)
                    .is_some_and(|goal| match goal.status {
                        GoalStatus::Cancelled => false,
                        GoalStatus::Completed => task.phase() == Phase::Completed,
                        GoalStatus::Active | GoalStatus::Paused => true,
                    })
        });
    TaskMembershipData {
        goal_id,
        goal_status,
        counts_toward_progress,
    }
}

fn counts_toward_progress(tracking: &super::tracking::Tracking, task: &TaskData) -> bool {
    task_membership(tracking, task).counts_toward_progress
}

impl super::TaskSnapshotData {
    /// Projects work from a single revision. Keep explicit cancellations visible
    /// as outcomes, but never surface residual pending work from terminal goals.
    pub fn progress_items(&self, batch: BatchIdData) -> impl Iterator<Item = &TaskData> {
        self.tasks().iter().filter(move |task| {
            task.batch() == batch
                && task.status() != TaskStatusData::Deleted
                && (task.phase() == super::tracking::Phase::Cancelled
                    || counts_toward_progress(self.tracking(), task))
        })
    }
}

impl TaskStoreState {
    /// Returns an owned read model, never a handle into mutable store state.
    /// Commands use the tombstone to preserve idempotent delete semantics; list
    /// and lifecycle projections filter it before exposing live work.
    pub fn get(&self, id: TaskIdData) -> Option<TaskData> {
        self.tasks().get(&id).cloned()
    }

    pub fn current_task_by_seq(&self, seq: u64) -> Option<TaskData> {
        let batch = self.current_batch()?;
        self.tasks()
            .values()
            .find(|task| {
                task.batch() == batch
                    && task.seq() == seq
                    && task.status() != TaskStatusData::Deleted
            })
            .cloned()
    }

    /// Returns all live Tasks in ascending typed-ID order.
    pub fn list(&self) -> Vec<TaskData> {
        let mut tasks: Vec<_> = self
            .tasks()
            .values()
            .filter(|task| task.status() != TaskStatusData::Deleted)
            .cloned()
            .collect();
        tasks.sort_unstable_by_key(TaskData::id);
        tasks
    }

    /// Returns all Batches in ascending typed-ID order.
    pub fn list_batches(&self) -> Vec<BatchData> {
        let mut batches: Vec<_> = self.batches().values().cloned().collect();
        batches.sort_unstable_by_key(BatchData::id);
        batches
    }

    pub(super) fn counts_toward_progress(&self, task: &TaskData) -> bool {
        counts_toward_progress(&self.tracking, task)
    }

    /// Returns an owned, coherent read model for one BatchData.
    pub fn batch_snapshot(&self, id: BatchIdData) -> Option<TaskBatchSnapshotData> {
        let batch = self.batches().get(&id)?.clone();
        let mut tasks: Vec<_> = self
            .tasks()
            .values()
            .filter(|task| task.batch() == id && task.status() != TaskStatusData::Deleted)
            .cloned()
            .collect();
        tasks.sort_unstable_by_key(TaskData::id);
        let memberships = tasks
            .iter()
            .map(|task| task_membership(&self.tracking, task))
            .collect();
        let mut goals: Vec<_> = self
            .tracking
            .goals()
            .filter(|goal| goal.batch == id)
            .map(|goal| (goal.id, goal.status))
            .collect();
        goals.sort_unstable_by_key(|(goal_id, _)| *goal_id);
        let mut stats = TaskStoreStatsData::default();
        for task in &tasks {
            if self.counts_toward_progress(task) {
                stats.increment(task);
            }
        }
        Some(TaskBatchSnapshotData {
            batch,
            stats,
            tasks,
            memberships,
            goals,
        })
    }

    /// Returns all BatchData read models in ascending typed-ID order.
    pub fn list_batch_snapshots(&self) -> Vec<TaskBatchSnapshotData> {
        self.list_batches()
            .into_iter()
            .filter_map(|batch| self.batch_snapshot(batch.id()))
            .collect()
    }

    #[allow(dead_code)] // 预留：TaskStore 全局 stats 查询（见 adapters/store.rs 说明）
    pub fn stats(&self) -> TaskStoreStatsData {
        self.tasks()
            .values()
            .filter(|task| self.counts_toward_progress(task))
            .fold(TaskStoreStatsData::default(), |mut stats, task| {
                stats.increment(task);
                stats
            })
    }

    pub fn progress_snapshot(
        &self,
        batch_id: BatchIdData,
        updated_id: TaskIdData,
        auto_closed: bool,
        auto_reopened: bool,
    ) -> Option<TaskProgressSnapshotData> {
        let batch = self.batches().get(&batch_id)?;
        let updated = self.tasks().get(&updated_id)?;
        let mut tasks = self
            .tasks()
            .values()
            .filter(|task| {
                task.batch() == batch_id
                    && task.status() != TaskStatusData::Deleted
                    && self.counts_toward_progress(task)
            })
            .collect::<Vec<_>>();
        tasks.sort_unstable_by_key(|task| task.id());

        let mut recently_completed = tasks
            .iter()
            .copied()
            .filter(|task| task.status() == TaskStatusData::Completed)
            .collect::<Vec<_>>();
        recently_completed.sort_unstable_by(|left, right| {
            right
                .completed_at()
                .cmp(&left.completed_at())
                .then_with(|| right.id().cmp(&left.id()))
        });
        let recently_completed = recently_completed
            .into_iter()
            .take(RECENT_LIMIT)
            .map(TaskProgressItemData::from)
            .collect();

        let in_progress = tasks
            .iter()
            .copied()
            .filter(|task| task.status() == TaskStatusData::InProgress)
            .map(TaskProgressItemData::from)
            .collect();

        let (ready, blocked): (Vec<_>, Vec<_>) = tasks
            .iter()
            .copied()
            .filter(|task| {
                matches!(
                    task.phase(),
                    super::tracking::Phase::Pending | super::tracking::Phase::Blocked
                )
            })
            .partition(|task| {
                task.phase() == super::tracking::Phase::Pending
                    && self.tracking.task(task.id()).is_none_or(|entry| {
                        self.tracking.goals[&entry.goal].status
                            == super::tracking::GoalStatus::Active
                    })
                    && self.blocking_ids(task.id()).is_ok_and(|ids| ids.is_empty())
            });
        let ready_omitted = ready.len().saturating_sub(READY_LIMIT);
        let ready = ready
            .into_iter()
            .take(READY_LIMIT)
            .map(TaskProgressItemData::from)
            .collect();

        Some(TaskProgressSnapshotData {
            task_list_id: batch_id,
            summary: batch.summary().map(str::to_owned),
            task_list_status: batch.status(),
            updated: TaskProgressItemData::from(updated),
            recently_completed,
            in_progress,
            ready,
            ready_omitted,
            blocked_count: blocked.len(),
            auto_closed,
            auto_reopened,
        })
    }

    /// Composes the existing pure lifecycle detectors over one deterministic
    /// state read. No lifecycle mutation is performed.
    pub fn lifecycle_snapshot(&self, stale_after_silence_turns: u64) -> TaskLifecycleSnapshotData {
        let tasks: Vec<_> = self
            .list()
            .into_iter()
            .filter(|t| self.counts_toward_progress(t))
            .collect();
        let batches = self.list_batches();
        let current_batch = self.current_batch();
        TaskLifecycleSnapshotData {
            current_batch,
            stale_after_silence_turns,
            all_completed: detect_batch_all_completed(current_batch, &tasks),
            interrupted: current_batch
                .and_then(|id| detect_interrupted_batch(id, &tasks, &batches, true)),
            stale_batches: detect_stale_batches(&tasks, &batches, stale_after_silence_turns),
        }
    }
}
