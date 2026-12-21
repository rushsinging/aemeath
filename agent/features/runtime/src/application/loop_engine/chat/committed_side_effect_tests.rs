use super::*;
use crate::application::loop_engine::chat::{ChatEventSinkHandle, EventFuture};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use task::{BatchCreateSpecData, TaskAccess, TaskCreateSpecData, TaskPriorityData, TaskStatusData};

struct CountingHandler {
    accepted_tool: &'static str,
    observations: Arc<AtomicUsize>,
}

#[async_trait]
impl CommittedSideEffectHandler for CountingHandler {
    fn accepts(&self, execution: &ToolExecution) -> bool {
        execution.tool_name == self.accepted_tool
    }

    async fn observe(
        &self,
        _call: &ToolCall,
        _execution: &ToolExecution,
        _step_id: &sdk::RunStepId,
        _cancel: &tokio_util::sync::CancellationToken,
    ) {
        self.observations.fetch_add(1, Ordering::SeqCst);
    }
}

fn call(name: &str) -> ToolCall {
    ToolCall {
        id: sdk::ToolCallId::new_v7(),
        provider_id: "provider-call".to_string(),
        name: name.to_string(),
        index: 0,
        input: serde_json::json!({}),
    }
}

#[tokio::test]
async fn dispatcher_routes_only_to_accepting_capability_handlers() {
    let first = Arc::new(AtomicUsize::new(0));
    let second = Arc::new(AtomicUsize::new(0));
    let dispatcher = CommittedSideEffectDispatcher::new(vec![
        Arc::new(CountingHandler {
            accepted_tool: "TaskCreate",
            observations: first.clone(),
        }),
        Arc::new(CountingHandler {
            accepted_tool: "WorkspaceCommit",
            observations: second.clone(),
        }),
    ]);
    let task_call = call("TaskCreate");
    let task_execution = ToolExecution::new(
        &task_call,
        tools::ToolOutcome::new("ok", serde_json::Value::Null, Vec::new()),
    );

    dispatcher
        .observe(
            &task_call,
            &task_execution,
            &sdk::RunStepId::new_v7(),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;

    assert_eq!(first.load(Ordering::SeqCst), 1);
    assert_eq!(second.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn dispatcher_supports_a_second_independent_capability() {
    let first = Arc::new(AtomicUsize::new(0));
    let second = Arc::new(AtomicUsize::new(0));
    let dispatcher = CommittedSideEffectDispatcher::new(vec![
        Arc::new(CountingHandler {
            accepted_tool: "TaskCreate",
            observations: first.clone(),
        }),
        Arc::new(CountingHandler {
            accepted_tool: "WorkspaceCommit",
            observations: second.clone(),
        }),
    ]);
    let workspace_call = call("WorkspaceCommit");
    let workspace_execution = ToolExecution::new(
        &workspace_call,
        tools::ToolOutcome::new("ok", serde_json::Value::Null, Vec::new()),
    );

    dispatcher
        .observe(
            &workspace_call,
            &workspace_execution,
            &sdk::RunStepId::new_v7(),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;

    assert_eq!(first.load(Ordering::SeqCst), 0);
    assert_eq!(second.load(Ordering::SeqCst), 1);
}

#[derive(Default)]
struct RecordingTaskHook {
    invocations: std::sync::Mutex<Vec<&'static str>>,
}

#[async_trait]
impl HookDispatcher for RecordingTaskHook {
    async fn dispatch(
        &self,
        invocation: HookInvocationData,
        _cancellation: &dyn hook::HookCancellationSignal,
    ) -> hook::HookOutcomeData {
        let kind = match invocation {
            HookInvocationData::TaskCreated { .. } => "created",
            HookInvocationData::TaskCompleted { .. } => "completed",
            _ => return hook::HookOutcomeData::proceed(),
        };
        self.invocations.lock().unwrap().push(kind);
        hook::HookOutcomeData::proceed()
    }
}

#[derive(Clone, Default)]
struct RecordingTaskSink {
    states: Arc<std::sync::Mutex<Vec<sdk::TaskStateView>>>,
}

impl RecordingTaskSink {
    fn record(&self, event: RuntimeStreamEvent) {
        if let RuntimeStreamEvent::TaskStateChanged { state } = event {
            self.states.lock().unwrap().push(*state);
        }
    }
}

impl ChatEventSink for RecordingTaskSink {
    fn send_event<'a>(&'a self, event: RuntimeStreamEvent) -> EventFuture<'a> {
        Box::pin(async move { self.record(event) })
    }

    fn try_send_event(&self, event: RuntimeStreamEvent) {
        self.record(event);
    }
}

struct TaskSideEffectHarness {
    store: Arc<task::TaskStore>,
    hook: Arc<RecordingTaskHook>,
    sink: RecordingTaskSink,
}

impl TaskSideEffectHarness {
    fn new() -> Self {
        let store = Arc::new(task::TaskStore::new());
        store
            .create_batch(BatchCreateSpecData::try_new("batch".to_owned()).unwrap(), 1)
            .unwrap();
        Self {
            store,
            hook: Arc::new(RecordingTaskHook::default()),
            sink: RecordingTaskSink::default(),
        }
    }

    async fn observe(&self, outcome: tools::ToolOutcome) {
        let hook_port: Arc<dyn HookDispatcher> = self.hook.clone();
        let handler = TaskCommittedSideEffectHandler::new(
            self.store.clone(),
            ChatEventSinkHandle::new(self.sink.clone()),
            "session-test".to_owned(),
            hook_port,
            Arc::new(ActivityCoordinator::production_without_publisher(
                sdk::RunId::new_v7(),
                crate::application::activity::RunPurpose::Main,
            )),
            std::env::current_dir().unwrap(),
        );
        let tool_call = call("TaskCreate");
        let execution = ToolExecution::new(&tool_call, outcome);
        handler
            .observe(
                &tool_call,
                &execution,
                &sdk::RunStepId::new_v7(),
                &tokio_util::sync::CancellationToken::new(),
            )
            .await;
    }

    fn invocations(&self) -> Vec<&'static str> {
        self.hook.invocations.lock().unwrap().clone()
    }

    fn states(&self) -> Vec<sdk::TaskStateView> {
        self.sink.states.lock().unwrap().clone()
    }
}

fn task_spec(subject: &str) -> TaskCreateSpecData {
    TaskCreateSpecData::try_new(
        subject.to_owned(),
        String::new(),
        None,
        TaskPriorityData::Normal,
    )
    .unwrap()
}

fn created_outcome(store: &task::TaskStore) -> tools::ToolOutcome {
    let result = store.create_task(task_spec("subject"), 2).unwrap();
    tools::ToolOutcome::new("created", Value::Null, Vec::new())
        .with_task_change(tools::CommittedTaskChange::from_command_result(&result))
}

fn completed_outcome(store: &task::TaskStore) -> tools::ToolOutcome {
    let created = store.create_task(task_spec("subject"), 2).unwrap();
    // 保留一个未完成任务，避免最后一个任务完成时批次被自动归档。
    store.create_task(task_spec("keeper"), 3).unwrap();
    let result = store
        .transition_with_progress(created.value.id(), TaskStatusData::Completed, 4)
        .unwrap();
    tools::ToolOutcome::new("completed", Value::Null, Vec::new())
        .with_task_change(tools::CommittedTaskChange::from_command_result(&result))
}

#[tokio::test]
async fn stale_created_revision_still_dispatches_committed_hook_once_without_old_view() {
    let harness = TaskSideEffectHarness::new();
    let outcome = created_outcome(&harness.store);
    // 模拟 PostToolUse Hook 等待期间异步追踪已经提交了 R+1。
    harness.store.create_task(task_spec("later"), 3).unwrap();

    harness.observe(outcome).await;

    assert_eq!(harness.invocations(), vec!["created"]);
    assert!(
        harness.states().is_empty(),
        "过期提交不得发布覆盖新状态的 SDK 视图"
    );
}

#[tokio::test]
async fn stale_completed_revision_still_dispatches_committed_hook_once_without_old_view() {
    let harness = TaskSideEffectHarness::new();
    let outcome = completed_outcome(&harness.store);
    harness.store.create_task(task_spec("later"), 5).unwrap();

    harness.observe(outcome).await;

    assert_eq!(harness.invocations(), vec!["completed"]);
    assert!(harness.states().is_empty());
}

#[tokio::test]
async fn final_completion_publishes_archived_progress_without_reactivating_the_batch() {
    let harness = TaskSideEffectHarness::new();
    let task = harness.store.create_task(task_spec("final"), 2).unwrap();
    let result = harness
        .store
        .transition_with_progress(task.value.id(), TaskStatusData::Completed, 3)
        .unwrap();
    let outcome = tools::ToolOutcome::new("completed", Value::Null, Vec::new())
        .with_task_change(tools::CommittedTaskChange::from_command_result(&result));
    harness.observe(outcome).await;

    assert_eq!(harness.invocations(), vec!["completed"]);
    let states = harness.states();
    assert_eq!(states.len(), 1);
    assert_eq!((states[0].completed, states[0].total), (1, 1));
    assert_eq!(states[0].items[0].subject, "final");
    assert_eq!(
        states[0].current_batch.as_ref().unwrap().status,
        sdk::TaskBatchStatusView::Archived
    );
    assert!(harness.store.current_batch().is_none());
    assert!(super::super::task_snapshot::build_task_state_view(
        harness.store.as_ref(),
        "session-test"
    )
    .current_batch
    .is_none());
}

#[tokio::test]
async fn matching_revision_publishes_one_consistent_view_and_dispatches_hook_once() {
    let harness = TaskSideEffectHarness::new();
    let outcome = completed_outcome(&harness.store);

    harness.observe(outcome).await;

    assert_eq!(harness.invocations(), vec!["completed"]);
    let states = harness.states();
    assert_eq!(states.len(), 1);
    let state = &states[0];
    assert_eq!(state.session_id, "session-test");
    assert_eq!(state.revision, 4);
    assert_eq!(
        state.current_batch.as_ref().unwrap().summary.as_deref(),
        Some("batch")
    );
    assert_eq!(state.total, 2);
    assert_eq!(state.completed, 1);
    assert_eq!(state.items.len(), 2);
    assert!(state
        .items
        .iter()
        .any(|item| item.status == sdk::TaskItemStatusView::Completed));
}
