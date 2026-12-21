use super::{message_facts::sanitized, AnalysisOutput, AnalysisRequest, Reason};
use task::tracking::{GoalId, GoalStatus, Operation, Reject, Source, TrackingEvent};
use task::{TaskIdData, TaskRevisionData, TaskSnapshotData, TaskStatusData};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fact {
    pub source: Source,
    pub run: String,
    pub execution: Option<String>,
    pub urgent: bool,
}

impl Fact {
    pub(super) fn identity(&self) -> String {
        match &self.execution {
            Some(call) => format!("execution:{}:{call}", self.run),
            None => self.source.event.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct GoalView {
    pub id: GoalId,
    pub description: String,
    pub criteria: Vec<String>,
    pub status: GoalStatus,
    pub requirement: TaskRevisionData,
}

#[derive(Clone, Debug)]
pub struct WorkView {
    pub id: TaskIdData,
    pub goal: GoalId,
    pub subject: String,
    pub status: TaskStatusData,
    pub phase: task::tracking::Phase,
}

/// No credentials, raw session history, task receipts or write capability.
#[derive(Clone, Debug)]
pub struct AnalysisBatch {
    pub goals: Vec<GoalView>,
    pub focus: Option<GoalId>,
    pub tasks: Vec<WorkView>,
    pub base: TaskRevisionData,
    pub first: u64,
    pub through: u64,
    /// Later accepted requests can qualify or withdraw earlier instructions.
    /// Context only. They cannot authorize operations until consumed.
    pub later_requests: Vec<String>,
    /// An incomplete lookahead permits an explicit NoChange only.
    pub later_requests_omitted: bool,
    pub facts: Vec<Fact>,
}

impl AnalysisBatch {
    pub fn new(snapshot: &TaskSnapshotData, facts: Vec<Fact>) -> Self {
        let tracking = snapshot.tracking();
        let goals = tracking
            .goals()
            .filter(|goal| Some(goal.batch) == snapshot.current_batch())
            .map(|goal| GoalView {
                id: goal.id,
                description: sanitized(&goal.description),
                criteria: goal.criteria.iter().map(|item| sanitized(item)).collect(),
                status: goal.status,
                requirement: goal.requirement,
            })
            .collect();
        let tasks = snapshot
            .tasks()
            .iter()
            .filter(|item| Some(item.batch()) == snapshot.current_batch())
            .filter_map(|item| {
                let tracked = tracking.task(item.id())?;
                tracked.merged_into.is_none().then(|| WorkView {
                    id: item.id(),
                    goal: tracked.goal,
                    subject: sanitized(item.subject()),
                    status: item.status(),
                    phase: item.phase(),
                })
            })
            .collect();
        Self {
            goals,
            focus: tracking.focus().filter(|id| {
                tracking
                    .goal(*id)
                    .is_some_and(|goal| Some(goal.batch) == snapshot.current_batch())
            }),
            tasks,
            facts,
            base: snapshot.revision(),
            first: 0,
            through: 0,
            later_requests: Vec::new(),
            later_requests_omitted: false,
        }
    }
}

/// An empty Changes payload is invalid. Only an explicit NoChange may
/// acknowledge a batch without proposing any operation.
pub enum Decision {
    NoChange,
    /// A billed response without a usable proposal. Never acknowledges input.
    Rejected(Reason),
    Changes(Vec<Operation>),
}

#[async_trait::async_trait]
pub trait TaskAnalyzer: Send + Sync {
    /// Reservation for the complete encoded input including protocol overhead.
    /// Usage above the reservation is charged but never published.
    fn input_tokens(&self, batch: &AnalysisBatch) -> u32;
    /// None means that this batch cannot be answered by a candidate scorer.
    fn scoring_tokens(&self, batch: &AnalysisBatch) -> Option<u32> {
        (!batch.goals.is_empty()).then(|| self.input_tokens(batch))
    }
    async fn analyze(
        &self,
        request: AnalysisRequest,
        batch: AnalysisBatch,
    ) -> Result<AnalysisOutput<Decision>, Reason>;
}

pub struct TaskCommit<'a> {
    pub session: &'a str,
    pub binding: uuid::Uuid,
    /// An off/on transition revokes notifications even for the same binding.
    pub task_epoch: u64,
    pub through: u64,
    /// Stable input identities for this window only. A retry must not mark
    /// later, merely queued facts as consumed.
    pub consumed: &'a [String],
    pub snapshot: &'a TaskSnapshotData,
    pub events: &'a [TrackingEvent],
}

/// A short atomic installation. Dropping it must discard the staged candidate.
pub type InstallCheckpoint<'a> = Box<dyn FnOnce() -> Result<(), Reject> + 'a>;

pub trait TaskCheckpoint: Send + Sync {
    /// Read-only resume. The original session messages are never re-enqueued.
    fn position(&self, _session: &str) -> (u64, std::collections::HashSet<String>) {
        Default::default()
    }

    /// Stage privately outside commit locks. The returned operation runs under
    /// commit protection and must not re-enter the store, scheduler or config.
    /// Failure at either boundary leaves the previous checkpoint intact.
    fn stage(&self, commit: &TaskCommit<'_>) -> Result<InstallCheckpoint<'_>, Reject>;
    /// Notify after a successful commit, outside all commit locks. Use its
    /// exact snapshot and reject a binding that has since been replaced.
    fn published(&self, commit: &TaskCommit<'_>);
}
