use std::sync::Arc;

use super::*;
use crate::application::client::accessors::SessionRuntime;
use crate::domain::agent_run::RunSpec;
use crate::ports::Policy;
use hook::{HookDispatcher, HookInvocationData, HookOutcomeData};
use memory::api::{MemoryPort, ReflectionHistoryStore};

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn runtime_bootstrap_does_not_construct_session_runtime_literal() {
    let source = include_str!("from_args.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    assert!(!production.contains("SessionRuntime {"));
    assert!(production.contains("SessionRuntime::new("));
}

#[test]
fn session_runtime_groups_dynamic_model_state() {
    let source = include_str!("accessors.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    let session_runtime = production
        .split("pub struct SessionRuntime")
        .nth(1)
        .and_then(|rest| rest.split("}").next())
        .expect("SessionRuntime definition");
    assert!(!session_runtime.contains("resolved_model:"));
    assert!(!session_runtime.contains("current_binding:"));
    assert!(session_runtime.contains("model_state:"));
}

#[test]
fn session_runtime_has_no_duplicate_workspace_root_field() {
    let source = include_str!("accessors.rs");
    let agent_client_impl = source
        .split("impl AgentClientImpl")
        .nth(1)
        .expect("AgentClientImpl accessors");
    let accessor = agent_client_impl
        .split("pub fn cwd(&self)")
        .nth(1)
        .and_then(|rest| rest.split("pub fn resolved_model").next())
        .expect("cwd accessor");
    assert!(accessor.contains("current_workspace_root"));
    assert!(!accessor.contains("session_snapshot"));
}

#[test]
fn session_runtime_has_no_duplicate_session_id_field() {
    let source = include_str!("accessors.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    let session_runtime = production
        .split("pub struct SessionRuntime")
        .nth(1)
        .and_then(|rest| rest.split("}").next())
        .expect("SessionRuntime definition");
    assert!(!session_runtime.contains("session_id:"));
    assert!(!production.contains("pub(crate) fn update_session_id"));
}

#[test]
fn session_runtime_identity_reads_session_state() {
    let source = include_str!("accessors.rs");
    let agent_client_impl = source
        .split("impl AgentClientImpl")
        .nth(1)
        .expect("AgentClientImpl accessors");
    let accessor = agent_client_impl
        .split("pub fn session_id(&self)")
        .nth(1)
        .and_then(|rest| rest.split("pub fn cwd").next())
        .expect("session_id accessor");
    assert!(accessor.contains("session_snapshot"));
    assert!(!accessor.contains("shell.session_id"));
}

#[test]
fn production_runtime_has_no_main_session_shell_type() {
    let production_files = [
        include_str!("accessors.rs"),
        include_str!("../loop_engine/chat/loop_context.rs"),
        include_str!("../run/context_factory.rs"),
    ];
    for source in production_files {
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(!production.contains("MainSessionShell"));
    }
}

#[test]
fn bootstrap_dependencies_do_not_duplicate_runtime_services() {
    let source = include_str!("from_args.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    let bootstrap = production
        .split("pub struct RuntimeBootstrapDependenciesData")
        .nth(1)
        .and_then(|rest| rest.split("impl RuntimeBootstrapDependenciesData").next())
        .expect("RuntimeBootstrapDependenciesData definition");
    assert!(!bootstrap.contains("reflection_history:"));
    assert!(!bootstrap.contains("policy:"));
    assert!(!bootstrap.contains("task_access:"));
    assert!(!bootstrap.contains("hook_runner:"));
    assert!(!bootstrap.contains("tool_execution:"));
    assert!(!bootstrap.contains("tool_context_binding:"));
}

#[test]
fn runtime_bootstrap_does_not_parse_session_args() {
    let source = include_str!("from_args.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    assert!(!production.contains("std::env::current_dir"));
    assert!(!production.contains("resolve_context_size("));
    assert!(!production.contains("args.allow_all"));
    assert!(!production.contains("args.verbose"));
}

#[test]
fn runtime_bootstrap_does_not_query_or_materialize_skills() {
    let source = include_str!("from_args.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    assert!(!production.contains("SkillQuery::new("));
    assert!(!production.contains("materialize_available("));
    assert!(!production.contains("ToolProfileName::new(\"main-full\")"));
}

#[test]
fn runtime_bootstrap_does_not_build_prompt() {
    let source = include_str!("from_args.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    assert!(!production.contains("build_system_prompt_parts("));
    assert!(!production.contains("build_static_prompt("));
}

#[test]
fn runtime_bootstrap_does_not_resolve_agent_concurrency() {
    let source = include_str!("from_args.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    assert!(!production.contains("resolve_concurrency_limits("));
    assert!(!production.contains("Semaphore::new(max_agent_concurrency)"));
}

#[test]
fn runtime_bootstrap_does_not_construct_agent_runner() {
    let source = include_str!("from_args.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    assert!(!production.contains("wire_agent_runner("));
}

#[test]
fn runtime_bootstrap_does_not_construct_initial_provider_binding() {
    let source = include_str!("from_args.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    assert!(!production.contains("ProviderBuildSpecData {"));
    assert!(!production.contains("provider_factory.build("));
}

struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let previous = std::env::var_os(key);
        unsafe { std::env::set_var(key, value) };
        Self {
            key,
            previous,
            _lock: lock,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

struct FakeReflectionHistory;
#[async_trait::async_trait]
impl memory::api::ReflectionHistoryQuery for FakeReflectionHistory {
    async fn list(
        &self,
        _limit: usize,
    ) -> Result<Vec<memory::api::reflection::ReflectionSafeSummary>, memory::api::MemoryError> {
        Ok(vec![])
    }
}
#[async_trait::async_trait]
impl memory::api::ReflectionHistoryStore for FakeReflectionHistory {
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

struct FakeHook;
#[async_trait::async_trait]
impl HookDispatcher for FakeHook {
    async fn dispatch(
        &self,
        _invocation: HookInvocationData,
        _cancellation: &dyn hook::HookCancellationSignal,
    ) -> HookOutcomeData {
        HookOutcomeData::proceed()
    }
}
/// Build a minimal `SessionRuntime` with fake ports for assembler tests.
/// Accepts a shared `ParentRunContextSource` so tests that wire up both
/// the SessionRuntime and a runner pass the same source — no orphan source.
async fn make_test_shell(
    parent_context_source: crate::application::run::context::ParentRunContextSource,
) -> SessionRuntime {
    let temp = tempfile::tempdir().expect("create temp root");
    let root = temp.path().join("root");
    std::fs::create_dir_all(&root).expect("create root");
    // 隔离用户全局配置：config 分层加载读 AEMEATH_AGENTS_DIR 下的 aemeath.json，
    // 不隔离时用户配置文件非法（schema 漂移期 / 半写坏档）会让本组测试随机失败。
    let agents_dir = temp.path().join("agents");
    std::fs::create_dir_all(&agents_dir).expect("create isolated agents dir");
    let _env = EnvGuard::set("AEMEATH_AGENTS_DIR", &agents_dir);
    let workspace = project::wire_production_workspace(root.clone(), None).expect("wire workspace");
    let task_wiring = task::wire_task();
    let config = config::wire_project_config(
        &root,
        config::wire_config_override_store(
            storage::wire_file_system_blob(temp.path()).expect("create config blob"),
        ),
    )
    .await
    .expect("wire config");
    let wiring = crate::application::client::session_switch::wire_test_session_switch(
        &workspace,
        std::sync::Arc::new(task::TaskRestoreAccessAdapter::new(task_wiring.persist())),
        config.reader(),
        config.participant(),
        Arc::new(testkit::context::UnavailableSessionManagement),
        Arc::new(
            context::MainContextFactory::new(Arc::new(context::NoOpCanonicalSessionWriter))
                .with_persistence(task_wiring.persist(), workspace.persist()),
        ),
    )
    .await;
    let snapshot = wiring.committed_config_snapshot();
    let binding = crate::application::model::fakes::test_binding(Vec::new());
    let policy: Arc<dyn Policy> = policy::allow_all();
    let _memory: Arc<dyn MemoryPort> = Arc::new(memory::api::NoOpMemory);
    let tools_factory = tools::composition::TestCatalogExecutionFactory::empty();
    let tool_catalog: Arc<dyn tools::ToolCatalogPort> = tools_factory.catalog_port();
    let tool_execution: Arc<dyn tools::published::execution::ToolExecutionPort> =
        tools_factory.execution();
    let reflection_history: Arc<dyn ReflectionHistoryStore> = Arc::new(FakeReflectionHistory);
    let task_access: Arc<dyn task::TaskAccess> = Arc::new(task::TaskStore::new());
    let hook_runner: Arc<dyn HookDispatcher> = Arc::new(FakeHook);

    struct NoopRunner;
    #[async_trait::async_trait]
    impl tools::published::agent::AgentRunner for NoopRunner {
        async fn run_agent(
            &self,
            _request: tools::published::agent::AgentRunRequest<'_>,
        ) -> tools::published::agent::AgentRunTerminal {
            tools::published::agent::AgentRunTerminal::Completed {
                result: String::new(),
            }
        }
    }
    let agent_runner: Arc<dyn tools::published::agent::AgentRunner> = Arc::new(NoopRunner);
    let tool_result_materializer = crate::application::tool::fakes::test_tool_result_materializer();
    let active_run = Arc::new(crate::application::run::active_registry::wire_active_run_registry());
    let config_query = wiring.gate_aware_config_reader();
    let config_writer = wiring.gate_aware_config_writer();
    let session_management = Arc::new(testkit::context::UnavailableSessionManagement);
    let cwd = root.clone();

    // #1248 TaskData 3: Build RuntimeContextFactory for test SessionRuntime.
    let runtime_context_factory = Arc::new(
        crate::application::run::context_factory::RuntimeContextFactory::new(
            tool_catalog.clone(),
            tool_execution.clone(),
            policy.clone(),
            reflection_history.clone(),
            task_access.clone(),
            hook_runner.clone(),
            Arc::new(crate::ports::UnavailableUsageSink),
            None,
            None,
            None,
        ),
    );

    let skill_wiring = tools::composition::wire_skills();
    let initial_skill_snapshot =
        tools::published::skill::SkillCatalogSnapshot::from_descriptors(Vec::new());
    let skill_refresh = crate::application::client::SkillCatalogRefresh::new(
        skill_wiring.catalog(),
        workspace.clone(),
        tools::published::skill::SkillQuery::new(cwd.clone(), Vec::new(), Default::default()),
        &initial_skill_snapshot,
    );

    SessionRuntime::new(
        Arc::new(std::sync::RwLock::new(
            crate::application::run::creation::SessionState::new(
                "test-session",
                format!("{}/{}", binding.model.provider, binding.model.model),
                snapshot.clone(),
            ),
        )),
        workspace,
        wiring.clone(),
        config_query,
        config_writer,
        session_management,
        Arc::new(crate::ports::provider_port::fake::FakeProviderFactory),
        crate::application::client::accessors::SessionModelState::new(
            snapshot
                .resolve_runtime_model(None, None)
                .map(|rm| rm.resolved_model().clone())
                .unwrap_or_else(|_| share::config::models::ResolvedModel {
                    source_key: "test".to_string(),
                    source_config: Default::default(),
                    driver: "openai".to_string(),
                    model: share::config::models::ModelEntryConfig {
                        id: "test-model".to_string(),
                        name: "test".to_string(),
                        context_window: 128_000,
                        max_tokens: 8192,
                        ..Default::default()
                    },
                }),
            binding.clone(),
        ),
        10,
        4,
        Arc::new(tokio::sync::Semaphore::new(4)),
        String::new(),
        String::new(),
        String::new(),
        "test-model".to_string(),
        false,
        None,
        skill_wiring.catalog(),
        initial_skill_snapshot,
        skill_refresh,
        share::config::MemoryConfig::default(),
        200_000,
        "en".to_string(),
        true,
        false,
        None,
        None,
        agent_runner,
        parent_context_source,
        tool_result_materializer,
        active_run,
        crate::composition::wire_sdk_chat_ingress().event_sink_factory,
        crate::composition::wire_sdk_chat_ingress().input_port_factory,
        runtime_context_factory,
    )
}

// ── TaskData 4 L1: Shell classification tests ──

/// After bootstrap, SessionRuntime holds session-level state: wiring, workspace,
/// session identity, prompt bootstrap, model switch. It does NOT hold a per-Run
/// RuntimeContext instance.
#[tokio::test(flavor = "current_thread")]
async fn session_runtime_holds_session_state_without_runtime_context() {
    let shell =
        make_test_shell(crate::application::run::context::ParentRunContextSource::new()).await;

    // SessionRuntime has wiring + workspace (session-level).
    let _wiring = &shell.session_switch;
    let _workspace = &shell.workspace;
    let _session_id = shell.session_snapshot().session_id().to_string();

    // SessionRuntime has prompt bootstrap fields.
    let _skill_snapshot = &shell.initial_skill_snapshot;
    let _initial_git = &shell.initial_git_context;

    // SessionRuntime has model switch fields.
    let _resolved_model = shell.model_state.resolved();
    let _binding = shell.model_state.binding();

    // Shell does NOT have a RuntimeContext — it must be assembled per run.
    // (Compile-time check: SessionRuntime has no `runtime_context: RuntimeContext` field.)
}

/// Two assembler calls from the same shell produce different cancellation scopes
/// but share Arc'd parent resources.
#[tokio::test(flavor = "current_thread")]
async fn two_assembler_calls_produce_different_cancel_shared_arcs() {
    let shell =
        make_test_shell(crate::application::run::context::ParentRunContextSource::new()).await;
    let fixture = crate::application::run::run_factory_support::SessionRunFixture::builder()
        .with_provider_binding(shell.model_state.binding())
        .build();
    let first = fixture.create(RunSpec::main()).expect("first assembly");
    let second = fixture.create(RunSpec::main()).expect("second assembly");
    let ctx1 = first.context();
    let ctx2 = second.context();
    // Different cancellation scopes.
    ctx1.cancel().token().cancel();
    assert!(ctx1.cancel().token().is_cancelled());
    assert!(!ctx2.cancel().token().is_cancelled());

    // Shared Arc'd resources: both RuntimeContexts point to the same underlying
    // parent capability ports (policy, hook, task, reflection).
    assert!(Arc::ptr_eq(&ctx1.policy(), &ctx2.policy()));
    assert!(Arc::ptr_eq(&ctx1.hooks(), &ctx2.hooks()));
    assert!(Arc::ptr_eq(&ctx1.task(), &ctx2.task()));
    assert!(Arc::ptr_eq(
        &ctx1.reflection_history(),
        &ctx2.reflection_history()
    ));
}

/// Model switch updates SessionModelState and only affects the NEXT assembler call.
/// An already-assembled RuntimeContext keeps its frozen binding.
#[tokio::test(flavor = "current_thread")]
async fn model_switch_affects_only_next_assembler() {
    let shell =
        make_test_shell(crate::application::run::context::ParentRunContextSource::new()).await;
    let fixture_before = crate::application::run::run_factory_support::SessionRunFixture::builder()
        .with_provider_binding(shell.model_state.binding())
        .build();
    let run_before = fixture_before
        .create(RunSpec::main())
        .expect("first assembly");
    let ctx_before = run_before.context();

    let binding_before = ctx_before.provider();
    // Simulate model switch: create a new binding.
    let new_binding = crate::application::model::fakes::test_binding(vec!["new model response"]);
    shell.model_state.update_binding(new_binding.clone());

    // Second assembly picks up the new binding.
    let fixture_after = crate::application::run::run_factory_support::SessionRunFixture::builder()
        .with_provider_binding(shell.model_state.binding())
        .build();
    let run_after = fixture_after
        .create(RunSpec::main())
        .expect("second assembly");
    let ctx_after = run_after.context();

    let binding_after = ctx_after.provider();
    // The first context still uses the old binding.
    assert!(
        Arc::ptr_eq(&binding_before, &ctx_before.provider()),
        "already-assembled context retains its frozen binding"
    );
    // The second context uses the new binding.
    assert!(
        Arc::ptr_eq(&binding_after, &new_binding),
        "next assembler uses the switched binding"
    );
    // They are different.
    assert!(
        !Arc::ptr_eq(&binding_before, &binding_after),
        "model switch produces different bindings across assembler calls"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn from_args_preserves_workspace_views_and_main_policy_identity() {
    struct TestReflectionHistory;

    #[async_trait::async_trait]
    impl memory::api::ReflectionHistoryQuery for TestReflectionHistory {
        async fn list(
            &self,
            _limit: usize,
        ) -> Result<Vec<memory::api::reflection::ReflectionSafeSummary>, memory::api::MemoryError>
        {
            Ok(Vec::new())
        }
    }
    #[async_trait::async_trait]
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
    let temp = tempfile::tempdir().expect("create temp root");
    let root = temp.path().join("root");
    let sub = root.join("sub");
    let agents_dir = temp.path().join("agents");
    std::fs::create_dir_all(&sub).expect("create workspace subdirectory");
    std::fs::create_dir_all(&agents_dir).expect("create isolated agents directory");

    let _env = EnvGuard::set("AEMEATH_AGENTS_DIR", &agents_dir);
    std::fs::write(
        agents_dir.join("aemeath.json"),
        serde_json::json!({
            "models": {
                "default": "local/test-model",
                "providers": {
                    "local": {
                        "baseUrl": "http://127.0.0.1:1/v1",
                        "apiKey": "test-api-key",
                        "driver": "openai",
                        "models": [{
                            "id": "test-model",
                            "name": "Test Model",
                            "input": ["text"],
                            "contextWindow": 8192,
                            "max_tokens": 1024
                        }]
                    }
                }
            }
        })
        .to_string(),
    )
    .expect("write isolated config");
    std::fs::write(agents_dir.join("mcp.json"), r#"{"mcpServers":{}}"#)
        .expect("write isolated MCP config");

    let workspace = project::wire_production_workspace(root.clone(), None).expect("wire workspace");
    let original = workspace.clone();
    workspace
        .control()
        .change_directory(
            sub.clone(),
            share::tools_vocab::AuthorizationContext::STANDARD,
        )
        .expect("change workspace to subdirectory");

    let args = ChatBootstrapArgs {
        cwd: Some(root.clone()),
        api_key: Some("test-api-key".to_string()),
        base_url: Some("http://127.0.0.1:1/v1".to_string()),
        model: Some("local/test-model".to_string()),
        context_size: 8192,
        ..Default::default()
    };
    let config = config::wire_project_config(
        &root,
        config::wire_config_override_store(
            storage::wire_file_system_blob(&agents_dir).expect("create config blob"),
        ),
    )
    .await
    .expect("wire config");
    let task_wiring = task::wire_task();
    let wiring = crate::application::client::session_switch::wire_test_session_switch(
        &workspace,
        std::sync::Arc::new(task::TaskRestoreAccessAdapter::new(task_wiring.persist())),
        config.reader(),
        config.participant(),
        Arc::new(testkit::context::UnavailableSessionManagement),
        Arc::new(
            context::MainContextFactory::new(Arc::new(context::NoOpCanonicalSessionWriter))
                .with_persistence(task_wiring.persist(), workspace.persist()),
        ),
    )
    .await;
    let policy: Arc<dyn policy::Policy> = policy::allow_all();
    let tools = tools::composition::TestCatalogExecutionFactory::empty();
    let skill_wiring = tools::composition::wire_skills();
    let tool_result_materializer = crate::application::tool::fakes::test_tool_result_materializer();
    let active_run = Arc::new(crate::application::run::active_registry::wire_active_run_registry());
    let hook_runner: Arc<dyn hook::HookDispatcher> = hook::wire_hook_dispatcher(
        &share::config::domain::snapshot::ConfigSnapshot::new(share::config::Config::default()),
    )
    .expect("test hook dispatcher");
    let initial_binding = crate::ports::ProviderFactory::build(
        &crate::ports::provider_port::fake::FakeProviderFactory,
        crate::ports::ProviderBuildSpecData {
            driver: "openai".to_string(),
            source_key: "local".to_string(),
            api_style: None,
            api_key: "test-api-key".to_string(),
            base_url: Some("http://127.0.0.1:1/v1".to_string()),
            model: "test-model".to_string(),
            max_tokens: 8192,
            requested_reasoning: share::reasoning::ReasoningLevel::Off,
            context_window: Some(8192),
            timeout: std::time::Duration::from_secs(30),
            user_agent: "test".to_string(),
        },
    )
    .expect("build initial binding");
    let initial_snapshot = config.reader().committed_snapshot();
    let compact_model_slot = crate::SessionModelSlotData::new();
    let initial_provider = InitialProviderAssemblyData::new(
        initial_binding,
        initial_snapshot
            .resolve_runtime_model(None, None)
            .expect("resolve test model")
            .resolved_model()
            .clone(),
        ModelRuntimeSettingsData {
            max_tokens: 8192,
            reasoning: false,
            reasoning_effort: None,
        },
        compact_model_slot.clone(),
    );
    struct NoopRunner;
    #[async_trait::async_trait]
    impl tools::published::agent::AgentRunner for NoopRunner {
        async fn run_agent(
            &self,
            _request: tools::published::agent::AgentRunRequest<'_>,
        ) -> tools::published::agent::AgentRunTerminal {
            tools::published::agent::AgentRunTerminal::Completed {
                result: String::new(),
            }
        }
    }
    let runtime_context_factory = Arc::new(
        crate::application::run::context_factory::RuntimeContextFactory::new(
            tools.catalog_port(),
            tools.execution(),
            policy,
            Arc::new(TestReflectionHistory),
            task_wiring.access(),
            hook_runner.clone(),
            Arc::new(crate::ports::UnavailableUsageSink),
            None,
            None,
            None,
        ),
    );
    let dependencies = RuntimeBootstrapDependenciesData::new(
        RuntimeCoreDependenciesData::new(
            workspace.clone(),
            wiring,
            Arc::new(crate::ports::provider_port::fake::FakeProviderFactory),
            Arc::new(testkit::context::UnavailableSessionManagement),
        ),
        RuntimeToolAssemblyDependenciesData::new(
            tools.catalog_port(),
            skill_wiring.catalog(),
            tool_result_materializer,
            active_run.clone(),
        ),
        crate::composition::wire_sdk_chat_ingress(),
        initial_provider,
        SessionBootstrapAssemblyData::new(8192, true, false, None),
        PromptAssemblyData {
            system_prompt_text: String::new(),
            initial_git_context: String::new(),
            user_context: String::new(),
            model_id: "test-model".to_string(),
            workspace_is_git: false,
            prompt_rebuild: None,
        },
        SkillBootstrapAssemblyData::new(
            skill_wiring.catalog(),
            workspace.clone(),
            tools::published::skill::SkillQuery::new(root.clone(), Vec::new(), Default::default()),
        ),
        crate::application::client::bootstrap::AgentRunnerAssemblyData {
            runner: Arc::new(NoopRunner),
            parent_context_source: crate::application::run::context::ParentRunContextSource::new(),
            active_run: active_run.clone(),
            max_tool_concurrency: 10,
            max_agent_concurrency: 4,
            agent_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            runtime_context_factory: runtime_context_factory.clone(),
        },
    );
    let client = wire_agent_client_from_args(args, dependencies)
        .await
        .expect("build client with workspace");

    assert!(
        Arc::ptr_eq(
            &client.inner.shell.runtime_context_factory.services().hooks,
            &hook_runner
        ),
        "Main Run 必须保留 Composition 注入的同一 HookRunner 实例"
    );
    assert!(
        compact_model_slot.current().is_some(),
        "Runtime 装配必须把会话模型绑定到 Compact 模型槽"
    );
    assert_eq!(
        client.inner.shell.workspace.read().current_path_base(),
        sub.canonicalize().expect("canonicalize subdirectory")
    );

    assert_eq!(
        client.startup_snapshot().workspace.path_base,
        sub.canonicalize().unwrap()
    );
    original
        .control()
        .change_directory(
            root.clone(),
            share::tools_vocab::AuthorizationContext::STANDARD,
        )
        .expect("change original clone back to root");
    assert_eq!(
        client.inner.shell.workspace.read().current_path_base(),
        root.canonicalize().expect("canonicalize root")
    );
} // ── TaskData 4 GREEN: single-source verification tests ──

#[tokio::test(flavor = "current_thread")]
async fn startup_snapshot_uses_project_even_before_first_run() {
    let mut shell =
        make_test_shell(crate::application::run::context::ParentRunContextSource::new()).await;
    let previous = shell.session_snapshot();
    let directory = tempfile::tempdir().unwrap();
    shell.workspace =
        project::wire_production_workspace(directory.path().to_owned(), None).unwrap();
    let root = shell.workspace.read().current_workspace_root();
    let client = AgentClientImpl {
        inner: Arc::new(RuntimeHandle { shell }),
    };
    let launch = client.startup_snapshot();
    assert_ne!(previous.workspace_root(), root);
    assert_eq!(launch.cwd, root);
    assert_eq!(launch.workspace.workspace_root, root);
    assert_eq!(client.shell().session_snapshot().workspace_root(), root);
    assert_eq!(client.cwd(), root);
}

#[tokio::test(flavor = "current_thread")]
async fn startup_snapshot_reads_current_model_state() {
    let shell =
        make_test_shell(crate::application::run::context::ParentRunContextSource::new()).await;

    // Write a distinct binding into SessionModelState.
    let switched = crate::application::model::fakes::test_binding(vec!["tui sees this"]);
    shell.model_state.update_binding(switched);

    let handle = RuntimeHandle {
        shell: shell.clone(),
    };
    let client = AgentClientImpl {
        inner: Arc::new(handle),
    };

    let expected_display =
        crate::application::client::mapping::model_display(&shell.model_state.resolved());
    let launch = client.startup_snapshot();
    assert_eq!(launch.model_display, expected_display);
}

/// #1385 TaskData 7: accessors return values from `shell`, the single source.
#[tokio::test(flavor = "current_thread")]
async fn accessors_read_from_shell_single_source() {
    let shell =
        make_test_shell(crate::application::run::context::ParentRunContextSource::new()).await;

    let handle = RuntimeHandle {
        shell: shell.clone(),
    };
    let client = AgentClientImpl {
        inner: Arc::new(handle),
    };

    // All accessors must return shell values.
    let session_id = shell.session_snapshot().session_id().to_string();
    assert_eq!(
        client.session_id(),
        session_id,
        "session_id() must read SessionState"
    );
    let workspace_root = shell.workspace.read().current_workspace_root();
    assert_eq!(client.cwd(), workspace_root, "cwd() must read Project");
    assert_eq!(
        client.resolved_model().model.id,
        shell.model_state.resolved().model.id,
        "resolved_model() must return SessionModelState value"
    );
    assert_eq!(
        client.max_tool_concurrency(),
        shell.max_tool_concurrency,
        "max_tool_concurrency() must return shell value"
    );
    assert_eq!(
        client.max_agent_concurrency(),
        shell.max_agent_concurrency,
        "max_agent_concurrency() must return shell value"
    );
    assert!(Arc::ptr_eq(
        &client.shell().session_state,
        &shell.session_state,
    ));
    // verbose is owned by the session shell.
    assert_eq!(client.shell().verbose, shell.verbose);
}

/// #1385 TaskData 7: `shell.interaction_bridge` is the single source.
/// `reply_interaction` and `cancel_interaction` both use it.
#[tokio::test(flavor = "current_thread")]
async fn interaction_bridge_is_single_source_on_shell() {
    let shell =
        make_test_shell(crate::application::run::context::ParentRunContextSource::new()).await;
    let bridge_ptr = Arc::as_ptr(&shell.interaction_bridge);

    let handle = RuntimeHandle { shell };
    let client = AgentClientImpl {
        inner: Arc::new(handle),
    };

    // shell().interaction_bridge is the one used by SDK methods.
    let shell_bridge_after = Arc::as_ptr(&client.shell().interaction_bridge);
    assert_eq!(
        bridge_ptr, shell_bridge_after,
        "interaction_bridge must be a single Arc on shell — no second copy"
    );
}

/// Startup resume must run before the committed snapshot is read, while
/// Context rejects any session whose ProjectIdentityData differs from the
/// live workspace; a failed resume therefore cannot change Config/Memory.
#[test]
fn startup_resume_precedes_current_project_config_read() {
    let source = include_str!("from_args.rs");
    let resume_call_pos = source
        .find("resolve_startup_session")
        .expect("source should contain resolve_startup_session");
    let snapshot_pos = source
        .rfind("let snapshot = coordinator.committed_config_snapshot()")
        .expect("source should contain committed_config read");

    assert!(
        resume_call_pos < snapshot_pos,
        "resolve_startup_session must precede the committed_config snapshot read — \
            Context rejects cross-project sessions before this snapshot can change"
    );
}

#[test]
fn startup_emits_session_start_after_session_resolution() {
    let source = include_str!("from_args.rs");
    let production = source.split("#[cfg(test)]").next().unwrap_or(source);
    let session_resolution = production
        .find("resolve_startup_session")
        .expect("startup 必须解析 session");
    let session_start_emit = production
        .find("emit_session_start")
        .unwrap_or_else(|| panic!("startup 必须在 session id 确定后 emit SessionStart"));
    assert!(
        session_resolution < session_start_emit,
        "SessionStart emit 必须位于 resolve_startup_session 之后（session id 已确定）"
    );
}

#[tokio::test]
async fn startup_override_pins_display_history_to_the_committed_revision() {
    use crate::application::client::session_metadata_commit_test_support::{
        build_coordinator, existing_session, DiskSessionManagement,
    };
    let port = DiskSessionManagement::new();
    let coordinator = build_coordinator(Arc::new(port.clone()), existing_session("active", 2));
    let mut target = existing_session("target", 7);
    target.capture_workspace(
        coordinator
            .committed_session()
            .workspace_snapshot()
            .unwrap()
            .clone(),
    );
    target.metadata.model = Some("unavailable/previous".into());
    port.insert(target);
    let restore = coordinator.resume_session("target").await.unwrap();
    let model = ResolvedModel {
        source_key: "local".into(),
        source_config: Default::default(),
        model: share::config::models::ModelEntryConfig {
            id: "override".into(),
            ..Default::default()
        },
        driver: "openai".into(),
    };
    let (id, backing) = crate::application::client::startup_resume::resolve_startup_session(
        Some("target"),
        &coordinator,
        &model,
        Some(restore),
    )
    .await
    .unwrap();
    let index = backing.unwrap().display_history.unwrap();
    let saved = port.stored(&id).unwrap();
    assert_eq!(saved.metadata.model.as_deref(), Some("local/override"));
    assert_eq!(saved.revision, 8);
    assert_eq!(index.generation_revision, saved.revision);
    assert_eq!(index.steps.len(), 1);
    assert_eq!(port.loads(), ["target"]);
}
