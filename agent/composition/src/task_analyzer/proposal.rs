use runtime::composition::{AnalysisBatch, Decision};
use sdk::task::TaskAnalysisReason::{
    self as Reason, InsufficientEvidence, InvalidProposal, InvalidReference,
};
use serde::Deserialize;
use std::collections::BTreeSet;
use task::tracking::{
    Change, GoalId, GoalRef, GoalStatus, Operation, Phase, Reference, SourceKind,
};
use task::TaskIdData;

#[derive(Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    None {},
    Change { ops: Vec<Op> },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Op {
    AddGoal {
        src: usize,
        id: i64,
        text: String,
        criteria: Vec<String>,
    },
    Revise {
        src: usize,
        goal: u64,
        text: String,
        criteria: Vec<String>,
    },
    AddTask {
        src: usize,
        goal: i64,
        text: String,
    },
    Rename {
        src: usize,
        task: u64,
        text: String,
    },
    MoveTask {
        src: usize,
        task: u64,
        goal: i64,
    },
    Focus {
        src: usize,
        goal: i64,
    },
    Goal {
        src: usize,
        goal: u64,
        status: String,
    },
    Task {
        src: usize,
        task: u64,
        status: String,
    },
    Merge {
        src: usize,
        task: u64,
        remove: u64,
    },
}

fn local(id: i64) -> Result<u32, Reason> {
    if id >= 0 {
        return Err(InvalidReference);
    }
    id.unsigned_abs().try_into().map_err(|_| InvalidReference)
}

fn goal_status(value: &str) -> Result<GoalStatus, Reason> {
    match value {
        "active" => Ok(GoalStatus::Active),
        "paused" => Ok(GoalStatus::Paused),
        "cancelled" => Ok(GoalStatus::Cancelled),
        "completed" => Ok(GoalStatus::Completed),
        _ => Err(InvalidProposal),
    }
}

fn phase(value: &str) -> Result<Phase, Reason> {
    match value {
        "pending" => Ok(Phase::Pending),
        "in_progress" => Ok(Phase::InProgress),
        "blocked" => Ok(Phase::Blocked),
        "paused" => Ok(Phase::Paused),
        "cancelled" => Ok(Phase::Cancelled),
        "completed" => Ok(Phase::Completed),
        _ => Err(InvalidProposal),
    }
}

/// Only the local catalog can supply evidence. The domain rechecks membership,
/// requirement revision, coverage, correction locks and the full transition.
fn authorized(kind: &SourceKind, change: &Change) -> bool {
    use Reference::Existing;
    match (kind, change) {
        (
            SourceKind::UserRequest,
            Change::SetGoal(_, GoalStatus::Completed)
            | Change::SetPhase(_, Phase::Completed)
            | Change::Merge { .. },
        ) => false,
        (SourceKind::UserRequest, _) => true,
        (SourceKind::Verified { task, .. }, Change::SetPhase(Existing(id), Phase::Completed))
        | (
            SourceKind::Counterexample { task, .. },
            Change::SetPhase(Existing(id), Phase::Pending | Phase::InProgress),
        ) => task == id,
        (
            SourceKind::Verified { goal, .. },
            Change::SetGoal(Existing(id), GoalStatus::Completed),
        ) => goal == id,
        (SourceKind::ExecutionStarted(t), Change::SetPhase(Existing(id), Phase::InProgress))
        | (SourceKind::Blocker(t), Change::SetPhase(Existing(id), Phase::Blocked)) => t.task == *id,
        (
            SourceKind::SameWork { keep, remove },
            Change::Merge {
                keep: Existing(a),
                remove: Existing(b),
            },
        ) => keep == a && remove == b,
        _ => false,
    }
}

pub(super) fn parse(text: &str, batch: &AnalysisBatch) -> Result<Decision, Reason> {
    if text.trim().is_empty() {
        return Err(Reason::EmptyResponse);
    }
    let reply: Reply = serde_json::from_str(text).map_err(|_| InvalidProposal)?;
    let Reply::Change { ops } = reply else {
        return Ok(Decision::NoChange);
    };
    if ops.is_empty() || batch.later_requests_omitted {
        return Err(InvalidProposal);
    }
    let goal = |id: u64| {
        batch
            .goals
            .iter()
            .find(|g| g.id == GoalId(id))
            .map(|g| Reference::Existing(g.id))
            .ok_or(InvalidReference)
    };
    let task = |id: u64| {
        batch
            .tasks
            .iter()
            .find(|t| t.id == TaskIdData::new(id))
            .map(|t| Reference::Existing(t.id))
            .ok_or(InvalidReference)
    };
    let mut locals = BTreeSet::new();
    let mut changes = Vec::with_capacity(ops.len());
    for (index, op) in ops.into_iter().enumerate() {
        let resolve = |id: i64| -> Result<GoalRef, Reason> {
            if let Ok(id) = u64::try_from(id) {
                return goal(id);
            }
            let key = local(id)?;
            locals
                .contains(&key)
                .then_some(Reference::Local(key))
                .ok_or(InvalidReference)
        };
        let (src, change) = match op {
            Op::AddGoal {
                src,
                id,
                text,
                criteria,
            } => {
                let key = local(id)?;
                if !locals.insert(key) {
                    return Err(InvalidReference);
                }
                (
                    src,
                    Change::AddGoal {
                        local: key,
                        description: text,
                        criteria,
                    },
                )
            }
            Op::Revise {
                src,
                goal: id,
                text,
                criteria,
            } => (
                src,
                Change::ReviseGoal {
                    goal: goal(id)?,
                    description: text,
                    criteria,
                },
            ),
            Op::AddTask { src, goal, text } => (
                src,
                Change::AddTask {
                    local: u32::try_from(index).map_err(|_| InvalidProposal)?,
                    goal: resolve(goal)?,
                    subject: text.clone(),
                    description: text,
                    criteria: Vec::new(),
                },
            ),
            Op::Rename {
                src,
                task: id,
                text,
            } => (src, Change::Rename(task(id)?, text)),
            Op::MoveTask {
                src,
                task: id,
                goal,
            } => (src, Change::Reassign(task(id)?, resolve(goal)?)),
            Op::Focus { src, goal } => (src, Change::Focus(resolve(goal)?)),
            Op::Goal {
                src,
                goal: id,
                status,
            } => (src, Change::SetGoal(goal(id)?, goal_status(&status)?)),
            Op::Task {
                src,
                task: id,
                status,
            } => (src, Change::SetPhase(task(id)?, phase(&status)?)),
            Op::Merge {
                src,
                task: id,
                remove,
            } => (
                src,
                Change::Merge {
                    keep: task(id)?,
                    remove: task(remove)?,
                },
            ),
        };
        let source = &batch
            .facts
            .get(src.checked_sub(1).ok_or(InvalidReference)?)
            .ok_or(InvalidReference)?
            .source;
        if !authorized(&source.kind, &change) {
            return Err(InsufficientEvidence);
        }
        changes.push(Operation {
            source: source.event.clone(),
            change,
        });
    }
    Ok(Decision::Changes(changes))
}
