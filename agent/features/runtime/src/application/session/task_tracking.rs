//! A binding lives exactly as long as one committed session incarnation.
//! Workers hold neither a run lease nor the main model's input or event ports.
mod message_facts;
mod protocol;
mod queue;
#[cfg(test)]
mod tests;
mod worker;

use super::task_analysis::{
    AnalysisOutput, AnalysisRequest, TaskAnalysis, TaskCapture, TaskDenial,
};
use crate::application::constants::{SUMMARY_BYTES, TASK_BATCH_SIZE, TASK_FACT_LIMIT};
use crate::ports::{ContextRequestData, RunStepReceiptData};
use parking_lot::Mutex;
pub use protocol::*;
use sdk::task::TaskAnalysisReason as Reason;
use share::message::Message;
use std::{collections::HashSet, sync::Arc};
use task::tracking::{Source, SourceKind};
use task::TaskAccess;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct Ports {
    analyzer: Arc<dyn TaskAnalyzer>,
    checkpoint: Arc<dyn TaskCheckpoint>,
}

impl TaskAnalysis {
    pub fn with_analyzer(mut self, analyzer: Arc<dyn TaskAnalyzer>) -> Self {
        self.analyzer = Some(analyzer);
        self
    }

    pub(crate) fn with_session_checkpoint(mut self, checkpoint: Arc<dyn TaskCheckpoint>) -> Self {
        if self.analyzer.is_some() && self.checkpoint.is_none() {
            self.checkpoint = Some(checkpoint);
        }
        self
    }

    pub fn with_checkpoint(mut self, checkpoint: Arc<dyn TaskCheckpoint>) -> Self {
        self.checkpoint = Some(checkpoint);
        self
    }

    pub fn with_tracking(
        self,
        analyzer: Arc<dyn TaskAnalyzer>,
        checkpoint: Arc<dyn TaskCheckpoint>,
    ) -> Self {
        self.with_analyzer(analyzer).with_checkpoint(checkpoint)
    }
}

pub(crate) struct Binding {
    analysis: Arc<TaskAnalysis>,
    task: Arc<dyn TaskAccess>,
    current: Mutex<Option<Arc<Lane>>>,
    /// 当前 chat 调用的 SDK 事件通道弱引用；不持有通道，chat 结束后升级失败。
    chat_sender: Mutex<Option<tokio::sync::mpsc::WeakUnboundedSender<sdk::ChatEvent>>>,
}

impl Binding {
    pub(crate) fn new(
        analysis: Arc<TaskAnalysis>,
        task: Arc<dyn TaskAccess>,
        session: &str,
    ) -> Arc<Self> {
        let this = Arc::new(Self {
            analysis,
            task,
            current: Mutex::default(),
            chat_sender: Mutex::default(),
        });
        this.rebind(session);
        this
    }

    pub(crate) fn current(&self, session: &str) -> Option<Arc<Lane>> {
        self.current
            .lock()
            .as_ref()
            .filter(|lane| lane.session == session)
            .cloned()
    }

    /// 绑定当前 chat 调用的事件通道。弱引用不会阻止 `ChatStream` 随 chat
    /// 任务结束关闭，后续绑定覆盖为最新 chat。
    pub(crate) fn bind_chat_sender(
        &self,
        sender: &tokio::sync::mpsc::UnboundedSender<sdk::ChatEvent>,
    ) {
        *self.chat_sender.lock() = Some(sender.downgrade());
    }

    /// 只在真实提交与当前会话代次匹配时，用该提交自身的快照生成一次
    /// `TaskStateChanged`。提交事实本身不可变，不读取变化中的全局状态。
    pub(crate) fn publish_task_state(&self, commit: &TaskCommit<'_>) {
        // Keep the binding stable through the nonblocking send. A suspend or
        // rebind that won the race with publication invalidates this event.
        let current = self.current.lock();
        if !current
            .as_ref()
            .is_some_and(|lane| lane.session == commit.session && lane.binding == commit.binding)
        {
            return;
        }
        let Some(sender) = self
            .chat_sender
            .lock()
            .as_ref()
            .and_then(|sender| sender.upgrade())
        else {
            return;
        };
        let completed = commit.events.iter().find_map(|event| match event {
            task::tracking::TrackingEvent::TaskStatusChanged(
                id,
                _,
                task::tracking::Phase::Completed,
            ) => Some(*id),
            _ => None,
        });
        let state = crate::application::loop_engine::chat::task_snapshot::build_task_event_view(
            commit.snapshot,
            commit.session,
            completed,
        );
        let _ = sender.send(sdk::ChatEvent::TaskStateChanged {
            state: Box::new(state),
        });
    }

    /// Stop the previous incarnation before replacing any TaskStore state.
    pub(crate) fn suspend(&self) {
        if let Some(old) = self.current.lock().take() {
            old.close();
        }
    }

    pub(crate) fn rebind(&self, session: &str) {
        let mut slot = self.current.lock();
        if let Some(old) = slot.take() {
            old.close();
        }
        *slot = self.new_lane(session);
    }

    fn new_lane(&self, session: &str) -> Option<Arc<Lane>> {
        // Never start collection until both real adapters are installed.
        let ports = Ports {
            analyzer: self.analysis.analyzer.clone()?,
            checkpoint: self.analysis.checkpoint.clone()?,
        };
        let (through, seen) = ports.checkpoint.position(session);
        Some(Arc::new(Lane {
            session: session.to_owned(),
            binding: Uuid::now_v7(),
            ports,
            analysis: self.analysis.clone(),
            task: self.task.clone(),
            state: Mutex::new(State {
                next: through,
                through,
                seen,
                ..State::default()
            }),
            commit_gate: Mutex::new(()),
            wake: Notify::new(),
            closed: CancellationToken::new(),
            #[cfg(test)]
            after_denial: Mutex::default(),
        }))
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        self.suspend();
    }
}

pub(crate) struct Lane {
    session: String,
    binding: Uuid,
    analysis: Arc<TaskAnalysis>,
    task: Arc<dyn TaskAccess>,
    ports: Ports,
    state: Mutex<State>,
    commit_gate: Mutex<()>,
    wake: Notify,
    closed: CancellationToken,
    #[cfg(test)]
    after_denial: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[derive(Clone)]
struct Entry {
    seq: u64,
    fact: Fact,
}

struct Admission {
    position: (u64, u64),
    result: Result<TaskCapture, TaskDenial>,
}

#[derive(Default)]
struct State {
    next: u64,
    through: u64,
    generation: u64,
    capture: Option<TaskCapture>,
    queue: queue::Inbox,
    queue_epoch: u64,
    seen: HashSet<String>,
    cancelled: HashSet<String>,
    step: Option<(String, String, CancellationToken)>,
    cancelled_steps: HashSet<String>,
    pending_users: std::collections::VecDeque<Entry>,
    working: bool,
    urgent: bool,
    incomplete: bool,
}

impl Lane {
    fn close(&self) {
        let _commit = self.commit_gate.lock();
        self.invalidate();
    }

    fn invalidate(&self) {
        let mut state = self.state.lock();
        self.closed.cancel();
        *state = State::default();
    }

    pub(crate) fn accepted(self: &Arc<Self>, request: &ContextRequestData, messages: &[Message]) {
        if request.session_id.as_str() == self.session && request.sub_agent.is_none() {
            self.collect(|| message_facts::accepted(request, messages));
        }
    }

    pub(crate) fn finalized(
        self: &Arc<Self>,
        request: &ContextRequestData,
        messages: &[Message],
        receipts: &[RunStepReceiptData],
    ) {
        if request.session_id.as_str() == self.session && request.sub_agent.is_none() {
            self.collect(|| message_facts::finalized(request, messages, receipts));
        }
    }

    pub(crate) fn terminal(
        self: &Arc<Self>,
        run: String,
        call_id: String,
        execution: String,
        agent: bool,
        outcome: &'static str,
    ) {
        self.collect(|| {
            vec![Fact {
                source: Source {
                    event: format!("terminal:{run}:{execution}"),
                    kind: if agent {
                        SourceKind::AgentExited
                    } else {
                        SourceKind::ModelReport
                    },
                    summary: format!("{} {outcome}", if agent { "Agent" } else { "Background" }),
                },
                run,
                execution: Some(call_id),
                urgent: true,
            }]
        });
    }

    pub(crate) fn step_started(&self, run: &str, step: &str, token: CancellationToken) {
        self.state.lock().step = Some((run.to_owned(), step.to_owned(), token));
    }

    pub(crate) fn step_finished(&self, run: &str, step: &str) {
        let mut state = self.state.lock();
        if state
            .step
            .as_ref()
            .is_some_and(|(r, s, _)| r == run && s == step)
        {
            state.observe_cancel();
            state.step = None;
        }
    }

    pub(crate) fn cancel_step(&self, run: &str, step: &str) {
        let mut state = self.state.lock();
        state.cancel_prefix(format!("run:{run}:step:{step}:"));
        self.wake.notify_one();
    }

    pub(crate) fn cancel(&self, run: String) {
        let mut state = self.state.lock();
        if state.cancelled.insert(run) {
            state.generation += 1;
            self.wake.notify_one();
        }
    }

    pub(crate) fn flush(self: &Arc<Self>) {
        let mut state = self.state.lock();
        if state.queue.len() != 0 {
            self.schedule(&mut state, true);
        }
    }

    fn schedule(self: &Arc<Self>, state: &mut State, immediate: bool) {
        state.urgent |= immediate;
        if !state.working {
            state.working = true;
            tokio::spawn(self.clone().drain());
        } else if immediate {
            self.wake.notify_one();
        }
    }

    fn admission(&self) -> Admission {
        let position = self.state.lock().position();
        let result = match self.analysis.admit(&self.session, false, true) {
            Err(denial)
                if denial.reason == Reason::ScoringOnly
                    && self
                        .task
                        .tracking_snapshot()
                        .tracking()
                        .goals()
                        .next()
                        .is_some() =>
            {
                self.analysis.admit(&self.session, true, true)
            }
            result => result,
        };
        #[cfg(test)]
        if result.is_err() {
            let hook = self.after_denial.lock().take();
            if let Some(after_denial) = hook {
                after_denial();
            }
        }
        Admission { position, result }
    }

    fn capture_for_collection(&self) -> Option<TaskCapture> {
        let admission = self.admission();
        // Never collect a denied event retroactively, even after a reload.
        self.state.lock().apply_admission(admission).ok()
    }

    fn collect(self: &Arc<Self>, project: impl FnOnce() -> Vec<Fact>) {
        if self.closed.is_cancelled() {
            return;
        }
        let Some(mut capture) = self.capture_for_collection() else {
            return;
        };
        let facts = project();
        let mut state = self.state.lock();
        while capture.stale() {
            drop(state);
            let Some(fresh) = self.capture_for_collection() else {
                return;
            };
            if !capture.same_window(&fresh) {
                return;
            }
            capture = fresh;
            state = self.state.lock();
        }
        if self.closed.is_cancelled() {
            return;
        }
        if state.capture.as_ref().is_some_and(TaskCapture::stale) {
            state.generation += 1;
            state.capture = Some(capture.for_batch(false));
        }
        if state.incomplete {
            return;
        }
        let before = state.next;
        let mut urgent = false;
        for fact in facts {
            let id = fact.identity();
            if state.cancelled.contains(&fact.run) || state.seen.contains(&id) {
                continue;
            }
            if state.queue.len() >= TASK_FACT_LIMIT {
                state.fail_closed();
                break;
            }
            let Some(seq) = state.next.checked_add(1) else {
                state.fail_closed();
                break;
            };
            let user = fact.source.kind == SourceKind::UserRequest;
            urgent |= fact.urgent;
            if user {
                state.pending_users.push_back(Entry {
                    seq,
                    fact: fact.clone(),
                });
            }
            if state.queue.push(Entry { seq, fact }).is_err() {
                state.fail_closed();
                break;
            }
            state.next = seq;
            state.seen.insert(id);
            if user {
                state.generation += 1;
            }
        }
        if state.next > before {
            state.capture = Some(capture);
            urgent |= state.queue.len() >= TASK_BATCH_SIZE;
            self.schedule(&mut state, urgent);
        }
    }
}

impl State {
    fn position(&self) -> (u64, u64) {
        (self.generation, self.next)
    }

    /// Admission can race a reload, another producer or a cancelled step. Only
    /// an unchanged denial may discard the window or stop its worker.
    fn apply_admission(&mut self, admission: Admission) -> Result<TaskCapture, Reason> {
        let reason = match admission.result {
            Ok(capture) if !capture.disconnected() => {
                if !capture.stale()
                    && self
                        .capture
                        .as_ref()
                        .is_some_and(|old| !old.same_window(&capture))
                {
                    self.reset_window();
                }
                return Ok(capture);
            }
            Ok(_) => Reason::Disabled,
            Err(denial) if denial.superseded() => return Err(Reason::Stale),
            Err(denial) => denial.reason,
        };
        if self.position() != admission.position {
            return Err(Reason::Stale);
        }
        if matches!(
            reason,
            Reason::Disabled | Reason::Unauthorized | Reason::MissingModel
        ) {
            self.reset_window();
        }
        Err(reason)
    }

    fn cancel_prefix(&mut self, prefix: String) {
        if self.cancelled_steps.insert(prefix) {
            self.generation += 1;
        }
    }

    fn observe_cancel(&mut self) {
        if let Some((run, step, token)) = &self.step {
            if token.is_cancelled() {
                self.cancel_prefix(format!("run:{run}:step:{step}:"));
            }
        }
    }

    fn reset_window(&mut self) {
        self.pending_users.clear();
        self.queue = queue::Inbox::default();
        self.queue_epoch += 1;
        self.capture = None;
        self.generation += 1;
        self.urgent = false;
        self.incomplete = false;
    }

    fn fail_closed(&mut self) {
        self.incomplete = true;
        self.generation += 1;
        log::warn!(target: crate::LOG_TARGET, "Task tracking input incomplete at position {}", self.next.saturating_add(1));
    }
}
