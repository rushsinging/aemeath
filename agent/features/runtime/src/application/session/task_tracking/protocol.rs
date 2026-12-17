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
}

/// No credentials, raw session history, task receipts or write capability.
#[derive(Clone, Debug)]
pub struct AnalysisBatch {
    pub goals: Vec<GoalView>,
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
    pub(super) fn new(snapshot: &TaskSnapshotData, facts: Vec<Fact>) -> Self {
        let tracking = snapshot.tracking();
        let goals = tracking
            .goals()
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
            .filter_map(|item| {
                let tracked = tracking.task(item.id())?;
                tracked.merged_into.is_none().then(|| WorkView {
                    id: item.id(),
                    goal: tracked.goal,
                    subject: sanitized(item.subject()),
                    status: item.status(),
                })
            })
            .collect();
        Self {
            goals,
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
    Changes(Vec<Operation>),
}

#[async_trait::async_trait]
pub trait TaskAnalyzer: Send + Sync {
    /// Upper bound for the complete encoded input including protocol overhead.
    fn input_tokens(&self, batch: &AnalysisBatch) -> u32;
    async fn analyze(
        &self,
        request: AnalysisRequest,
        batch: AnalysisBatch,
    ) -> Result<AnalysisOutput<Decision>, Reason>;
}

pub struct TaskCommit<'a> {
    pub session: &'a str,
    pub binding: uuid::Uuid,
    pub through: u64,
    pub snapshot: &'a TaskSnapshotData,
    pub events: &'a [TrackingEvent],
}

/// A short atomic installation. Dropping it must discard the staged candidate.
pub type InstallCheckpoint<'a> = Box<dyn FnOnce() -> Result<(), Reject> + 'a>;

pub trait TaskCheckpoint: Send + Sync {
    /// Stage privately outside commit locks. The returned operation runs under
    /// commit protection and must not re-enter the store, scheduler or config.
    /// Failure at either boundary leaves the previous checkpoint intact.
    fn stage(&self, commit: &TaskCommit<'_>) -> Result<InstallCheckpoint<'_>, Reject>;
    /// Notify only after a successful publication, using its exact snapshot.
    fn published(&self, commit: &TaskCommit<'_>);
}
