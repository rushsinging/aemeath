use std::path::PathBuf;
use std::sync::Arc;

use crate::application::interaction::port::{InteractionBridge, InteractionPort};
use crate::application::run::context_factory::RuntimeContextFactory;
use crate::application::run::creation::{
    RunCreationError, RunCreationRequest, RunInstance, SessionRunBindings, SessionState,
};
use crate::application::run::factory::RunFactory;
use crate::domain::agent_run::RunSpec;
use crate::ports::{ContextPorts, ProviderBindingData};

use super::doubles::{
    fake_context_service, fake_policy, fake_provider_binding, fake_tool_execution, FakeHookPort,
    FakeReflectionHistory, FakeToolCatalog, RecordingEventSink,
};

pub(crate) struct SessionRunFixture {
    context_factory: Arc<RuntimeContextFactory>,
    session_state: SessionState,
    session_bindings: SessionRunBindings,
    context_port: ContextPorts,
    memory: Arc<dyn memory::api::MemoryPort>,
    provider: Arc<ProviderBindingData>,
    interaction: Arc<dyn InteractionPort>,
    reasoning:
        Arc<std::sync::Mutex<crate::application::run::session_reasoning::SessionReasoningControl>>,
    event_sink: RecordingEventSink,
    tool_catalog: Arc<dyn tools::ToolCatalogPort>,
    tool_execution: Arc<dyn tools::published::execution::ToolExecutionPort>,
    policy: Arc<dyn crate::ports::Policy>,
    hooks: Arc<dyn hook::HookDispatcher>,
    workspace: crate::application::run::workspace::RuntimeWorkspaceAccess,
}
impl SessionRunFixture {
    pub(crate) fn builder() -> SessionRunFixtureBuilder {
        SessionRunFixtureBuilder::new()
    }

    /// Derived/scenario 测试取 RuntimeContextFactory。
    pub(crate) fn runtime_context_factory(&self) -> Arc<RuntimeContextFactory> {
        self.context_factory.clone()
    }

    pub(crate) fn use_snapshot_hooks(&mut self) {
        Arc::get_mut(&mut self.context_factory)
            .expect("fixture owns its context factory")
            .use_snapshot_hooks_for_test();
    }

    pub(crate) fn session_revision(&self) -> u64 {
        self.session_snapshot().revision()
    }

    pub(crate) fn session_snapshot(&self) -> crate::application::run::creation::SessionItem {
        self.session_state
            .snapshot_for_run(self.workspace.views().read().current_workspace_root())
    }

    pub(crate) fn committed_context(&self) -> &ContextPorts {
        &self.context_port
    }

    pub(crate) fn memory(&self) -> &Arc<dyn memory::api::MemoryPort> {
        &self.memory
    }

    pub(crate) fn provider(&self) -> &Arc<ProviderBindingData> {
        &self.provider
    }

    pub(crate) fn interaction(&self) -> &Arc<dyn InteractionPort> {
        &self.interaction
    }

    pub(crate) fn reasoning(
        &self,
    ) -> &Arc<std::sync::Mutex<crate::application::run::session_reasoning::SessionReasoningControl>>
    {
        &self.reasoning
    }

    pub(crate) fn event_sink(&self) -> &RecordingEventSink {
        &self.event_sink
    }

    pub(crate) fn tool_catalog(&self) -> &Arc<dyn tools::ToolCatalogPort> {
        &self.tool_catalog
    }

    pub(crate) fn tool_execution(
        &self,
    ) -> &Arc<dyn tools::published::execution::ToolExecutionPort> {
        &self.tool_execution
    }

    pub(crate) fn policy(&self) -> &Arc<dyn crate::ports::Policy> {
        &self.policy
    }

    pub(crate) fn hooks(&self) -> &Arc<dyn hook::HookDispatcher> {
        &self.hooks
    }

    pub(crate) fn workspace(&self) -> &crate::application::run::workspace::RuntimeWorkspaceAccess {
        &self.workspace
    }

    pub(crate) fn create(&self, spec: RunSpec) -> Result<RunInstance, RunCreationError> {
        let request = RunCreationRequest::new(spec, self.session_snapshot(), None)?;
        RunFactory::for_session(self.context_factory.clone(), self.session_bindings.clone())
            .create(request)
    }
}

impl Default for SessionRunFixture {
    fn default() -> Self {
        SessionRunFixtureBuilder::new().build()
    }
}

pub(crate) struct SessionRunFixtureBuilder {
    context_port: ContextPorts,
    provider: Arc<ProviderBindingData>,
    interaction: Arc<dyn InteractionPort>,
    reasoning:
        Arc<std::sync::Mutex<crate::application::run::session_reasoning::SessionReasoningControl>>,
    event_sink: RecordingEventSink,
    event_sink_handle: Option<crate::application::loop_engine::chat::ChatEventSinkHandle>,
    hooks: Arc<dyn hook::HookDispatcher>,
    tool_catalog: Arc<dyn tools::ToolCatalogPort>,
    tool_execution: Arc<dyn tools::published::execution::ToolExecutionPort>,
    policy: Arc<dyn crate::ports::Policy>,
    context_factory: Option<Arc<RuntimeContextFactory>>,
    config: share::config::domain::snapshot::ConfigSnapshot,
    session_id: String,
    workspace_root: PathBuf,
    usage: crate::application::run::context::RunUsageTracker,
    usage_sink: Arc<dyn crate::ports::UsageSink>,
    reflection_history: Arc<dyn memory::api::ReflectionHistoryStore>,
    /// System One 评分双槽（None = 场景关闭/零成本路径）。
    scoring_for_recall: Option<Arc<dyn systemone::ScoringPort>>,
    scoring_for_skill_match: Option<Arc<dyn systemone::ScoringPort>>,
}

impl SessionRunFixtureBuilder {
    pub(crate) fn new() -> Self {
        Self {
            context_port: ContextPorts::from_service(fake_context_service()),
            provider: fake_provider_binding(),
            interaction: Arc::new(InteractionBridge::new()),
            reasoning: Arc::new(std::sync::Mutex::new(
                crate::application::run::session_reasoning::SessionReasoningControl::from_model_default(
                    share::reasoning::ReasoningLevel::Medium,
                ),
            )),
            event_sink: RecordingEventSink::default(),
            event_sink_handle: None,
            hooks: Arc::new(FakeHookPort),
            tool_catalog: Arc::new(FakeToolCatalog),
            tool_execution: fake_tool_execution(),
            policy: fake_policy(),
            scoring_for_recall: None,
            scoring_for_skill_match: None,
            context_factory: None,
            config: share::config::domain::snapshot::ConfigSnapshot::new_with_revision(
                share::config::domain::snapshot::ConfigRevision::new(1),
                share::config::Config::default(),
            ),
            session_id: "test-session".to_string(),
            workspace_root: std::env::temp_dir().join(format!(
                "aemeath-session-run-fixture-{}",
                uuid::Uuid::now_v7()
            )),
            usage: crate::application::run::context::RunUsageTracker::new(),
            usage_sink: Arc::new(crate::ports::UnavailableUsageSink),
            reflection_history: Arc::new(FakeReflectionHistory),
        }
    }

    pub(crate) fn with_context_port(mut self, context: ContextPorts) -> Self {
        self.context_port = context;
        self
    }

    pub(crate) fn with_provider_binding(mut self, provider: Arc<ProviderBindingData>) -> Self {
        self.provider = provider;
        self
    }

    pub(crate) fn with_interaction(mut self, interaction: Arc<dyn InteractionPort>) -> Self {
        self.interaction = interaction;
        self
    }

    pub(crate) fn with_reasoning(
        mut self,
        reasoning: Arc<
            std::sync::Mutex<crate::application::run::session_reasoning::SessionReasoningControl>,
        >,
    ) -> Self {
        self.reasoning = reasoning;
        self
    }

    pub(crate) fn with_event_sink(mut self, event_sink: RecordingEventSink) -> Self {
        self.event_sink = event_sink;
        self
    }

    pub(crate) fn with_event_sink_handle(
        mut self,
        event_sink: crate::application::loop_engine::chat::ChatEventSinkHandle,
    ) -> Self {
        self.event_sink_handle = Some(event_sink);
        self
    }

    pub(crate) fn with_tool_catalog(
        mut self,
        tool_catalog: Arc<dyn tools::ToolCatalogPort>,
    ) -> Self {
        self.tool_catalog = tool_catalog;
        self
    }

    pub(crate) fn with_tool_execution(
        mut self,
        tool_execution: Arc<dyn tools::published::execution::ToolExecutionPort>,
    ) -> Self {
        self.tool_execution = tool_execution;
        self
    }

    pub(crate) fn with_policy(mut self, policy: Arc<dyn crate::ports::Policy>) -> Self {
        self.policy = policy;
        self
    }

    /// 注入 System One 评分双槽（None = 场景关闭；两槽独立以便测试断言不串槽）。
    pub(crate) fn with_scoring_slots(
        mut self,
        scoring_for_recall: Option<Arc<dyn systemone::ScoringPort>>,
        scoring_for_skill_match: Option<Arc<dyn systemone::ScoringPort>>,
    ) -> Self {
        self.scoring_for_recall = scoring_for_recall;
        self.scoring_for_skill_match = scoring_for_skill_match;
        self
    }

    pub(crate) fn with_usage_sink(mut self, usage_sink: Arc<dyn crate::ports::UsageSink>) -> Self {
        self.usage_sink = usage_sink;
        self
    }

    pub(crate) fn with_context_factory(
        mut self,
        context_factory: Arc<RuntimeContextFactory>,
    ) -> Self {
        self.context_factory = Some(context_factory);
        self
    }

    /// Replace the reflection history so a test can observe which reflection
    /// runs reached persistence, and with which trigger.
    pub(crate) fn with_reflection_history(
        mut self,
        reflection_history: Arc<dyn memory::api::ReflectionHistoryStore>,
    ) -> Self {
        self.reflection_history = reflection_history;
        self
    }

    pub(crate) fn with_hooks(mut self, hooks: Arc<dyn hook::HookDispatcher>) -> Self {
        self.hooks = hooks;
        self
    }

    pub(crate) fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = session_id.into();
        self
    }

    pub(crate) fn with_config(
        mut self,
        config: share::config::domain::snapshot::ConfigSnapshot,
    ) -> Self {
        self.config = config;
        self
    }

    pub(crate) fn build(self) -> SessionRunFixture {
        std::fs::create_dir_all(&self.workspace_root).expect("create fixture workspace");
        let session_state = SessionState::new(
            self.session_id.clone(),
            format!(
                "{}/{}",
                self.provider.model.provider, self.provider.model.model
            ),
            self.config.clone(),
        );
        let workspace = project::wire_production_workspace(self.workspace_root.clone(), None)
            .expect("wire fixture workspace");
        let session_snapshot =
            session_state.snapshot_for_run(workspace.read().current_workspace_root());
        let workspace_access =
            crate::application::run::workspace::RuntimeWorkspaceAccess::new(workspace.clone());
        let task_store = Arc::new(task::TaskStore::new());
        let config_service = Arc::new(config::ConfigAppService::with_global_path(
            Some(&self.workspace_root),
            share::config::paths::global_config_path(),
        ));
        let memory: Arc<dyn memory::api::MemoryPort> = Arc::new(memory::api::NoOpMemory);
        let wiring = Arc::new(crate::SessionSwitchCoordinator::assemble_with_ports(
            crate::SessionSwitchCoordinatorBuilder {
                workspace_read: workspace.read(),
                workspace_persist: workspace.persist(),
                task_restore: std::sync::Arc::new(task::TaskRestoreAccessAdapter::new(
                    task_store.clone(),
                )),
                config_reader: config_service.clone(),
                config_participant: config_service,
                memory_opener: Box::new(testkit::context::InMemoryTestOpener),
                session_management: Arc::new(testkit::context::UnavailableSessionManagement),
                initial_session: {
                    let mut session = context::session::CanonicalSession::empty(
                        session_snapshot.session_id().to_string(),
                    );
                    session.capture_workspace(workspace.persist().snapshot());
                    session.revision = session_snapshot.revision();
                    session
                },
                initial_memory: memory.clone(),
                context_factory: std::sync::Arc::new(
                    context::MainContextFactory::new(std::sync::Arc::new(
                        context::NoOpCanonicalSessionWriter,
                    ))
                    .with_persistence(
                        std::sync::Arc::new(task::TaskStore::new()),
                        workspace.persist(),
                    ),
                ),
            },
            self.context_port.clone(),
        ));
        let committed_context = wiring.committed_context();
        let committed_memory = wiring.committed_memory();
        let event_sink_handle = self
            .event_sink_handle
            .unwrap_or_else(|| self.event_sink.handle());
        let session_bindings = SessionRunBindings::new(
            std::sync::Arc::clone(&wiring),
            self.provider.clone(),
            self.interaction.clone(),
            self.reasoning.clone(),
            event_sink_handle,
            self.usage.clone(),
        );
        let tool_catalog = self.tool_catalog;
        let tool_execution = self.tool_execution;
        let policy = self.policy;
        let context_factory = self.context_factory.unwrap_or_else(|| {
            Arc::new(RuntimeContextFactory::new(
                tool_catalog.clone(),
                tool_execution.clone(),
                policy.clone(),
                self.reflection_history,
                task_store,
                self.hooks.clone(),
                self.usage_sink.clone(),
                self.scoring_for_recall.clone(),
                self.scoring_for_skill_match.clone(),
                None,
                None,
                None,
            ))
        });
        SessionRunFixture {
            context_factory,
            session_state,
            session_bindings,
            context_port: committed_context.clone(),
            memory: committed_memory,
            provider: self.provider,
            interaction: self.interaction,
            reasoning: self.reasoning,
            event_sink: self.event_sink,
            tool_catalog,
            tool_execution,
            policy,
            hooks: self.hooks,
            workspace: workspace_access,
        }
    }
}
