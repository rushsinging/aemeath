use super::*;

impl Draft {
    pub(super) fn edge(
        &mut self,
        id: TaskIdData,
        blocker: TaskIdData,
        add: bool,
        source: &Source,
    ) -> Check {
        if self.state.tasks[&id].blocked_by().contains(&blocker) == add {
            return Ok(());
        }
        // Redirected edges also touch neighbours that were never named by the proposal.
        if self.now < self.state.tasks[&id].updated_at()
            || self.now < self.state.tasks[&blocker].updated_at()
        {
            return Err(Reject::Content);
        }
        self.active(self.tracking.tasks[&id].goal)?;
        self.touch(id, Field::Dependencies, source)?;
        let reverse = self
            .tracking
            .tasks
            .get_mut(&blocker)
            .ok_or(Reject::Reference)?;
        reverse.revision = self.stamp;
        if add {
            self.state
                .add_dependency(id, blocker, self.now)
                .map_err(|_| Reject::Dependency)?;
            self.events
                .push(TrackingEvent::DependencyAdded(id, blocker));
        } else {
            self.state
                .remove_dependency(id, blocker, self.now)
                .map_err(|_| Reject::Dependency)?;
            self.events
                .push(TrackingEvent::DependencyRemoved(id, blocker));
        }
        Ok(())
    }

    pub(super) fn validate_dependencies(&self, baseline: &TaskStoreState) -> Check {
        for &id in self.tracking.tasks.keys() {
            let task = &self.state.tasks[&id];
            // A counterexample can reopen a prerequisite after work started.
            // Recheck admission and rewiring, without retroactively revoking work.
            if baseline.tasks.get(&id).is_some_and(|old| {
                old.phase() == task.phase() && old.blocked_by() == task.blocked_by()
            }) {
                continue;
            }
            if matches!(task.phase(), Phase::Completed | Phase::InProgress)
                && !self
                    .state
                    .blocking_ids(id)
                    .map_err(|_| Reject::Dependency)?
                    .is_empty()
            {
                return Err(Reject::Dependency);
            }
        }
        Ok(())
    }

    pub(super) fn merge(&mut self, keep: TaskIdData, remove: TaskIdData, source: &Source) -> Check {
        let retained = &self.tracking.tasks[&keep];
        let old = &self.tracking.tasks[&remove];
        if keep == remove || retained.goal != old.goal || retained.criteria != old.criteria {
            return Err(Reject::Ownership);
        }
        self.active(retained.goal)?;
        if source.kind != (SourceKind::SameWork { keep, remove }) {
            return Err(Reject::Evidence);
        }
        if !old.corrections.is_empty() || !retained.corrections.is_empty() {
            return Err(Reject::Protected);
        }
        let task = &self.state.tasks[&remove];
        if task.phase() != self.state.tasks[&keep].phase()
            || matches!(task.phase(), Phase::Cancelled | Phase::Completed)
        {
            return Err(Reject::Transition);
        }
        let incoming = task.blocks().to_vec();
        let outgoing = task.blocked_by().to_vec();
        // Detach before redirecting. The original DAG validator checks every
        // replacement edge, including self-loops and indirect cycles.
        for &id in &incoming {
            self.edge(id, remove, false, source)?;
        }
        for &id in &outgoing {
            self.edge(remove, id, false, source)?;
        }
        for id in incoming {
            self.edge(id, keep, true, source)?;
        }
        for id in outgoing {
            self.edge(keep, id, true, source)?;
        }
        for (id, entry) in &mut self.tracking.tasks {
            if *id == remove || entry.merged_into == Some(remove) {
                entry.merged_into = Some(keep);
            } else if *id != keep {
                continue;
            }
            entry.revision = self.stamp;
            if entry.evidence.last() != Some(source) {
                entry.evidence.push(source.clone());
            }
        }
        self.events.push(TrackingEvent::TaskMerged { keep, remove });
        Ok(())
    }
}
