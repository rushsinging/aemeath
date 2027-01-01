use super::events::{ChatEventSink, EventFuture, RuntimeRunContext, RuntimeStreamEvent};
use super::main_run_port::ChatToolRoundObserver;
use crate::application::run::run_factory_support::SessionRunFixture;
use crate::application::tool::agent::{ToolCall, ToolExecution};
use crate::application::tool::coordination::ToolRoundObserver;
use crate::application::tool::tool_result_materializer::{
    ToolResultMaterializationPolicyData, ToolResultMaterializer,
};
use crate::ports::{ToolResultBlobError, ToolResultBlobPort, ToolResultBlobRef};
use std::sync::{Arc, Mutex};
use task::{BatchCreateSpecData, TaskAccess, TaskCreateSpecData, TaskPriorityData};

#[derive(Clone, Default)]
struct TaskStateRecordingSink {
    states: Arc<Mutex<Vec<sdk::TaskStateView>>>,
}

impl ChatEventSink for TaskStateRecordingSink {
    fn send_event<'a>(&'a self, event: RuntimeStreamEvent) -> EventFuture<'a> {
        self.try_send_event(event);
        Box::pin(std::future::ready(()))
    }

    fn try_send_event(&self, event: RuntimeStreamEvent) {
        if let RuntimeStreamEvent::TaskStateChanged { state } = event {
            self.states.lock().unwrap().push(*state);
        }
    }
}

#[derive(Default)]
struct UnusedBlobPort;

#[async_trait::async_trait]
impl ToolResultBlobPort for UnusedBlobPort {
    async fn write_once(
        &self,
        _session_id: &str,
        _tool_use_id: &str,
        _bytes: &[u8],
    ) -> Result<ToolResultBlobRef, ToolResultBlobError> {
        panic!("task state test must not persist tool-result blobs")
    }
}

fn materializer() -> Arc<ToolResultMaterializer> {
    Arc::new(ToolResultMaterializer::new(
        Arc::new(UnusedBlobPort),
        ToolResultMaterializationPolicyData::new(1, 1, 0),
    ))
}

fn create_task(access: &dyn TaskAccess, subject: &str, now_ms: u64) {
    access
        .create_task(
            TaskCreateSpecData::try_new(
                subject.to_owned(),
                String::new(),
                None,
                TaskPriorityData::Normal,
            )
            .unwrap(),
            now_ms,
        )
        .unwrap();
}

fn task_execution_with_committed_change(store: &task::TaskStore) -> ToolExecution {
    let command_result = store
        .create_task(
            TaskCreateSpecData::try_new(
                "second".to_owned(),
                String::new(),
                None,
                TaskPriorityData::Normal,
            )
            .unwrap(),
            3,
        )
        .unwrap();
    let call = ToolCall {
        id: sdk::ToolCallId::new_v7(),
        provider_id: "provider-call".to_owned(),
        name: "ordinary".to_owned(),
        index: 0,
        input: serde_json::json!({}),
    };
    ToolExecution::new(
        &call,
        tools::ToolOutcome::new("ok", serde_json::Value::Null, Vec::new()).with_task_change(
            tools::CommittedTaskChange::from_command_result(&command_result),
        ),
    )
}

fn observer_with_task_store(
    sink: TaskStateRecordingSink,
    store: Arc<task::TaskStore>,
) -> ChatToolRoundObserver {
    let fixture = SessionRunFixture::builder()
        .with_event_sink_handle(super::events::ChatEventSinkHandle::new(sink))
        .with_context_factory(Arc::new(
            crate::application::run::context_factory::RuntimeContextFactory::new(
                Arc::new(crate::application::run::run_factory_support::doubles::FakeToolCatalog),
                crate::application::run::run_factory_support::doubles::fake_tool_execution(),
                crate::application::run::run_factory_support::doubles::fake_policy(),
                Arc::new(
                    crate::application::run::run_factory_support::doubles::FakeReflectionHistory,
                ),
                store,
                Arc::new(crate::application::run::run_factory_support::doubles::FakeHookPort),
                Arc::new(crate::ports::UnavailableUsageSink),
                None,
                None,
                None,
            ),
        ))
        .with_session_id("session-live")
        .build();
    let instance = fixture
        .create(crate::domain::agent_run::RunSpec::main())
        .expect("create main run context");

    ChatToolRoundObserver {
        runtime_context: instance.context().clone(),
        workspace_read: project::wire_production_workspace(std::env::temp_dir(), None)
            .expect("workspace 初始化成功")
            .read(),
        turn_context: RuntimeRunContext::new(
            sdk::ChatId::new("chat-live"),
            sdk::ChatRunId::new("run-live"),
        ),
        session_id: "session-live".to_owned(),
        materializer: materializer(),
    }
}

#[tokio::test]
async fn task_mutation_round_publishes_one_final_complete_authoritative_state() {
    let sink = TaskStateRecordingSink::default();
    let store = Arc::new(task::TaskStore::new());
    store
        .create_batch(BatchCreateSpecData::try_new("batch".to_owned()).unwrap(), 1)
        .unwrap();
    create_task(store.as_ref(), "first", 2);
    let observer = observer_with_task_store(sink.clone(), store.clone());
    let execution = task_execution_with_committed_change(store.as_ref());
    let call = ToolCall {
        id: execution.call_id.clone(),
        provider_id: execution.provider_id.clone(),
        name: execution.tool_name.clone(),
        index: 0,
        input: serde_json::json!({}),
    };
    let dispatcher = super::committed_side_effect::task_dispatcher(
        &observer.runtime_context,
        observer.session_id.clone(),
        observer.workspace_read.current_workspace_root(),
    );

    dispatcher
        .observe(
            &call,
            &execution,
            &sdk::RunStepId::new_v7(),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;

    let states = sink.states.lock().unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].session_id, "session-live");
    assert_eq!(states[0].revision, store.revision().get());
    assert_eq!(states[0].total, 2);
    assert_eq!(
        states[0]
            .items
            .iter()
            .map(|item| item.subject.as_str())
            .collect::<Vec<_>>(),
        vec!["first", "second"]
    );
}

#[tokio::test]
async fn round_without_committed_task_mutation_publishes_no_task_state() {
    let sink = TaskStateRecordingSink::default();
    let store = Arc::new(task::TaskStore::new());
    let mut observer = observer_with_task_store(sink.clone(), store);
    let execution = crate::application::run::execution_state::RunExecutionState::new();

    observer.results_materialized(&execution).await;

    assert!(sink.states.lock().unwrap().is_empty());
}

struct ManualCompactHookStub {
    block: bool,
}

#[async_trait::async_trait]
impl hook::HookDispatcher for ManualCompactHookStub {
    async fn dispatch(
        &self,
        _invocation: hook::HookInvocationData,
        _cancellation: &dyn hook::HookCancellationSignal,
    ) -> hook::HookOutcomeData {
        if self.block {
            hook::HookOutcomeData {
                executions: Vec::new(),
                directive: hook::HookDirectiveData::Block {
                    reason: hook::HookReasonData::JsonBlock {
                        reason: "blocked by PreCompact test hook".to_owned(),
                    },
                },
                messages: Vec::new(),
                block_detail: None,
            }
        } else {
            hook::HookOutcomeData::proceed()
        }
    }
}

#[tokio::test]
async fn manual_compact_forwards_cancel_max_output_pre_compact_hook_and_usage() {
    use super::main_run_port::ChatManualCompaction;
    use super::pre_compact_trigger_tests::RecordingUsageSink;
    use crate::application::loop_engine::compaction::compact_skipped_notice;
    use crate::application::loop_engine::{
        LoopEngineError, ManualCompactionOutcome, ManualCompactionPort,
    };
    use crate::application::run::run_factory_support::doubles::RecordingEventSink;
    use context::compact::{CompactResult, CompactSkipReason, CompactSummaryQuality};

    // 1) PreCompact Hook 阻断手动压缩：不调用 context.compact，发 HookBlocked 提示。
    let stub = Arc::new(testkit::context::StubContextService::new());
    let events = Arc::new(RecordingEventSink::default());
    let runtime_context = SessionRunFixture::builder()
        .with_context_port(crate::ports::ContextPorts::from_service(stub.clone()))
        .with_hooks(Arc::new(ManualCompactHookStub { block: true }))
        .with_provider_binding(crate::application::reflection::fakes::static_reflection_binding())
        .with_config(share::config::domain::snapshot::ConfigSnapshot::new(
            share::config::Config::default(),
        ))
        .with_session_id("session-manual".to_string())
        .with_event_sink((*events).clone())
        .build()
        .create(crate::domain::agent_run::RunSpec::manual_compaction())
        .expect("manual run creation must succeed")
        .context()
        .clone();

    let mut manual = ChatManualCompaction {
        runtime_context,
        session_id: "session-manual".to_owned(),
        workspace_root: std::path::PathBuf::from("/tmp/workspace"),
        workspace_is_git: false,
        context_size: 128_000,
    };
    let progress = Arc::new(|_: sdk::CompactStageView, _: sdk::CompactWorkView| {});
    let outcome = manual
        .manual_compact(
            &sdk::RunId::new("run-manual"),
            &tokio_util::sync::CancellationToken::new(),
            progress.clone(),
        )
        .await
        .expect("hook-blocked manual compact must return Ok(Skipped)");
    assert_eq!(outcome, ManualCompactionOutcome::Skipped);
    assert!(stub.compact_requests().is_empty());
    let notices = events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            RuntimeStreamEvent::SystemMessage(text) => Some(text),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        notices,
        vec![compact_skipped_notice(CompactSkipReason::HookBlocked)]
    );

    // 2) 允许放行时：透传真实 max_output_tokens，并记录 LLM 用量。
    let usage_sink = Arc::new(RecordingUsageSink::default());
    let stub_allow = Arc::new(testkit::context::StubContextService::new());
    let mut llm_metrics = context::compact::CompactMetricsData {
        model: Some("manual-prov/manual-model".to_owned()),
        ..Default::default()
    };
    llm_metrics.provider.usage_calls = 1;
    llm_metrics.provider.usage_input_tokens = Some(800);
    llm_metrics.provider.usage_output_tokens = Some(180);
    stub_allow.set_compact_outcome(Ok(crate::ports::CompactOutcome::Committed(CompactResult {
        summary: "summary".to_owned(),
        recent_messages: vec![],
        source_revision: crate::ports::SessionRevision::new(1),
        quality: CompactSummaryQuality::Llm,
        metrics: Box::new(llm_metrics),
        source_positions: vec![],
        discarded_messages: vec![],
    })));
    let provider_binding = crate::application::reflection::fakes::static_reflection_binding();
    let expected_max_tokens = provider_binding.max_tokens as usize;
    let runtime_context_allow = SessionRunFixture::builder()
        .with_context_port(crate::ports::ContextPorts::from_service(stub_allow.clone()))
        .with_hooks(Arc::new(ManualCompactHookStub { block: false }))
        .with_usage_sink(usage_sink.clone())
        .with_provider_binding(provider_binding)
        .with_config(share::config::domain::snapshot::ConfigSnapshot::new(
            share::config::Config::default(),
        ))
        .with_session_id("session-manual-ok".to_string())
        .build()
        .create(crate::domain::agent_run::RunSpec::manual_compaction())
        .expect("manual run creation must succeed")
        .context()
        .clone();

    let mut manual_ok = ChatManualCompaction {
        runtime_context: runtime_context_allow,
        session_id: "session-manual-ok".to_owned(),
        workspace_root: std::path::PathBuf::from("/tmp/workspace"),
        workspace_is_git: false,
        context_size: 128_000,
    };
    let committed_outcome = manual_ok
        .manual_compact(
            &sdk::RunId::new("run-manual-2"),
            &tokio_util::sync::CancellationToken::new(),
            progress.clone(),
        )
        .await
        .expect("manual compact must commit");
    assert_eq!(committed_outcome, ManualCompactionOutcome::Committed);
    let captured = stub_allow.compact_requests();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].source.max_output_tokens, expected_max_tokens);
    assert!(expected_max_tokens > 0);
    assert_eq!(usage_sink.records().len(), 1);
    assert_eq!(usage_sink.records()[0].provider, "manual-prov");
    assert_eq!(usage_sink.records()[0].input_tokens, 800);

    // 3) 取消信号生效时必须返回 Err(LoopEngineError::Cancelled)。
    let cancelled = tokio_util::sync::CancellationToken::new();
    cancelled.cancel();
    let cancel_err = manual_ok
        .manual_compact(&sdk::RunId::new("run-manual-3"), &cancelled, progress)
        .await
        .expect_err("cancelled manual compact must return Err(Cancelled)");
    assert!(matches!(cancel_err, LoopEngineError::Cancelled));
}
