//! Multi-goal commands and read models. Sources come from the caller's trusted
//! catalog. An operation can refer to a source, but cannot manufacture one.
use super::{BatchIdData, TaskIdData, TaskRevisionData, TaskStatusData};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct GoalId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Reference<T> {
    Existing(T),
    Local(u32),
}
pub type GoalRef = Reference<GoalId>;
pub type TaskRef = Reference<TaskIdData>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GoalStatus {
    Active,
    Paused,
    Completed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Pending,
    InProgress,
    Blocked,
    Paused,
    Completed,
    Cancelled,
    Deleted,
}

impl From<TaskStatusData> for Phase {
    fn from(value: TaskStatusData) -> Self {
        match value {
            TaskStatusData::Pending => Self::Pending,
            TaskStatusData::InProgress => Self::InProgress,
            TaskStatusData::Completed => Self::Completed,
            TaskStatusData::Deleted => Self::Deleted,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EvidenceTarget {
    pub goal: GoalId,
    pub task: TaskIdData,
    pub requirement: TaskRevisionData,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceKind {
    UserRequest,
    ModelReport,
    EditSucceeded,
    AgentExited,
    ExecutionStarted(EvidenceTarget),
    Blocker(EvidenceTarget),
    Verified {
        goal: GoalId,
        task: TaskIdData,
        requirement: TaskRevisionData,
        criteria: Vec<String>,
    },
    Counterexample {
        goal: GoalId,
        task: TaskIdData,
        requirement: TaskRevisionData,
    },
    SameWork {
        keep: TaskIdData,
        remove: TaskIdData,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Source {
    pub event: String,
    pub kind: SourceKind,
    pub summary: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Field {
    Subject,
    Description,
    Status,
    Owner,
    Dependencies,
    Requirements,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Correction {
    pub revision: TaskRevisionData,
    pub event: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Goal {
    pub id: GoalId,
    pub batch: BatchIdData,
    pub origin: String,
    pub description: String,
    pub criteria: Vec<String>,
    /// Only a scope change invalidates delivery evidence. Focus and pauses do not.
    pub requirement: TaskRevisionData,
    pub revision: TaskRevisionData,
    pub status: GoalStatus,
    pub corrections: BTreeMap<Field, Correction>,
    pub evidence: Vec<Source>,
    /// Task receipts still eligible to prove this goal. A counterexample
    /// invalidates all of them without erasing any task's completion history.
    pub(crate) eligible_proofs: BTreeMap<TaskIdData, String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackedTask {
    pub goal: GoalId,
    /// Empty means this task must satisfy the complete goal.
    pub criteria: Vec<String>,
    pub revision: TaskRevisionData,
    pub evidence: Vec<Source>,
    pub corrections: BTreeMap<Field, Correction>,
    pub merged_into: Option<TaskIdData>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Change {
    AddGoal {
        local: u32,
        description: String,
        criteria: Vec<String>,
    },
    ReviseGoal {
        goal: GoalRef,
        description: String,
        criteria: Vec<String>,
    },
    Focus(GoalRef),
    SetGoal(GoalRef, GoalStatus),
    AddTask {
        local: u32,
        goal: GoalRef,
        subject: String,
        description: String,
        criteria: Vec<String>,
    },
    Rename(TaskRef, String),
    Describe(TaskRef, String),
    SetPhase(TaskRef, Phase),
    Reassign(TaskRef, GoalRef),
    Depend(TaskRef, TaskRef),
    Unlink(TaskRef, TaskRef),
    Merge {
        keep: TaskRef,
        remove: TaskRef,
    },
    UnlockTask(TaskRef, Field),
    UnlockGoal(GoalRef, Field),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Operation {
    pub source: String,
    pub change: Change,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Proposal {
    pub base: TaskRevisionData,
    pub key: String,
    pub changes: Vec<Operation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TrackingEvent {
    GoalCreated(GoalId),
    GoalRevised(GoalId),
    GoalStatusChanged(GoalId, GoalStatus, GoalStatus),
    FocusChanged(GoalId),
    TaskCreated(TaskIdData, GoalId),
    TaskChanged(TaskIdData, Field),
    TaskStatusChanged(TaskIdData, Phase, Phase),
    TaskReassigned(TaskIdData, GoalId),
    TaskMerged {
        keep: TaskIdData,
        remove: TaskIdData,
    },
    DependencyAdded(TaskIdData, TaskIdData),
    DependencyRemoved(TaskIdData, TaskIdData),
    TaskUnlocked(TaskIdData, Field),
    GoalUnlocked(GoalId, Field),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Reject {
    #[error("任务基线已变更")]
    Stale,
    #[error("幂等键缺失或与原提案冲突")]
    Key,
    #[error("无效或重复的对象引用")]
    Reference,
    #[error("目标或任务内容无效")]
    Content,
    #[error("来源缺失、无权执行该操作或证据不满足当前要求")]
    Evidence,
    #[error("用户纠正保护该字段")]
    Protected,
    #[error("非法状态变更")]
    Transition,
    #[error("依赖关系非法或前置任务未完成")]
    Dependency,
    #[error("任务归属不匹配")]
    Ownership,
    #[error("标识或修订号已耗尽")]
    Exhausted,
}

/// Publish only to the store that prepared the candidate. The baseline check
/// and replacement must occur under a single lock.
pub(crate) trait TrackingPublisher: Sync {
    fn publish(
        &self,
        baseline: &super::TaskStoreState,
        next: Option<super::TaskStoreState>,
    ) -> Result<(), Reject>;
}

/// A single-use candidate. Dropping it leaves the shared state untouched.
#[must_use]
pub struct PreparedTracking<'a> {
    pub(crate) store: &'a dyn TrackingPublisher,
    pub(crate) baseline: super::TaskStoreState,
    pub(crate) next: Option<super::TaskStoreState>,
    pub(crate) events: Vec<TrackingEvent>,
}

impl PreparedTracking<'_> {
    pub fn snapshot(&self) -> super::TaskSnapshotData {
        self.next
            .as_ref()
            .unwrap_or(&self.baseline)
            .capture_snapshot()
    }

    pub fn confirm(self) -> Result<Vec<TrackingEvent>, Reject> {
        self.store.publish(&self.baseline, self.next)?;
        Ok(self.events)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Receipt {
    pub proposal: Proposal,
    pub correction: bool,
    pub sources: Vec<Source>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Tracking {
    pub(crate) goals: BTreeMap<GoalId, Goal>,
    pub(crate) tasks: BTreeMap<TaskIdData, TrackedTask>,
    pub(crate) focus: Option<GoalId>,
    pub(crate) last_goal: u64,
    pub(crate) applied: BTreeMap<String, Receipt>,
}

impl Tracking {
    pub fn focus(&self) -> Option<GoalId> {
        self.focus
    }
    pub fn goals(&self) -> impl Iterator<Item = &Goal> {
        self.goals.values()
    }
    pub fn goal(&self, id: GoalId) -> Option<&Goal> {
        self.goals.get(&id)
    }
    pub fn task(&self, id: TaskIdData) -> Option<&TrackedTask> {
        self.tasks.get(&id)
    }
    pub(crate) fn enabled(&self) -> bool {
        !self.goals.is_empty()
    }
}
