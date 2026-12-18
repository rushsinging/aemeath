//! V3 snapshot vocabulary shared by the canonical writer and strict reader.
mod decode;
mod encode;
mod ids;

use super::*;
use crate::domain::tracking::{
    Change, Correction, EvidenceTarget, Field, Goal, GoalId, GoalRef, GoalStatus, Operation, Phase,
    Proposal, Receipt, ReceiptAction, ReceiptEffect, ReceiptTarget, Reference, Source, SourceKind,
    TaskRef, TrackedTask, Tracking,
};
pub(super) use decode::decode_v3;
use std::collections::BTreeMap;

fn invalid_tracking(message: impl Into<String>) -> TaskSnapshotCodecError {
    TaskSnapshotCodecError::InvalidTracking {
        message: message.into(),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotWireV3 {
    schema_version: u64,
    revision: String,
    tasks: Vec<TaskWireV3>,
    next_task_id: String,
    next_batch_id: String,
    current_batch: Option<String>,
    batches: Vec<BatchWireV3>,
    tracking: TrackingWireV3,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskWireV3 {
    id: String,
    batch: String,
    seq: u64,
    subject: String,
    description: String,
    active_form: Option<String>,
    session_id: Option<String>,
    tags: Vec<String>,
    blocked_by: Vec<String>,
    status: TaskStatusData,
    phase: PhaseWireV3,
    priority: TaskPriorityData,
    created_at: u64,
    updated_at: u64,
    started_at: Option<u64>,
    completed_at: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchWireV3 {
    id: String,
    summary: Option<String>,
    status: BatchStatusData,
    created_at: u64,
    last_active_turn: u64,
    silence_turns: u64,
}

impl From<&TaskData> for TaskWireV3 {
    fn from(task: &TaskData) -> Self {
        Self {
            id: task.id().get().to_string(),
            batch: task.batch().get().to_string(),
            seq: task.seq(),
            subject: task.subject().to_owned(),
            description: task.description().to_owned(),
            active_form: task.active_form().map(str::to_owned),
            session_id: task.session_id().map(str::to_owned),
            tags: task.tags().to_vec(),
            blocked_by: task.blocked_by().iter().map(ToString::to_string).collect(),
            status: task.status(),
            phase: task.phase().into(),
            priority: task.priority(),
            created_at: task.created_at(),
            updated_at: task.updated_at(),
            started_at: task.started_at(),
            completed_at: task.completed_at(),
        }
    }
}

impl From<&BatchData> for BatchWireV3 {
    fn from(batch: &BatchData) -> Self {
        Self {
            id: batch.id().get().to_string(),
            summary: batch.summary().map(str::to_owned),
            status: batch.status(),
            created_at: batch.created_at(),
            last_active_turn: batch.last_active_turn(),
            silence_turns: batch.silence_turns(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackingWireV3 {
    goals: Vec<GoalWireV3>,
    tracked_tasks: Vec<TrackedTaskWireV3>,
    focus: Option<String>,
    last_goal: String,
    applied: Vec<AppliedWireV3>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalWireV3 {
    id: String,
    batch: String,
    origin: String,
    description: String,
    criteria: Vec<String>,
    requirement: String,
    revision: String,
    status: GoalStatusWireV3,
    corrections: Vec<CorrectionWireV3>,
    evidence: Vec<SourceWireV3>,
    eligible_proofs: Vec<ProofWireV3>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackedTaskWireV3 {
    task_id: String,
    goal: String,
    criteria: Vec<String>,
    revision: String,
    evidence: Vec<SourceWireV3>,
    corrections: Vec<CorrectionWireV3>,
    merged_into: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CorrectionWireV3 {
    field: FieldWireV3,
    revision: String,
    event: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProofWireV3 {
    task_id: String,
    event: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceWireV3 {
    event: String,
    kind: SourceKindWireV3,
    summary: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum SourceKindWireV3 {
    UserRequest,
    ModelReport,
    EditSucceeded,
    AgentExited,
    ExecutionStarted {
        goal: String,
        task: String,
        requirement: String,
    },
    Blocker {
        goal: String,
        task: String,
        requirement: String,
    },
    Verified {
        goal: String,
        task: String,
        requirement: String,
        criteria: Vec<String>,
    },
    Counterexample {
        goal: String,
        task: String,
        requirement: String,
    },
    SameWork {
        keep: String,
        remove: String,
    },
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum GoalStatusWireV3 {
    Active,
    Paused,
    Completed,
    Cancelled,
}

impl From<GoalStatus> for GoalStatusWireV3 {
    fn from(status: GoalStatus) -> Self {
        match status {
            GoalStatus::Active => Self::Active,
            GoalStatus::Paused => Self::Paused,
            GoalStatus::Completed => Self::Completed,
            GoalStatus::Cancelled => Self::Cancelled,
        }
    }
}

impl From<GoalStatusWireV3> for GoalStatus {
    fn from(status: GoalStatusWireV3) -> Self {
        match status {
            GoalStatusWireV3::Active => Self::Active,
            GoalStatusWireV3::Paused => Self::Paused,
            GoalStatusWireV3::Completed => Self::Completed,
            GoalStatusWireV3::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum PhaseWireV3 {
    Pending,
    InProgress,
    Blocked,
    Paused,
    Completed,
    Cancelled,
    Deleted,
}

impl From<Phase> for PhaseWireV3 {
    fn from(phase: Phase) -> Self {
        match phase {
            Phase::Pending => Self::Pending,
            Phase::InProgress => Self::InProgress,
            Phase::Blocked => Self::Blocked,
            Phase::Paused => Self::Paused,
            Phase::Completed => Self::Completed,
            Phase::Cancelled => Self::Cancelled,
            Phase::Deleted => Self::Deleted,
        }
    }
}

impl From<PhaseWireV3> for Phase {
    fn from(phase: PhaseWireV3) -> Self {
        match phase {
            PhaseWireV3::Pending => Self::Pending,
            PhaseWireV3::InProgress => Self::InProgress,
            PhaseWireV3::Blocked => Self::Blocked,
            PhaseWireV3::Paused => Self::Paused,
            PhaseWireV3::Completed => Self::Completed,
            PhaseWireV3::Cancelled => Self::Cancelled,
            PhaseWireV3::Deleted => Self::Deleted,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum FieldWireV3 {
    Subject,
    Description,
    Status,
    Owner,
    Dependencies,
    Requirements,
}

impl From<Field> for FieldWireV3 {
    fn from(field: Field) -> Self {
        match field {
            Field::Subject => Self::Subject,
            Field::Description => Self::Description,
            Field::Status => Self::Status,
            Field::Owner => Self::Owner,
            Field::Dependencies => Self::Dependencies,
            Field::Requirements => Self::Requirements,
        }
    }
}

impl From<FieldWireV3> for Field {
    fn from(field: FieldWireV3) -> Self {
        match field {
            FieldWireV3::Subject => Self::Subject,
            FieldWireV3::Description => Self::Description,
            FieldWireV3::Status => Self::Status,
            FieldWireV3::Owner => Self::Owner,
            FieldWireV3::Dependencies => Self::Dependencies,
            FieldWireV3::Requirements => Self::Requirements,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ReferenceWireV3 {
    Existing { id: String },
    Local { id: u32 },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppliedWireV3 {
    key: String,
    proposal: ProposalWireV3,
    correction: bool,
    sources: Vec<SourceWireV3>,
    effects: Vec<EffectWireV3>,
    goal_locals: Vec<LocalBindingWireV3>,
    task_locals: Vec<LocalBindingWireV3>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalBindingWireV3 {
    local: u32,
    id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectWireV3 {
    operation: usize,
    action: EffectActionWireV3,
    target: EffectTargetWireV3,
    field: FieldWireV3,
}

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum EffectActionWireV3 {
    Protect,
    Unlock,
    Complete,
    Invalidate,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum EffectTargetWireV3 {
    Goal { id: String },
    Task { id: String },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposalWireV3 {
    base: String,
    key: String,
    changes: Vec<OperationWireV3>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OperationWireV3 {
    source: String,
    change: ChangeWireV3,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum ChangeWireV3 {
    AddGoal {
        local: u32,
        description: String,
        criteria: Vec<String>,
    },
    ReviseGoal {
        goal: ReferenceWireV3,
        description: String,
        criteria: Vec<String>,
    },
    Focus {
        goal: ReferenceWireV3,
    },
    SetGoal {
        goal: ReferenceWireV3,
        status: GoalStatusWireV3,
    },
    AddTask {
        local: u32,
        goal: ReferenceWireV3,
        subject: String,
        description: String,
        criteria: Vec<String>,
    },
    Rename {
        task: ReferenceWireV3,
        subject: String,
    },
    Describe {
        task: ReferenceWireV3,
        description: String,
    },
    SetPhase {
        task: ReferenceWireV3,
        phase: PhaseWireV3,
    },
    Reassign {
        task: ReferenceWireV3,
        goal: ReferenceWireV3,
    },
    Depend {
        task: ReferenceWireV3,
        blocked_by: ReferenceWireV3,
    },
    Unlink {
        task: ReferenceWireV3,
        blocked_by: ReferenceWireV3,
    },
    Merge {
        keep: ReferenceWireV3,
        remove: ReferenceWireV3,
    },
    UnlockTask {
        task: ReferenceWireV3,
        field: FieldWireV3,
    },
    UnlockGoal {
        goal: ReferenceWireV3,
        field: FieldWireV3,
    },
}
