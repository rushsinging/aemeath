use super::*;

impl TaskSnapshotData {
    pub(in super::super) fn encode_v3(&self) -> Result<Vec<u8>, TaskSnapshotCodecError> {
        let mut tasks: Vec<_> = self.tasks().iter().map(TaskWireV3::from).collect();
        tasks.sort_unstable_by_key(|task| parse_wire_u64(&task.id).unwrap_or(u64::MAX));
        for task in &mut tasks {
            task.tags.sort();
            task.blocked_by
                .sort_unstable_by_key(|id| parse_wire_u64(id).unwrap_or(u64::MAX));
        }
        let mut batches: Vec<_> = self.batches().iter().map(BatchWireV3::from).collect();
        batches.sort_unstable_by_key(|batch| parse_wire_u64(&batch.id).unwrap_or(u64::MAX));
        let wire = SnapshotWireV3 {
            schema_version: CURRENT_SCHEMA_VERSION,
            revision: self.revision().get().to_string(),
            tasks,
            next_task_id: self.next_task_id().get().to_string(),
            next_batch_id: self.next_batch_id().get().to_string(),
            current_batch: self.current_batch().map(|id| id.get().to_string()),
            batches,
            tracking: tracking_to_wire(self.tracking()),
        };
        serde_json::to_vec(&wire)
            .map_err(|error| TaskSnapshotCodecError::InvalidJson(error.to_string()))
    }
}

fn tracking_to_wire(tracking: &Tracking) -> TrackingWireV3 {
    TrackingWireV3 {
        goals: tracking.goals.values().map(goal_to_wire).collect(),
        tracked_tasks: tracking
            .tasks
            .iter()
            .map(|(&id, task)| tracked_task_to_wire(id, task))
            .collect(),
        focus: tracking.focus.map(|id| id.0.to_string()),
        last_goal: tracking.last_goal.to_string(),
        applied: tracking
            .applied
            .iter()
            .map(|(key, receipt)| applied_to_wire(key, receipt))
            .collect(),
    }
}

fn goal_to_wire(goal: &Goal) -> GoalWireV3 {
    GoalWireV3 {
        id: goal.id.0.to_string(),
        batch: goal.batch.get().to_string(),
        origin: goal.origin.clone(),
        description: goal.description.clone(),
        criteria: goal.criteria.clone(),
        requirement: goal.requirement.get().to_string(),
        revision: goal.revision.get().to_string(),
        status: goal.status.into(),
        corrections: corrections_to_wire(&goal.corrections),
        evidence: goal.evidence.iter().map(source_to_wire).collect(),
        eligible_proofs: goal
            .eligible_proofs
            .iter()
            .map(|(&task_id, event)| ProofWireV3 {
                task_id: task_id.get().to_string(),
                event: event.clone(),
            })
            .collect(),
    }
}

fn tracked_task_to_wire(task_id: TaskIdData, task: &TrackedTask) -> TrackedTaskWireV3 {
    TrackedTaskWireV3 {
        task_id: task_id.get().to_string(),
        goal: task.goal.0.to_string(),
        criteria: task.criteria.clone(),
        revision: task.revision.get().to_string(),
        evidence: task.evidence.iter().map(source_to_wire).collect(),
        corrections: corrections_to_wire(&task.corrections),
        merged_into: task.merged_into.map(|id| id.get().to_string()),
    }
}

fn corrections_to_wire(corrections: &BTreeMap<Field, Correction>) -> Vec<CorrectionWireV3> {
    corrections
        .iter()
        .map(|(&field, correction)| CorrectionWireV3 {
            field: field.into(),
            revision: correction.revision.get().to_string(),
            event: correction.event.clone(),
        })
        .collect()
}

fn source_to_wire(source: &Source) -> SourceWireV3 {
    SourceWireV3 {
        event: source.event.clone(),
        kind: source_kind_to_wire(&source.kind),
        summary: source.summary.clone(),
    }
}

fn source_kind_to_wire(kind: &SourceKind) -> SourceKindWireV3 {
    match kind {
        SourceKind::UserRequest => SourceKindWireV3::UserRequest,
        SourceKind::ModelReport => SourceKindWireV3::ModelReport,
        SourceKind::EditSucceeded => SourceKindWireV3::EditSucceeded,
        SourceKind::AgentExited => SourceKindWireV3::AgentExited,
        SourceKind::ExecutionStarted(target) => SourceKindWireV3::ExecutionStarted {
            goal: target.goal.0.to_string(),
            task: target.task.get().to_string(),
            requirement: target.requirement.get().to_string(),
        },
        SourceKind::Blocker(target) => SourceKindWireV3::Blocker {
            goal: target.goal.0.to_string(),
            task: target.task.get().to_string(),
            requirement: target.requirement.get().to_string(),
        },
        SourceKind::Verified {
            goal,
            task,
            requirement,
            criteria,
        } => SourceKindWireV3::Verified {
            goal: goal.0.to_string(),
            task: task.get().to_string(),
            requirement: requirement.get().to_string(),
            criteria: criteria.clone(),
        },
        SourceKind::Counterexample {
            goal,
            task,
            requirement,
        } => SourceKindWireV3::Counterexample {
            goal: goal.0.to_string(),
            task: task.get().to_string(),
            requirement: requirement.get().to_string(),
        },
        SourceKind::SameWork { keep, remove } => SourceKindWireV3::SameWork {
            keep: keep.get().to_string(),
            remove: remove.get().to_string(),
        },
    }
}

fn applied_to_wire(key: &str, receipt: &Receipt) -> AppliedWireV3 {
    AppliedWireV3 {
        key: key.to_owned(),
        proposal: ProposalWireV3 {
            base: receipt.proposal.base.get().to_string(),
            key: receipt.proposal.key.clone(),
            changes: receipt
                .proposal
                .changes
                .iter()
                .map(operation_to_wire)
                .collect(),
        },
        correction: receipt.correction,
        sources: receipt.sources.iter().map(source_to_wire).collect(),
        effects: receipt.effects.iter().map(effect_to_wire).collect(),
        goal_locals: receipt
            .goal_locals
            .iter()
            .map(|(&local, goal)| LocalBindingWireV3 {
                local,
                id: goal.0.to_string(),
            })
            .collect(),
        task_locals: receipt
            .task_locals
            .iter()
            .map(|(&local, task)| LocalBindingWireV3 {
                local,
                id: task.get().to_string(),
            })
            .collect(),
    }
}

fn effect_to_wire(effect: &ReceiptEffect) -> EffectWireV3 {
    EffectWireV3 {
        operation: effect.operation,
        action: match effect.action {
            ReceiptAction::Protect => EffectActionWireV3::Protect,
            ReceiptAction::Unlock => EffectActionWireV3::Unlock,
            ReceiptAction::Complete => EffectActionWireV3::Complete,
            ReceiptAction::Invalidate => EffectActionWireV3::Invalidate,
        },
        target: match effect.target {
            ReceiptTarget::Goal(id) => EffectTargetWireV3::Goal {
                id: id.0.to_string(),
            },
            ReceiptTarget::Task(id) => EffectTargetWireV3::Task {
                id: id.get().to_string(),
            },
        },
        field: effect.field.into(),
    }
}

fn operation_to_wire(operation: &Operation) -> OperationWireV3 {
    OperationWireV3 {
        source: operation.source.clone(),
        change: change_to_wire(&operation.change),
    }
}

fn goal_ref_to_wire(reference: GoalRef) -> ReferenceWireV3 {
    match reference {
        Reference::Existing(id) => ReferenceWireV3::Existing {
            id: id.0.to_string(),
        },
        Reference::Local(id) => ReferenceWireV3::Local { id },
    }
}

fn task_ref_to_wire(reference: TaskRef) -> ReferenceWireV3 {
    match reference {
        Reference::Existing(id) => ReferenceWireV3::Existing {
            id: id.get().to_string(),
        },
        Reference::Local(id) => ReferenceWireV3::Local { id },
    }
}

fn change_to_wire(change: &Change) -> ChangeWireV3 {
    match change {
        Change::AddGoal {
            local,
            description,
            criteria,
        } => ChangeWireV3::AddGoal {
            local: *local,
            description: description.clone(),
            criteria: criteria.clone(),
        },
        Change::ReviseGoal {
            goal,
            description,
            criteria,
        } => ChangeWireV3::ReviseGoal {
            goal: goal_ref_to_wire(*goal),
            description: description.clone(),
            criteria: criteria.clone(),
        },
        Change::Focus(goal) => ChangeWireV3::Focus {
            goal: goal_ref_to_wire(*goal),
        },
        Change::SetGoal(goal, status) => ChangeWireV3::SetGoal {
            goal: goal_ref_to_wire(*goal),
            status: (*status).into(),
        },
        Change::AddTask {
            local,
            goal,
            subject,
            description,
            criteria,
        } => ChangeWireV3::AddTask {
            local: *local,
            goal: goal_ref_to_wire(*goal),
            subject: subject.clone(),
            description: description.clone(),
            criteria: criteria.clone(),
        },
        Change::Rename(task, subject) => ChangeWireV3::Rename {
            task: task_ref_to_wire(*task),
            subject: subject.clone(),
        },
        Change::Describe(task, description) => ChangeWireV3::Describe {
            task: task_ref_to_wire(*task),
            description: description.clone(),
        },
        Change::SetPhase(task, phase) => ChangeWireV3::SetPhase {
            task: task_ref_to_wire(*task),
            phase: (*phase).into(),
        },
        Change::Reassign(task, goal) => ChangeWireV3::Reassign {
            task: task_ref_to_wire(*task),
            goal: goal_ref_to_wire(*goal),
        },
        Change::Depend(task, blocker) => ChangeWireV3::Depend {
            task: task_ref_to_wire(*task),
            blocked_by: task_ref_to_wire(*blocker),
        },
        Change::Unlink(task, blocker) => ChangeWireV3::Unlink {
            task: task_ref_to_wire(*task),
            blocked_by: task_ref_to_wire(*blocker),
        },
        Change::Merge { keep, remove } => ChangeWireV3::Merge {
            keep: task_ref_to_wire(*keep),
            remove: task_ref_to_wire(*remove),
        },
        Change::UnlockTask(task, field) => ChangeWireV3::UnlockTask {
            task: task_ref_to_wire(*task),
            field: (*field).into(),
        },
        Change::UnlockGoal(goal, field) => ChangeWireV3::UnlockGoal {
            goal: goal_ref_to_wire(*goal),
            field: (*field).into(),
        },
    }
}
