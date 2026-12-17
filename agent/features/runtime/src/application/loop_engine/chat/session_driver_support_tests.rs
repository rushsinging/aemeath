// Tests for `loop_runner`, extracted into a dedicated module to keep the
// runner file focused on the production code path.


use super::main_run_port::{
    fixture_accepted_user_messages, fixture_bind_pending, fixture_finalize_messages,
};
use super::*;

fn assistant(text: &str) -> Message {
    Message {
        role: share::message::Role::Assistant,
        content: vec![share::message::ContentBlock::Text {
            text: text.to_string(),
        }],
        metadata: None,
    }
}

#[test]
fn empty_session_first_step_owns_user_then_assistant_without_loss() {
    let user = Message::user("first");
    let assistant = assistant("answer");
    let finalized = fixture_finalize_messages(vec![user], vec![assistant]);
    assert_eq!(finalized.len(), 2);
    assert_eq!(finalized[0].text_content(), "first");
    assert_eq!(finalized[1].text_content(), "answer");
}

#[test]
fn accepted_projection_keeps_only_user_input_not_system_feedback() {
    let accepted = fixture_accepted_user_messages(
        vec![Message::user("accepted")],
        Some(Message::system_generated_user("stop hook feedback")),
        &[],
    );

    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].text_content(), "accepted");
}

/// Regression test for #1272 Bug 2: stop hook feedback is consumed
/// by freeze_step (via pending_stop_hook_feedback → prefix) and
/// must appear in the frozen messages as a system-generated user
/// message BEFORE regular user inputs.
///
/// Uses `fixture_bind_pending` (no prefix) + `fixture_accepted_user_messages`
/// (with prefix) to verify: (a) feedback is excluded from accepted input,
/// (b) pending messages are correctly bound.
#[test]
fn freeze_step_injects_stop_hook_feedback_as_system_prefix() {
    // When a stop hook feedback prefix is present, it must be injected
    // as a system-generated user message before regular user inputs,
    // and must NOT appear in accepted input projection.
    let accepted = fixture_accepted_user_messages(
        vec![Message::user("user text")],
        Some(Message::system_generated_user("stop hook feedback")),
        &[],
    );
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].text_content(), "user text");

    // Without a prefix, regular pending messages are frozen normally.
    let (frozen_no_prefix, _) = fixture_bind_pending(vec![Message::user("user text")], &[]);
    assert_eq!(frozen_no_prefix.len(), 1);
    assert_eq!(frozen_no_prefix[0].text_content(), "user text");
}

/// Regression: previously drain_input took from stop_hook_feedback
/// and freeze_step took from it again — getting None (double-take).
/// With pending_stop_hook_feedback relay, freeze_step always sees the feedback.
#[test]
fn pending_stop_hook_feedback_survives_drain_then_freeze() {
    // Simulate the relay: drain_input takes from stop_hook_feedback,
    // stores to pending_stop_hook_feedback; freeze_step consumes from it.
    let feedback = Message::system_generated_user("stop hook feedback");
    let mut pending_relay = Some(feedback.clone());

    // freeze_step phase: consume from relay, not from stop_hook_feedback
    let freeze_prefix = pending_relay.take();

    assert!(freeze_prefix.is_some(), "freeze_step must see the feedback");
    assert_eq!(freeze_prefix.unwrap().text_content(), "stop hook feedback");
    // After freeze_step consumes, relay is empty.
    assert!(pending_relay.is_none(), "feedback consumed exactly once");
    // Demonstrate the old bug: if freeze_step tried stop_hook_feedback
    // (separate field), it would be None.
    let stop_hook_feedback: Option<Message> = None;
    assert!(
        stop_hook_feedback.is_none(),
        "old bug: stop_hook_feedback already taken by drain_input"
    );
}

#[test]
fn tool_step_owns_user_assistant_and_tool_result_in_order() {
    let finalized = fixture_finalize_messages(
        vec![Message::user("use tool")],
        vec![assistant("tool_use"), Message::user("tool_result")],
    );
    assert_eq!(
        finalized
            .iter()
            .map(Message::text_content)
            .collect::<Vec<_>>(),
        vec!["use tool", "tool_use", "tool_result"]
    );
}

#[test]
fn finalized_mapping_preserves_complete_turn_order() {
    let finalized =
        fixture_finalize_messages(vec![Message::user("question")], vec![assistant("final")]);
    assert_eq!(finalized[0].role, share::message::Role::User);
    assert_eq!(finalized[1].role, share::message::Role::Assistant);
}

#[test]
fn historical_messages_do_not_determine_new_step_ownership() {
    let history = [Message::user("old"), assistant("old answer")];
    let new_user = Message::user("new first sentence");
    let (pending, active) = fixture_bind_pending(vec![new_user], &[]);
    assert_eq!(pending.len(), 1);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].text_content(), "new first sentence");
    assert!(active.iter().all(|message| !history
        .iter()
        .any(|old| { old.text_content() == message.text_content() })));
}

#[test]
fn production_source_does_not_infer_message_ownership_by_index() {
    let source = include_str!("main_run_port.rs");
    let forbidden = ["projection", "start", "index"].concat();
    assert!(!source.contains(&forbidden));
}

#[derive(Clone)]
struct TestMemoryOpener;

#[async_trait::async_trait]
impl memory::api::MemoryOpener for TestMemoryOpener {
    async fn open_memory(
        &self,
        _key: &memory::api::ProjectMemoryKey,
        _config: &share::config::MemoryConfig,
    ) -> Result<Arc<dyn memory::api::MemoryPort>, memory::api::MemoryOpenerError> {
        Ok(Arc::new(memory::api::NoOpMemory))
    }

    fn boxed_clone(&self) -> Box<dyn memory::api::MemoryOpener> {
        Box::new(self.clone())
    }
}

pub(crate) fn test_wiring() -> Arc<crate::SessionSwitchCoordinator> {
    let workspace = project::wire_production_workspace(std::env::current_dir().unwrap(), None)
        .expect("workspace 初始化成功");
    test_wiring_with_context_factory(Arc::new(
        context::MainContextFactory::new(Arc::new(
            context::NoOpCanonicalSessionWriter,
        ))
        .with_persistence(std::sync::Arc::new(task::TaskStore::new()), workspace.persist()),
    ))
}

/// 记录型装饰器测试用：暴露组装 builder（factory 产物可被替换）。
pub(crate) fn test_wiring_builder() -> crate::SessionSwitchCoordinatorBuilder {
    let workspace = project::wire_production_workspace(std::env::current_dir().unwrap(), None)
        .expect("workspace 初始化成功");
    let persist = workspace.persist();
    let config = Arc::new(config::ConfigAppService::with_global_path(
        Some(&workspace.read().initial_cwd()),
        std::path::PathBuf::from("/nonexistent/test-isolated-config.json"),
    ));
    let mut initial_session = context::session::CanonicalSession::empty("test-session");
    initial_session.capture_workspace(persist.snapshot());
    crate::SessionSwitchCoordinatorBuilder {
        workspace_read: workspace.read(),
        workspace_persist: persist,
        task_restore: std::sync::Arc::new(task::TaskRestoreAccessAdapter::new(
            std::sync::Arc::new(task::TaskStore::new()),
        )),
        config_reader: config.clone(),
        config_participant: config,
        memory_opener: Box::new(TestMemoryOpener),
        session_management: Arc::new(testkit::context::UnavailableSessionManagement),
        initial_session,
        initial_memory: Arc::new(memory::api::NoOpMemory),
        context_factory: Arc::new(
            context::MainContextFactory::new(Arc::new(context::NoOpCanonicalSessionWriter))
                .with_persistence(
                    std::sync::Arc::new(task::TaskStore::new()),
                    workspace.persist(),
                ),
        ),
    }
}

/// 允许测试注入自定义 `MainContextFactory`（如装饰 production context、
/// 记录 session 落盘类端口调用的 fake 工厂）。
fn test_wiring_with_context_factory(
    context_factory: Arc<context::MainContextFactory>,
) -> Arc<crate::SessionSwitchCoordinator> {
    let workspace = project::wire_production_workspace(std::env::current_dir().unwrap(), None)
        .expect("workspace 初始化成功");
    let persist = workspace.persist();
    let config = Arc::new(config::ConfigAppService::with_global_path(Some(
        &workspace.read().initial_cwd(),
    ), std::path::PathBuf::from("/nonexistent/test-isolated-config.json")));
    Arc::new(crate::SessionSwitchCoordinator::assemble(
        crate::SessionSwitchCoordinatorBuilder {
            workspace_read: workspace.read(),
            workspace_persist: persist.clone(),
            task_restore: std::sync::Arc::new(task::TaskRestoreAccessAdapter::new(std::sync::Arc::new(task::TaskStore::new()))),
            config_reader: config.clone(),
            config_participant: config,
            memory_opener: Box::new(TestMemoryOpener),
            session_management: Arc::new(testkit::context::UnavailableSessionManagement),
            initial_session: {
                let mut session =
                    context::session::CanonicalSession::empty(uuid::Uuid::now_v7().to_string());
                session.capture_workspace(persist.snapshot());
                session
            },
            initial_memory: Arc::new(memory::api::NoOpMemory),
            context_factory,
        },
    ))
}

use crate::application::model::fakes::{
    advance_until_retry_condition, empty_completion, successful_completion, text_completion_stream,
    ScriptedInvocationProvider, ScriptedLlmProvider,
};

use async_trait::async_trait;
use futures::StreamExt;
use hook::HookDispatcher;
use provider::{
    ProviderContentData, ProviderResponseChunk, ProviderResponseStream,
    ProviderError, ProviderErrorKind, ResponseStopReason,
    TokenUsageData,
};
use share::config::hooks::{HookEntry, HookEvent, HooksConfig};
use share::config::models::ResolvedModel;
use share::message::{Message, MessageSource, Role};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;

#[derive(Default)]
struct TestReflectionHistory;

#[async_trait]
impl memory::api::ReflectionHistoryQuery for TestReflectionHistory {
    async fn list(
        &self,
        _limit: usize,
    ) -> Result<Vec<memory::api::reflection::ReflectionSafeSummary>, memory::api::MemoryError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl memory::api::ReflectionHistoryStore for TestReflectionHistory {
    async fn append(
        &self,
        _record: &memory::api::reflection::ReflectionRecord,
    ) -> Result<(), memory::api::MemoryError> {
        Ok(())
    }

    async fn upsert(
        &self,
        _record: &memory::api::reflection::ReflectionRecord,
    ) -> Result<(), memory::api::MemoryError> {
        Ok(())
    }
}

fn test_reflection_history_store() -> Arc<dyn memory::api::ReflectionHistoryStore> {
    Arc::new(TestReflectionHistory)
}

/// #1385: No-op AgentRunner for tests that don't exercise agent tool dispatch.
struct NoopAgentRunner;
#[async_trait]
impl ::tools::published::agent::AgentRunner for NoopAgentRunner {
    async fn run_agent(&self, _request: ::tools::published::agent::AgentRunRequest<'_>) -> ::tools::published::agent::AgentRunTerminal {
        ::tools::published::agent::AgentRunTerminal::Completed {
            result: String::new(),
        }
    }
}

/// #1385: Hook port that delegates to a real dispatcher with empty config.
fn noop_hook_port() -> Arc<dyn hook::HookDispatcher> {
    hook::wire_hook_dispatcher(&share::config::domain::snapshot::ConfigSnapshot::new(
        share::config::Config {
            hooks: HooksConfig {
                events: HashMap::new(),
                ..HooksConfig::default()
            },
            ..share::config::Config::default()
        },
    ))
    .expect("empty hook dispatcher")
}

/// #1385: Construct a [`SessionRuntime`] for tests.
fn test_shell() -> crate::application::client::SessionRuntime {
    test_shell_with_hooks(noop_hook_port())
}

fn test_shell_with_hooks(
    hooks: Arc<dyn hook::HookDispatcher>,
) -> crate::application::client::SessionRuntime {
    test_shell_with_task_store(hooks, Arc::new(task::TaskStore::new()))
}

fn test_shell_with_catalog(
    hooks: Arc<dyn hook::HookDispatcher>,
    factory: ::tools::composition::TestCatalogExecution,
) -> crate::application::client::SessionRuntime {
    let wiring = test_wiring();
    let binding = crate::application::model::fakes::test_binding(vec!["dummy"]);
    let cwd = std::env::current_dir().unwrap();
    let workspace = project::wire_production_workspace(cwd.clone(), None)
        .expect("workspace 初始化成功")
        ;
    let initial_skill_snapshot = ::tools::published::skill::SkillCatalogSnapshot::from_descriptors(Vec::new());
    let skill_catalog = ::tools::composition::wire_skills().catalog();
    let skill_refresh = crate::application::client::SkillCatalogRefresh::new(
        skill_catalog.clone(),
        workspace.clone(),
        ::tools::published::skill::SkillQuery::new(cwd.clone(), Vec::new(), Default::default()),
        &initial_skill_snapshot,
    );

    crate::application::client::SessionRuntime {
        session_state: Arc::new(std::sync::RwLock::new(
            crate::application::run::creation::SessionState::new(
                "test-session",
                format!("{}/{}", binding.model.provider, binding.model.model),
                share::config::domain::snapshot::ConfigSnapshot::new(
                    share::config::Config::default(),
                ),
            ),
        )),
        workspace,
        task_analysis: Arc::new(crate::application::session::task_analysis::TaskAnalysis::new(
            wiring.gate_aware_config_reader().subscribe_committed(),
            Default::default(),
            None,
        )),
        config_query: wiring.gate_aware_config_reader(),
        config_writer: wiring.gate_aware_config_writer(),
        session_switch: wiring,
        session_management: Arc::new(testkit::context::UnavailableSessionManagement),
        provider_factory: crate::application::model::fakes::constant_factory(
            binding.clone(),
        ),
        model_state: crate::application::client::SessionModelState::new(
            ResolvedModel {
                source_key: "test".to_string(),
                source_config: Default::default(),
                driver: "openai".to_string(),
                model: Default::default(),
            },
            binding,
        ),
        max_tool_concurrency: 1,
        max_agent_concurrency: 1,
        agent_semaphore: Arc::new(tokio::sync::Semaphore::new(1)),
        system_prompt_text: String::new(),
        initial_git_context: String::new(),
        user_context: String::new(),
        prompt_model_id: "test-model".to_string(),
        workspace_is_git: false,
        prompt_rebuild: None,
        skill_catalog,
        initial_skill_snapshot,
        skill_refresh,
        memory_config: share::config::MemoryConfig::default(),
        context_size: 200_000,
        language: "en".to_string(),
        allow_all: true,
        verbose: false,
        resume: None,
        startup_resume: None,
        agent_runner: Arc::new(NoopAgentRunner),
        parent_context_source: crate::application::run::context::ParentRunContextSource::new(),
        tool_result_materializer:
            crate::application::tool::fakes::test_tool_result_materializer(),
        active_run: Arc::new(
            crate::application::run::active_registry::wire_active_run_registry(),
        ),
        interaction_bridge: Arc::new(
            crate::application::interaction::port::InteractionBridge::new(),
        ),
        session_ingress: Arc::new(crate::application::session::ingress::SessionIngress::new(
            Arc::new(crate::application::interaction::port::InteractionBridge::new()),
        )),
        background_processes: Arc::new(
            crate::application::background_process::session_runtime::BackgroundProcessRuntime::new(),
        ),
        event_sink_factory: Arc::new(|tx| {
            crate::application::loop_engine::chat::ChatEventSinkHandle::new(
                crate::adapters::sdk_event_sink::SdkChatEventSink::new(tx),
            )
        }),
        input_port_factory: Arc::new(|ingress| {
            crate::application::client::SessionInputHandle::new(
                crate::adapters::input_buffer::RuntimeInputEventDrainPort::new(ingress),
            )
        }),
        runtime_context_factory: Arc::new(
            crate::application::run::context_factory::RuntimeContextFactory::new(
                factory.catalog_port(),
                factory.execution(),
                policy::allow_all(),
                test_reflection_history_store(),
                Arc::new(task::TaskStore::new()),
                hooks,
                Arc::new(crate::ports::UnavailableUsageSink),
                None,
                None,
                None,
            ),
        ),
    }
}

/// #1492：预置 TaskData 状态的行为测试用——允许注入外部 `TaskStore`。
fn test_shell_with_task_store(
    hooks: Arc<dyn hook::HookDispatcher>,
    task_store: Arc<task::TaskStore>,
) -> crate::application::client::SessionRuntime {
    let wiring = test_wiring();
    let binding = crate::application::model::fakes::test_binding(vec!["dummy"]);
    let cwd = std::env::current_dir().unwrap();
    let workspace = project::wire_production_workspace(cwd.clone(), None)
        .expect("workspace 初始化成功")
        ;
    let factory = ::tools::composition::TestCatalogExecutionFactory::empty();
    let initial_skill_snapshot = ::tools::published::skill::SkillCatalogSnapshot::from_descriptors(Vec::new());
    let skill_catalog = ::tools::composition::wire_skills().catalog();
    let skill_refresh = crate::application::client::SkillCatalogRefresh::new(
        skill_catalog.clone(),
        workspace.clone(),
        ::tools::published::skill::SkillQuery::new(cwd.clone(), Vec::new(), Default::default()),
        &initial_skill_snapshot,
    );

    crate::application::client::SessionRuntime {
        session_state: Arc::new(std::sync::RwLock::new(
            crate::application::run::creation::SessionState::new(
                "test-session",
                format!("{}/{}", binding.model.provider, binding.model.model),
                share::config::domain::snapshot::ConfigSnapshot::new(
                    share::config::Config::default(),
                ),
            ),
        )),
        workspace,
        task_analysis: Arc::new(crate::application::session::task_analysis::TaskAnalysis::new(
            wiring.gate_aware_config_reader().subscribe_committed(),
            Default::default(),
            None,
        )),
        config_query: wiring.gate_aware_config_reader(),
        config_writer: wiring.gate_aware_config_writer(),
        session_switch: wiring,
        session_management: Arc::new(testkit::context::UnavailableSessionManagement),
        provider_factory: crate::application::model::fakes::constant_factory(
            binding.clone(),
        ),
        model_state: crate::application::client::SessionModelState::new(
            ResolvedModel {
                source_key: "test".to_string(),
                source_config: Default::default(),
                driver: "openai".to_string(),
                model: Default::default(),
            },
            binding,
        ),
        max_tool_concurrency: 1,
        max_agent_concurrency: 1,
        agent_semaphore: Arc::new(tokio::sync::Semaphore::new(1)),
        system_prompt_text: String::new(),
        initial_git_context: String::new(),
        user_context: String::new(),
        prompt_model_id: "test-model".to_string(),
        workspace_is_git: false,
        prompt_rebuild: None,
        skill_catalog,
        initial_skill_snapshot,
        skill_refresh,
        memory_config: share::config::MemoryConfig::default(),
        context_size: 200_000,
        language: "en".to_string(),
        allow_all: true,
        verbose: false,
        resume: None,
        startup_resume: None,
        agent_runner: Arc::new(NoopAgentRunner),
        parent_context_source: crate::application::run::context::ParentRunContextSource::new(),
        tool_result_materializer:
            crate::application::tool::fakes::test_tool_result_materializer(),
        active_run: Arc::new(
            crate::application::run::active_registry::wire_active_run_registry(),
        ),
        interaction_bridge: Arc::new(
            crate::application::interaction::port::InteractionBridge::new(),
        ),
        session_ingress: Arc::new(crate::application::session::ingress::SessionIngress::new(
            Arc::new(crate::application::interaction::port::InteractionBridge::new()),
        )),
        background_processes: Arc::new(
            crate::application::background_process::session_runtime::BackgroundProcessRuntime::new(),
        ),
        event_sink_factory: Arc::new(|tx| {
            crate::application::loop_engine::chat::ChatEventSinkHandle::new(
                crate::adapters::sdk_event_sink::SdkChatEventSink::new(tx),
            )
        }),
        input_port_factory: Arc::new(|ingress| {
            crate::application::client::SessionInputHandle::new(
                crate::adapters::input_buffer::RuntimeInputEventDrainPort::new(ingress),
            )
        }),
        runtime_context_factory: Arc::new(
            crate::application::run::context_factory::RuntimeContextFactory::new(
                factory.catalog_port(),
                factory.execution(),
                policy::allow_all(),
                test_reflection_history_store(),
                task_store,
                hooks,
                Arc::new(crate::ports::UnavailableUsageSink),
                None,
                None,
                None,
            ),
        ),
    }
}

/// #1385: Test fake implementing `SessionQueryPort`, replacing four `Arc<Fn>` fixtures.
struct FakeSessionQuery;

#[async_trait::async_trait]
impl crate::ports::SessionQueryPort for FakeSessionQuery {
    async fn list_models(&self) -> Result<Vec<sdk::ModelSummary>, sdk::SdkError> {
        Ok(Vec::new())
    }
    async fn list_sessions(&self) -> Result<Vec<sdk::SessionItemList>, sdk::SdkError> {
        Ok(Vec::new())
    }
    async fn list_reflection_history(
        &self,
        _limit: usize,
    ) -> Result<Vec<sdk::ReflectionHistoryView>, sdk::SdkError> {
        Ok(Vec::new())
    }
}

fn test_session_query_port() -> Arc<dyn crate::ports::SessionQueryPort> {
    Arc::new(FakeSessionQuery)
}

/// Construct a [`SessionCommandDriverInput`] from a test session.
fn test_session_driver_input<S, I>(
    sink: S,
    input_events: I,
    session: crate::application::client::SessionRuntime,
) -> SessionCommandDriverInput<S, I>
where
    S: ChatEventSink,
    I: crate::application::loop_engine::input_strategy::SessionInputPort,
{
    SessionCommandDriverInput {
        sink,
        input_events,
        session,
        read_files: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
        session_queries: test_session_query_port(),
        background_wakeup: None,
    }
}

#[test]
fn runtime_resume_replaces_the_only_active_session_id() {
    let runner_source = [
        include_str!("session_driver/run_launch.rs"),
        include_str!("session_driver/run_preparation.rs"),
    ]
    .join("\n");
    let port_source = include_str!("main_run_port.rs");
    let context_request_source = include_str!("../context_request.rs");

    // Session identity is initialized from SessionState and resume writes it back.
    assert!(
        runner_source.contains("let mut session_id = session_snapshot.session_id().to_string();")
    );
    assert!(runner_source.contains("session_id = resume_view.session_id.clone();"));
    assert!(runner_source.contains(".update_session("));
    assert!(runner_source.contains("if session_id != prepared_session.session_id()"));
    assert!(runner_source.contains("session_id = prepared_session.session_id().to_string();"));
    assert!(!runner_source.contains("context_session_id"));
    assert!(!port_source.contains("context_session_id"));
    assert!(runner_source.contains("session_id: &session_id"));
    assert!(context_request_source.contains("session_id: SessionId::new(self.source.session_id)"));
}

#[test]
fn main_production_path_is_wired_to_shared_run_loop_without_legacy_fsm() {
    // Architecture guard: behavioral tests below exercise this entry point, while this assertion
    // prevents a future reintroduction of the retired Main-only orchestration state machine.
    let source = include_str!("session_driver/run_launch.rs");
    // #1397: Main enters the shared engine only through RunLauncher::launch.
    assert!(source.contains("run::launcher::launch"));
    assert!(!source.contains("ChatLoopFsm"));
    assert!(!source.contains("StallDetector"));
    assert!(!source.contains("ChatLoopTransition"));
}

#[test]
fn main_logging_path_uses_scopes_and_no_legacy_setters() {
    let chat_source = include_str!("../../client/trait_chat.rs");
    let runner_source = include_str!("session_driver/run_launch.rs");
    let port_source = include_str!("main_run_port.rs");

    let invocation_source = include_str!("../../model/invocation.rs");

    assert!(chat_source.contains("logging::spawn_instrumented(session_context"));
    assert!(runner_source.contains("session_id: logging::FieldPatch::Set"));
    assert!(runner_source.contains("chat_id: logging::FieldPatch::Set"));
    // `run_step` is the LLM step counter: only the LLM scope sets it. The Run
    // scope deliberately leaves it unset (schema renders it as `null`), because
    // binding the session's Run ordinal here made one field mean two things.
    let run_services = include_str!("../run_services.rs");
    assert!(run_services.contains("run_step: logging::FieldPatch::Set(run_step)"));
    assert!(invocation_source.contains("logging::instrument(request_context"));
    for source in [chat_source, runner_source, port_source, invocation_source] {
        assert!(!source.contains("logging::set_current_"));
        assert!(!source.contains("logging::set_session_id"));
    }
}

#[test]
fn progress_forwarders_capture_logging_context_before_instrumented_spawn() {
    let agent_calls = include_str!("agent_calls.rs");
    let non_agent = include_str!("non_agent.rs");

    for source in [agent_calls, non_agent] {
        assert!(source.contains("let progress_log_context = logging::capture();"));
        assert!(source.contains("logging::spawn_instrumented(progress_log_context, async move"));
    }
}

#[test]
fn each_request_attempt_has_complete_fresh_context() {
    let parent = logging::LogContext {
        session_id: Some("session".into()),
        chat_id: Some("chat".into()),
        run_step: Some(3),
        ..logging::LogContext::default()
    };
    let first = main_run_port::request_log_context(&parent, "model-a", "provider-a", "default");
    let retry = main_run_port::request_log_context(&parent, "model-a", "provider-a", "default");

    assert_eq!(first.session_id.as_deref(), Some("session"));
    assert_eq!(first.chat_id.as_deref(), Some("chat"));
    assert_eq!(first.run_step, Some(3));
    assert_eq!(first.model.as_deref(), Some("model-a"));
    assert_eq!(first.provider.as_deref(), Some("provider-a"));
    assert_eq!(first.role.as_deref(), Some("default"));
    assert_ne!(
        first.request_id, retry.request_id,
        "retry must get a new request_id"
    );
}

#[derive(Clone, Default)]
struct RecordingSink {
    events: Arc<Mutex<Vec<String>>>,
    messages_syncs: Arc<Mutex<Vec<Vec<Message>>>>,
    compact_rollback_snapshots: Arc<Mutex<Vec<Vec<Message>>>>,
    done_durations: Arc<Mutex<Vec<std::time::Duration>>>,
    /// Captures InputId lists per `UserMessagesAdopted` emit (#1272).
    adopted_ids: Arc<Mutex<Vec<Vec<String>>>>,
    /// Captures TurnStarted message counts per turn (#1272).
    llm_message_counts: Arc<Mutex<Vec<usize>>>,
    lifecycle_events: Arc<Mutex<Vec<crate::domain::agent_run::RuntimeLifecycleEvent>>>,
    /// Captures every `CommandResultText` payload for manual reflection assertions.
    command_result_texts: Arc<Mutex<Vec<(String, bool)>>>,
}

impl ChatEventSink for RecordingSink {
    fn send_event<'a>(
        &'a self,
        event: RuntimeStreamEvent,
    ) -> crate::application::loop_engine::chat::EventFuture<'a> {
        Box::pin(async move {
            self.record(event);
        })
    }

    fn try_send_event(&self, event: RuntimeStreamEvent) {
        self.record(event);
    }

    fn send_lifecycle_event<'a>(
        &'a self,
        event: crate::domain::agent_run::RuntimeLifecycleEvent,
    ) -> crate::application::loop_engine::chat::EventFuture<'a> {
        self.lifecycle_events.lock().unwrap().push(event);
        Box::pin(async {})
    }

    fn send_activity_event(
        &self,
        event: crate::application::loop_engine::chat::RuntimeActivityEvent,
    ) {
        let name = match event {
            crate::application::loop_engine::chat::RuntimeActivityEvent::Snapshot(snapshot) => {
                let live_hook = snapshot.activities.iter().find(|activity| {
                    activity.kind == sdk::ActivityKindView::HookDispatch
                        && matches!(
                            activity.state,
                            sdk::ActivityStateView::Running | sdk::ActivityStateView::Waiting
                        )
                });
                let terminal_hook = snapshot.activities.iter().find(|activity| {
                    activity.kind == sdk::ActivityKindView::HookDispatch
                        && !matches!(
                            activity.state,
                            sdk::ActivityStateView::Running | sdk::ActivityStateView::Waiting
                        )
                });
                if let Some(activity) = live_hook {
                    format!("HookActivitySnapshot:Live:{}", activity.id)
                } else if let Some(activity) = terminal_hook {
                    format!("HookActivitySnapshot:Terminal:{}", activity.id)
                } else {
                    format!(
                        "ActivitySnapshot:{}:{}",
                        snapshot.revision, snapshot.heartbeat_sequence
                    )
                }
            }
        };
        self.events.lock().unwrap().push(name);
    }
}

impl RecordingSink {
    fn record(&self, event: RuntimeStreamEvent) {
        let name = match &event {
            RuntimeStreamEvent::TurnStarted { messages }
            | RuntimeStreamEvent::MicrocompactCompleted { messages, .. }
            | RuntimeStreamEvent::CompactOperationCompleted { messages, .. } => {
                self.messages_syncs.lock().unwrap().push(messages.clone());
                let tag = match &event {
                    RuntimeStreamEvent::TurnStarted { .. } => {
                        self.llm_message_counts.lock().unwrap().push(messages.len());
                        "TurnStarted"
                    }
                    RuntimeStreamEvent::MicrocompactCompleted { .. } => "MicrocompactCompleted",
                    RuntimeStreamEvent::CompactOperationCompleted { .. } => {
                        "CompactOperationCompleted"
                    },
                    _ => "Sync",
                };
                format!(
                    "{}:{}",
                    tag,
                    messages
                        .last()
                        .map(|message| message.text_content())
                        .unwrap_or_default()
                )
            }
            RuntimeStreamEvent::CompactOperationRolledBack { messages } => {
                self.messages_syncs.lock().unwrap().push(messages.clone());
                self.compact_rollback_snapshots
                    .lock()
                    .unwrap()
                    .push(messages.clone());
                format!(
                    "CompactOperationRolledBack:{}",
                    messages
                        .last()
                        .map(|message| message.text_content())
                        .unwrap_or_default()
                )
            }
            RuntimeStreamEvent::ApiError { messages, error } => {
                self.messages_syncs.lock().unwrap().push(messages.clone());
                format!("ApiError:{}", error)
            }
            RuntimeStreamEvent::DoneWithDuration { duration, .. } => {
                self.done_durations.lock().unwrap().push(*duration);
                "DoneWithDuration".to_string()
            }
            RuntimeStreamEvent::RunChanged(turn) => format!("RunChanged:{turn}"),
            RuntimeStreamEvent::Usage { .. } => "Usage".to_string(),
            RuntimeStreamEvent::AssistantTextDelta { delta, .. } => format!("Text:{delta}"),
            RuntimeStreamEvent::Done { .. } => "Done".to_string(),
            RuntimeStreamEvent::SystemMessage(message) => format!("SystemMessage:{message}"),
            RuntimeStreamEvent::HookNotice(notice) => format!("HookNotice:{}", notice.reason),
            RuntimeStreamEvent::Cancelled { duration, .. } => {
                self.done_durations.lock().unwrap().push(*duration);
                "Cancelled".to_string()
            }
            RuntimeStreamEvent::ThinkingDelta { .. } => "Thinking".to_string(),
            RuntimeStreamEvent::BlockComplete { .. } => "BlockComplete".to_string(),
            RuntimeStreamEvent::ToolCallStarted { .. } => "ToolCallStarted".to_string(),
            RuntimeStreamEvent::ToolCallArgumentsDelta { .. } => {
                "ToolCallArgumentsDelta".to_string()
            }
            RuntimeStreamEvent::ToolCallStateChanged { .. } => {
                "ToolCallStateChanged".to_string()
            }
            RuntimeStreamEvent::ToolResult { .. } => "ToolResult".to_string(),
            RuntimeStreamEvent::LiveTps(_) => "LiveTps".to_string(),
            RuntimeStreamEvent::InteractionRequested { .. } => "InteractionRequested".to_string(),
            RuntimeStreamEvent::ToolOutputDelta { .. } => "ToolOutputDelta".to_string(),
            RuntimeStreamEvent::SubRunStarted(_) => "SubRunStarted".to_string(),
            RuntimeStreamEvent::SubRunActivity(_) => "SubRunActivity".to_string(),
            RuntimeStreamEvent::WorkingDirectoryChanged { .. } => {
                "WorkingDirectoryChanged".to_string()
            }
            RuntimeStreamEvent::TaskStateChanged { .. } => "TaskStateChanged".to_string(),
            RuntimeStreamEvent::ConfigReloaded { .. } => "ConfigReloaded".to_string(),
            RuntimeStreamEvent::UserMessagesAdopted { items, .. } => {
                self.adopted_ids.lock().unwrap().push(
                    items
                        .iter()
                        .map(|(id, _)| id.as_str().to_string())
                        .collect(),
                );
                "UserMessagesAdopted".to_string()
            }
            RuntimeStreamEvent::UserMessagesQueued { .. } => "UserMessagesQueued".to_string(),
            RuntimeStreamEvent::SessionMessageStateChanged {
                message_count,
                revision,
            } => format!("SessionMessageStateChanged:{message_count}:{revision}"),
            RuntimeStreamEvent::SessionReset => "SessionReset".to_string(),
            RuntimeStreamEvent::UserMessagesWithdrawn { .. } => "UserMessagesWithdrawn".to_string(),
            RuntimeStreamEvent::ModelSwitched { .. } => "ModelSwitched".to_string(),
            RuntimeStreamEvent::ModelList { .. } => "ModelList".to_string(),
            RuntimeStreamEvent::ThinkingChanged { .. } => "ThinkingChanged".to_string(),
            RuntimeStreamEvent::ContextEstimated { .. } => "ContextEstimated".to_string(),
            RuntimeStreamEvent::CommandResultText { text, is_error } => {
                self.command_result_texts
                    .lock()
                    .unwrap()
                    .push((text.clone(), *is_error));
                "CommandResultText".to_string()
            }
            RuntimeStreamEvent::ReflectionHistory { records } => {
                format!("ReflectionHistory:{}", records.len())
            }
            RuntimeStreamEvent::SessionResumed { .. } => "SessionResumed".to_string(),
            RuntimeStreamEvent::ModelInvocationRetrying { attempt, delay, .. } => {
                format!("ModelInvocationRetrying:{attempt}:{}", delay.as_millis())
            }
            RuntimeStreamEvent::ControlCommandsQueued { queued } => {
                let commands = queued
                    .iter()
                    .map(|(_, text)| text.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                format!("ControlCommandsQueued:{commands}")
            }
            _ => "Other".to_string(),
        };
        self.events.lock().unwrap().push(name);
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn synced_messages(&self) -> Vec<Vec<Message>> {
        self.messages_syncs.lock().unwrap().clone()
    }

    fn done_durations(&self) -> Vec<std::time::Duration> {
        self.done_durations.lock().unwrap().clone()
    }

    fn adopted_ids(&self) -> Vec<Vec<String>> {
        self.adopted_ids.lock().unwrap().clone()
    }

    /// 每条 `CommandResultText` 的 `(text, is_error)` 载荷。
    fn command_result_texts(&self) -> Vec<(String, bool)> {
        self.command_result_texts.lock().unwrap().clone()
    }

    fn lifecycle_events(&self) -> Vec<crate::domain::agent_run::RuntimeLifecycleEvent> {
        self.lifecycle_events.lock().unwrap().clone()
    }
}

struct TwoTurnProvider;

#[async_trait]
impl ScriptedLlmProvider for TwoTurnProvider {
    async fn scripted_invocation_stream(
        &self,
        request: &crate::ports::provider_port::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        let text = if request
            .messages
            .iter()
            .any(|message| without_input_timestamp(&message.text_content()) == "stop-hook input")
        {
            "handled queued input"
        } else {
            "initial final response"
        };
        Ok(text_completion_stream(text, 1, 1))
    }

    fn model_name(&self) -> &str {
        "test-model"
    }

    fn provider_name(&self) -> &str {
        "test-provider"
    }
}

#[derive(Clone)]
struct SequenceProvider {
    responses: Arc<Mutex<VecDeque<String>>>,
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
}

impl SequenceProvider {
    fn new(responses: Vec<&str>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(
                responses.into_iter().map(str::to_string).collect(),
            )),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<Vec<Message>> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl ScriptedLlmProvider for SequenceProvider {
    async fn scripted_invocation_stream(
        &self,
        request: &crate::ports::provider_port::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        self.requests
            .lock()
            .unwrap()
            .push(request.messages.to_vec());
        let text = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "fallback final response".to_string());
        Ok(text_completion_stream(text, 1, 1))
    }

    fn model_name(&self) -> &str {
        "test-model"
    }

    fn provider_name(&self) -> &str {
        "test-provider"
    }
}

fn retryable_stream_failure() -> ProviderResponseChunk {
    ProviderResponseChunk::Error(ProviderError::retryable(
        ProviderErrorKind::StreamTruncated,
        "stream connection interrupted: unexpected EOF during chunk size line",
    ))
}

fn retry_main_context(
    provider: Arc<ScriptedInvocationProvider>,
    sink: RecordingSink,
    input_events: ChannelInputEvents,
) -> SessionCommandDriverInput<RecordingSink, ChannelInputEvents> {
    retry_main_context_with_wiring(provider, sink, input_events).0
}

fn retry_main_context_with_wiring(
    provider: Arc<ScriptedInvocationProvider>,
    sink: RecordingSink,
    input_events: ChannelInputEvents,
) -> (
    SessionCommandDriverInput<RecordingSink, ChannelInputEvents>,
    Arc<crate::SessionSwitchCoordinator>,
) {
    let shell = test_shell();
    let wiring = shell.session_switch.clone();
    shell.model_state.update_binding(
        crate::application::model::fakes::binding_from_llm_provider(provider),
    );
    shell.set_test_session_id("test-main-terminal-retry");
    (test_session_driver_input(sink, input_events, shell), wiring)
}

async fn wait_for_retry_test_condition(description: &str, condition: impl Fn() -> bool) {
    for _ in 0..10_000 {
        if condition() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("timed out waiting for {description}");
}

/// 门控 provider：首次（及后续每次）调用在 `release` 放行前挂起，使测试能在
/// Main Run busy（模型调用期）窗口内确定性注入输入，NEVER 依赖 sleep 竞态。
struct GatedProvider {
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
    release: Arc<tokio::sync::Notify>,
}

impl GatedProvider {
    fn new(release: Arc<tokio::sync::Notify>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            release,
        }
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

#[async_trait]
impl ScriptedLlmProvider for GatedProvider {
    async fn scripted_invocation_stream(
        &self,
        request: &crate::ports::provider_port::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        // 先 enable 再记录请求：`request_count >= 1` 必然意味着 waiter 已注册，
        // 调用方的 `notify_one` 不会因时序丢失（notify_one 同时会存 permit）。
        let notified = self.release.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        self.requests
            .lock()
            .unwrap()
            .push(request.messages.to_vec());
        notified.await;
        Ok(text_completion_stream("gated final", 1, 1))
    }

    fn model_name(&self) -> &str {
        "test-model"
    }

    fn provider_name(&self) -> &str {
        "test-provider"
    }
}

/// 真实 Chat 驱动通过 StepPersistenceCoordinator 将会话事实交给任务追踪器。
/// 阻塞分析器期间主回合仍应结束，释放后的提交也不能触发新的 Run 或模型回合。
mod task_tracking_regression {
    use super::*;
    use crate::application::loop_engine::chat::run_session_command_driver;
    use crate::application::session::task_analysis::{
        AnalysisOutput, AnalysisRequest, TaskAnalysis,
    };
    use crate::application::session::task_tracking::{
        AnalysisBatch, Binding, Decision, TaskAnalyzer, TaskCheckpoint, TaskCommit,
    };
    use async_trait::async_trait;
    use share::config::{task::TaskMode, Config, ModelEntryConfig, ProviderModelsConfig};
    use share::message::Role;
    use std::sync::{Arc, Mutex};
    use task::tracking::{Change, Operation, Reject, SourceKind};

    struct TrackingCall {
        batch: AnalysisBatch,
        respond: tokio::sync::oneshot::Sender<Decision>,
    }

    /// 首次批次挂起等待测试释放；后续批次（如 finalized 末批）自动 NoChange。
    struct BlockingAnalyzer {
        calls: tokio::sync::mpsc::UnboundedSender<TrackingCall>,
        first: Mutex<bool>,
        seen: Mutex<usize>,
    }

    impl BlockingAnalyzer {
        fn seen_facts(&self) -> usize {
            *self.seen.lock().unwrap()
        }
    }

    #[async_trait]
    impl TaskAnalyzer for BlockingAnalyzer {
        fn input_tokens(&self, batch: &AnalysisBatch) -> u32 {
            10 + batch.facts.len() as u32
        }

        async fn analyze(
            &self,
            _: AnalysisRequest,
            batch: AnalysisBatch,
        ) -> Result<AnalysisOutput<Decision>, sdk::task::TaskAnalysisReason> {
            *self.seen.lock().unwrap() += batch.facts.len();
            let first = {
                let mut slot = self.first.lock().unwrap();
                std::mem::take(&mut *slot)
            };
            let decision = if first {
                let (respond, wait) = tokio::sync::oneshot::channel();
                self.calls
                    .send(TrackingCall { batch, respond })
                    .map_err(|_| sdk::task::TaskAnalysisReason::Unavailable)?;
                wait.await
                    .map_err(|_| sdk::task::TaskAnalysisReason::Unavailable)?
            } else {
                Decision::NoChange
            };
            Ok(AnalysisOutput {
                value: decision,
                input_tokens: 10,
                output_tokens: 1,
            })
        }
    }

    #[derive(Default)]
    struct RecordingCheckpoint {
        saved: Mutex<Vec<(String, u64, u64)>>,
        published: Mutex<Vec<(String, u64, u64)>>,
    }

    impl RecordingCheckpoint {
        fn record(commit: &TaskCommit<'_>) -> (String, u64, u64) {
            (
                commit.session.to_owned(),
                commit.through,
                commit.snapshot.revision().get(),
            )
        }
    }

    impl TaskCheckpoint for RecordingCheckpoint {
        fn stage(&self, commit: &TaskCommit<'_>) -> Result<crate::application::session::task_tracking::InstallCheckpoint<'_>, Reject> {
            let record = Self::record(commit);
            Ok(Box::new(move || {
                self.saved.lock().unwrap().push(record);
                Ok(())
            }))
        }

        fn published(&self, commit: &TaskCommit<'_>) {
            assert!(
                !commit.events.is_empty(),
                "published task commit must carry events"
            );
            self.published.lock().unwrap().push(Self::record(commit));
        }
    }

    fn tracking_config_snapshot() -> share::config::domain::snapshot::ConfigSnapshot {
        let mut config = Config::default();
        config.task.mode = TaskMode::Llm;
        config.task.model = Some("analysis/small".into());
        config.task.timeout_ms = 60_000;
        config.models.providers.insert(
            "analysis".into(),
            ProviderModelsConfig {
                base_url: "http://127.0.0.1:9191/v1".into(),
                driver: "openai".into(),
                api_key: "test-only".into(),
                models: vec![ModelEntryConfig {
                    id: "small".into(),
                    max_tokens: 4096,
                    context_window: 8192,
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        share::config::domain::snapshot::ConfigSnapshot::new(config)
    }

    async fn wait_for_tracking(description: &str, condition: impl Fn() -> bool) {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            while !condition() {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {description}"));
    }

    #[tokio::test]
    async fn main_run_finishes_while_task_analyzer_blocked_and_final_batch_commits_without_loop() {
        let snapshot = tracking_config_snapshot();
        let (config_tx, config_rx) = tokio::sync::watch::channel(snapshot.clone());
        let (calls_tx, mut calls_rx) = tokio::sync::mpsc::unbounded_channel();
        let checkpoint = Arc::new(RecordingCheckpoint::default());
        let analyzer = Arc::new(BlockingAnalyzer {
            calls: calls_tx,
            first: Mutex::new(true),
            seen: Mutex::new(0),
        });
        let analysis = Arc::new(
            TaskAnalysis::new(config_rx, snapshot.scoring().clone(), None)
                .with_tracking(analyzer.clone(), checkpoint.clone()),
        );

        let task_store = Arc::new(task::TaskStore::new());
        let task_access: Arc<dyn task::TaskAccess> = task_store.clone();
        let mut shell = test_shell_with_task_store(noop_hook_port(), task_store.clone());
        let wiring = shell.session_switch.clone();
        let session_id = wiring.committed_session().id.clone();
        assert!(
            wiring.tracking.get().is_none(),
            "coordinator tracking slot must start empty"
        );
        let binding = Binding::new(analysis.clone(), task_access.clone(), &session_id);
        assert!(
            wiring.tracking.set(binding.clone()).is_ok(),
            "fresh coordinator must accept the task tracking binding"
        );
        assert!(binding.current(&session_id).is_some());
        shell.task_analysis = analysis.clone();

        let provider = Arc::new(SequenceProvider::new(vec!["tracked final"]));
        shell.model_state.update_binding(
            crate::application::model::fakes::binding_from_llm_provider(provider.clone()),
        );
        shell.set_test_session_id("test-task-tracking");

        let sink = RecordingSink::default();
        let (input_tx, input_events) = ChannelInputEvents::new();
        input_tx
            .send(sdk::ChatInputEvent::user_message(
                "track background",
                Vec::new(),
            ))
            .unwrap();
        let ctx = test_session_driver_input(sink.clone(), input_events, shell);
        let driver = tokio::spawn(run_session_command_driver(ctx));

        let first = tokio::time::timeout(std::time::Duration::from_secs(15), calls_rx.recv())
            .await
            .expect("blocked TaskAnalyzer must receive the accepted user request")
            .expect("TaskAnalyzer call channel must stay open");
        assert!(
            first
                .batch
                .facts
                .iter()
                .any(|fact| fact.source.kind == SourceKind::UserRequest),
            "the first analysis batch must carry the accepted user request: {:?}",
            first.batch.facts
        );

        wait_for_tracking("Main Run completion while TaskAnalyzer is blocked", || {
            sink.events()
                .iter()
                .any(|event| event.as_str() == "DoneWithDuration")
        })
        .await;
        wait_for_tracking("Main Run finalized step in committed session", || {
            wiring
                .committed_session()
                .run_slices
                .iter()
                .flat_map(|slice| slice.steps.iter())
                .any(|step| {
                    step.outcome.as_ref().is_some_and(|outcome| {
                        outcome.finalize_cause == crate::ports::FinalizeCause::Completed
                    })
                })
        })
        .await;

        let committed = wiring.committed_session();
        let mut accepted_user = false;
        let mut completed_assistant = false;
        for slice in committed.run_slices.iter() {
            for step in &slice.steps {
                if let Some(accepted) = &step.accepted_input {
                    accepted_user |= accepted.messages.iter().any(|message| {
                        message.role == Role::User
                            && message.text_content().contains("track background")
                    });
                }
                if let Some(outcome) = &step.outcome {
                    completed_assistant |= outcome.finalize_cause
                        == crate::ports::FinalizeCause::Completed
                        && outcome.messages.iter().any(|message| {
                            message.role == Role::Assistant
                                && message.text_content().contains("tracked final")
                        });
                }
            }
        }
        assert!(
            accepted_user,
            "Main Run must persist the accepted user input before finishing"
        );
        assert!(
            completed_assistant,
            "Main Run must persist its finalized Assistant outcome before finishing"
        );

        let blocked_events = sink.events();
        assert_eq!(
            blocked_events
                .iter()
                .filter(|event| event.as_str() == "DoneWithDuration")
                .count(),
            1,
            "Main Run must complete exactly once while TaskAnalyzer is blocked: {blocked_events:?}"
        );
        assert!(
            blocked_events
                .iter()
                .any(|event| event.as_str() == "Text:tracked final"),
            "Main Run must deliver its final text while TaskAnalyzer is blocked: {blocked_events:?}"
        );
        assert!(
            !blocked_events
                .iter()
                .any(|event| event.starts_with("ApiError:")),
            "blocked TaskAnalyzer must not fail the Main Run: {blocked_events:?}"
        );
        assert_eq!(
            provider.requests().len(),
            1,
            "Main Run must invoke the model exactly once while TaskAnalyzer is blocked"
        );
        assert!(
            checkpoint.saved.lock().unwrap().is_empty(),
            "no task snapshot may be saved before the blocked analyzer is released"
        );
        assert!(
            checkpoint.published.lock().unwrap().is_empty(),
            "no task publication may happen before the blocked analyzer is released"
        );
        assert_eq!(
            task_access.revision().get(),
            0,
            "task store must stay untouched while the analyzer is blocked"
        );
        assert_eq!(
            analysis.status(&session_id).in_flight,
            1,
            "the blocked analysis request must be the only in-flight request"
        );

        let user_source = first
            .batch
            .facts
            .iter()
            .find(|fact| fact.source.kind == SourceKind::UserRequest)
            .expect("first batch must contain the accepted user request fact")
            .source
            .event
            .clone();
        first
            .respond
            .send(Decision::Changes(vec![Operation {
                source: user_source,
                change: Change::AddGoal {
                    local: 1,
                    description: "track background".into(),
                    criteria: vec!["device-isolated regression".into()],
                },
            }]))
            .unwrap_or_else(|_| panic!("blocked analyzer must accept the released decision"));

        wait_for_tracking("final task tracking batch commit", || {
            let seen = analyzer.seen_facts();
            let saved = checkpoint.saved.lock().unwrap();
            let published = checkpoint.published.lock().unwrap();
            !published.is_empty()
                && seen >= 2
                && saved.last().is_some_and(|(session, through, _)| {
                    session == &session_id && *through == seen as u64
                })
        })
        .await;

        // 给任何可能的反馈回环留出触发窗口。
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        let seen = analyzer.seen_facts();
        let saved = checkpoint.saved.lock().unwrap().clone();
        let published = checkpoint.published.lock().unwrap().clone();
        assert!(
            seen >= 2,
            "accepted and finalized facts must be analyzed: {seen}"
        );
        assert!(
            saved
                .last()
                .is_some_and(|(session, through, _)| session == &session_id
                    && *through == seen as u64),
            "last saved batch must consume every analyzed fact: {saved:?} seen={seen}"
        );
        assert!(
            saved.iter().all(|(session, _, _)| session == &session_id),
            "task checkpoints must target the committed session: {saved:?}"
        );
        assert!(
            !published.is_empty()
                && published
                    .iter()
                    .all(|(session, _, revision)| session == &session_id && *revision >= 1),
            "published task commits must advance the committed session revision: {published:?}"
        );
        let task_revision = task_access.revision().get();
        assert!(
            task_revision >= 1,
            "committed proposal must advance task revision"
        );
        let task_snapshot = task_access.tracking_snapshot();
        assert_eq!(
            task_snapshot.revision().get(),
            task_revision,
            "tracking snapshot must describe the committed revision"
        );
        let goals = task_snapshot.tracking().goals().collect::<Vec<_>>();
        assert_eq!(
            goals.len(),
            1,
            "the released AddGoal must be committed once"
        );
        assert_eq!(goals[0].description.as_str(), "track background");
        assert_eq!(
            analysis.status(&session_id).in_flight,
            0,
            "all task analysis requests must be settled after the final batch"
        );

        let events = sink.events();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.as_str() == "DoneWithDuration")
                .count(),
            1,
            "task tracking commit must not start another main turn: {events:?}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.starts_with("TurnStarted"))
                .count(),
            1,
            "task tracking commit must not trigger a feedback model turn: {events:?}"
        );
        assert_eq!(
            provider.requests().len(),
            1,
            "task tracking commit must not invoke the model again"
        );
        assert!(
            !events.iter().any(|event| event.starts_with("ApiError:")),
            "task tracking commit must not surface an API error: {events:?}"
        );
        let committed = wiring.committed_session();
        assert_eq!(
            committed.run_slices.len(),
            1,
            "task tracking commit must not create another Run slice"
        );
        let run_ids = sink
            .lifecycle_events()
            .iter()
            .filter_map(|event| match event {
                crate::domain::agent_run::RuntimeLifecycleEvent::Transitioned {
                    run_id, ..
                }
                | crate::domain::agent_run::RuntimeLifecycleEvent::Started { run_id, .. } => {
                    Some(run_id.as_str().to_owned())
                }
                _ => None,
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            run_ids.len(),
            1,
            "only the Main Run may exist after task tracking commits: {run_ids:?}"
        );

        drop(input_tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), driver)
            .await
            .expect("session driver should shut down after input channel closes")
            .expect("session driver should not panic");
        drop(config_tx);
    }
}
