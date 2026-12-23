use super::*;
use std::collections::VecDeque;
use task::{BatchCreateSpecData, TaskAccess, TaskCreateSpecData, TaskPersist, TaskPriorityData};

#[derive(Clone, Default)]
struct ResumeRecordingSink {
    events: Arc<Mutex<Vec<RuntimeStreamEvent>>>,
}

impl ChatEventSink for ResumeRecordingSink {
    fn send_event<'a>(&'a self, event: RuntimeStreamEvent) -> EventFuture<'a> {
        self.try_send_event(event);
        Box::pin(std::future::ready(()))
    }

    fn try_send_event(&self, event: RuntimeStreamEvent) {
        if matches!(
            event,
            RuntimeStreamEvent::SessionResumed { .. }
                | RuntimeStreamEvent::TaskStateChanged { .. }
                | RuntimeStreamEvent::SessionResumeFailed { .. }
                | RuntimeStreamEvent::ModelSwitched { .. }
                | RuntimeStreamEvent::ThinkingChanged { .. }
                | RuntimeStreamEvent::CommandResultText { is_error: true, .. }
        ) {
            self.events.lock().unwrap().push(event);
        }
    }
}

#[derive(Clone)]
struct ResumeInputEvents {
    events: Arc<Mutex<VecDeque<sdk::ChatInputEvent>>>,
}

impl ResumeInputEvents {
    fn new(session_id: &str) -> Self {
        Self {
            events: Arc::new(Mutex::new(VecDeque::from([
                sdk::ChatInputEvent::ResumeSession {
                    id: session_id.to_owned(),
                },
            ]))),
        }
    }
}

impl crate::application::loop_engine::input_strategy::SessionInputPort for ResumeInputEvents {
    fn defer(&self, event: sdk::ChatInputEvent) {
        self.events.lock().unwrap().push_back(event);
    }
}

impl InputEventDrainPort for ResumeInputEvents {
    fn drain_input_events<'a>(&'a self) -> InputEventFuture<'a> {
        Box::pin(async move { self.events.lock().unwrap().drain(..).collect() })
    }

    fn recv_next_input<'a>(&'a self) -> InputEventOptFuture<'a> {
        Box::pin(async move { self.events.lock().unwrap().pop_front() })
    }
}

fn restored_session(
    session_id: &str,
    workspace: share::session_types::PersistedWorkspaceContext,
    tasks: task::TaskSnapshotData,
) -> context::session::CanonicalSession {
    let mut session = context::session::CanonicalSession::empty(session_id.to_owned());
    session.capture_tasks(tasks);
    session.capture_workspace(workspace);
    session.revision = 9;
    session
}

async fn resumed_shell(
    task_store: Arc<task::TaskStore>,
    session_management: Arc<dyn context::SessionManagementPort>,
    hooks: Arc<dyn hook::HookDispatcher>,
) -> crate::application::client::SessionRuntime {
    let mut shell = test_shell_with_task_store(hooks, task_store.clone());
    let workspace = shell.workspace.clone();
    // 测试不读真实全局配置：用不存在的隔离路径，避免用户 aemeath.json
    // 非法（schema 漂移期/半写坏档）时 hook 装配静默降级、断言随机失败。
    let config = Arc::new(config::ConfigAppService::with_global_path(
        Some(&workspace.read().initial_cwd()),
        workspace
            .read()
            .initial_cwd()
            .join("nonexistent-isolated-config.json"),
    ));
    use share::config::domain::merge::{ConfigPatch, ModelsConfigPatch};
    use share::config::models::{ModelEntryConfig, ProviderModelsConfig};
    config
        .set_cli_patch(ConfigPatch {
            models: Some(ModelsConfigPatch {
                default: Some("local/default".into()),
                providers: Some(std::collections::HashMap::from([(
                    "local".into(),
                    ProviderModelsConfig {
                        driver: "openai".into(),
                        api_key: "test-key".into(),
                        models: ["default", "restored"]
                            .into_iter()
                            .map(|id| ModelEntryConfig {
                                id: id.into(),
                                name: id.into(),
                                context_window: 8192,
                                max_tokens: 1024,
                                ..Default::default()
                            })
                            .collect(),
                        ..Default::default()
                    },
                )])),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await;
    shell.provider_factory = crate::application::client::trait_model::test_factory();
    shell.session_switch = Arc::new(crate::SessionSwitchCoordinator::assemble(
        crate::SessionSwitchCoordinatorBuilder {
            workspace_read: workspace.read(),
            workspace_persist: workspace.persist(),
            task_restore: std::sync::Arc::new(task::TaskRestoreAccessAdapter::new(task_store)),
            config_reader: config.clone(),
            config_participant: config,
            memory_opener: Box::new(TestMemoryOpener),
            session_management,
            initial_session: shell.session_switch.committed_session().as_ref().clone(),
            initial_memory: shell.session_switch.committed_memory(),
            context_factory: Arc::new(
                context::MainContextFactory::new(Arc::new(context::NoOpCanonicalSessionWriter))
                    .with_persistence(
                        std::sync::Arc::new(task::TaskStore::new()),
                        workspace.persist(),
                    )
                    .with_persistence(
                        std::sync::Arc::new(task::TaskStore::new()),
                        workspace.persist(),
                    ),
            ),
        },
    ));
    shell
}

async fn run_resume(
    session_id: &str,
    shell: crate::application::client::SessionRuntime,
) -> ResumeRecordingSink {
    let sink = ResumeRecordingSink::default();
    let input = SessionCommandDriverInput {
        background_wakeup: None,
        sink: sink.clone(),
        input_events: ResumeInputEvents::new(session_id),
        session: shell,
        read_files: Arc::new(Mutex::new(std::collections::HashSet::new())),
        session_queries: test_session_query_port(),
    };
    run_session_command_driver(input).await;
    sink
}

fn snapshot_with_one_task() -> task::TaskSnapshotData {
    let store = task::TaskStore::new();
    store
        .create_batch(
            BatchCreateSpecData::try_new("restored batch".to_owned()).unwrap(),
            1,
        )
        .unwrap();
    store
        .create_task(
            TaskCreateSpecData::try_new(
                "restored task".to_owned(),
                String::new(),
                None,
                TaskPriorityData::High,
            )
            .unwrap(),
            2,
        )
        .unwrap();
    store.collect_snapshot()
}

fn shell_workspace_snapshot() -> share::session_types::PersistedWorkspaceContext {
    project::wire_production_workspace(std::env::current_dir().unwrap(), None)
        .expect("workspace")
        .persist()
        .snapshot()
}

#[tokio::test]
async fn failed_thinking_commit_does_not_announce_success() {
    let mut shell = test_shell();
    let mut builder = test_wiring_builder();
    builder.initial_session.revision = 8;
    shell.session_switch = Arc::new(crate::SessionSwitchCoordinator::assemble(builder));
    let sink = ResumeRecordingSink::default();
    run_session_command_driver(SessionCommandDriverInput {
        background_wakeup: None,
        sink: sink.clone(),
        input_events: ResumeInputEvents {
            events: Arc::new(Mutex::new(VecDeque::from([
                sdk::ChatInputEvent::SetThinking {
                    request: sdk::ThinkingRequest::Level(share::reasoning::ReasoningLevel::High),
                },
            ]))),
        },
        session: shell.clone(),
        read_files: Arc::new(Mutex::new(std::collections::HashSet::new())),
        session_queries: test_session_query_port(),
    })
    .await;
    assert!(shell
        .session_switch
        .committed_session()
        .metadata
        .reasoning_effort
        .is_none());
    let events = sink.events.lock().unwrap();
    assert!(
        matches!(
            events.as_slice(),
            [RuntimeStreamEvent::CommandResultText { is_error: true, .. }]
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn resume_rejects_unavailable_target_model_before_replacing_active_session() {
    let shell = resumed_shell(
        Arc::new(task::TaskStore::new()),
        Arc::new(testkit::context::ScriptedSessionManagement::new(|_| {
            let mut target = restored_session(
                "session-missing-model",
                shell_workspace_snapshot(),
                snapshot_with_one_task(),
            );
            target.metadata.model = Some("missing-provider/missing-model".into());
            target
        })),
        noop_hook_port(),
    )
    .await;
    let active = shell.session_switch.committed_session();
    let binding = shell.model_state.binding();
    let sink = run_resume("session-missing-model", shell.clone()).await;
    assert_eq!(shell.session_switch.committed_session().id, active.id);
    assert!(Arc::ptr_eq(&shell.model_state.binding(), &binding));
    assert!(matches!(
        sink.events.lock().unwrap().as_slice(),
        [RuntimeStreamEvent::SessionResumeFailed { .. }]
    ));
}

#[tokio::test]
async fn resume_without_saved_model_persists_the_selected_default_before_publishing() {
    let port = Arc::new(testkit::context::ScriptedSessionManagement::new(|id| {
        restored_session(id, shell_workspace_snapshot(), snapshot_with_one_task())
    }));
    let shell = resumed_shell(
        Arc::new(task::TaskStore::new()),
        port.clone(),
        noop_hook_port(),
    )
    .await;
    let sink = run_resume("legacy", shell.clone()).await;
    let updates = port.updates();
    assert_eq!(updates.len(), 1, "{:?}", sink.events.lock().unwrap());
    let session = shell.session_switch.committed_session();
    assert_eq!(session.revision, 10);
    assert_eq!(
        session.metadata.model.as_deref(),
        Some(shell.session_snapshot().model_key())
    );
    assert_eq!(updates[0].model, session.metadata.model);
    assert_eq!(updates[0].reasoning_effort, None);
}

#[tokio::test]
async fn successful_resume_emits_session_then_same_complete_task_state_contract() {
    let session_id = "session-resumed";
    let task_store = Arc::new(task::TaskStore::new());
    let shell = resumed_shell(
        task_store,
        Arc::new(testkit::context::ScriptedSessionManagement::new(|_| {
            let mut session = restored_session(
                session_id,
                shell_workspace_snapshot(),
                snapshot_with_one_task(),
            );
            session.metadata.model = Some("local/restored".into());
            session.metadata.reasoning_effort = Some("off".into());
            session
        })),
        noop_hook_port(),
    )
    .await;

    let sink = run_resume(session_id, shell.clone()).await;
    let effective = shell.workspace.persist().snapshot();
    assert_eq!(
        shell.session_snapshot().workspace_root(),
        std::path::Path::new(&effective.workspace_root)
    );
    let events = sink.events.lock().unwrap();
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(shell.session_snapshot().model_key(), "local/restored");
    assert_eq!(shell.model_state.resolved().model.id, "restored");
    assert_eq!(shell.model_state.binding().model.model, "restored");
    assert!(
        matches!(&events[2], RuntimeStreamEvent::ModelSwitched { result }
        if result.display_name == "local/restored" && result.context_window == 8192
            && result.reasoning_level == Some(share::reasoning::ReasoningLevel::Off)
            && result.reasoning_active == Some(false))
    );
    assert!(matches!(
        &events[0],
        RuntimeStreamEvent::SessionResumed { session_id: restored_id, workspace, .. }
            if restored_id == session_id && workspace == &effective
    ));
    match &events[1] {
        RuntimeStreamEvent::TaskStateChanged { state } => {
            assert_eq!(state.session_id, session_id);
            assert_eq!(state.total, 1);
            assert_eq!(state.items[0].subject, "restored task");
            assert_eq!(state.items[0].priority, sdk::TaskPriorityView::High);
        }
        other => panic!("expected TaskStateChanged after SessionResumed, got {other:?}"),
    }
}

#[tokio::test]
async fn successful_resume_without_active_batch_emits_empty_state_to_clear_old_session() {
    let session_id = "session-empty";
    let task_store = Arc::new(task::TaskStore::new());
    let shell = resumed_shell(
        task_store,
        Arc::new(testkit::context::ScriptedSessionManagement::new(|_| {
            restored_session(
                session_id,
                shell_workspace_snapshot(),
                task::TaskSnapshotData::empty(),
            )
        })),
        noop_hook_port(),
    )
    .await;

    let sink = run_resume(session_id, shell).await;
    let events = sink.events.lock().unwrap();
    match &events[1] {
        RuntimeStreamEvent::TaskStateChanged { state } => {
            assert_eq!(state.session_id, session_id);
            assert!(state.current_batch.is_none());
            assert!(state.items.is_empty());
        }
        other => panic!("expected empty TaskStateChanged after SessionResumed, got {other:?}"),
    }
}

// ════════════════════════════════════════════════════════════
// SessionStart emit（/resume 成功后重新捕获会话 ID）
// ════════════════════════════════════════════════════════════

/// 记录 (触发点, context.session_id) 的 dispatch 轨迹。
type SessionDispatchLog = Arc<Mutex<Vec<(hook::HookPointData, Option<String>)>>>;

/// 记录型 HookDispatcher：捕获每次 dispatch_at 的触发点与 context 携带的 session_id。
#[derive(Clone, Default)]
struct RecordingSessionStartHookPort {
    dispatches: SessionDispatchLog,
}

#[async_trait::async_trait]
impl hook::HookDispatcher for RecordingSessionStartHookPort {
    async fn dispatch(
        &self,
        _invocation: hook::HookInvocationData,
        _cancellation: &dyn hook::HookCancellationSignal,
    ) -> hook::HookOutcomeData {
        unreachable!("resume emit 必须经 dispatch_at 携带 workspace 上下文");
    }

    async fn dispatch_at(
        &self,
        invocation: hook::HookInvocationData,
        context: hook::HookDispatchContextData,
        _cancellation: &dyn hook::HookCancellationSignal,
    ) -> hook::HookOutcomeData {
        self.dispatches
            .lock()
            .unwrap()
            .push((invocation.point(), context.session_id().map(str::to_string)));
        hook::HookOutcomeData {
            executions: Vec::new(),
            directive: hook::HookDirectiveData::Continue,
            messages: Vec::new(),
            block_detail: None,
        }
    }
}

/// /resume 成功后必须 emit 一次 SessionStart：invocation 与 dispatch context
/// 都携带恢复后的新 session id，外部集成（终端会话恢复）据此重新捕获。
#[tokio::test]
async fn successful_resume_emits_session_start_hook_with_resumed_session_id() {
    let session_id = "session-resume-start";
    let task_store = Arc::new(task::TaskStore::new());
    let recording_hook = RecordingSessionStartHookPort::default();
    let shell = resumed_shell(
        task_store,
        Arc::new(testkit::context::ScriptedSessionManagement::new(|_| {
            restored_session(
                session_id,
                shell_workspace_snapshot(),
                task::TaskSnapshotData::empty(),
            )
        })),
        Arc::new(recording_hook.clone()),
    )
    .await;

    let sink = run_resume(session_id, shell).await;
    assert!(
        !sink.events.lock().unwrap().is_empty(),
        "resume 本身必须先成功"
    );

    let dispatches = recording_hook.dispatches.lock().unwrap();
    let session_starts: Vec<_> = dispatches
        .iter()
        .filter(|(point, _)| *point == hook::HookPointData::SessionStart)
        .collect();
    assert_eq!(
        session_starts.len(),
        1,
        "resume 成功后恰好 emit 一次 SessionStart，实际 dispatches: {dispatches:?}"
    );
    assert_eq!(
        session_starts[0].1.as_deref(),
        Some(session_id),
        "SessionStart 的 dispatch context 必须携带恢复后的 session id"
    );
}
