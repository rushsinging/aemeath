use super::{
    is_legacy_origin, validate_verified_criteria, Change, Correction, Field, Goal, GoalId, GoalRef,
    GoalStatus, Phase, Receipt, ReceiptAction, ReceiptTarget, Reference, Source, SourceKind,
    TaskRef, Tracking,
};
use crate::{TaskData, TaskIdData, TaskRevisionData, TaskStatusData};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(crate) fn goal_field_allowed(field: Field) -> bool {
    matches!(field, Field::Requirements | Field::Status)
}

pub(crate) fn task_field_allowed(field: Field) -> bool {
    matches!(
        field,
        Field::Subject | Field::Description | Field::Status | Field::Owner | Field::Dependencies
    )
}

fn validate_goal_reference(
    reference: &GoalRef,
    defined: &HashSet<u32>,
    label: &str,
) -> Result<(), String> {
    if let Reference::Local(local) = reference {
        if !defined.contains(local) {
            return Err(format!(
                "{label} local reference to goal {local} is not defined earlier"
            ));
        }
    }
    Ok(())
}

fn validate_task_reference(
    reference: &TaskRef,
    defined: &HashSet<u32>,
    label: &str,
) -> Result<(), String> {
    if let Reference::Local(local) = reference {
        if !defined.contains(local) {
            return Err(format!(
                "{label} local reference to task {local} is not defined earlier"
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_receipt_locals(
    receipt: &Receipt,
    tracking: &Tracking,
    label: &str,
) -> Result<(), String> {
    let mut defined_goals = HashSet::new();
    let mut defined_tasks = HashSet::new();
    for operation in &receipt.proposal.changes {
        match &operation.change {
            Change::AddGoal { local, .. } => {
                if !defined_goals.insert(*local) {
                    return Err(format!("{label} defines duplicate local goal {local}"));
                }
            }
            Change::AddTask { local, goal, .. } => {
                validate_goal_reference(goal, &defined_goals, label)?;
                if !defined_tasks.insert(*local) {
                    return Err(format!("{label} defines duplicate local task {local}"));
                }
            }
            Change::ReviseGoal { goal, .. }
            | Change::Focus(goal)
            | Change::SetGoal(goal, _)
            | Change::UnlockGoal(goal, _) => {
                validate_goal_reference(goal, &defined_goals, label)?;
            }
            Change::Rename(task, _)
            | Change::Describe(task, _)
            | Change::SetPhase(task, _)
            | Change::UnlockTask(task, _) => {
                validate_task_reference(task, &defined_tasks, label)?;
            }
            Change::Reassign(task, goal) => {
                validate_task_reference(task, &defined_tasks, label)?;
                validate_goal_reference(goal, &defined_goals, label)?;
            }
            Change::Depend(task, blocker)
            | Change::Unlink(task, blocker)
            | Change::Merge {
                keep: task,
                remove: blocker,
            } => {
                validate_task_reference(task, &defined_tasks, label)?;
                validate_task_reference(blocker, &defined_tasks, label)?;
            }
        }
    }
    if receipt.goal_locals.len() != defined_goals.len()
        || receipt
            .goal_locals
            .keys()
            .any(|local| !defined_goals.contains(local))
    {
        return Err(format!(
            "{label} goal local bindings do not match its added goals"
        ));
    }
    if receipt.task_locals.len() != defined_tasks.len()
        || receipt
            .task_locals
            .keys()
            .any(|local| !defined_tasks.contains(local))
    {
        return Err(format!(
            "{label} task local bindings do not match its added tasks"
        ));
    }
    let mut bound_goals = HashSet::new();
    for (index, operation) in receipt.proposal.changes.iter().enumerate() {
        let Change::AddGoal { local, .. } = &operation.change else {
            continue;
        };
        let Some(&goal_id) = receipt.goal_locals.get(local) else {
            return Err(format!("{label} goal local {local} is not bound"));
        };
        let Some(goal) = tracking.goals.get(&goal_id) else {
            return Err(format!(
                "{label} binds goal local {local} to missing goal {}",
                goal_id.0
            ));
        };
        let Some(source) = receipt.sources.get(index) else {
            return Err(format!("{label} is missing a source for operation {index}"));
        };
        if !goal.evidence.iter().any(|entry| entry == source) {
            return Err(format!(
                "{label} goal local {local} does not match its creation source"
            ));
        }
        if !bound_goals.insert(goal_id) {
            return Err(format!(
                "{label} binds multiple goal locals to goal {}",
                goal_id.0
            ));
        }
    }
    let mut bound_tasks = HashSet::new();
    for (index, operation) in receipt.proposal.changes.iter().enumerate() {
        let Change::AddTask { local, .. } = &operation.change else {
            continue;
        };
        let Some(&task_id) = receipt.task_locals.get(local) else {
            return Err(format!("{label} task local {local} is not bound"));
        };
        let Some(entry) = tracking.tasks.get(&task_id) else {
            return Err(format!(
                "{label} binds task local {local} to missing task {}",
                task_id.get()
            ));
        };
        let Some(source) = receipt.sources.get(index) else {
            return Err(format!("{label} is missing a source for operation {index}"));
        };
        if !entry.evidence.iter().any(|candidate| candidate == source) {
            return Err(format!(
                "{label} task local {local} does not match its creation source"
            ));
        }
        if !bound_tasks.insert(task_id) {
            return Err(format!(
                "{label} binds multiple task locals to task {}",
                task_id.get()
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_receipt_fields(receipt: &Receipt, label: &str) -> Result<(), String> {
    for operation in &receipt.proposal.changes {
        match &operation.change {
            Change::UnlockGoal(_, field) => {
                if !goal_field_allowed(*field) {
                    return Err(format!("{label} uses unsupported field {field:?}"));
                }
                if !receipt.correction {
                    return Err(format!("{label} unlock requires a correction receipt"));
                }
            }
            Change::UnlockTask(_, field) => {
                if !task_field_allowed(*field) {
                    return Err(format!("{label} uses unsupported field {field:?}"));
                }
                if !receipt.correction {
                    return Err(format!("{label} unlock requires a correction receipt"));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn validate_receipt_effects(
    receipt: &Receipt,
    tracking: &Tracking,
    task_by_id: &HashMap<TaskIdData, &TaskData>,
    label: &str,
) -> Result<(), String> {
    for (index, effect) in receipt.effects.iter().enumerate() {
        let path = format!("{label} effect {index}");
        if effect.operation >= receipt.proposal.changes.len() {
            return Err(format!(
                "{path} references missing operation {}",
                effect.operation
            ));
        }
        let Some(source) = receipt.sources.get(effect.operation) else {
            return Err(format!(
                "{path} references missing source for operation {}",
                effect.operation
            ));
        };
        match effect.action {
            ReceiptAction::Protect | ReceiptAction::Unlock => {
                if !receipt.correction {
                    return Err(format!(
                        "{label} non-correction receipt cannot carry protection effects"
                    ));
                }
                if source.kind != SourceKind::UserRequest {
                    return Err(format!("{path} must use a user source"));
                }
            }
            ReceiptAction::Complete | ReceiptAction::Invalidate => {
                if effect.field != Field::Status {
                    return Err(format!("{path} uses unsupported field {:?}", effect.field));
                }
            }
        }
        match effect.target {
            ReceiptTarget::Goal(goal_id) => {
                if !goal_field_allowed(effect.field) {
                    return Err(format!("{path} uses unsupported field {:?}", effect.field));
                }
                if !tracking.goals.contains_key(&goal_id) {
                    return Err(format!("{path} references missing goal {}", goal_id.0));
                }
                if !goal_has_source(tracking, &goal_id, source) {
                    return Err(format!(
                        "{path} source is not recorded on goal {}",
                        goal_id.0
                    ));
                }
            }
            ReceiptTarget::Task(task_id) => {
                if !task_field_allowed(effect.field) {
                    return Err(format!("{path} uses unsupported field {:?}", effect.field));
                }
                if !tracking.tasks.contains_key(&task_id) || !task_by_id.contains_key(&task_id) {
                    return Err(format!("{path} references missing task {}", task_id.get()));
                }
                if !task_has_source(tracking, &task_id, source) {
                    return Err(format!(
                        "{path} source is not recorded on task {}",
                        task_id.get()
                    ));
                }
            }
        }
        if !effect_matches_operation(receipt, tracking, effect) {
            return Err(format!(
                "{path} does not match operation {}",
                effect.operation
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_applied_revisions(tracking: &Tracking) -> Result<(), String> {
    let mut bases = HashSet::new();
    let mut allowed_goals: HashMap<GoalId, HashSet<TaskRevisionData>> = HashMap::new();
    let mut allowed_tasks: HashMap<TaskIdData, HashSet<TaskRevisionData>> = HashMap::new();
    for (key, receipt) in &tracking.applied {
        let base = receipt.proposal.base;
        if !bases.insert(base) {
            return Err(format!(
                "applied receipt {key} repeats base revision {}",
                base.get()
            ));
        }
        let result = base
            .get()
            .checked_add(1)
            .ok_or_else(|| format!("applied receipt {key} base revision overflows"))?;
        let result = TaskRevisionData::new(result);
        for (index, operation) in receipt.proposal.changes.iter().enumerate() {
            let Some(source) = receipt.sources.get(index) else {
                continue;
            };
            for (&goal_id, goal) in &tracking.goals {
                if goal.evidence.iter().any(|entry| entry == source) {
                    allowed_goals.entry(goal_id).or_default().insert(result);
                }
            }
            for (&task_id, entry) in &tracking.tasks {
                if entry.evidence.iter().any(|entry| entry == source) {
                    allowed_tasks.entry(task_id).or_default().insert(result);
                }
            }
            match &operation.change {
                Change::Depend(_, blocker) | Change::Unlink(_, blocker) => {
                    if let Reference::Existing(blocker_id) = blocker {
                        allowed_tasks.entry(*blocker_id).or_default().insert(result);
                    }
                }
                Change::Merge { .. } => {
                    for &task_id in tracking.tasks.keys() {
                        allowed_tasks.entry(task_id).or_default().insert(result);
                    }
                }
                Change::ReviseGoal { goal, .. } => {
                    let target_goals: Vec<GoalId> = match goal {
                        Reference::Existing(goal_id) => vec![*goal_id],
                        Reference::Local(local) => receipt
                            .goal_locals
                            .get(local)
                            .copied()
                            .into_iter()
                            .collect(),
                    };
                    for (&task_id, entry) in &tracking.tasks {
                        if target_goals.contains(&entry.goal) {
                            allowed_tasks.entry(task_id).or_default().insert(result);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for (&id, goal) in &tracking.goals {
        if !is_legacy_origin(&goal.origin)
            && !allowed_goals
                .get(&id)
                .is_some_and(|results| results.contains(&goal.revision))
        {
            return Err(format!(
                "goal {} revision {} does not match an applied receipt",
                id.0,
                goal.revision.get()
            ));
        }
    }
    for (&task_id, entry) in &tracking.tasks {
        let Some(goal) = tracking.goals.get(&entry.goal) else {
            continue;
        };
        if !is_legacy_origin(&goal.origin)
            && !allowed_tasks
                .get(&task_id)
                .is_some_and(|results| results.contains(&entry.revision))
        {
            return Err(format!(
                "tracked task {} revision {} does not match an applied receipt",
                task_id.get(),
                entry.revision.get()
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_tracking_ownership(
    tracking: &Tracking,
    task_by_id: &HashMap<TaskIdData, &TaskData>,
) -> Result<(), String> {
    if !tracking.enabled() {
        return Ok(());
    }
    for task in task_by_id.values() {
        if task.status() == TaskStatusData::Deleted {
            continue;
        }
        if !tracking.tasks.contains_key(&task.id()) {
            return Err(format!(
                "untracked task {} in enabled tracking",
                task.id().get()
            ));
        }
    }
    Ok(())
}

fn goal_reference_matches(reference: &GoalRef, goal_id: GoalId, receipt: &Receipt) -> bool {
    match reference {
        Reference::Existing(target) => *target == goal_id,
        Reference::Local(local) => receipt.goal_locals.get(local) == Some(&goal_id),
    }
}

fn task_reference_matches(reference: &TaskRef, task_id: TaskIdData, receipt: &Receipt) -> bool {
    match reference {
        Reference::Existing(target) => *target == task_id,
        Reference::Local(local) => receipt.task_locals.get(local) == Some(&task_id),
    }
}

fn goal_reference_valid(reference: &GoalRef, receipt: &Receipt, tracking: &Tracking) -> bool {
    match reference {
        Reference::Existing(id) => tracking.goals.contains_key(id),
        Reference::Local(local) => receipt
            .goal_locals
            .get(local)
            .is_some_and(|id| tracking.goals.contains_key(id)),
    }
}

fn task_reference_valid(reference: &TaskRef, receipt: &Receipt, tracking: &Tracking) -> bool {
    match reference {
        Reference::Existing(id) => tracking.tasks.contains_key(id),
        Reference::Local(local) => receipt
            .task_locals
            .get(local)
            .is_some_and(|id| tracking.tasks.contains_key(id)),
    }
}

fn effect_matches_operation(
    receipt: &Receipt,
    tracking: &Tracking,
    effect: &super::ReceiptEffect,
) -> bool {
    let Some(operation) = receipt.proposal.changes.get(effect.operation) else {
        return false;
    };
    match effect.action {
        ReceiptAction::Unlock => match (effect.target, &operation.change) {
            (ReceiptTarget::Goal(id), Change::UnlockGoal(goal, field)) => {
                *field == effect.field && goal_reference_matches(goal, id, receipt)
            }
            (ReceiptTarget::Task(id), Change::UnlockTask(task, field)) => {
                *field == effect.field && task_reference_matches(task, id, receipt)
            }
            _ => false,
        },
        ReceiptAction::Protect => match (effect.target, effect.field, &operation.change) {
            (ReceiptTarget::Goal(id), Field::Requirements, Change::ReviseGoal { goal, .. })
            | (ReceiptTarget::Goal(id), Field::Status, Change::SetGoal(goal, _))
            | (ReceiptTarget::Goal(id), Field::Status, Change::ReviseGoal { goal, .. }) => {
                goal_reference_matches(goal, id, receipt)
            }
            (ReceiptTarget::Goal(_), Field::Status, Change::SetPhase(task, _)) => {
                task_reference_valid(task, receipt, tracking)
            }
            (ReceiptTarget::Task(id), Field::Status, Change::SetPhase(task, _)) => {
                task_reference_matches(task, id, receipt)
            }
            (ReceiptTarget::Task(_), Field::Status, Change::ReviseGoal { goal, .. }) => {
                goal_reference_valid(goal, receipt, tracking)
            }
            (ReceiptTarget::Task(id), Field::Subject, Change::Rename(task, _))
            | (ReceiptTarget::Task(id), Field::Description, Change::Describe(task, _))
            | (ReceiptTarget::Task(id), Field::Owner, Change::Reassign(task, _))
            | (ReceiptTarget::Task(id), Field::Dependencies, Change::Depend(task, _))
            | (ReceiptTarget::Task(id), Field::Dependencies, Change::Unlink(task, _)) => {
                task_reference_matches(task, id, receipt)
            }
            (ReceiptTarget::Task(_), Field::Dependencies, Change::Merge { .. }) => true,
            _ => false,
        },
        ReceiptAction::Complete => match (effect.target, &operation.change) {
            (ReceiptTarget::Goal(id), Change::SetGoal(goal, GoalStatus::Completed)) => {
                goal_reference_matches(goal, id, receipt)
            }
            (ReceiptTarget::Task(id), Change::SetPhase(task, Phase::Completed)) => {
                task_reference_matches(task, id, receipt)
            }
            _ => false,
        },
        ReceiptAction::Invalidate => match (effect.target, &operation.change) {
            (ReceiptTarget::Goal(id), Change::SetGoal(goal, status)) => {
                *status != GoalStatus::Completed && goal_reference_matches(goal, id, receipt)
            }
            (ReceiptTarget::Goal(id), Change::ReviseGoal { goal, .. }) => {
                goal_reference_matches(goal, id, receipt)
            }
            (ReceiptTarget::Goal(_), Change::SetPhase(task, phase)) => {
                *phase != Phase::Completed && task_reference_valid(task, receipt, tracking)
            }
            (ReceiptTarget::Task(id), Change::SetPhase(task, phase)) => {
                *phase != Phase::Completed && task_reference_matches(task, id, receipt)
            }
            (ReceiptTarget::Task(_), Change::ReviseGoal { goal, .. }) => {
                goal_reference_valid(goal, receipt, tracking)
            }
            _ => false,
        },
    }
}

fn validate_goal_correction_link(
    goal_id: GoalId,
    evidence: &[Source],
    field: Field,
    correction: &Correction,
    tracking: &Tracking,
) -> Result<(), String> {
    let label = format!("goal {}", goal_id.0);
    if !evidence
        .iter()
        .any(|source| source.event == correction.event && source.kind == SourceKind::UserRequest)
    {
        return Err(format!(
            "{label} correction event {} has no matching user source",
            correction.event
        ));
    }
    let mut operation_found = false;
    for receipt in tracking.applied.values() {
        if !receipt.correction {
            continue;
        }
        let Some(result) = receipt.proposal.base.get().checked_add(1) else {
            continue;
        };
        for effect in &receipt.effects {
            if effect.action != ReceiptAction::Protect
                || effect.target != ReceiptTarget::Goal(goal_id)
                || effect.field != field
            {
                continue;
            }
            let Some(operation) = receipt.proposal.changes.get(effect.operation) else {
                continue;
            };
            let Some(source) = receipt.sources.get(effect.operation) else {
                continue;
            };
            if operation.source != correction.event
                || source.event != correction.event
                || source.kind != SourceKind::UserRequest
                || !evidence.iter().any(|entry| entry == source)
            {
                continue;
            }
            operation_found = true;
            if correction.revision.get() == result {
                return Ok(());
            }
        }
    }
    if operation_found {
        Err(format!(
            "{label} correction revision {} does not match a correction receipt",
            correction.revision.get()
        ))
    } else {
        Err(format!(
            "{label} correction event {} has no matching correction receipt",
            correction.event
        ))
    }
}

fn validate_task_correction_link(
    task_id: TaskIdData,
    evidence: &[Source],
    field: Field,
    correction: &Correction,
    tracking: &Tracking,
) -> Result<(), String> {
    let label = format!("tracked task {}", task_id.get());
    if !evidence
        .iter()
        .any(|source| source.event == correction.event && source.kind == SourceKind::UserRequest)
    {
        return Err(format!(
            "{label} correction event {} has no matching user source",
            correction.event
        ));
    }
    let mut operation_found = false;
    for receipt in tracking.applied.values() {
        if !receipt.correction {
            continue;
        }
        let Some(result) = receipt.proposal.base.get().checked_add(1) else {
            continue;
        };
        for effect in &receipt.effects {
            if effect.action != ReceiptAction::Protect
                || effect.target != ReceiptTarget::Task(task_id)
                || effect.field != field
            {
                continue;
            }
            let Some(operation) = receipt.proposal.changes.get(effect.operation) else {
                continue;
            };
            let Some(source) = receipt.sources.get(effect.operation) else {
                continue;
            };
            if operation.source != correction.event
                || source.event != correction.event
                || source.kind != SourceKind::UserRequest
                || !evidence.iter().any(|entry| entry == source)
            {
                continue;
            }
            operation_found = true;
            if correction.revision.get() == result {
                return Ok(());
            }
        }
    }
    if operation_found {
        Err(format!(
            "{label} correction revision {} does not match a correction receipt",
            correction.revision.get()
        ))
    } else {
        Err(format!(
            "{label} correction event {} has no matching correction receipt",
            correction.event
        ))
    }
}

fn goal_has_source(tracking: &Tracking, goal_id: &GoalId, source: &Source) -> bool {
    tracking
        .goals
        .get(goal_id)
        .is_some_and(|goal| goal.evidence.iter().any(|entry| entry == source))
}

fn task_has_source(tracking: &Tracking, task_id: &TaskIdData, source: &Source) -> bool {
    tracking
        .tasks
        .get(task_id)
        .is_some_and(|entry| entry.evidence.iter().any(|candidate| candidate == source))
}

fn validate_protection_replay(tracking: &Tracking, receipts: &[&Receipt]) -> Result<(), String> {
    let mut expected_goals: BTreeMap<GoalId, BTreeMap<Field, Correction>> = BTreeMap::new();
    let mut expected_tasks: BTreeMap<TaskIdData, BTreeMap<Field, Correction>> = BTreeMap::new();
    for receipt in receipts {
        let Some(result) = receipt.proposal.base.get().checked_add(1) else {
            continue;
        };
        let revision = TaskRevisionData::new(result);
        for effect in &receipt.effects {
            let Some(source) = receipt.sources.get(effect.operation) else {
                continue;
            };
            let correction = Correction {
                revision,
                event: source.event.clone(),
            };
            match (effect.action, effect.target) {
                (ReceiptAction::Protect, ReceiptTarget::Goal(goal_id)) => {
                    expected_goals
                        .entry(goal_id)
                        .or_default()
                        .insert(effect.field, correction);
                }
                (ReceiptAction::Protect, ReceiptTarget::Task(task_id)) => {
                    expected_tasks
                        .entry(task_id)
                        .or_default()
                        .insert(effect.field, correction);
                }
                (ReceiptAction::Unlock, ReceiptTarget::Goal(goal_id)) => {
                    let removed = expected_goals
                        .get_mut(&goal_id)
                        .and_then(|fields| fields.remove(&effect.field));
                    if removed.is_none() {
                        return Err(format!(
                            "goal {} unlock effect does not match an active protection",
                            goal_id.0
                        ));
                    }
                }
                (ReceiptAction::Unlock, ReceiptTarget::Task(task_id)) => {
                    let removed = expected_tasks
                        .get_mut(&task_id)
                        .and_then(|fields| fields.remove(&effect.field));
                    if removed.is_none() {
                        return Err(format!(
                            "tracked task {} unlock effect does not match an active protection",
                            task_id.get()
                        ));
                    }
                }
                (ReceiptAction::Complete | ReceiptAction::Invalidate, _) => {}
            }
        }
    }
    for (&goal_id, goal) in &tracking.goals {
        let expected = expected_goals.remove(&goal_id).unwrap_or_default();
        if goal.corrections != expected {
            return Err(format!(
                "goal {} protection state does not match applied correction receipts",
                goal_id.0
            ));
        }
    }
    for (&task_id, entry) in &tracking.tasks {
        let expected = expected_tasks.remove(&task_id).unwrap_or_default();
        if entry.corrections != expected {
            return Err(format!(
                "tracked task {} protection state does not match applied correction receipts",
                task_id.get()
            ));
        }
    }
    if let Some((goal_id, _)) = expected_goals.iter().next() {
        return Err(format!(
            "goal {} protection state does not match applied correction receipts",
            goal_id.0
        ));
    }
    if let Some((task_id, _)) = expected_tasks.iter().next() {
        return Err(format!(
            "tracked task {} protection state does not match applied correction receipts",
            task_id.get()
        ));
    }
    Ok(())
}

pub(super) fn validate_correction_protection(tracking: &Tracking) -> Result<(), String> {
    for (&goal_id, goal) in &tracking.goals {
        for (&field, correction) in &goal.corrections {
            validate_goal_correction_link(goal_id, &goal.evidence, field, correction, tracking)?;
        }
    }
    for (&task_id, entry) in &tracking.tasks {
        for (&field, correction) in &entry.corrections {
            validate_task_correction_link(task_id, &entry.evidence, field, correction, tracking)?;
        }
    }
    let mut receipts: Vec<_> = tracking.applied.values().collect();
    receipts.sort_by_key(|receipt| receipt.proposal.base.get());
    validate_protection_replay(tracking, &receipts)
}

fn validate_goal_completion(
    goal_id: GoalId,
    goal: &Goal,
    tracking: &Tracking,
    task_by_id: &HashMap<TaskIdData, &TaskData>,
    receipts: &[&Receipt],
) -> Result<(), String> {
    if goal.status != GoalStatus::Completed || is_legacy_origin(&goal.origin) {
        return Ok(());
    }
    let label = format!("goal {}", goal_id.0);
    let mut latest: Option<(&Receipt, usize, ReceiptAction)> = None;
    for receipt in receipts {
        for effect in &receipt.effects {
            if effect.target != ReceiptTarget::Goal(goal_id) || effect.field != Field::Status {
                continue;
            }
            if matches!(
                effect.action,
                ReceiptAction::Complete | ReceiptAction::Invalidate
            ) {
                latest = Some((receipt, effect.operation, effect.action));
            }
        }
    }
    let Some((receipt, operation, ReceiptAction::Complete)) = latest else {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    };
    let Some(source) = receipt.sources.get(operation) else {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    };
    if receipt.correction {
        if source.kind != SourceKind::UserRequest {
            return Err(format!(
                "{label} completed without a legal completion source"
            ));
        }
        return Ok(());
    }
    let SourceKind::Verified {
        goal: owner,
        task: target,
        requirement,
        criteria,
    } = &source.kind
    else {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    };
    if *owner != goal_id || *requirement != goal.requirement {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    }
    validate_verified_criteria(goal, *requirement, criteria, &label)?;
    if !goal
        .criteria
        .iter()
        .all(|criterion| criteria.contains(criterion))
    {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    }
    let Some(target_task) = task_by_id.get(target) else {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    };
    let Some(target_entry) = tracking.tasks.get(target) else {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    };
    if target_entry.goal != goal_id
        || target_entry.merged_into.is_some()
        || target_task.phase() != Phase::Completed
    {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    }
    let mut required = tracking
        .tasks
        .iter()
        .filter(|(_, entry)| entry.goal == goal_id && entry.merged_into.is_none())
        .filter_map(|(task_id, _)| task_by_id.get(task_id).map(|task| (*task_id, task)))
        .filter(|(_, task)| task.phase() != Phase::Cancelled)
        .peekable();
    if required.peek().is_none() || !required.all(|(_, task)| task.phase() == Phase::Completed) {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    }
    Ok(())
}

fn validate_task_completion(
    task_id: TaskIdData,
    entry: &super::TrackedTask,
    owner_goal: &Goal,
    receipts: &[&Receipt],
) -> Result<(), String> {
    if is_legacy_origin(&owner_goal.origin) {
        return Ok(());
    }
    let label = format!("tracked task {}", task_id.get());
    let mut latest: Option<(&Receipt, usize, ReceiptAction)> = None;
    for receipt in receipts {
        for effect in &receipt.effects {
            if effect.target != ReceiptTarget::Task(task_id) || effect.field != Field::Status {
                continue;
            }
            if matches!(
                effect.action,
                ReceiptAction::Complete | ReceiptAction::Invalidate
            ) {
                latest = Some((receipt, effect.operation, effect.action));
            }
        }
    }
    let Some((receipt, operation, ReceiptAction::Complete)) = latest else {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    };
    let Some(source) = receipt.sources.get(operation) else {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    };
    if receipt.correction {
        if source.kind != SourceKind::UserRequest {
            return Err(format!(
                "{label} completed without a legal completion source"
            ));
        }
        return Ok(());
    }
    let SourceKind::Verified {
        goal: owner,
        task: target,
        requirement,
        criteria,
    } = &source.kind
    else {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    };
    if *owner != entry.goal || *target != task_id {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    }
    validate_verified_criteria(owner_goal, *requirement, criteria, &label)?;
    let required = if entry.criteria.is_empty() {
        &owner_goal.criteria
    } else {
        &entry.criteria
    };
    if !required
        .iter()
        .all(|criterion| criteria.contains(criterion))
    {
        return Err(format!(
            "{label} completed without a legal completion source"
        ));
    }
    Ok(())
}

pub(super) fn validate_completion_sources(
    tracking: &Tracking,
    task_by_id: &HashMap<TaskIdData, &TaskData>,
) -> Result<(), String> {
    let mut receipts: Vec<_> = tracking.applied.values().collect();
    receipts.sort_by_key(|receipt| receipt.proposal.base.get());
    for (&goal_id, goal) in &tracking.goals {
        validate_goal_completion(goal_id, goal, tracking, task_by_id, &receipts)?;
    }
    for (&task_id, entry) in &tracking.tasks {
        let Some(task) = task_by_id.get(&task_id) else {
            continue;
        };
        if task.phase() != Phase::Completed {
            continue;
        }
        let Some(owner_goal) = tracking.goals.get(&entry.goal) else {
            continue;
        };
        validate_task_completion(task_id, entry, owner_goal, &receipts)?;
    }
    Ok(())
}
