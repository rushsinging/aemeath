//! RuntimeContextFactory — domain-responsible RuntimeContext assembly.
//!
//! The factory holds [`RuntimeServices`] (session-scoped shared ports) and
//! assembles a per-Run [`RuntimeContext`] from a [`RunSpec`], a
//! [`SessionItem`] and optional parent Run capabilities.
//!
//! Capability-semantic decisions (interaction, hook, reasoning) are driven
//! by the binding-mode fields in [`RunSpec`], validated against parent
//! availability.

use std::sync::Arc;

use crate::application::hook::empty::BoundaryHookPort;
use crate::application::interaction::port::{
    ParentMediatedInteractionPort, UnavailableInteractionPort,
};
use crate::application::run::context::{
    RunCapabilityBindings, RuntimeContext, RuntimeContextAssemblyToken, RuntimeServices,
};
use crate::application::run::creation::{
    RunCreationBindings, RunCreationError, RunCreationRequest, SessionItem,
};
use crate::application::run::workspace::RuntimeWorkspaceAccess;
use crate::domain::agent_run::{HookBindingMode, InteractionBindingMode, RunSpec};
use crate::ports::Policy;
use hook::HookDispatcher;
use memory::api::ReflectionHistoryStore;
use task::TaskAccess;
use tools::published::execution::ToolExecutionPort;
use tools::{
    RegistryScopeName, ToolCatalogError, ToolCatalogPort, ToolCatalogSnapshot, ToolProfileName,
};

// ── Factory-owned immutable services ──

struct RestrictedToolCatalog {
    snapshot: ToolCatalogSnapshot,
}

impl ToolCatalogPort for RestrictedToolCatalog {
    fn snapshot_with_backgrounding(
        &self,
        scope: &RegistryScopeName,
        profile: &ToolProfileName,
        _backgrounding_enabled: bool,
    ) -> Result<ToolCatalogSnapshot, ToolCatalogError> {
        // sub run 的快照创建时已按其 role profile 裁剪；此处只服务
        // sub-agent scope（restricted 与 role:<name> profile 均可重复取回）。
        if scope.as_str() != "sub-agent" {
            return Err(ToolCatalogError::UnknownScope {
                scope: format!("{scope}/{profile} — restricted catalog only serves sub-agent"),
            });
        }
        Ok(self.snapshot.clone())
    }
}

// ── Factory ──

struct SessionResolution {
    snapshot: SessionItem,
    lease: Option<crate::OwnedSessionSharedPermit>,
}

struct WorkspaceSelection {
    access: Option<RuntimeWorkspaceAccess>,
}

struct ProviderSelection {
    binding: Arc<crate::ports::ProviderBindingData>,
}

struct ContextSelection {
    ports: context::ContextPorts,
}

struct MemorySelection {
    port: Arc<dyn memory::api::MemoryPort>,
}

struct ToolCatalogSelection {
    port: Option<Arc<dyn ToolCatalogPort>>,
}

struct InteractionSelection {
    port: Arc<dyn crate::application::interaction::port::InteractionPort>,
}

struct HookSelection {
    port: Arc<dyn HookDispatcher>,
}

struct ReasoningSelection {
    port:
        Arc<std::sync::Mutex<crate::application::run::session_reasoning::SessionReasoningControl>>,
}

struct EventRouteSelection {
    sink: crate::application::loop_engine::chat::ChatEventSinkHandle,
}

#[derive(Clone)]
struct IsolatedRunEventSink;

impl crate::application::loop_engine::chat::ChatEventSink for IsolatedRunEventSink {
    fn send_event<'a>(
        &'a self,
        _event: crate::application::loop_engine::chat::RuntimeStreamEvent,
    ) -> crate::application::loop_engine::chat::EventFuture<'a> {
        Box::pin(std::future::ready(()))
    }

    fn try_send_event(&self, _event: crate::application::loop_engine::chat::RuntimeStreamEvent) {}
}

struct LifecycleSelection {
    cancel: crate::application::run::context::RunCancellationScope,
    usage: crate::application::run::context::RunUsageTracker,
}

struct SkillLoadSelection {
    state: Arc<dyn tools::published::skill::SkillLoadStatePort>,
    session_id: String,
}

struct RunCreationResources {
    session: SessionResolution,
    workspace: WorkspaceSelection,
}

/// Domain-responsible RuntimeContext assembly.
///
/// Holds [`RuntimeServices`] (session-scoped shared ports) and assembles
/// per-Run [`RuntimeContext`] instances from a [`RunSpec`], grouped
/// [`RunCapabilityBindings`], and an optional parent [`RuntimeContext`].
pub struct RuntimeContextFactory {
    services: RuntimeServices,
    provider_factory: Option<Arc<dyn crate::ports::ProviderFactory>>,
    skill_catalog: Option<Arc<dyn tools::published::skill::SkillCatalogPort>>,
    use_injected_hooks: bool,
}

impl RuntimeContextFactory {
    /// Narrow crate-root construction entry.
    ///
    /// Accepts session-scoped port parameters — no opaque
    /// service bag. This is the only constructor callable from outside the
    /// runtime crate.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tool_catalog: Arc<dyn ToolCatalogPort>,
        tool_execution: Arc<dyn ToolExecutionPort>,
        policy: Arc<dyn Policy>,
        reflection_history: Arc<dyn ReflectionHistoryStore>,
        task: Arc<dyn TaskAccess>,
        hooks: Arc<dyn HookDispatcher>,
        usage_sink: Arc<dyn crate::ports::UsageSink>,
        scoring_for_recall: Option<Arc<dyn systemone::ScoringPort>>,
        scoring_for_skill_match: Option<Arc<dyn systemone::ScoringPort>>,
        policy_triage: Option<Arc<crate::application::tool::PolicyTriage>>,
        workflow_probe: Option<Arc<dyn workflow::WorkflowStateProbe>>,
        workflow_reset: Option<Arc<dyn workflow::WorkflowSessionReset>>,
    ) -> Self {
        Self::from_services(
            tool_catalog,
            tool_execution,
            policy,
            reflection_history,
            task,
            hooks,
            usage_sink,
            scoring_for_recall,
            scoring_for_skill_match,
            policy_triage,
            workflow_probe,
            workflow_reset,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn from_services(
        tool_catalog: Arc<dyn ToolCatalogPort>,
        tool_execution: Arc<dyn ToolExecutionPort>,
        policy: Arc<dyn Policy>,
        reflection_history: Arc<dyn ReflectionHistoryStore>,
        task: Arc<dyn TaskAccess>,
        hooks: Arc<dyn HookDispatcher>,
        usage_sink: Arc<dyn crate::ports::UsageSink>,
        scoring_for_recall: Option<Arc<dyn systemone::ScoringPort>>,
        scoring_for_skill_match: Option<Arc<dyn systemone::ScoringPort>>,
        policy_triage: Option<Arc<crate::application::tool::PolicyTriage>>,
        workflow_probe: Option<Arc<dyn workflow::WorkflowStateProbe>>,
        workflow_reset: Option<Arc<dyn workflow::WorkflowSessionReset>>,
    ) -> Self {
        Self {
            services: RuntimeServices {
                tool_catalog,
                tool_execution,
                policy,
                reflection_history,
                task,
                published_state:
                    crate::application::published_state::PublishedStateRegistry::default(),
                hooks,
                usage_sink,
                scoring_for_recall,
                scoring_for_skill_match,
                policy_triage,
                compact_model_resolver: None,
                workflow_probe,
                workflow_reset,
                workflow_session_context: None,
                workflow_backend: None,
                sub_run_context_factory: None,
            },
            provider_factory: None,
            skill_catalog: None,
            use_injected_hooks: cfg!(test),
        }
    }

    /// 绑定 compact 模型解析器（#2142）：Composition 装配
    /// [`CompactModelResolver`](crate::application::client::CompactModelResolver)
    /// 后经本方法注入，主 Run 的 manual/自动压缩经它按轮解析 LLM 绑定。
    /// 消费型 builder：须在工厂被 `Arc` 共享前调用。
    /// 绑定 Session 级 Workflow 上下文端口（#2160 D1 / Selecting）。
    ///
    /// 未装配（`workflow.enabled=false` 或测试装配）时，Selecting gate 与默认
    /// 建图全部短路，行为与底层化之前一致。
    pub fn with_workflow_session_context(
        mut self,
        port: std::sync::Arc<dyn workflow::WorkflowSessionContextPort>,
    ) -> Self {
        self.services.workflow_session_context = Some(port);
        self
    }

    /// 可选版本：`None` 表示不装配（开关关闭），与未调用等价。
    pub fn with_workflow_session_context_opt(
        mut self,
        port: Option<std::sync::Arc<dyn workflow::WorkflowSessionContextPort>>,
    ) -> Self {
        self.services.workflow_session_context = port;
        self
    }

    /// 可选版本：装配 Workflow Tool 后端（#2160 D1 默认建图）。
    pub fn with_workflow_backend_opt(
        mut self,
        backend: Option<std::sync::Arc<dyn workflow::WorkflowToolBackend>>,
    ) -> Self {
        self.services.workflow_backend = backend;
        self
    }

    /// 装配 Sub run 存档工厂（#2163 P2）：sub run 全程 canonical 落盘。
    pub fn with_sub_run_context_factory(
        mut self,
        factory: std::sync::Arc<dyn context::SubRunContextFactoryPort>,
    ) -> Self {
        self.services.sub_run_context_factory = Some(factory);
        self
    }

    pub fn with_compact_resolver(
        mut self,
        resolver: std::sync::Arc<crate::application::client::CompactModelResolver>,
    ) -> Self {
        self.services.compact_model_resolver = Some(resolver);
        self
    }

    #[cfg(test)]
    pub(crate) fn use_snapshot_hooks_for_test(&mut self) {
        self.use_injected_hooks = false;
    }

    pub fn with_derived_bindings(
        &self,
        provider_factory: Arc<dyn crate::ports::ProviderFactory>,
        skill_catalog: Arc<dyn tools::published::skill::SkillCatalogPort>,
    ) -> Self {
        Self {
            services: self.services.clone(),
            provider_factory: Some(provider_factory),
            skill_catalog: Some(skill_catalog),
            use_injected_hooks: self.use_injected_hooks,
        }
    }

    /// Read-only access to process-stable [`RuntimeServices`].
    pub fn services(&self) -> &RuntimeServices {
        &self.services
    }

    pub(crate) fn prepare(
        &self,
        request: &RunCreationRequest,
        bindings: &RunCreationBindings,
    ) -> Result<(RuntimeContext, SessionItem, Option<RuntimeWorkspaceAccess>), RunCreationError>
    {
        let session = self.resolve_session(request, bindings)?;
        let workspace = self.select_workspace(bindings)?;
        // sub run 的 agent 只解析一次，供 provider 选择与 tool catalog 裁剪共用。
        let derived_agent = match bindings.session() {
            Some(_) => None,
            None => Some(self.resolve_derived_agent(request)?),
        };
        let provider = self.select_provider(request, bindings, derived_agent.as_ref())?;
        let context = self.select_context(request, bindings, &session, &workspace)?;
        let memory = self.select_memory(bindings)?;
        let tool_catalog = self.select_tool_catalog(request, bindings, derived_agent.as_ref())?;
        let parent: Option<RuntimeContext> = bindings
            .parent()
            .map(|parent| (*parent.context().clone()).clone());
        let interaction =
            self.select_interaction_port(request.spec(), bindings, parent.as_ref())?;
        let run_config = crate::application::run::config::RunConfigSnapshot::capture(
            session.snapshot.config().clone(),
        );
        let hook = self.select_hook_port(request.spec(), &run_config, parent.as_ref())?;
        let reasoning = self.select_reasoning_port(bindings, parent.as_ref())?;
        let event_route = self.select_event_route(bindings)?;
        let activity_publisher = Arc::new(event_route.sink.clone());
        let lifecycle = self.select_lifecycle(request, bindings, parent.as_ref())?;
        let skill_load = self.select_skill_load(&context, parent.as_ref(), &session);
        // Run 根 Activity 目的由 spec intent 决定（Manual Reflection Run 投影 Reflection）。
        let run_purpose = crate::application::activity::RunPurpose::from(request.spec().intent());
        let bindings = RunCapabilityBindings {
            model: crate::application::run::context::ModelBindings {
                context: context.ports,
                provider: provider.binding,
                interaction: interaction.port,
                memory: memory.port,
                config: run_config,
                reasoning: reasoning.port,
                tool_catalog: tool_catalog.port,
            },
            io: crate::application::run::context::IoBindings {
                event_sink: event_route.sink,
                input: crate::application::run::context::RunInputBufferHandle::new(),
            },
            lifecycle: crate::application::run::context::LifecycleBindings {
                cancel: lifecycle.cancel,
                usage: lifecycle.usage,
            },
            skill_load_session_id: skill_load.session_id,
        };
        self.bind_runtime_context(
            request
                .run_id()
                .cloned()
                .unwrap_or_else(crate::domain::agent_run::RunId::new_v7),
            activity_publisher,
            run_purpose,
            bindings,
            hook,
            skill_load.state,
            RunCreationResources { session, workspace },
        )
    }

    fn bind_runtime_context(
        &self,
        run_id: crate::domain::agent_run::RunId,
        activity_publisher: Arc<dyn crate::application::activity::ActivityChangePublisher>,
        run_purpose: crate::application::activity::RunPurpose,
        bindings: RunCapabilityBindings,
        hook: HookSelection,
        skill_load_state: Arc<dyn tools::published::skill::SkillLoadStatePort>,
        resources: RunCreationResources,
    ) -> Result<(RuntimeContext, SessionItem, Option<RuntimeWorkspaceAccess>), RunCreationError>
    {
        let services = RuntimeServices {
            tool_catalog: bindings
                .model
                .tool_catalog
                .clone()
                .unwrap_or_else(|| self.services.tool_catalog.clone()),
            hooks: hook.port,
            ..self.services.clone()
        };
        let context = RuntimeContext::new(
            services,
            bindings,
            skill_load_state,
            Arc::new(
                crate::application::activity::ActivityCoordinator::production(
                    run_id,
                    activity_publisher,
                    run_purpose,
                ),
            ),
            RuntimeContextAssemblyToken::new(),
        );
        let context = match resources.session.lease {
            Some(lease) => context.hold_session_lease(lease),
            None => context,
        };
        Ok((
            context,
            resources.session.snapshot,
            resources.workspace.access,
        ))
    }

    fn resolve_session(
        &self,
        request: &RunCreationRequest,
        bindings: &RunCreationBindings,
    ) -> Result<SessionResolution, RunCreationError> {
        if request.parent().is_some() != bindings.parent().is_some() {
            return Err(RunCreationError::ContextAssembly);
        }
        let Some(session) = bindings.session() else {
            if bindings.parent().is_none() {
                return Err(RunCreationError::ContextAssembly);
            }
            return Ok(SessionResolution {
                snapshot: request.session().clone(),
                lease: None,
            });
        };
        let session_switch = session.session_switch();
        let lease = session_switch
            .try_acquire_shared()
            .map_err(|_| RunCreationError::ContextAssembly)?;
        let committed = session_switch.committed_session();
        let config = session_switch.committed_config_snapshot();
        let snapshot = if committed.id == request.session().session_id()
            && config.revision().get() == request.session().revision()
        {
            request.session().clone()
        } else {
            request.session().with_bound_values(
                committed.id.clone(),
                request.session().workspace_root().to_path_buf(),
                request.session().model_key().to_string(),
                config,
            )
        };
        Ok(SessionResolution {
            snapshot,
            lease: Some(lease),
        })
    }

    fn select_workspace(
        &self,
        bindings: &RunCreationBindings,
    ) -> Result<WorkspaceSelection, RunCreationError> {
        Ok(WorkspaceSelection {
            access: bindings
                .parent()
                .map(|parent| parent.workspace().derive_isolated()),
        })
    }

    fn select_provider(
        &self,
        request: &RunCreationRequest,
        bindings: &RunCreationBindings,
        derived_agent: Option<&share::config::ResolvedAgent>,
    ) -> Result<ProviderSelection, RunCreationError> {
        if let Some(session) = bindings.session() {
            return Ok(ProviderSelection {
                binding: session.provider().clone(),
            });
        }
        let agent = match derived_agent {
            Some(agent) => agent.clone(),
            None => self.resolve_derived_agent(request)?,
        };
        if agent.model.trim().is_empty() {
            return Err(RunCreationError::SubAgentNoModel {
                agent: request.spec().name.clone(),
                available: request.session().config().agents().enabled_instance_names(),
            });
        }
        let (source_key, source, model) = request
            .session()
            .config()
            .models()
            .find_model(&agent.model)
            .ok_or_else(|| RunCreationError::SubUnknownModel {
                agent: agent.instance_name.clone(),
                model: agent.model.clone(),
            })?;
        let max_tokens = agent
            .max_tokens
            .filter(|tokens| *tokens > 0)
            .or_else(|| (model.max_tokens > 0).then_some(model.max_tokens))
            .unwrap_or(8192);
        let requested_reasoning = model
            .reasoning_effort
            .as_deref()
            .and_then(share::reasoning::ReasoningLevel::parse)
            .unwrap_or(if model.reasoning.unwrap_or(false) {
                share::reasoning::ReasoningLevel::Medium
            } else {
                share::reasoning::ReasoningLevel::Off
            });
        let runtime_provider = config::resolve_provider_runtime_for_selection(
            request.session().config(),
            &agent.model,
            None,
        );
        let binding = self
            .provider_factory
            .as_ref()
            .ok_or(RunCreationError::ContextAssembly)?
            .build(crate::ports::ProviderBuildSpecData {
                driver: source.driver.clone(),
                source_key,
                api_style: model.api_style.clone(),
                api_key: source.api_key.clone(),
                base_url: runtime_provider.base_url,
                model: model.id.clone(),
                max_tokens,
                requested_reasoning,
                context_window: (model.context_window > 0).then_some(model.context_window),
                timeout: std::time::Duration::from_secs(
                    request.session().config().api_timeout_secs(),
                ),
                user_agent: runtime_provider.user_agent,
            })
            .map_err(|error| RunCreationError::SubProviderBuild {
                message: error.to_string(),
            })?;
        Ok(ProviderSelection {
            binding: Arc::new(binding),
        })
    }

    fn select_context(
        &self,
        request: &RunCreationRequest,
        bindings: &RunCreationBindings,
        session: &SessionResolution,
        workspace: &WorkspaceSelection,
    ) -> Result<ContextSelection, RunCreationError> {
        if let Some(bindings) = bindings.session() {
            return Ok(ContextSelection {
                ports: bindings.session_switch().committed_context().clone(),
            });
        }
        let workspace = workspace
            .access
            .as_ref()
            .ok_or(RunCreationError::ContextAssembly)?;
        // #2160 P2：装配了 Sub run 存档工厂时，sub run 复用 main 的 canonical
        // append 契约落盘（子空间 dataset）；未装配时保持 in-memory。
        if let Some(factory) = self.services.sub_run_context_factory.as_ref() {
            let parent = bindings.parent().ok_or(RunCreationError::ContextAssembly)?;
            // #2160 D4：workflow 模式下由 adaptor 依据 main 当前服务节点注入
            // 归属（不改 Agent 工具 schema，LLM 不参与填写）。开关关闭或
            // Selecting/Replanning 时 serving 为 None，保持既有行为。
            let serving = self
                .services
                .workflow_probe
                .as_ref()
                .and_then(|probe| probe.serving_node());
            let origin = context::SubRunOriginData {
                parent_session_id: parent.context().skill_load_session_id().to_owned(),
                parent_run_id: request
                    .parent()
                    .map(|facts| facts.run_id().to_string())
                    .unwrap_or_default(),
                workflow_id: serving.as_ref().map(|node| node.workflow_id.clone()),
                node_id: serving.as_ref().map(|node| node.node_id.to_string()),
                attempt: serving.as_ref().map(|node| node.attempt),
            };
            return Ok(ContextSelection {
                ports: factory.build(
                    session.snapshot.session_id(),
                    &origin,
                    workspace.persist().snapshot(),
                ),
            });
        }
        let skill_catalog = self
            .skill_catalog
            .as_ref()
            .ok_or(RunCreationError::ContextAssembly)?
            .clone();
        Ok(ContextSelection {
            ports: context::wire_isolated_context_with_workspace_skills(
                session.snapshot.session_id(),
                skill_catalog,
                workspace.views().read(),
            ),
        })
    }

    fn select_memory(
        &self,
        bindings: &RunCreationBindings,
    ) -> Result<MemorySelection, RunCreationError> {
        let port = match bindings.session() {
            Some(session) => session.session_switch().committed_memory(),
            None => Arc::new(memory::api::NoOpMemory),
        };
        Ok(MemorySelection { port })
    }

    fn select_tool_catalog(
        &self,
        _request: &RunCreationRequest,
        bindings: &RunCreationBindings,
        derived_agent: Option<&share::config::ResolvedAgent>,
    ) -> Result<ToolCatalogSelection, RunCreationError> {
        let Some(parent) = bindings.parent() else {
            return Ok(ToolCatalogSelection { port: None });
        };
        // 实例引用的职能带 policy → role:<职能名> profile（composition 已编译注册）；
        // 无 policy → 现状 sub-agent-restricted（等价迁移）。
        let profile_name = match derived_agent.and_then(|agent| agent.policy.as_ref()) {
            Some(_) => {
                tools::role_profile_name(&derived_agent.expect("policy implies agent").role_name)
            }
            None => ToolProfileName::new("sub-agent-restricted"),
        };
        let snapshot = parent
            .context()
            .tool_catalog()
            .snapshot_with_backgrounding(
                &RegistryScopeName::new("sub-agent"),
                &profile_name,
                crate::application::run::config::background_threshold_from_context(
                    parent.context(),
                )
                .is_some(),
            )
            .map_err(|error| RunCreationError::SubToolCatalog {
                message: error.to_string(),
            })?;
        Ok(ToolCatalogSelection {
            port: Some(Arc::new(RestrictedToolCatalog { snapshot })),
        })
    }

    fn select_interaction_port(
        &self,
        spec: &RunSpec,
        bindings: &RunCreationBindings,
        parent: Option<&RuntimeContext>,
    ) -> Result<InteractionSelection, RunCreationError> {
        let port = match spec.interaction_binding() {
            InteractionBindingMode::Client => bindings
                .session()
                .map(|session| session.interaction().clone())
                .or_else(|| parent.map(RuntimeContext::interaction))
                .ok_or(RunCreationError::ContextAssembly)?,
            InteractionBindingMode::ParentMediated => Arc::new(ParentMediatedInteractionPort::new(
                parent
                    .ok_or(RunCreationError::ContextAssembly)?
                    .interaction(),
            )),
            InteractionBindingMode::Unavailable => Arc::new(UnavailableInteractionPort),
        };
        Ok(InteractionSelection { port })
    }

    fn select_hook_port(
        &self,
        spec: &RunSpec,
        config: &crate::application::run::config::RunConfigSnapshot,
        parent: Option<&RuntimeContext>,
    ) -> Result<HookSelection, RunCreationError> {
        let run_hooks: Arc<dyn HookDispatcher> = if cfg!(test) && self.use_injected_hooks {
            self.services.hooks.clone()
        } else {
            hook::wire_hook_dispatcher(config.config())
                .map_err(|_| RunCreationError::ContextAssembly)?
        };
        let port = match spec.hook_binding() {
            HookBindingMode::Full => run_hooks,
            HookBindingMode::BoundaryOnly => {
                parent.ok_or(RunCreationError::ContextAssembly)?;
                Arc::new(BoundaryHookPort::new(run_hooks))
            }
        };
        Ok(HookSelection { port })
    }

    fn select_reasoning_port(
        &self,
        bindings: &RunCreationBindings,
        parent: Option<&RuntimeContext>,
    ) -> Result<ReasoningSelection, RunCreationError> {
        let port = match bindings.session() {
            Some(session) => session.reasoning().clone(),
            None => Arc::new(std::sync::Mutex::new(
                *parent
                    .ok_or(RunCreationError::ContextAssembly)?
                    .reasoning_ref()
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()),
            )),
        };
        Ok(ReasoningSelection { port })
    }

    fn select_event_route(
        &self,
        bindings: &RunCreationBindings,
    ) -> Result<EventRouteSelection, RunCreationError> {
        let sink = match bindings.session() {
            Some(session) => session.event_sink().clone(),
            None => {
                bindings.parent().ok_or(RunCreationError::ContextAssembly)?;
                crate::application::loop_engine::chat::ChatEventSinkHandle::new(
                    IsolatedRunEventSink,
                )
            }
        };
        Ok(EventRouteSelection { sink })
    }

    fn select_lifecycle(
        &self,
        _request: &RunCreationRequest,
        bindings: &RunCreationBindings,
        parent: Option<&RuntimeContext>,
    ) -> Result<LifecycleSelection, RunCreationError> {
        Ok(LifecycleSelection {
            cancel: parent
                .map(|context| context.cancel().child_scope())
                .unwrap_or_default(),
            // Session Runs share a per-Session usage tracker so that a new Run
            // inherits the last known API total tokens from the previous Run.
            // Sub-Runs (Parent variant) get an isolated tracker.
            usage: match bindings.session() {
                Some(session) => session.usage().clone(),
                None => crate::application::run::context::RunUsageTracker::new(),
            },
        })
    }

    fn select_skill_load(
        &self,
        context: &ContextSelection,
        parent: Option<&RuntimeContext>,
        session: &SessionResolution,
    ) -> SkillLoadSelection {
        match parent {
            Some(parent) => SkillLoadSelection {
                state: parent.skill_load_state(),
                session_id: parent.skill_load_session_id().to_string(),
            },
            None => SkillLoadSelection {
                state: Arc::new(
                    crate::application::context::skill_load_state::ContextSkillLoadState::new(
                        context.ports.append.clone(),
                    ),
                ),
                session_id: session.snapshot.session_id().to_string(),
            },
        }
    }

    fn resolve_derived_agent(
        &self,
        request: &RunCreationRequest,
    ) -> Result<share::config::ResolvedAgent, RunCreationError> {
        let agent_name = request.spec().name.clone();
        let available = request.session().config().agents().enabled_instance_names();
        match request
            .session()
            .config()
            .agents()
            .resolve_agent(&agent_name)
        {
            Some(share::config::ResolveAgentOutcome::Agent(agent)) => Ok(agent),
            Some(share::config::ResolveAgentOutcome::Disabled { instance_name }) => {
                Err(RunCreationError::SubAgentDisabled {
                    agent: instance_name,
                    available,
                })
            }
            None => Err(RunCreationError::SubAgentNotFound {
                agent: agent_name,
                available,
            }),
        }
    }
}
