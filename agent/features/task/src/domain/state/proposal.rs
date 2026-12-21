//! Scratch state is never installed or observable until all operations pass.
use super::*;
use crate::domain::tracking::*;
use std::collections::BTreeMap;

mod goals;
mod graph;
mod tasks;

type Check<T = ()> = Result<T, Reject>;

pub(crate) struct Candidate {
    pub state: TaskStoreState,
    pub events: Vec<TrackingEvent>,
}

struct Draft {
    state: TaskStoreState,
    tracking: Tracking,
    stamp: TaskRevisionData,
    now: u64,
    correction: bool,
    goals: BTreeMap<u32, GoalId>,
    tasks: BTreeMap<u32, TaskIdData>,
    events: Vec<TrackingEvent>,
    effects: Vec<ReceiptEffect>,
    operation: usize,
}

impl TaskStoreState {
    pub(crate) fn propose(
        &self,
        proposal: &Proposal,
        catalog: &[Source],
        correction: bool,
        now: u64,
    ) -> Check<Option<Candidate>> {
        if proposal.key.trim().is_empty() {
            return Err(Reject::Key);
        }
        let mut sources = BTreeMap::new();
        for source in catalog {
            if source.event.trim().is_empty()
                || source.summary.trim().is_empty()
                || sources.insert(&source.event, source).is_some()
            {
                return Err(Reject::Evidence);
            }
        }
        let selected = proposal
            .changes
            .iter()
            .map(|op| {
                let source = sources.get(&op.source).copied().ok_or(Reject::Evidence)?;
                if correction && source.kind != SourceKind::UserRequest {
                    return Err(Reject::Evidence);
                }
                Ok(source.clone())
            })
            .collect::<Check<Vec<_>>>()?;
        if let Some(previous) = self.tracking.applied.get(&proposal.key) {
            let same = previous.proposal.base == proposal.base
                && previous.proposal.key == proposal.key
                && previous.proposal.changes == proposal.changes
                && previous.correction == correction
                && previous.sources == selected;
            return if same { Ok(None) } else { Err(Reject::Key) };
        }
        if self.revision != proposal.base {
            return Err(Reject::Stale);
        }
        if proposal.changes.is_empty() {
            return Ok(None);
        }
        let mut state = self.clone();
        // Existing single-command helpers work on a private scratch revision.
        // Only the final commit below consumes an aggregate revision.
        let mut tracking = std::mem::take(&mut state.tracking);
        let mut legacy_tasks: Vec<_> = state
            .tasks
            .values()
            .filter(|task| task.status() != TaskStatusData::Deleted)
            .cloned()
            .collect();
        legacy_tasks.sort_unstable_by_key(TaskData::id);
        let mut legacy_batches: Vec<_> = state.batches.values().cloned().collect();
        legacy_batches.sort_unstable_by_key(BatchData::id);
        tracking = crate::domain::snapshot::compatibility_tracking(
            &tracking,
            &legacy_tasks,
            &legacy_batches,
            self.revision,
        );
        tracking.legacy = false;
        tracking.explicit = true;
        state.revision = TaskRevisionData::new(0);
        let mut draft = Draft {
            state,
            tracking,
            now,
            correction,
            stamp: TaskRevisionData::new(self.revision.get().saturating_add(1)),
            tasks: BTreeMap::new(),
            goals: BTreeMap::new(),
            events: Vec::new(),
            effects: Vec::new(),
            operation: 0,
        };
        // Validate each revision in order, but invalidate completions only for
        // the final requirements submitted for that goal in this transaction.
        let mut last_revision = BTreeMap::new();
        for (index, op) in proposal.changes.iter().enumerate() {
            if let Change::ReviseGoal { goal, .. } = op.change {
                last_revision.insert(goal, index);
            }
        }
        for (index, (op, source)) in proposal.changes.iter().zip(&selected).enumerate() {
            draft.operation = index;
            if let Change::ReviseGoal {
                goal,
                description,
                criteria,
            } = &op.change
            {
                if last_revision[goal] != index {
                    draft.check_revision(draft.goal(*goal)?, description, criteria, source)?;
                    continue;
                }
            }
            draft.apply(&op.change, source)?;
        }
        draft.validate_dependencies(self)?;
        if draft.events.is_empty() || !draft.changed_since(self) {
            return Ok(None);
        }
        draft.state.revision = self.next_revision().map_err(|_| Reject::Exhausted)?;
        let receipt = Receipt {
            proposal: proposal.clone(),
            correction,
            sources: selected,
            effects: std::mem::take(&mut draft.effects),
            goal_locals: std::mem::take(&mut draft.goals),
            task_locals: std::mem::take(&mut draft.tasks),
        };
        draft.tracking.applied.insert(proposal.key.clone(), receipt);
        draft.tracking.legacy = false;
        draft.tracking.explicit = true;
        draft.state.tracking = draft.tracking;
        let snapshot = super::super::TaskSnapshotData::from_state(&draft.state);
        snapshot.validate().map_err(|_| Reject::Content)?;
        Ok(Some(Candidate {
            state: draft.state,
            events: draft.events,
        }))
    }
}

impl Draft {
    /// Compare the business values, excluding timestamps, receipts and tentative
    /// revisions written while evaluating intermediate operations.
    fn changed_since(&self, old: &TaskStoreState) -> bool {
        self.tracking.focus != old.tracking.focus
            || self.tracking.goals.iter().any(|(&id, goal)| {
                old.tracking.goal(id).is_none_or(|prior| {
                    goal.status != prior.status
                        || goal.description != prior.description
                        || goal.criteria != prior.criteria
                        || goal.corrections != prior.corrections
                })
            })
            || self.tracking.tasks.iter().any(|(&id, entry)| {
                old.tracking.task(id).is_none_or(|prior| {
                    let current = &self.state.tasks[&id];
                    let previous = &old.tasks[&id];
                    entry.goal != prior.goal
                        || entry.merged_into != prior.merged_into
                        || entry.criteria != prior.criteria
                        || entry.corrections != prior.corrections
                        || current.phase() != previous.phase()
                        || current.subject() != previous.subject()
                        || current.description() != previous.description()
                        || current.blocked_by() != previous.blocked_by()
                })
            })
    }

    fn goal(&self, reference: GoalRef) -> Check<GoalId> {
        let id = resolve(reference, &self.goals)?;
        let goal = self.tracking.goal(id).ok_or(Reject::Reference)?;
        if Some(goal.batch) != self.state.current_batch {
            return Err(Reject::Ownership);
        }
        Ok(id)
    }

    fn task(&self, reference: TaskRef) -> Check<TaskIdData> {
        let id = resolve(reference, &self.tasks)?;
        let entry = self
            .tracking
            .task(id)
            .filter(|t| t.merged_into.is_none())
            .ok_or(Reject::Reference)?;
        let task = self.state.tasks.get(&id).ok_or(Reject::Reference)?;
        let goal = self.tracking.goal(entry.goal).ok_or(Reject::Ownership)?;
        if Some(task.batch()) != self.state.current_batch || task.batch() != goal.batch {
            return Err(Reject::Ownership);
        }
        if self.now < task.updated_at() {
            return Err(Reject::Content);
        }
        Ok(id)
    }

    fn apply(&mut self, change: &Change, source: &Source) -> Check {
        use Change::*;
        match change {
            AddGoal {
                local,
                description,
                criteria,
            } => self.add_goal(*local, description, criteria, source),
            ReviseGoal {
                goal,
                description,
                criteria,
            } => self.revise(self.goal(*goal)?, description, criteria, source),
            Focus(reference) => {
                let id = self.goal(*reference)?;
                if self.tracking.focus != Some(id) {
                    self.tracking.focus = Some(id);
                    self.events.push(TrackingEvent::FocusChanged(id));
                }
                Ok(())
            }
            SetGoal(reference, status) => self.set_goal(self.goal(*reference)?, *status, source),
            AddTask {
                local,
                goal,
                subject,
                description,
                criteria,
            } => self.add_task(
                *local,
                self.goal(*goal)?,
                subject,
                description,
                criteria,
                source,
            ),
            Rename(reference, text) | Describe(reference, text) => {
                let field = if matches!(change, Rename(..)) {
                    Field::Subject
                } else {
                    Field::Description
                };
                self.edit(self.task(*reference)?, field, text, source)
            }
            SetPhase(reference, phase) => self.transition(self.task(*reference)?, *phase, source),
            Reassign(task, goal) => self.reassign(self.task(*task)?, self.goal(*goal)?, source),
            Depend(task, blocker) | Unlink(task, blocker) => self.edge(
                self.task(*task)?,
                self.task(*blocker)?,
                matches!(change, Depend(..)),
                source,
            ),
            Merge { keep, remove } => self.merge(self.task(*keep)?, self.task(*remove)?, source),
            UnlockGoal(reference, field) => {
                if !self.correction {
                    return Err(Reject::Protected);
                }
                if !goal_field_allowed(*field) {
                    return Err(Reject::Content);
                }
                let id = self.goal(*reference)?;
                let goal = self.tracking.goals.get_mut(&id).ok_or(Reject::Reference)?;
                if goal.corrections.remove(field).is_some() {
                    goal.revision = self.stamp;
                    goal.evidence.push(source.clone());
                    self.events.push(TrackingEvent::GoalUnlocked(id, *field));
                    self.effects.push(ReceiptEffect {
                        operation: self.operation,
                        action: ReceiptAction::Unlock,
                        target: ReceiptTarget::Goal(id),
                        field: *field,
                    });
                }
                Ok(())
            }
            UnlockTask(reference, field) => {
                if !self.correction {
                    return Err(Reject::Protected);
                }
                if !task_field_allowed(*field) {
                    return Err(Reject::Content);
                }
                let id = self.task(*reference)?;
                let entry = self.tracking.tasks.get_mut(&id).ok_or(Reject::Reference)?;
                if entry.corrections.remove(field).is_some() {
                    entry.revision = self.stamp;
                    entry.evidence.push(source.clone());
                    self.events.push(TrackingEvent::TaskUnlocked(id, *field));
                    self.effects.push(ReceiptEffect {
                        operation: self.operation,
                        action: ReceiptAction::Unlock,
                        target: ReceiptTarget::Task(id),
                        field: *field,
                    });
                }
                Ok(())
            }
        }
    }
}

// Existing IDs must have been visible at the baseline. Even an accurate guess
// of the next allocator value cannot address an object created in this draft.
fn resolve<T: Copy + Eq>(reference: Reference<T>, local: &BTreeMap<u32, T>) -> Check<T> {
    match reference {
        Reference::Local(key) => local.get(&key).copied().ok_or(Reject::Reference),
        Reference::Existing(id) if !local.values().any(|v| *v == id) => Ok(id),
        _ => Err(Reject::Reference),
    }
}

fn protect(
    locks: &mut BTreeMap<Field, Correction>,
    field: Field,
    correction: bool,
    revision: TaskRevisionData,
    source: &Source,
) -> Check<bool> {
    if correction {
        locks.insert(
            field,
            Correction {
                revision,
                event: source.event.clone(),
            },
        );
        Ok(true)
    } else if locks.contains_key(&field) {
        Err(Reject::Protected)
    } else {
        Ok(false)
    }
}
