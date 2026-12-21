use super::*;

pub(in super::super) fn decode_v3(
    value: serde_json::Value,
) -> Result<TaskSnapshotData, TaskSnapshotCodecError> {
    ids::validate_v3_ids(&value)?;
    let wire: SnapshotWireV3 = serde_json::from_value(value)
        .map_err(|error| TaskSnapshotCodecError::InvalidJson(error.to_string()))?;
    let revision = parse_id(&wire.revision, "revision", true)?;
    let next_task_id = parse_id(&wire.next_task_id, "next_task_id", false)?;
    let next_batch_id = parse_id(&wire.next_batch_id, "next_batch_id", false)?;
    let current_batch = wire
        .current_batch
        .as_deref()
        .map(|id| parse_id(id, "current_batch", false).map(BatchIdData::new))
        .transpose()?;
    let tracking = tracking_from_wire(wire.tracking)?;
    let mut tasks = wire
        .tasks
        .into_iter()
        .enumerate()
        .map(|(index, task)| task_from_v3(task, index, &tracking.tasks))
        .collect::<Result<Vec<_>, _>>()?;
    tasks.sort_unstable_by_key(TaskData::id);
    v3_rules::validate_v3_sequences(&tasks)?;
    let batches = wire
        .batches
        .into_iter()
        .enumerate()
        .map(|(index, batch)| batch_from_v3(batch, index))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TaskSnapshotData::from_decoded_parts_v3(
        TaskRevisionData::new(revision),
        tasks,
        TaskIdData::new(next_task_id),
        BatchIdData::new(next_batch_id),
        current_batch,
        batches,
        tracking,
    ))
}

fn task_from_v3(
    mut wire: TaskWireV3,
    index: usize,
    tracked: &BTreeMap<TaskIdData, TrackedTask>,
) -> Result<TaskData, TaskSnapshotCodecError> {
    let id = parse_id(&wire.id, &format!("tasks[{index}].id"), false)?;
    let batch = parse_id(&wire.batch, &format!("tasks[{index}].batch"), false)?;
    let blocked_by = wire
        .blocked_by
        .into_iter()
        .enumerate()
        .map(|(dependency, value)| {
            parse_id(
                &value,
                &format!("tasks[{index}].blocked_by[{dependency}]"),
                false,
            )
            .map(TaskIdData::new)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let id = TaskIdData::new(id);
    if wire.status == TaskStatusData::Pending
        && wire.completed_at.is_none()
        && !tracked.contains_key(&id)
    {
        wire.started_at = None;
    }
    let phase = v3_rules::resolve_v3_phase(index, wire.status, wire.phase.into())?;
    let task = TaskData::from_snapshot(TaskSnapshotFields {
        id,
        batch: BatchIdData::new(batch),
        seq: wire.seq,
        subject: wire.subject,
        description: wire.description,
        active_form: wire.active_form,
        session_id: wire.session_id,
        tags: wire.tags,
        blocked_by,
        status: wire.status,
        phase: Some(phase),
        priority: wire.priority,
        created_at: wire.created_at,
        updated_at: wire.updated_at,
        started_at: wire.started_at,
        completed_at: wire.completed_at,
    });
    Ok(task)
}

fn batch_from_v3(wire: BatchWireV3, index: usize) -> Result<BatchData, TaskSnapshotCodecError> {
    let id = parse_id(&wire.id, &format!("batches[{index}].id"), false)?;
    Ok(BatchData::from_snapshot(
        BatchIdData::new(id),
        wire.summary,
        wire.status,
        wire.created_at,
        wire.last_active_turn,
        wire.silence_turns,
    ))
}

fn tracking_from_wire(wire: TrackingWireV3) -> Result<Tracking, TaskSnapshotCodecError> {
    let mut goals = BTreeMap::new();
    for (index, goal) in wire.goals.into_iter().enumerate() {
        let parsed = goal_from_wire(goal, index)?;
        if goals.insert(parsed.id, parsed).is_some() {
            return Err(invalid_tracking(format!(
                "duplicate goal ID at goals[{index}]"
            )));
        }
    }
    let mut tracked = BTreeMap::new();
    for (index, task) in wire.tracked_tasks.into_iter().enumerate() {
        let (task_id, parsed) = tracked_task_from_wire(task, index)?;
        if tracked.insert(task_id, parsed).is_some() {
            return Err(invalid_tracking(format!(
                "duplicate tracked task ID at tracked_tasks[{index}]"
            )));
        }
    }
    let focus = wire
        .focus
        .as_deref()
        .map(|id| parse_id(id, "tracking.focus", false).map(GoalId))
        .transpose()?;
    let last_goal = parse_id(&wire.last_goal, "tracking.last_goal", true)?;
    let mut applied = BTreeMap::new();
    for (index, receipt) in wire.applied.into_iter().enumerate() {
        let parsed = applied_from_wire(receipt, index)?;
        if applied.insert(parsed.0, parsed.1).is_some() {
            return Err(invalid_tracking(format!(
                "duplicate applied receipt key at applied[{index}]"
            )));
        }
    }
    Ok(Tracking {
        goals,
        tasks: tracked,
        focus,
        last_goal,
        applied,
        legacy: false,
        explicit: true,
    })
}

fn goal_from_wire(wire: GoalWireV3, index: usize) -> Result<Goal, TaskSnapshotCodecError> {
    let field = format!("tracking.goals[{index}]");
    let id = GoalId(parse_id(&wire.id, &format!("{field}.id"), false)?);
    let batch = BatchIdData::new(parse_id(&wire.batch, &format!("{field}.batch"), false)?);
    let requirement = TaskRevisionData::new(parse_id(
        &wire.requirement,
        &format!("{field}.requirement"),
        true,
    )?);
    let revision = TaskRevisionData::new(parse_id(
        &wire.revision,
        &format!("{field}.revision"),
        true,
    )?);
    let corrections = corrections_from_wire(wire.corrections, &format!("{field}.corrections"))?;
    let evidence = sources_from_wire(wire.evidence, &format!("{field}.evidence"))?;
    let mut eligible_proofs = BTreeMap::new();
    for (proof_index, proof) in wire.eligible_proofs.into_iter().enumerate() {
        let task_id = TaskIdData::new(parse_id(
            &proof.task_id,
            &format!("{field}.eligible_proofs[{proof_index}].task_id"),
            false,
        )?);
        if eligible_proofs.insert(task_id, proof.event).is_some() {
            return Err(invalid_tracking(format!(
                "duplicate eligible proof for task {} at {field}",
                task_id.get()
            )));
        }
    }
    Ok(Goal {
        id,
        batch,
        origin: wire.origin,
        description: wire.description,
        criteria: wire.criteria,
        requirement,
        revision,
        status: wire.status.into(),
        corrections,
        evidence,
        eligible_proofs,
    })
}

fn tracked_task_from_wire(
    wire: TrackedTaskWireV3,
    index: usize,
) -> Result<(TaskIdData, TrackedTask), TaskSnapshotCodecError> {
    let field = format!("tracking.tracked_tasks[{index}]");
    let task_id = TaskIdData::new(parse_id(&wire.task_id, &format!("{field}.task_id"), false)?);
    let goal = GoalId(parse_id(&wire.goal, &format!("{field}.goal"), false)?);
    let revision = TaskRevisionData::new(parse_id(
        &wire.revision,
        &format!("{field}.revision"),
        true,
    )?);
    let corrections = corrections_from_wire(wire.corrections, &format!("{field}.corrections"))?;
    let evidence = sources_from_wire(wire.evidence, &format!("{field}.evidence"))?;
    let merged_into = wire
        .merged_into
        .as_deref()
        .map(|id| parse_id(id, &format!("{field}.merged_into"), false).map(TaskIdData::new))
        .transpose()?;
    Ok((
        task_id,
        TrackedTask {
            goal,
            criteria: wire.criteria,
            revision,
            evidence,
            corrections,
            merged_into,
        },
    ))
}

fn corrections_from_wire(
    corrections: Vec<CorrectionWireV3>,
    field: &str,
) -> Result<BTreeMap<Field, Correction>, TaskSnapshotCodecError> {
    let mut parsed = BTreeMap::new();
    for (index, correction) in corrections.into_iter().enumerate() {
        let revision = TaskRevisionData::new(parse_id(
            &correction.revision,
            &format!("{field}[{index}].revision"),
            true,
        )?);
        let item = Correction {
            revision,
            event: correction.event,
        };
        if parsed.insert(correction.field.into(), item).is_some() {
            return Err(invalid_tracking(format!(
                "duplicate correction field at {field}[{index}]"
            )));
        }
    }
    Ok(parsed)
}

fn sources_from_wire(
    sources: Vec<SourceWireV3>,
    field: &str,
) -> Result<Vec<Source>, TaskSnapshotCodecError> {
    sources
        .into_iter()
        .enumerate()
        .map(|(index, source)| source_from_wire(source, &format!("{field}[{index}]")))
        .collect()
}

fn source_from_wire(wire: SourceWireV3, field: &str) -> Result<Source, TaskSnapshotCodecError> {
    let kind = match wire.kind {
        SourceKindWireV3::UserRequest => SourceKind::UserRequest,
        SourceKindWireV3::ModelReport => SourceKind::ModelReport,
        SourceKindWireV3::EditSucceeded => SourceKind::EditSucceeded,
        SourceKindWireV3::AgentExited => SourceKind::AgentExited,
        SourceKindWireV3::ExecutionStarted {
            goal,
            task,
            requirement,
        } => SourceKind::ExecutionStarted(target_from_ids(
            &goal,
            &task,
            &requirement,
            &format!("{field}.kind"),
        )?),
        SourceKindWireV3::Blocker {
            goal,
            task,
            requirement,
        } => SourceKind::Blocker(target_from_ids(
            &goal,
            &task,
            &requirement,
            &format!("{field}.kind"),
        )?),
        SourceKindWireV3::Verified {
            goal,
            task,
            requirement,
            criteria,
        } => SourceKind::Verified {
            goal: GoalId(parse_id(&goal, &format!("{field}.kind.goal"), false)?),
            task: TaskIdData::new(parse_id(&task, &format!("{field}.kind.task"), false)?),
            requirement: TaskRevisionData::new(parse_id(
                &requirement,
                &format!("{field}.kind.requirement"),
                true,
            )?),
            criteria,
        },
        SourceKindWireV3::Counterexample {
            goal,
            task,
            requirement,
        } => SourceKind::Counterexample {
            goal: GoalId(parse_id(&goal, &format!("{field}.kind.goal"), false)?),
            task: TaskIdData::new(parse_id(&task, &format!("{field}.kind.task"), false)?),
            requirement: TaskRevisionData::new(parse_id(
                &requirement,
                &format!("{field}.kind.requirement"),
                true,
            )?),
        },
        SourceKindWireV3::SameWork { keep, remove } => SourceKind::SameWork {
            keep: TaskIdData::new(parse_id(&keep, &format!("{field}.kind.keep"), false)?),
            remove: TaskIdData::new(parse_id(&remove, &format!("{field}.kind.remove"), false)?),
        },
    };
    Ok(Source {
        event: wire.event,
        kind,
        summary: wire.summary,
    })
}

fn target_from_ids(
    goal: &str,
    task: &str,
    requirement: &str,
    field: &str,
) -> Result<EvidenceTarget, TaskSnapshotCodecError> {
    Ok(EvidenceTarget {
        goal: GoalId(parse_id(goal, &format!("{field}.goal"), false)?),
        task: TaskIdData::new(parse_id(task, &format!("{field}.task"), false)?),
        requirement: TaskRevisionData::new(parse_id(
            requirement,
            &format!("{field}.requirement"),
            true,
        )?),
    })
}

fn applied_from_wire(
    wire: AppliedWireV3,
    index: usize,
) -> Result<(String, Receipt), TaskSnapshotCodecError> {
    let field = format!("tracking.applied[{index}]");
    let base = TaskRevisionData::new(parse_id(
        &wire.proposal.base,
        &format!("{field}.proposal.base"),
        true,
    )?);
    let mut changes = Vec::with_capacity(wire.proposal.changes.len());
    for (change_index, operation) in wire.proposal.changes.into_iter().enumerate() {
        changes.push(Operation {
            source: operation.source,
            change: change_from_wire(
                operation.change,
                &format!("{field}.proposal.changes[{change_index}].change"),
            )?,
        });
    }
    let sources = sources_from_wire(wire.sources, &format!("{field}.sources"))?;
    let mut goal_locals = BTreeMap::new();
    for (index, binding) in wire.goal_locals.into_iter().enumerate() {
        let path = format!("{field}.goal_locals[{index}]");
        let id = GoalId(parse_id(&binding.id, &format!("{path}.id"), false)?);
        if goal_locals.insert(binding.local, id).is_some() {
            return Err(invalid_tracking(format!(
                "{path} repeats local goal {}",
                binding.local
            )));
        }
    }
    let mut task_locals = BTreeMap::new();
    for (index, binding) in wire.task_locals.into_iter().enumerate() {
        let path = format!("{field}.task_locals[{index}]");
        let id = TaskIdData::new(parse_id(&binding.id, &format!("{path}.id"), false)?);
        if task_locals.insert(binding.local, id).is_some() {
            return Err(invalid_tracking(format!(
                "{path} repeats local task {}",
                binding.local
            )));
        }
    }
    let mut effects = Vec::with_capacity(wire.effects.len());
    for (effect_index, effect) in wire.effects.into_iter().enumerate() {
        let path = format!("{field}.effects[{effect_index}]");
        let target = match effect.target {
            EffectTargetWireV3::Goal { id } => {
                ReceiptTarget::Goal(GoalId(parse_id(&id, &format!("{path}.target.id"), false)?))
            }
            EffectTargetWireV3::Task { id } => ReceiptTarget::Task(TaskIdData::new(parse_id(
                &id,
                &format!("{path}.target.id"),
                false,
            )?)),
        };
        effects.push(ReceiptEffect {
            operation: effect.operation,
            action: match effect.action {
                EffectActionWireV3::Protect => ReceiptAction::Protect,
                EffectActionWireV3::Unlock => ReceiptAction::Unlock,
                EffectActionWireV3::Complete => ReceiptAction::Complete,
                EffectActionWireV3::Invalidate => ReceiptAction::Invalidate,
            },
            target,
            field: effect.field.into(),
        });
    }
    Ok((
        wire.key.clone(),
        Receipt {
            proposal: Proposal {
                base,
                key: wire.proposal.key,
                changes,
            },
            correction: wire.correction,
            sources,
            effects,
            goal_locals,
            task_locals,
        },
    ))
}

fn reference_from_wire<T>(
    wire: ReferenceWireV3,
    field: &str,
    existing: impl FnOnce(u64) -> T,
) -> Result<Reference<T>, TaskSnapshotCodecError> {
    Ok(match wire {
        ReferenceWireV3::Existing { id } => Reference::Existing(existing(parse_id(
            &id,
            &format!("{field}.existing"),
            false,
        )?)),
        ReferenceWireV3::Local { id } => Reference::Local(id),
    })
}

fn change_from_wire(wire: ChangeWireV3, field: &str) -> Result<Change, TaskSnapshotCodecError> {
    Ok(match wire {
        ChangeWireV3::AddGoal {
            local,
            description,
            criteria,
        } => Change::AddGoal {
            local,
            description,
            criteria,
        },
        ChangeWireV3::ReviseGoal {
            goal: goal_wire,
            description,
            criteria,
        } => Change::ReviseGoal {
            goal: reference_from_wire(goal_wire, &format!("{field}.goal"), GoalId)?,
            description,
            criteria,
        },
        ChangeWireV3::Focus { goal: goal_wire } => Change::Focus(reference_from_wire(
            goal_wire,
            &format!("{field}.goal"),
            GoalId,
        )?),
        ChangeWireV3::SetGoal {
            goal: goal_wire,
            status,
        } => Change::SetGoal(
            reference_from_wire(goal_wire, &format!("{field}.goal"), GoalId)?,
            status.into(),
        ),
        ChangeWireV3::AddTask {
            local,
            goal: goal_wire,
            subject,
            description,
            criteria,
        } => Change::AddTask {
            local,
            goal: reference_from_wire(goal_wire, &format!("{field}.goal"), GoalId)?,
            subject,
            description,
            criteria,
        },
        ChangeWireV3::Rename {
            task: task_wire,
            subject,
        } => Change::Rename(
            reference_from_wire(task_wire, &format!("{field}.task"), TaskIdData::new)?,
            subject,
        ),
        ChangeWireV3::Describe {
            task: task_wire,
            description,
        } => Change::Describe(
            reference_from_wire(task_wire, &format!("{field}.task"), TaskIdData::new)?,
            description,
        ),
        ChangeWireV3::SetPhase {
            task: task_wire,
            phase,
        } => Change::SetPhase(
            reference_from_wire(task_wire, &format!("{field}.task"), TaskIdData::new)?,
            phase.into(),
        ),
        ChangeWireV3::Reassign {
            task: task_wire,
            goal: goal_wire,
        } => Change::Reassign(
            reference_from_wire(task_wire, &format!("{field}.task"), TaskIdData::new)?,
            reference_from_wire(goal_wire, &format!("{field}.goal"), GoalId)?,
        ),
        ChangeWireV3::Depend {
            task: task_wire,
            blocked_by: blocker_wire,
        } => Change::Depend(
            reference_from_wire(task_wire, &format!("{field}.task"), TaskIdData::new)?,
            reference_from_wire(
                blocker_wire,
                &format!("{field}.blocked_by"),
                TaskIdData::new,
            )?,
        ),
        ChangeWireV3::Unlink {
            task: task_wire,
            blocked_by: blocker_wire,
        } => Change::Unlink(
            reference_from_wire(task_wire, &format!("{field}.task"), TaskIdData::new)?,
            reference_from_wire(
                blocker_wire,
                &format!("{field}.blocked_by"),
                TaskIdData::new,
            )?,
        ),
        ChangeWireV3::Merge { keep, remove } => Change::Merge {
            keep: reference_from_wire(keep, &format!("{field}.keep"), TaskIdData::new)?,
            remove: reference_from_wire(remove, &format!("{field}.remove"), TaskIdData::new)?,
        },
        ChangeWireV3::UnlockTask {
            task: task_wire,
            field: field_wire,
        } => Change::UnlockTask(
            reference_from_wire(task_wire, &format!("{field}.task"), TaskIdData::new)?,
            field_wire.into(),
        ),
        ChangeWireV3::UnlockGoal {
            goal: goal_wire,
            field: field_wire,
        } => Change::UnlockGoal(
            reference_from_wire(goal_wire, &format!("{field}.goal"), GoalId)?,
            field_wire.into(),
        ),
    })
}
