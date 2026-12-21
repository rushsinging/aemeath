//! Older checkpoints contain events only. Preserve the transition endpoints
//! they do carry and avoid inventing previous values for all other fields.
use super::{
    goal_status_code, phase_code, Field, TaskNoticeChange, TaskNoticeEntity, TaskNoticeField,
    TrackingEvent,
};
use std::collections::BTreeMap;

type Key = (TaskNoticeEntity, u64, TaskNoticeField);
type Position = (u64, usize);

#[derive(Default)]
pub(super) struct LegacyEvents<'a> {
    // Separate a creation from a title update and keep each dependency edge.
    latest: BTreeMap<(Key, Option<u64>), (Position, &'a TrackingEvent)>,
    transitions: BTreeMap<Key, Vec<Position>>,
}

impl<'a> LegacyEvents<'a> {
    pub(super) fn collect(
        &mut self,
        through: u64,
        events: &'a [TrackingEvent],
    ) -> Vec<TaskNoticeChange> {
        use TaskNoticeEntity::{Goal, Task};
        use TaskNoticeField::*;
        use TrackingEvent::*;
        let mut changes = Vec::new();
        for (index, event) in events.iter().enumerate() {
            let pos = (through, index);
            let transition = match event {
                TaskStatusChanged(id, from, to) => Some((
                    (Task, id.get(), TaskStatus),
                    phase_code(*from),
                    phase_code(*to),
                )),
                GoalStatusChanged(id, from, to) => Some((
                    (Goal, id.0, GoalStatus),
                    goal_status_code(*from),
                    goal_status_code(*to),
                )),
                _ => None,
            };
            if let Some((key, from, to)) = transition {
                self.transitions.entry(key).or_default().push(pos);
                changes.push(TaskNoticeChange {
                    entity: key.0,
                    id: key.1,
                    field: key.2,
                    before: Some(from.to_owned()),
                    after: Some(to.to_owned()),
                });
                continue;
            }
            let key = match event {
                GoalCreated(id) => ((Goal, id.0, GoalDescription), None),
                GoalRevised(id) => ((Goal, id.0, GoalCriteria), None),
                FocusChanged(_) => ((Goal, 0, GoalFocus), None),
                TaskCreated(id, _) => ((Task, id.get(), TaskTitle), Some(0)),
                TaskChanged(id, field) => (
                    (
                        Task,
                        id.get(),
                        match field {
                            Field::Subject => TaskTitle,
                            Field::Description => TaskDescription,
                            Field::Owner => TaskGoal,
                            Field::Status => TaskStatus,
                            Field::Dependencies => TaskBlockedBy,
                            Field::Requirements => TaskCriteria,
                        },
                    ),
                    None,
                ),
                TaskReassigned(id, _) => ((Task, id.get(), TaskGoal), None),
                TaskMerged { remove, .. } => ((Task, remove.get(), TaskMergedInto), None),
                DependencyAdded(id, dep) | DependencyRemoved(id, dep) => {
                    let edge = ((Task, id.get(), TaskBlockedBy), Some(dep.get()));
                    if self.latest.get(&edge).is_some_and(|(_, old)| *old != event) {
                        self.latest.remove(&edge);
                        continue;
                    }
                    edge
                }
                TaskUnlocked(id, field) => ((Task, id.get(), TaskProtection), Some(*field as u64)),
                GoalUnlocked(id, field) => ((Goal, id.0, GoalProtection), Some(*field as u64)),
                TaskStatusChanged(..) | GoalStatusChanged(..) => continue,
            };
            self.latest.insert(key, (pos, event));
        }
        changes
    }

    pub(super) fn remaining(
        self,
        mut covered: impl FnMut(Key) -> bool,
    ) -> BTreeMap<Position, &'a TrackingEvent> {
        self.latest
            .into_iter()
            .filter(|((key, _), _)| !covered(*key))
            .map(|(_, event)| event)
            .collect()
    }

    pub(super) fn deferred(&self, key: &Key) -> impl Iterator<Item = Position> + '_ {
        self.transitions.get(key).into_iter().flatten().copied()
    }
}
