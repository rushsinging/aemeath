use super::*;
use GoalStatus::*;

fn validate_requirements(description: &str, criteria: &[String], source: &Source) -> Check {
    if source.kind != SourceKind::UserRequest {
        return Err(Reject::Evidence);
    }
    if description.trim().is_empty()
        || criteria.is_empty()
        || criteria.iter().any(|c| c.trim().is_empty())
        || criteria.iter().collect::<HashSet<_>>().len() != criteria.len()
    {
        return Err(Reject::Content);
    }
    Ok(())
}

impl Draft {
    pub(super) fn add_goal(
        &mut self,
        local: u32,
        description: &str,
        criteria: &[String],
        source: &Source,
    ) -> Check {
        validate_requirements(description, criteria, source)?;
        if self.goals.contains_key(&local) {
            return Err(Reject::Reference);
        }
        let batch = match self.state.current_batch {
            Some(id) => {
                // Do not invent goal membership for a legacy batch. Migration belongs to restore.
                if self.state.tasks.values().any(|t| {
                    t.batch() == id
                        && t.phase() != Phase::Deleted
                        && !self.tracking.tasks.contains_key(&t.id())
                }) {
                    return Err(Reject::Ownership);
                }
                id
            }
            None => {
                let spec = BatchCreateSpecData::try_new(description.into())
                    .map_err(|_| Reject::Content)?;
                self.state
                    .create_batch(spec, self.now)
                    .map_err(|_| Reject::Exhausted)?
                    .value
                    .id()
            }
        };
        self.tracking.last_goal = self
            .tracking
            .last_goal
            .checked_add(1)
            .ok_or(Reject::Exhausted)?;
        let id = GoalId(self.tracking.last_goal);
        self.goals.insert(local, id);
        self.tracking.goals.insert(
            id,
            Goal {
                id,
                batch,
                origin: source.event.clone(),
                description: description.into(),
                criteria: criteria.to_vec(),
                requirement: self.stamp,
                revision: self.stamp,
                status: Active,
                corrections: BTreeMap::new(),
                evidence: vec![source.clone()],
                eligible_proofs: BTreeMap::new(),
            },
        );
        self.events.push(TrackingEvent::GoalCreated(id));
        self.tracking.focus = Some(id);
        self.events.push(TrackingEvent::FocusChanged(id));
        Ok(())
    }

    pub(super) fn check_revision(
        &self,
        id: GoalId,
        description: &str,
        criteria: &[String],
        source: &Source,
    ) -> Check {
        validate_requirements(description, criteria, source)?;
        let goal = &self.tracking.goals[&id];
        if goal.description == description && goal.criteria == criteria {
            return Ok(());
        }
        if goal.status == Cancelled {
            return Err(Reject::Transition);
        }
        if !self.correction
            && (goal.corrections.contains_key(&Field::Requirements)
                || (goal.status == Completed && goal.corrections.contains_key(&Field::Status)))
        {
            return Err(Reject::Protected);
        }
        Ok(())
    }

    pub(super) fn revise(
        &mut self,
        id: GoalId,
        description: &str,
        criteria: &[String],
        source: &Source,
    ) -> Check {
        self.check_revision(id, description, criteria, source)?;
        let goal = &self.tracking.goals[&id];
        if goal.description == description && goal.criteria == criteria {
            return Ok(());
        }
        if goal.status == Completed {
            self.change_goal(id, Active, source)?;
        }
        let goal = self.tracking.goals.get_mut(&id).ok_or(Reject::Reference)?;
        let protected = protect(
            &mut goal.corrections,
            Field::Requirements,
            self.correction,
            self.stamp,
            source,
        )?;
        goal.description = description.into();
        goal.criteria = criteria.to_vec();
        goal.revision = self.stamp;
        goal.requirement = self.stamp;
        goal.eligible_proofs.clear();
        goal.evidence.push(source.clone());
        self.events.push(TrackingEvent::GoalRevised(id));
        if protected {
            self.effects.push(ReceiptEffect {
                operation: self.operation,
                action: ReceiptAction::Protect,
                target: ReceiptTarget::Goal(id),
                field: Field::Requirements,
            });
        }
        // Explicit, unchanged subsets retain their original evidence. If the
        // subset disappeared, require full coverage until it is specified again.
        let members: Vec<_> = self.members(id).collect();
        for task in members {
            let entry = self
                .tracking
                .tasks
                .get_mut(&task)
                .ok_or(Reject::Reference)?;
            if !entry.criteria.is_empty() {
                if entry
                    .criteria
                    .iter()
                    .all(|condition| criteria.contains(condition))
                {
                    continue;
                }
                entry.criteria.clear();
                entry.revision = self.stamp;
                self.events
                    .push(TrackingEvent::TaskChanged(task, Field::Requirements));
            }
            if self.state.tasks[&task].phase() == Phase::Completed {
                self.record_phase(task, Phase::Pending, source)?;
            }
        }
        Ok(())
    }

    fn members(&self, id: GoalId) -> impl Iterator<Item = TaskIdData> + '_ {
        self.tracking
            .tasks
            .iter()
            .filter(move |(_, t)| t.goal == id && t.merged_into.is_none())
            .map(|(id, _)| *id)
    }

    pub(super) fn set_goal(&mut self, id: GoalId, to: GoalStatus, source: &Source) -> Check {
        let goal = &self.tracking.goals[&id];
        if goal.status == to {
            return Ok(());
        }
        let user = source.kind == SourceKind::UserRequest;
        match (goal.status, to) {
            (Active, Completed) => {
                if !self.correction {
                    let mut required = self
                        .members(id)
                        .filter(|t| self.state.tasks[t].phase() != Phase::Cancelled)
                        .peekable();
                    if required.peek().is_none()
                        || !required.all(|task| self.state.tasks[&task].phase() == Phase::Completed)
                    {
                        return Err(Reject::Evidence);
                    }
                    let SourceKind::Verified {
                        goal: owner,
                        task,
                        requirement,
                        criteria,
                    } = &source.kind
                    else {
                        return Err(Reject::Evidence);
                    };
                    let entry = self.tracking.task(*task).ok_or(Reject::Evidence)?;
                    let historical = entry.evidence.iter().any(|s| s.event == source.event);
                    if *owner != id
                        || entry.goal != id
                        || entry.merged_into.is_some()
                        || *requirement != goal.requirement
                        || validate_verified_criteria(
                            goal,
                            *requirement,
                            criteria,
                            &format!("goal {}", id.0),
                        )
                        .is_err()
                        || !goal.criteria.iter().all(|c| criteria.contains(c))
                        || self.state.tasks[task].phase() != Phase::Completed
                        || goal.evidence.iter().any(|s| s.event == source.event)
                        || (historical
                            && (goal.eligible_proofs.get(task) != Some(&source.event)
                                || !entry.evidence.contains(source)))
                    {
                        return Err(Reject::Evidence);
                    }
                }
            }
            (Active, Paused | Cancelled) | (Paused, Active | Cancelled) | (Cancelled, Active)
                if user => {}
            (Completed, Active) if self.correction => (),
            _ => return Err(Reject::Transition),
        }
        self.change_goal(id, to, source)
    }

    pub(super) fn change_goal(&mut self, id: GoalId, to: GoalStatus, source: &Source) -> Check {
        let goal = self.tracking.goals.get_mut(&id).ok_or(Reject::Reference)?;
        let from = goal.status;
        let protected = protect(
            &mut goal.corrections,
            Field::Status,
            self.correction,
            self.stamp,
            source,
        )?;
        self.events
            .push(TrackingEvent::GoalStatusChanged(id, goal.status, to));
        if to == Completed {
            goal.eligible_proofs.clear();
        }
        goal.status = to;
        goal.revision = self.stamp;
        goal.evidence.push(source.clone());
        if protected {
            self.effects.push(ReceiptEffect {
                operation: self.operation,
                action: ReceiptAction::Protect,
                target: ReceiptTarget::Goal(id),
                field: Field::Status,
            });
        }
        if from != to {
            let action = match (from, to) {
                (_, GoalStatus::Completed) => Some(ReceiptAction::Complete),
                (GoalStatus::Completed, _) => Some(ReceiptAction::Invalidate),
                _ => None,
            };
            if let Some(action) = action {
                self.effects.push(ReceiptEffect {
                    operation: self.operation,
                    action,
                    target: ReceiptTarget::Goal(id),
                    field: Field::Status,
                });
            }
        }
        Ok(())
    }

    pub(super) fn active(&self, id: GoalId) -> Check {
        let status = self.tracking.goal(id).ok_or(Reject::Ownership)?.status;
        if status != Active && !(self.correction && status == Paused) {
            return Err(Reject::Transition);
        }
        Ok(())
    }
}
