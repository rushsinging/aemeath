//! Classic TaskAccess write authorization and validation under multi-goal V3
//! tracking. Classic mode without any tracking goals keeps its original
//! semantics; when tracking is authoritative, classic writes must satisfy the
//! same ownership, active-goal, terminal and dependency admission rules as
//! tracking proposals.

use super::*;
use crate::domain::constants::{
    CLASSIC_COMPLETION_REQUIRES_PROPOSAL, CLASSIC_DELETE_REQUIRES_PROPOSAL,
    CLASSIC_GOAL_ID_EXHAUSTED, CLASSIC_GOAL_INACTIVE, CLASSIC_PROTECTED_FIELD,
    CLASSIC_TASK_OWNERSHIP, CLASSIC_TERMINAL_TASK_WRITE, CLASSIC_UNFINISHED_FORMAL_GOAL,
};
use crate::domain::tracking::{
    is_legacy_origin, legacy_compatibility_goal, Change, Field, Goal, GoalId, GoalStatus, Phase,
    Reference, TrackedTask,
};
use crate::domain::TaskSnapshotData;
use share::error::DomainError;

impl TaskStoreState {
    /// Resolves the tracked entry and owning goal of a task while enhanced
    /// tracking is authoritative. A missing entry would already violate the
    /// ownership invariant, so it is rejected instead of guessed.
    fn tracked_task_and_goal(&self, id: TaskIdData) -> Result<(&TrackedTask, &Goal), DomainError> {
        let entry = self
            .tracking
            .tasks
            .get(&id)
            .ok_or_else(|| classic_write_error(CLASSIC_TASK_OWNERSHIP))?;
        let goal = self
            .tracking
            .goals
            .get(&entry.goal)
            .ok_or_else(|| classic_write_error(CLASSIC_TASK_OWNERSHIP))?;
        Ok((entry, goal))
    }

    // Migration supplies only a batch label. A user revision, explicit goal
    // transition or correction makes the goal subject to proposal rules even
    // though its origin remains unchanged across recovery.
    fn is_unmanaged_legacy_goal(goal: &Goal) -> bool {
        is_legacy_origin(&goal.origin)
            && goal.criteria.is_empty()
            && goal.evidence.is_empty()
            && goal.corrections.is_empty()
            && goal.eligible_proofs.is_empty()
    }

    /// Authorizes a classic field write on a tracked task. Returns whether the
    /// owning goal is a compatibility goal built from legacy batches. Classic
    /// mode (`tracking` disabled) keeps its original semantics and returns
    /// `false`. A field locked by a user correction is never silently
    /// overwritten, inactive goals reject member mutation, and completed or
    /// cancelled work content is immutable outside a proposal transaction.
    pub(super) fn authorize_classic_task_write(
        &self,
        id: TaskIdData,
        field: Option<Field>,
    ) -> Result<bool, DomainError> {
        if !self.tracking.enabled() {
            return Ok(false);
        }
        let (entry, goal) = self.tracked_task_and_goal(id)?;
        if field.is_some_and(|field| entry.corrections.contains_key(&field)) {
            return Err(classic_write_error(CLASSIC_PROTECTED_FIELD));
        }
        if goal.status != GoalStatus::Active {
            return Err(classic_write_error(CLASSIC_GOAL_INACTIVE));
        }
        if matches!(
            field,
            None | Some(Field::Subject) | Some(Field::Description)
        ) {
            let task = self
                .tasks
                .get(&id)
                .ok_or_else(|| classic_write_error(CLASSIC_TASK_OWNERSHIP))?;
            if matches!(task.phase(), Phase::Completed | Phase::Cancelled) {
                return Err(classic_write_error(CLASSIC_TERMINAL_TASK_WRITE));
            }
        }
        Ok(Self::is_unmanaged_legacy_goal(goal))
    }

    /// A classic state transition must not complete tracked work without
    /// proposal evidence or reopen/completed-goal work whose completion proof
    /// would no longer satisfy snapshot validation. Compatibility goals keep
    /// classic completion semantics.
    pub(super) fn authorize_classic_transition(
        &self,
        id: TaskIdData,
        to: TaskStatusData,
    ) -> Result<(), DomainError> {
        if !self.tracking.enabled() {
            return Ok(());
        }
        let legacy = self.authorize_classic_task_write(id, Some(Field::Status))?;
        let task = self
            .tasks
            .get(&id)
            .ok_or_else(|| classic_write_error(CLASSIC_TASK_OWNERSHIP))?;
        // A status tool collapses paused/blocked/cancelled phases to pending;
        // rewriting them through it would silently drop tracked phase facts.
        if !matches!(
            task.phase(),
            Phase::Pending | Phase::InProgress | Phase::Completed
        ) {
            return Err(classic_write_error(CLASSIC_TASK_OWNERSHIP));
        }
        let (_, goal) = self.tracked_task_and_goal(id)?;
        let proposal_created = self.task_created_by_proposal(id);
        if task.phase() == Phase::Completed
            || goal.eligible_proofs.contains_key(&id)
            || ((!legacy || proposal_created) && to == TaskStatusData::Completed)
        {
            return Err(classic_write_error(CLASSIC_COMPLETION_REQUIRES_PROPOSAL));
        }
        Ok(())
    }

    /// Proposal-created tasks keep proposal completion semantics even when
    /// they live in a legacy compatibility goal; only tasks created through
    /// the classic tools own the classic completion shortcut.
    fn task_created_by_proposal(&self, id: TaskIdData) -> bool {
        self.tracking
            .applied
            .values()
            .any(|receipt| receipt.task_locals.values().any(|bound| *bound == id))
    }

    /// Classic completion must respect the same dependency admission rule as
    /// proposals when target tracking is authoritative.
    pub(super) fn ensure_classic_transition_dependencies(
        &self,
        id: TaskIdData,
        to: TaskStatusData,
    ) -> Result<(), DomainError> {
        if !self.tracking.enabled() || to != TaskStatusData::Completed {
            return Ok(());
        }
        let blocked_by = self.blocking_ids(id)?;
        if !blocked_by.is_empty() {
            return Err(TaskCommandError::TaskBlocked { id, blocked_by }.into());
        }
        Ok(())
    }

    /// Classic dependency add must not leave a completed or in-progress task
    /// with incomplete blockers. Completed blockers do not block admission.
    pub(super) fn ensure_classic_dependencies_admissible(
        &self,
        task: &TaskData,
        prospective_blocked_by: &[TaskIdData],
    ) -> Result<(), DomainError> {
        if !self.tracking.enabled() || !matches!(task.phase(), Phase::Completed | Phase::InProgress)
        {
            return Ok(());
        }
        let blocked_by: Vec<_> = prospective_blocked_by
            .iter()
            .copied()
            .filter(|dependency_id| {
                self.tasks
                    .get(dependency_id)
                    .is_some_and(TaskData::is_blocking_prerequisite)
            })
            .collect();
        if !blocked_by.is_empty() {
            return Err(TaskCommandError::TaskBlocked {
                id: task.id(),
                blocked_by,
            }
            .into());
        }
        Ok(())
    }

    /// Classic deletion is only safe for an unreferenced task of an active
    /// compatibility goal: no applied receipt names it (including local task
    /// bindings), it carries no correction or eligible proof, and deleting it
    /// does not silently rewrite a protected dependency of a neighbour.
    pub(super) fn authorize_classic_delete(&self, id: TaskIdData) -> Result<(), DomainError> {
        if !self.tracking.enabled() {
            return Ok(());
        }
        let Some(task) = self.tasks.get(&id) else {
            return Err(classic_write_error(CLASSIC_TASK_OWNERSHIP));
        };
        if task.status() == TaskStatusData::Deleted {
            return Ok(());
        }
        let (entry, goal) = self.tracked_task_and_goal(id)?;
        if goal.status != GoalStatus::Active {
            return Err(classic_write_error(CLASSIC_GOAL_INACTIVE));
        }
        // Deletion removes each incident edge. Validate the affected members
        // before mutating either side, just as for a direct dependency edit.
        for other in task.blocked_by().iter().chain(task.blocks()) {
            self.authorize_classic_task_write(*other, Some(Field::Dependencies))?;
        }
        let referenced_by_receipt = self.tracking.applied.values().any(|receipt| {
            receipt.task_locals.values().any(|bound| *bound == id)
                || receipt
                    .proposal
                    .changes
                    .iter()
                    .any(|operation| change_references_existing_task(&operation.change, id))
        });
        if !Self::is_unmanaged_legacy_goal(goal)
            || !entry.corrections.is_empty()
            || entry.merged_into.is_some()
            || goal.eligible_proofs.contains_key(&id)
            || referenced_by_receipt
            || !matches!(
                task.phase(),
                Phase::Pending | Phase::InProgress | Phase::Completed
            )
        {
            return Err(classic_write_error(CLASSIC_DELETE_REQUIRES_PROPOSAL));
        }
        Ok(())
    }

    /// Validates the complete prospective V3 snapshot after a classic deletion.
    /// Receipt local bindings, evidence references, merge targets, eligible
    /// proofs and dependency invariants are all checked by the domain snapshot
    /// validator before the candidate is committed.
    pub(super) fn validate_classic_delete_candidate(
        candidate: &TaskStoreState,
    ) -> Result<(), DomainError> {
        if !candidate.tracking.enabled() {
            return Ok(());
        }
        TaskSnapshotData::from_state(candidate)
            .validate()
            .map_err(|_| classic_write_error(CLASSIC_DELETE_REQUIRES_PROPOSAL))
    }

    /// Resolves the compatibility goal that a classic task created in `batch`
    /// must belong to. An ambiguous batch (no goal, multiple goals or an
    /// authoritative goal) is rejected rather than inventing an owner.
    pub(super) fn classic_create_task_goal(
        &self,
        batch: BatchIdData,
    ) -> Result<Option<GoalId>, DomainError> {
        if !self.tracking.enabled() {
            return Ok(None);
        }
        let mut goals = self
            .tracking
            .goals
            .values()
            .filter(|goal| goal.batch == batch);
        match (goals.next(), goals.next()) {
            (Some(goal), None)
                if Self::is_unmanaged_legacy_goal(goal) && goal.status == GoalStatus::Active =>
            {
                Ok(Some(goal.id))
            }
            _ => Err(classic_write_error(CLASSIC_TASK_OWNERSHIP)),
        }
    }

    /// Allocates a stable compatibility goal for a newly created batch while
    /// preserving the goal-ID high-water mark and every existing goal.
    pub(super) fn classic_compatibility_goal(
        &self,
        batch: &BatchData,
        revision: TaskRevisionData,
    ) -> Result<Goal, DomainError> {
        let high_water = self
            .tracking
            .goals
            .keys()
            .map(|goal| goal.0)
            .max()
            .unwrap_or(0)
            .max(self.tracking.last_goal);
        let next = high_water
            .checked_add(1)
            .ok_or_else(|| classic_write_error(CLASSIC_GOAL_ID_EXHAUSTED))?;
        Ok(legacy_compatibility_goal(GoalId(next), batch, revision))
    }

    pub(super) fn install_classic_compatibility_goal(&mut self, goal: Goal) {
        self.tracking.last_goal = self.tracking.last_goal.max(goal.id.0);
        self.tracking.goals.insert(goal.id, goal);
        self.tracking.legacy = false;
        self.tracking.explicit = true;
    }

    /// A compatibility goal can contain both classic and proposal-managed work.
    /// Archiving a batch removes its proposal entry point, including for a
    /// classic task paused or blocked by a later proposal.
    fn has_unfinished_tracked_work(&self, batch: Option<BatchIdData>) -> bool {
        let in_scope = |goal: &Goal| {
            batch.is_none_or(|id| goal.batch == id)
                && self
                    .batches
                    .get(&goal.batch)
                    .is_some_and(|owner| owner.status() != BatchStatusData::Archived)
                && !matches!(goal.status, GoalStatus::Completed | GoalStatus::Cancelled)
        };
        if self
            .tracking
            .goals
            .values()
            .any(|goal| in_scope(goal) && !Self::is_unmanaged_legacy_goal(goal))
        {
            return true;
        }
        let live_phase = |id: &TaskIdData| {
            let entry = self.tracking.tasks.get(id)?;
            let goal = self.tracking.goals.get(&entry.goal)?;
            if entry.merged_into.is_some() || !in_scope(goal) {
                return None;
            }
            self.tasks.get(id).map(TaskData::phase)
        };
        self.tracking
            .tasks
            .iter()
            .any(|(id, entry)| match live_phase(id) {
                Some(Phase::Paused | Phase::Blocked) => true,
                Some(Phase::Pending | Phase::InProgress) => {
                    entry.corrections.contains_key(&Field::Status)
                }
                _ => false,
            })
            || self.tracking.applied.values().any(|receipt| {
                receipt
                    .task_locals
                    .values()
                    .any(|id| matches!(live_phase(id), Some(Phase::Pending | Phase::InProgress)))
            })
    }

    pub(super) fn can_auto_archive(&self, batch: BatchIdData) -> bool {
        !self.tasks.values().any(|task| {
            task.batch() == batch
                && self.counts_toward_progress(task)
                && !matches!(task.phase(), Phase::Completed | Phase::Deleted)
        }) && !self.has_unfinished_tracked_work(Some(batch))
    }

    pub(super) fn ensure_classic_batch_archivable(
        &self,
        batch: BatchIdData,
    ) -> Result<(), DomainError> {
        if self.has_unfinished_tracked_work(Some(batch)) {
            return Err(classic_write_error(CLASSIC_UNFINISHED_FORMAL_GOAL));
        }
        Ok(())
    }

    /// Switching to a new active batch would make every existing batch
    /// non-current, so an unfinished formal goal anywhere would lose its
    /// proposal and transition entry point.
    pub(super) fn ensure_classic_batch_switch_allowed(&self) -> Result<(), DomainError> {
        if self.has_unfinished_tracked_work(None) {
            return Err(classic_write_error(CLASSIC_UNFINISHED_FORMAL_GOAL));
        }
        Ok(())
    }
}

fn classic_write_error(message: &'static str) -> DomainError {
    DomainError::invalid("task", message)
}

fn change_references_existing_task(change: &Change, id: TaskIdData) -> bool {
    let task_matches = |reference: &Reference<TaskIdData>| matches!(reference, Reference::Existing(existing) if *existing == id);
    match change {
        Change::Rename(task, _)
        | Change::Describe(task, _)
        | Change::SetPhase(task, _)
        | Change::Reassign(task, _)
        | Change::UnlockTask(task, _) => task_matches(task),
        Change::Depend(task, blocker)
        | Change::Unlink(task, blocker)
        | Change::Merge {
            keep: task,
            remove: blocker,
        } => task_matches(task) || task_matches(blocker),
        _ => false,
    }
}
