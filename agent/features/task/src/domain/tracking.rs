//! Multi-goal commands and read models. Sources come from the caller's trusted
//! catalog. An operation can refer to a source, but cannot manufacture one.
use super::{
    BatchData, BatchIdData, BatchStatusData, TaskData, TaskIdData, TaskRevisionData, TaskStatusData,
};
use std::collections::{BTreeMap, HashMap, HashSet};

mod validation;

pub(crate) use validation::{goal_field_allowed, task_field_allowed};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct GoalId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Reference<T> {
    Existing(T),
    Local(u32),
}
pub type GoalRef = Reference<GoalId>;
pub type TaskRef = Reference<TaskIdData>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum GoalStatus {
    Active,
    Paused,
    Completed,
    Cancelled,
}

impl GoalStatus {
    /// Stable wire and model-facing spelling for this goal lifecycle state.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }
}

pub use super::model::Phase;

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReceiptAction {
    Protect,
    Unlock,
    Complete,
    Invalidate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReceiptTarget {
    Goal(GoalId),
    Task(TaskIdData),
}

/// A protection, unlock, completion or invalidation that actually took effect
/// while applying an operation. Linked changes (for example reopening a
/// completed task when a goal's requirements change) are recorded against the
/// same operation index, while no-op operations record nothing. `target` is the
/// resolved entity ID, so local references never need re-guessing on restore.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReceiptEffect {
    pub operation: usize,
    pub action: ReceiptAction,
    pub target: ReceiptTarget,
    pub field: Field,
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
    #[error("无法保存已准备的变更")]
    Persistence,
}

pub(crate) type SaveTracking<'a> =
    dyn FnMut(&super::TaskSnapshotData, &[TrackingEvent]) -> Result<(), Reject> + 'a;

/// Publish only to the store that prepared the candidate. The baseline check
/// and replacement must occur under a single lock.
pub(crate) trait TrackingPublisher: Sync {
    fn publish(
        &self,
        baseline: &super::TaskStoreState,
        next: Option<super::TaskStoreState>,
    ) -> Result<(), Reject>;

    /// Reserve the writer, verify the full baseline and publish only after
    /// `save` succeeds. A stale baseline returns [`Reject::Stale`] without
    /// calling `save`. Readers can inspect the previous committed state during
    /// the save. `save` must not request another write or persistence snapshot.
    /// Any `save` failure is reported as
    /// [`Reject::Persistence`] and publishes nothing.
    fn publish_after_save(
        &self,
        baseline: &super::TaskStoreState,
        next: Option<super::TaskStoreState>,
        events: &[TrackingEvent],
        save: &mut SaveTracking<'_>,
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
    /// Changes belonging to this candidate. They are private to the staged
    /// checkpoint until the store confirms the baseline and publishes it.
    pub fn events(&self) -> &[TrackingEvent] {
        &self.events
    }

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

    /// Save the candidate snapshot (or the unchanged baseline snapshot for a
    /// no-op) before publishing it. Baseline validation, `save`, and the
    /// infallible publish share one writer reservation. A stale baseline
    /// never invokes `save`; a `save` failure returns [`Reject::Persistence`]
    /// and leaves the shared state untouched.
    pub fn confirm_after(
        self,
        save: impl FnOnce(&super::TaskSnapshotData, &[TrackingEvent]) -> Result<(), Reject>,
    ) -> Result<Vec<TrackingEvent>, Reject> {
        let mut save = Some(save);
        let mut once =
            |snapshot: &super::TaskSnapshotData, events: &[TrackingEvent]| match save.take() {
                Some(save) => save(snapshot, events),
                None => Err(Reject::Persistence),
            };
        self.store
            .publish_after_save(&self.baseline, self.next, &self.events, &mut once)?;
        Ok(self.events)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Receipt {
    pub proposal: Proposal,
    pub correction: bool,
    pub sources: Vec<Source>,
    pub effects: Vec<ReceiptEffect>,
    /// Local IDs allocated by this receipt, resolved to the actual entities.
    pub goal_locals: BTreeMap<u32, GoalId>,
    pub task_locals: BTreeMap<u32, TaskIdData>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Tracking {
    pub(crate) goals: BTreeMap<GoalId, Goal>,
    pub(crate) tasks: BTreeMap<TaskIdData, TrackedTask>,
    pub(crate) focus: Option<GoalId>,
    pub(crate) last_goal: u64,
    pub(crate) applied: BTreeMap<String, Receipt>,
    /// Compatibility projection synthesized from a legacy V1/V2 snapshot or
    /// classic tasks. It is read-only: it never gates classic commands and is
    /// never written back as V3 until a real tracking mutation occurs.
    pub(crate) legacy: bool,
    /// The snapshot/state carries an authoritative multi-goal tracking shape
    /// (including an intentionally empty goal set after `clear`).
    pub(crate) explicit: bool,
}

use super::constants::LEGACY_GOAL_ORIGIN_PREFIX;

pub(crate) fn is_legacy_origin(origin: &str) -> bool {
    origin.starts_with(LEGACY_GOAL_ORIGIN_PREFIX)
}

pub(crate) fn legacy_compatibility_goal(
    id: GoalId,
    batch: &BatchData,
    revision: TaskRevisionData,
) -> Goal {
    let status = match batch.status() {
        BatchStatusData::Active => GoalStatus::Active,
        BatchStatusData::Paused | BatchStatusData::Archived => GoalStatus::Paused,
    };
    let description = batch
        .summary()
        .map(str::trim)
        .filter(|summary| !summary.is_empty())
        .map_or_else(|| format!("历史分组 {}", batch.id().get()), str::to_owned);
    Goal {
        id,
        batch: batch.id(),
        origin: format!("{LEGACY_GOAL_ORIGIN_PREFIX}{}", batch.id().get()),
        description,
        criteria: Vec::new(),
        requirement: revision,
        revision,
        status,
        corrections: BTreeMap::new(),
        evidence: Vec::new(),
        eligible_proofs: BTreeMap::new(),
    }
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
        !self.legacy && !self.goals.is_empty()
    }
    pub(crate) fn requires_v3(&self) -> bool {
        !self.legacy
            && (self.explicit
                || !self.goals.is_empty()
                || !self.tasks.is_empty()
                || self.focus.is_some()
                || self.last_goal != 0
                || !self.applied.is_empty())
    }

    /// Deterministically groups legacy tasks by batch ID. Each batch with at
    /// least one persisted task receives one compatibility goal in ascending
    /// batch-ID order, and tasks keep their original IDs and persisted fields.
    /// No evidence, correction, receipt or completion proof is invented.
    pub(crate) fn from_legacy_batches(
        tasks: &[TaskData],
        batches: &[BatchData],
        revision: TaskRevisionData,
    ) -> Self {
        let mut sorted_batches = batches.to_vec();
        sorted_batches.sort_unstable_by_key(BatchData::id);
        let mut goals = BTreeMap::new();
        let mut goal_by_batch = BTreeMap::new();
        let mut last_goal = 0u64;
        for batch in &sorted_batches {
            if !tasks
                .iter()
                .any(|task| task.batch() == batch.id() && task.status() != TaskStatusData::Deleted)
            {
                continue;
            }
            last_goal = last_goal.saturating_add(1);
            let id = GoalId(last_goal);
            goals.insert(id, legacy_compatibility_goal(id, batch, revision));
            goal_by_batch.insert(batch.id(), id);
        }
        if goals.is_empty() {
            return Self::default();
        }
        let mut tracked = BTreeMap::new();
        for task in tasks {
            if task.status() == TaskStatusData::Deleted {
                continue;
            }
            let Some(&goal_id) = goal_by_batch.get(&task.batch()) else {
                continue;
            };
            tracked.insert(
                task.id(),
                TrackedTask {
                    goal: goal_id,
                    criteria: Vec::new(),
                    revision,
                    evidence: Vec::new(),
                    corrections: BTreeMap::new(),
                    merged_into: None,
                },
            );
        }
        Self {
            goals,
            tasks: tracked,
            focus: None,
            last_goal,
            applied: BTreeMap::new(),
            legacy: true,
            explicit: false,
        }
    }
}

/// Validates every aggregate invariant carried by the V3 tracking state.
/// Legacy compatibility projections (`legacy == true`) are validated with the
/// same references, except that historical goals/tasks may keep revision zero.
pub(crate) fn validate_snapshot_tracking(
    tracking: &Tracking,
    tasks: &[TaskData],
    batches: &[BatchData],
    snapshot_revision: TaskRevisionData,
) -> Result<(), String> {
    let task_by_id: HashMap<TaskIdData, &TaskData> =
        tasks.iter().map(|task| (task.id(), task)).collect();
    let batch_ids: HashSet<BatchIdData> = batches.iter().map(BatchData::id).collect();

    let mut max_goal = 0u64;
    for (&id, goal) in &tracking.goals {
        if goal.id != id {
            return Err(format!("goal {} has mismatched ID {}", id.0, goal.id.0));
        }
        max_goal = max_goal.max(id.0);
        if !batch_ids.contains(&goal.batch) {
            return Err(format!(
                "goal {} references missing batch {}",
                id.0,
                goal.batch.get()
            ));
        }
        if goal.origin.trim().is_empty() {
            return Err(format!("goal {} has empty origin", id.0));
        }
        if goal.description.trim().is_empty() {
            return Err(format!("goal {} has empty description", id.0));
        }
        validate_criteria(&goal.criteria, &format!("goal {}", id.0))?;
        let legacy_goal = is_legacy_origin(&goal.origin);
        validate_revision_bounds(
            &format!("goal {} revision", id.0),
            goal.revision,
            snapshot_revision,
            legacy_goal,
        )?;
        if goal.requirement > goal.revision {
            return Err(format!(
                "goal {} requirement {} exceeds revision {}",
                id.0,
                goal.requirement.get(),
                goal.revision.get()
            ));
        }
        if goal.requirement.get() == 0 && !legacy_goal {
            return Err(format!("goal {} has invalid zero requirement", id.0));
        }
        for (&field, correction) in &goal.corrections {
            validate_correction(
                field,
                correction,
                goal.revision,
                &format!("goal {}", id.0),
                goal_field_allowed,
            )?;
        }
        for evidence in &goal.evidence {
            validate_source(
                evidence,
                &task_by_id,
                &tracking.goals,
                &format!("goal {}", id.0),
            )?;
        }
        for (&task_id, proof_event) in &goal.eligible_proofs {
            let Some(task) = task_by_id.get(&task_id) else {
                return Err(format!(
                    "eligible proof for task {} references missing task",
                    task_id.get()
                ));
            };
            if task.status() != TaskStatusData::Completed {
                return Err(format!(
                    "eligible proof for task {} requires a completed task",
                    task_id.get()
                ));
            }
            let Some(entry) = tracking.tasks.get(&task_id) else {
                return Err(format!(
                    "eligible proof for task {} has no tracked task",
                    task_id.get()
                ));
            };
            if entry.goal != id {
                return Err(format!(
                    "eligible proof for task {} references goal {} instead of {}",
                    task_id.get(),
                    entry.goal.0,
                    id.0
                ));
            }
            if entry.merged_into.is_some() {
                return Err(format!(
                    "eligible proof for task {} requires an unmerged task",
                    task_id.get()
                ));
            }
            if proof_event.trim().is_empty() {
                return Err(format!(
                    "eligible proof for task {} has empty event",
                    task_id.get()
                ));
            }
            let verified = entry.evidence.iter().any(|source| {
                source.event == *proof_event
                    && matches!(
                        &source.kind,
                        SourceKind::Verified {
                            goal: owner,
                            task: target,
                            requirement,
                            ..
                        } if *owner == id && *target == task_id && *requirement == goal.requirement
                    )
            });
            if !verified {
                return Err(format!(
                    "eligible proof for task {} is not verified for goal {}",
                    task_id.get(),
                    id.0
                ));
            }
        }
    }

    if tracking.last_goal < max_goal {
        return Err(format!(
            "last_goal {} is smaller than goal {}",
            tracking.last_goal, max_goal
        ));
    }
    if let Some(focus) = tracking.focus {
        if !tracking.goals.contains_key(&focus) {
            return Err(format!("focus references missing goal {}", focus.0));
        }
    }

    for (&task_id, entry) in &tracking.tasks {
        let Some(task) = task_by_id.get(&task_id) else {
            return Err(format!(
                "tracked task {} references missing task",
                task_id.get()
            ));
        };
        if task.status() == TaskStatusData::Deleted {
            return Err(format!(
                "tracked task {} references deleted task",
                task_id.get()
            ));
        }
        let Some(goal) = tracking.goals.get(&entry.goal) else {
            return Err(format!(
                "tracked task {} references missing goal {}",
                task_id.get(),
                entry.goal.0
            ));
        };
        if task.batch() != goal.batch {
            return Err(format!(
                "tracked task {} belongs to batch {} but goal {} requires batch {}",
                task_id.get(),
                task.batch().get(),
                goal.id.0,
                goal.batch.get()
            ));
        }
        validate_criteria(&entry.criteria, &format!("tracked task {}", task_id.get()))?;
        if entry.merged_into.is_none() {
            for criterion in &entry.criteria {
                if !goal.criteria.contains(criterion) {
                    return Err(format!(
                        "tracked task {} criterion is not in goal {}",
                        task_id.get(),
                        goal.id.0
                    ));
                }
            }
        }
        validate_revision_bounds(
            &format!("tracked task {} revision", task_id.get()),
            entry.revision,
            snapshot_revision,
            is_legacy_origin(&goal.origin),
        )?;
        for (&field, correction) in &entry.corrections {
            validate_correction(
                field,
                correction,
                entry.revision,
                &format!("tracked task {}", task_id.get()),
                task_field_allowed,
            )?;
        }
        for evidence in &entry.evidence {
            validate_source(
                evidence,
                &task_by_id,
                &tracking.goals,
                &format!("tracked task {}", task_id.get()),
            )?;
        }
        if let Some(target) = entry.merged_into {
            if target == task_id {
                return Err(format!(
                    "tracked task {} is merged into itself",
                    task_id.get()
                ));
            }
            let mut seen = HashSet::new();
            seen.insert(task_id);
            let mut current = target;
            loop {
                if !seen.insert(current) {
                    return Err(format!("tracked task {} merged_into cycle", task_id.get()));
                }
                let Some(target_entry) = tracking.tasks.get(&current) else {
                    return Err(format!(
                        "tracked task {} merged_into missing task {}",
                        task_id.get(),
                        current.get()
                    ));
                };
                match target_entry.merged_into {
                    Some(next) if next != current => current = next,
                    _ => break,
                }
            }
            if !task_by_id.contains_key(&current) {
                return Err(format!(
                    "tracked task {} merged_into missing task {}",
                    task_id.get(),
                    current.get()
                ));
            }
        }
    }

    for (key, receipt) in &tracking.applied {
        if key.trim().is_empty() {
            return Err("applied receipt has empty key".to_owned());
        }
        if receipt.proposal.key != *key {
            return Err(format!(
                "applied receipt key {key} does not match proposal key {}",
                receipt.proposal.key
            ));
        }
        if receipt.proposal.changes.is_empty() {
            return Err(format!("applied receipt {key} has no changes"));
        }
        if receipt.proposal.base >= snapshot_revision {
            return Err(format!(
                "applied receipt {key} base revision {} is not before snapshot revision {}",
                receipt.proposal.base.get(),
                snapshot_revision.get()
            ));
        }
        if receipt.proposal.changes.len() != receipt.sources.len() {
            return Err(format!(
                "applied receipt {key} sources length does not match changes"
            ));
        }
        if receipt.correction
            && receipt
                .sources
                .iter()
                .any(|source| source.kind != SourceKind::UserRequest)
        {
            return Err(format!(
                "applied correction receipt {key} must use user sources"
            ));
        }
        for (operation, source) in receipt.proposal.changes.iter().zip(&receipt.sources) {
            if operation.source != source.event {
                return Err(format!(
                    "applied receipt {key} source does not match operation source"
                ));
            }
            validate_source(
                source,
                &task_by_id,
                &tracking.goals,
                &format!("applied receipt {key}"),
            )?;
            validate_change_references(&operation.change, tracking, &task_by_id)?;
        }
        validation::validate_receipt_locals(receipt, tracking, &format!("applied receipt {key}"))?;
        validation::validate_receipt_fields(receipt, &format!("applied receipt {key}"))?;
        validation::validate_receipt_effects(
            receipt,
            tracking,
            &task_by_id,
            &format!("applied receipt {key}"),
        )?;
    }
    validation::validate_tracking_ownership(tracking, &task_by_id)?;
    validation::validate_correction_protection(tracking)?;
    validation::validate_completion_sources(tracking, &task_by_id)?;
    validation::validate_applied_revisions(tracking)?;
    Ok(())
}

fn validate_criteria(criteria: &[String], label: &str) -> Result<(), String> {
    let mut seen = HashSet::new();
    for criterion in criteria {
        if criterion.trim().is_empty() {
            return Err(format!("{label} contains empty criterion"));
        }
        if !seen.insert(criterion.as_str()) {
            return Err(format!("{label} contains duplicate criterion"));
        }
    }
    Ok(())
}

pub(crate) fn validate_verified_criteria(
    goal: &Goal,
    requirement: TaskRevisionData,
    criteria: &[String],
    label: &str,
) -> Result<(), String> {
    validate_requirement(goal, requirement, label)?;
    validate_criteria(criteria, &format!("{label} verified evidence"))
}

fn validate_revision_bounds(
    label: &str,
    revision: TaskRevisionData,
    snapshot_revision: TaskRevisionData,
    allow_zero: bool,
) -> Result<(), String> {
    if revision > snapshot_revision {
        return Err(format!(
            "{label} {} exceeds snapshot revision {}",
            revision.get(),
            snapshot_revision.get()
        ));
    }
    if revision.get() == 0 && !allow_zero {
        return Err(format!("{label} has invalid zero revision"));
    }
    Ok(())
}

fn validate_correction(
    field: Field,
    correction: &Correction,
    entity_revision: TaskRevisionData,
    label: &str,
    allowed: fn(Field) -> bool,
) -> Result<(), String> {
    if !allowed(field) {
        return Err(format!(
            "{label} correction uses unsupported field {field:?}"
        ));
    }
    if correction.revision.get() == 0 || correction.revision > entity_revision {
        return Err(format!(
            "{label} has invalid correction revision {}",
            correction.revision.get()
        ));
    }
    if correction.event.trim().is_empty() {
        return Err(format!("{label} has empty correction event"));
    }
    Ok(())
}

fn validate_source(
    source: &Source,
    task_by_id: &HashMap<TaskIdData, &TaskData>,
    goals: &BTreeMap<GoalId, Goal>,
    label: &str,
) -> Result<(), String> {
    if source.event.trim().is_empty() {
        return Err(format!("{label} evidence has empty event"));
    }
    if source.summary.trim().is_empty() {
        return Err(format!("{label} evidence has empty summary"));
    }
    match &source.kind {
        SourceKind::UserRequest
        | SourceKind::ModelReport
        | SourceKind::EditSucceeded
        | SourceKind::AgentExited => Ok(()),
        SourceKind::ExecutionStarted(target) | SourceKind::Blocker(target) => {
            validate_target(target, task_by_id, goals, label)
        }
        SourceKind::Verified {
            goal,
            task,
            requirement,
            criteria,
        } => {
            let target = EvidenceTarget {
                goal: *goal,
                task: *task,
                requirement: *requirement,
            };
            let Some(goal_entry) = goals.get(goal) else {
                return Err(format!(
                    "{label} evidence references missing goal {}",
                    goal.0
                ));
            };
            validate_target(&target, task_by_id, goals, label)?;
            validate_verified_criteria(goal_entry, *requirement, criteria, label)
        }
        SourceKind::Counterexample {
            goal,
            task,
            requirement,
        } => {
            let target = EvidenceTarget {
                goal: *goal,
                task: *task,
                requirement: *requirement,
            };
            validate_target(&target, task_by_id, goals, label)
        }
        SourceKind::SameWork { keep, remove } => {
            if keep == remove {
                return Err(format!(
                    "{label} same-work evidence references one task twice"
                ));
            }
            for task_id in [keep, remove] {
                if !task_by_id.contains_key(task_id) {
                    return Err(format!(
                        "{label} same-work evidence references missing task {}",
                        task_id.get()
                    ));
                }
            }
            Ok(())
        }
    }
}

fn validate_target(
    target: &EvidenceTarget,
    task_by_id: &HashMap<TaskIdData, &TaskData>,
    goals: &BTreeMap<GoalId, Goal>,
    label: &str,
) -> Result<(), String> {
    let Some(goal) = goals.get(&target.goal) else {
        return Err(format!(
            "{label} evidence references missing goal {}",
            target.goal.0
        ));
    };
    if !task_by_id.contains_key(&target.task) {
        return Err(format!(
            "{label} evidence references missing task {}",
            target.task.get()
        ));
    }
    validate_requirement(goal, target.requirement, label)
}

fn validate_requirement(
    goal: &Goal,
    requirement: TaskRevisionData,
    label: &str,
) -> Result<(), String> {
    if requirement > goal.requirement {
        return Err(format!(
            "{label} evidence requirement {} exceeds goal {} requirement {}",
            requirement.get(),
            goal.id.0,
            goal.requirement.get()
        ));
    }
    if requirement.get() == 0 && !is_legacy_origin(&goal.origin) {
        return Err(format!(
            "{label} evidence has invalid zero requirement for goal {}",
            goal.id.0
        ));
    }
    Ok(())
}

fn validate_change_references(
    change: &Change,
    tracking: &Tracking,
    task_by_id: &HashMap<TaskIdData, &TaskData>,
) -> Result<(), String> {
    let goal_ref = |reference: &GoalRef| -> Result<(), String> {
        if let Reference::Existing(id) = reference {
            if !tracking.goals.contains_key(id) {
                return Err(format!("applied receipt references missing goal {}", id.0));
            }
        }
        Ok(())
    };
    let task_ref = |reference: &TaskRef| -> Result<(), String> {
        if let Reference::Existing(id) = reference {
            if !tracking.tasks.contains_key(id) || !task_by_id.contains_key(id) {
                return Err(format!(
                    "applied receipt references missing task {}",
                    id.get()
                ));
            }
        }
        Ok(())
    };
    match change {
        Change::AddGoal { .. } => Ok(()),
        Change::ReviseGoal { goal, .. }
        | Change::Focus(goal)
        | Change::SetGoal(goal, _)
        | Change::AddTask { goal, .. }
        | Change::UnlockGoal(goal, _) => goal_ref(goal),
        Change::Rename(task, _)
        | Change::Describe(task, _)
        | Change::SetPhase(task, _)
        | Change::UnlockTask(task, _) => task_ref(task),
        Change::Reassign(task, goal) => {
            task_ref(task)?;
            goal_ref(goal)
        }
        Change::Depend(task, blocker)
        | Change::Unlink(task, blocker)
        | Change::Merge {
            keep: task,
            remove: blocker,
        } => {
            task_ref(task)?;
            task_ref(blocker)
        }
    }
}
