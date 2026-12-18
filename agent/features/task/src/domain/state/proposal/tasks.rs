use super::*;
use Phase::*;

impl Draft {
    pub(super) fn add_task(
        &mut self,
        local: u32,
        goal: GoalId,
        subject: &str,
        description: &str,
        criteria: &[String],
        source: &Source,
    ) -> Check {
        self.active(goal)?;
        if criteria
            .iter()
            .any(|criterion| !self.tracking.goals[&goal].criteria.contains(criterion))
            || criteria.iter().collect::<HashSet<_>>().len() != criteria.len()
        {
            return Err(Reject::Content);
        }
        if self.tasks.contains_key(&local) {
            return Err(Reject::Reference);
        }
        let spec = TaskCreateSpecData::try_new(
            subject.into(),
            description.into(),
            None,
            TaskPriorityData::Normal,
        )
        .map_err(|_| Reject::Content)?;
        let id = self
            .state
            .create_task(spec, self.now)
            .map_err(|_| Reject::Exhausted)?
            .value
            .id();
        self.tasks.insert(local, id);
        self.tracking.tasks.insert(
            id,
            TrackedTask {
                goal,
                criteria: criteria.to_vec(),
                revision: self.stamp,
                corrections: BTreeMap::new(),
                evidence: vec![source.clone()],
                merged_into: None,
            },
        );
        self.events.push(TrackingEvent::TaskCreated(id, goal));
        Ok(())
    }

    pub(super) fn touch(&mut self, id: TaskIdData, field: Field, source: &Source) -> Check {
        let task = self.tracking.tasks.get_mut(&id).ok_or(Reject::Reference)?;
        let protected = protect(
            &mut task.corrections,
            field,
            self.correction,
            self.stamp,
            source,
        )?;
        task.revision = self.stamp;
        if task.evidence.last() != Some(source) {
            task.evidence.push(source.clone());
        }
        if protected {
            self.effects.push(ReceiptEffect {
                operation: self.operation,
                action: ReceiptAction::Protect,
                target: ReceiptTarget::Task(id),
                field,
            });
        }
        Ok(())
    }

    pub(super) fn edit(
        &mut self,
        id: TaskIdData,
        field: Field,
        value: &str,
        source: &Source,
    ) -> Check {
        let task = &self.state.tasks[&id];
        let current = if field == Field::Subject {
            task.subject()
        } else {
            task.description()
        };
        if current == value {
            return Ok(());
        }
        self.active(self.tracking.tasks[&id].goal)?;
        if matches!(task.phase(), Completed | Cancelled) {
            return Err(Reject::Transition);
        }
        self.touch(id, field, source)?;
        if field == Field::Subject {
            self.state.set_subject(id, value.into(), self.now)
        } else {
            self.state.set_description(id, value.into(), self.now)
        }
        .map_err(|_| Reject::Content)?;
        self.events.push(TrackingEvent::TaskChanged(id, field));
        Ok(())
    }

    pub(super) fn reassign(&mut self, id: TaskIdData, to: GoalId, source: &Source) -> Check {
        let from = self.tracking.tasks[&id].goal;
        if from == to {
            return Ok(());
        }
        self.active(from)?;
        self.active(to)?;
        if source.kind != SourceKind::UserRequest
            || self.tracking.tasks[&id]
                .criteria
                .iter()
                .any(|c| !self.tracking.goals[&to].criteria.contains(c))
            || matches!(self.state.tasks[&id].phase(), Completed | Cancelled)
        {
            return Err(Reject::Ownership);
        }
        self.touch(id, Field::Owner, source)?;
        self.tracking
            .tasks
            .get_mut(&id)
            .ok_or(Reject::Reference)?
            .goal = to;
        self.events.push(TrackingEvent::TaskReassigned(id, to));
        Ok(())
    }

    pub(super) fn transition(&mut self, id: TaskIdData, to: Phase, source: &Source) -> Check {
        let from = self.state.tasks[&id].phase();
        if from == to {
            return Ok(());
        }
        let entry = &self.tracking.tasks[&id];
        let goal = &self.tracking.goals[&entry.goal];
        let user = source.kind == SourceKind::UserRequest;
        let target = EvidenceTarget {
            goal: goal.id,
            task: id,
            requirement: goal.requirement,
        };
        let required = if entry.criteria.is_empty() {
            &goal.criteria
        } else {
            &entry.criteria
        };
        let fresh = !entry.evidence.iter().any(|s| s.event == source.event);
        let valid = match (from, to) {
            (Pending | InProgress, Completed) => {
                self.correction
                    || matches!(&source.kind,
                SourceKind::Verified { goal: owner, task, requirement, criteria }
                    if *owner == goal.id
                        && *task == id
                        && *requirement == goal.requirement
                        && validate_verified_criteria(
                            goal,
                            *requirement,
                            criteria,
                            &format!("task {}", id.get()),
                        )
                        .is_ok()
                        && required.iter().all(|c| criteria.contains(c))
                        && fresh)
            }
            (Completed, Pending | InProgress) => {
                self.correction
                    || matches!(source.kind,
                SourceKind::Counterexample { goal: owner, task, requirement }
                    if owner == goal.id && task == id && requirement == goal.requirement && fresh)
            }
            (Pending | InProgress | Blocked | Paused, Cancelled)
            | (Cancelled, Pending)
            | (Pending | InProgress | Blocked, Paused)
            | (Paused, Pending | InProgress | Blocked) => user,
            (Pending | Blocked, InProgress) => {
                user || (fresh && source.kind == SourceKind::ExecutionStarted(target))
            }
            (Pending | InProgress, Blocked) => {
                user || (fresh && source.kind == SourceKind::Blocker(target))
            }
            (InProgress | Blocked, Pending) => user || source.kind == SourceKind::ModelReport,
            _ => return Err(Reject::Transition),
        };
        if !valid {
            return Err(Reject::Evidence);
        }
        if matches!(to, InProgress | Completed)
            && !self
                .state
                .blocking_ids(id)
                .map_err(|_| Reject::Dependency)?
                .is_empty()
        {
            return Err(Reject::Dependency);
        }
        if from == Completed && goal.status == GoalStatus::Completed {
            self.change_goal(goal.id, GoalStatus::Active, source)?;
        } else {
            self.active(goal.id)?;
        }
        self.record_phase(id, to, source)
    }

    pub(super) fn record_phase(&mut self, id: TaskIdData, to: Phase, source: &Source) -> Check {
        self.touch(id, Field::Status, source)?;
        let task = self.state.tasks.get_mut(&id).ok_or(Reject::Reference)?;
        let from = task.phase();
        let owner = self.tracking.tasks[&id].goal;
        let goal = self
            .tracking
            .goals
            .get_mut(&owner)
            .ok_or(Reject::Ownership)?;
        if from == Completed {
            // Even an active goal can have completed siblings with older receipts.
            goal.eligible_proofs.clear();
        } else if to == Completed && matches!(source.kind, SourceKind::Verified { .. }) {
            goal.eligible_proofs.insert(id, source.event.clone());
        }
        if self.now < task.updated_at() {
            return Err(Reject::Content);
        }
        if from != to {
            let action = match (from, to) {
                (_, Completed) => Some(ReceiptAction::Complete),
                (Completed, _) => Some(ReceiptAction::Invalidate),
                _ => None,
            };
            if let Some(action) = action {
                self.effects.push(ReceiptEffect {
                    operation: self.operation,
                    action,
                    target: ReceiptTarget::Task(id),
                    field: Field::Status,
                });
            }
        }
        self.events
            .push(TrackingEvent::TaskStatusChanged(id, from, to));
        task.record_phase(to, self.now);
        Ok(())
    }
}
