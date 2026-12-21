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
        src: i64,
        id: i64,
        text: String,
        criteria: Vec<String>,
    },
    Revise {
        src: i64,
        goal: i64,
        text: String,
        criteria: Vec<String>,
    },
    AddTask {
        src: i64,
        goal: i64,
        text: String,
    },
    Rename {
        src: i64,
        task: i64,
        text: String,
    },
    MoveTask {
        src: i64,
        task: i64,
        goal: i64,
    },
    Focus {
        src: i64,
        goal: i64,
    },
    Goal {
        src: i64,
        goal: i64,
        status: String,
    },
    Task {
        src: i64,
        task: i64,
        status: String,
    },
    Merge {
        src: i64,
        task: i64,
        remove: i64,
    },
}

impl Op {
    fn kind(&self) -> &'static str {
        match self {
            Self::AddGoal { .. } => "add_goal",
            Self::Revise { .. } => "revise",
            Self::AddTask { .. } => "add_task",
            Self::Rename { .. } => "rename",
            Self::MoveTask { .. } => "move_task",
            Self::Focus { .. } => "focus",
            Self::Goal { .. } => "goal",
            Self::Task { .. } => "task",
            Self::Merge { .. } => "merge",
        }
    }
}

/// Bounded, redacted rejection metadata. It only carries fixed codes and
/// clamped numeric references, never user text or raw model output.
#[derive(Debug)]
pub(super) struct Rejection {
    reason: Reason,
    cause: &'static str,
    op: Option<usize>,
    kind: Option<&'static str>,
    evidence: Option<&'static str>,
    reference: Option<i64>,
}

impl Rejection {
    fn new(reason: Reason, cause: &'static str) -> Self {
        Self {
            reason,
            cause,
            op: None,
            kind: None,
            evidence: None,
            reference: None,
        }
    }

    fn reference(mut self, value: i64) -> Self {
        self.reference = Some(value);
        self
    }

    fn evidence(mut self, code: &'static str) -> Self {
        self.evidence = Some(code);
        self
    }

    fn at(mut self, index: usize, kind: &'static str) -> Self {
        self.op = Some(index);
        self.kind = Some(kind);
        self
    }

    #[cfg(test)]
    pub(super) fn cause(&self) -> &'static str {
        self.cause
    }

    pub(super) fn diagnostic(&self) -> String {
        const MAX_OP_INDEX: usize = 999;
        let op = self.op.map_or_else(
            || "-".to_string(),
            |index| index.min(MAX_OP_INDEX).to_string(),
        );
        let reference = self.reference.map_or_else(
            || "-".to_string(),
            |value| {
                if (-999_999..=999_999).contains(&value) {
                    value.to_string()
                } else {
                    "large".to_string()
                }
            },
        );
        format!(
            "task analysis proposal rejected: reason={:?} cause={} op={} kind={} evidence={} ref={}",
            self.reason,
            self.cause,
            op,
            self.kind.unwrap_or("-"),
            self.evidence.unwrap_or("-"),
            reference,
        )
    }
}

fn local(id: i64) -> Result<u32, Rejection> {
    if id == 0 {
        return Err(Rejection::new(InvalidReference, "local_id_zero").reference(id));
    }
    if id > 0 {
        return Err(Rejection::new(InvalidReference, "local_id_not_negative").reference(id));
    }
    id.unsigned_abs()
        .try_into()
        .map_err(|_| Rejection::new(InvalidReference, "local_id_out_of_range").reference(id))
}

fn goal_status(value: &str) -> Result<GoalStatus, Rejection> {
    match value {
        "active" => Ok(GoalStatus::Active),
        "paused" => Ok(GoalStatus::Paused),
        "cancelled" => Ok(GoalStatus::Cancelled),
        "completed" => Ok(GoalStatus::Completed),
        _ => Err(Rejection::new(InvalidProposal, "unknown_goal_status")),
    }
}

fn phase(value: &str) -> Result<Phase, Rejection> {
    match value {
        "pending" => Ok(Phase::Pending),
        "in_progress" => Ok(Phase::InProgress),
        "blocked" => Ok(Phase::Blocked),
        "paused" => Ok(Phase::Paused),
        "cancelled" => Ok(Phase::Cancelled),
        "completed" => Ok(Phase::Completed),
        _ => Err(Rejection::new(InvalidProposal, "unknown_task_status")),
    }
}

fn exact_goal(id: i64, batch: &AnalysisBatch) -> Result<GoalRef, Rejection> {
    if id <= 0 {
        return Err(Rejection::new(InvalidReference, "goal_ref_not_positive").reference(id));
    }
    let id = u64::try_from(id)
        .map_err(|_| Rejection::new(InvalidReference, "goal_ref_out_of_range").reference(id))?;
    batch
        .goals
        .iter()
        .find(|goal| goal.id == GoalId(id))
        .map(|goal| Reference::Existing(goal.id))
        .ok_or_else(|| Rejection::new(InvalidReference, "unknown_goal").reference(id as i64))
}

fn exact_task(id: i64, batch: &AnalysisBatch) -> Result<Reference<TaskIdData>, Rejection> {
    if id <= 0 {
        return Err(Rejection::new(InvalidReference, "task_ref_not_positive").reference(id));
    }
    let id = u64::try_from(id)
        .map_err(|_| Rejection::new(InvalidReference, "task_ref_out_of_range").reference(id))?;
    batch
        .tasks
        .iter()
        .find(|task| task.id == TaskIdData::new(id))
        .map(|task| Reference::Existing(task.id))
        .ok_or_else(|| Rejection::new(InvalidReference, "unknown_task").reference(id as i64))
}

/// Existing goals are positive catalog IDs; local goals are negative IDs that
/// must have been defined earlier by an `add_goal` operation in this reply.
fn goal_reference(
    id: i64,
    locals: &BTreeSet<u32>,
    batch: &AnalysisBatch,
) -> Result<GoalRef, Rejection> {
    if id > 0 {
        return exact_goal(id, batch);
    }
    let key = local(id)?;
    locals
        .contains(&key)
        .then_some(Reference::Local(key))
        .ok_or_else(|| Rejection::new(InvalidReference, "undefined_local_goal").reference(id))
}

fn source_kind_code(kind: &SourceKind) -> &'static str {
    match kind {
        SourceKind::UserRequest => "user",
        SourceKind::Verified { .. } => "verified",
        SourceKind::Counterexample { .. } => "counterexample",
        SourceKind::ExecutionStarted(_) => "started",
        SourceKind::Blocker(_) => "blocker",
        SourceKind::SameWork { .. } => "same_work",
        SourceKind::EditSucceeded | SourceKind::AgentExited | SourceKind::ModelReport => "report",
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

fn build(
    op: Op,
    index: usize,
    locals: &mut BTreeSet<u32>,
    batch: &AnalysisBatch,
) -> Result<(i64, Change), Rejection> {
    Ok(match op {
        Op::AddGoal {
            src,
            id,
            text,
            criteria,
        } => {
            let key = local(id)?;
            if !locals.insert(key) {
                return Err(Rejection::new(InvalidReference, "duplicate_local_goal").reference(id));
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
            goal,
            text,
            criteria,
        } => (
            src,
            Change::ReviseGoal {
                goal: goal_reference(goal, locals, batch)?,
                description: text,
                criteria,
            },
        ),
        Op::AddTask { src, goal, text } => (
            src,
            Change::AddTask {
                local: u32::try_from(index)
                    .map_err(|_| Rejection::new(InvalidProposal, "too_many_ops"))?,
                goal: goal_reference(goal, locals, batch)?,
                subject: text.clone(),
                description: text,
                criteria: Vec::new(),
            },
        ),
        Op::Rename {
            src,
            task: id,
            text,
        } => (src, Change::Rename(exact_task(id, batch)?, text)),
        Op::MoveTask {
            src,
            task: id,
            goal,
        } => (
            src,
            Change::Reassign(exact_task(id, batch)?, goal_reference(goal, locals, batch)?),
        ),
        Op::Focus { src, goal } => (src, Change::Focus(goal_reference(goal, locals, batch)?)),
        Op::Goal {
            src,
            goal: id,
            status,
        } => (
            src,
            Change::SetGoal(goal_reference(id, locals, batch)?, goal_status(&status)?),
        ),
        Op::Task {
            src,
            task: id,
            status,
        } => (
            src,
            Change::SetPhase(exact_task(id, batch)?, phase(&status)?),
        ),
        Op::Merge { src, task, remove } => (
            src,
            Change::Merge {
                keep: exact_task(task, batch)?,
                remove: exact_task(remove, batch)?,
            },
        ),
    })
}

pub(super) fn parse(text: &str, batch: &AnalysisBatch) -> Result<Decision, Reason> {
    parse_detailed(text, batch).map_err(|rejection| {
        log::warn!(target: crate::LOG_TARGET, "{}", rejection.diagnostic());
        rejection.reason
    })
}

pub(super) fn parse_detailed(text: &str, batch: &AnalysisBatch) -> Result<Decision, Rejection> {
    if text.trim().is_empty() {
        return Err(Rejection::new(Reason::EmptyResponse, "empty_response"));
    }
    let reply: Reply =
        serde_json::from_str(text).map_err(|_| Rejection::new(InvalidProposal, "reply_schema"))?;
    let Reply::Change { ops } = reply else {
        return Ok(Decision::NoChange);
    };
    if ops.is_empty() {
        return Err(Rejection::new(InvalidProposal, "empty_ops"));
    }
    if batch.later_requests_omitted {
        return Err(Rejection::new(InvalidProposal, "lookahead_incomplete"));
    }
    let mut locals = BTreeSet::new();
    let mut changes = Vec::with_capacity(ops.len());
    for (index, op) in ops.into_iter().enumerate() {
        let kind = op.kind();
        let (src, change) =
            build(op, index, &mut locals, batch).map_err(|rejection| rejection.at(index, kind))?;
        let raw_index = src
            .checked_sub(1)
            .ok_or_else(|| Rejection::new(InvalidReference, "src_out_of_range").reference(src))?;
        let source_index = usize::try_from(raw_index)
            .map_err(|_| Rejection::new(InvalidReference, "src_out_of_range").reference(src))?;
        let source = &batch
            .facts
            .get(source_index)
            .ok_or_else(|| Rejection::new(InvalidReference, "src_out_of_range").reference(src))?
            .source;
        if !authorized(&source.kind, &change) {
            return Err(
                Rejection::new(InsufficientEvidence, "evidence_does_not_authorize_op")
                    .evidence(source_kind_code(&source.kind))
                    .at(index, kind),
            );
        }
        changes.push(Operation {
            source: source.event.clone(),
            change,
        });
    }
    Ok(Decision::Changes(changes))
}
