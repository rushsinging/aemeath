use super::CliAgentRunner;
use crate::application::run::context::RuntimeContext;
use crate::application::run::context_factory::RuntimeContextFactory;
use crate::application::run::creation::{
    ParentRunBindings, ParentRunFacts, RunCreationRequest, RunInstance, SessionState,
};
use crate::application::run::workspace::RuntimeWorkspaceAccess;
use crate::application::tool::agent::Agent;
use crate::domain::agent_run::RunSpec;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;
use tools::published::agent::{AgentProgressKind, AgentProgressSourceContext};
use tools::published::agent::{AgentRunRequest, AgentRunner};
use tools::published::execution::ToolExecutionContext;

// ── Sub-run derivation types ──

/// Minimal request for sub-run derivation — only the fields needed to
/// determine the derived [`RunSpec`] and [`RuntimeContext`].
#[derive(Debug, Clone)]
pub struct SubRunRequest {
    pub agent_name: String,
    pub timeout: Duration,
    /// 派发入口捕获的不可变归属，后续不得重新查询当前服务节点。
    pub workflow_binding: Option<workflow::ServingNodeHint>,
}

/// Result of [`derive_sub_run`]: a single-source-of-truth bundle for the
/// derived launcher. Run ownership stays in `instance`; remaining fields are
/// derived-only metadata and never duplicate Run execution state.
///
/// #1385: holds full [`RuntimeWorkspaceAccess`] (not just [`project::Workspace`]);
/// all scope/read_access/persist/skill query/hook workspace root come from the
/// workspace capability retained by `DerivedRun.instance`.
pub struct DerivedRun {
    pub instance: RunInstance,
    /// Resolved named agent — avoids re-parsing config snapshot in run_agent.
    pub resolved_agent: share::config::ResolvedAgent,
    /// Resolved model display string (e.g. "test-provider/test-model").
    pub model_display: String,
    /// Resolved model name (e.g. "test-model").
    pub model_name: String,
    /// Max tokens for this sub-run.
    pub max_tokens: u32,
    /// Requested reasoning level.
    pub reasoning_level: share::reasoning::ReasoningLevel,
    /// Session ID for the isolated context.
    pub session_id: String,
    /// Stable Skill 去重作用域，绑定当前 Sub-agent instance，不使用 run_id。
    pub skill_load_scope: tools::published::skill::SkillLoadScope,
}

/// #1385: Combined cancellation signal — wraps an external signal (from the
/// tools-layer [`AgentRunRequest`]) and an internal [`tokio_util::sync::CancellationToken`].
/// Either source cancelling makes the combined signal fire, so a parent
/// cancellation propagates into tool execution AND the runtime LLM token.
struct CombinedCancellationSignal {
    external: Arc<dyn tools::published::execution::CancellationSignal>,
    token: tokio_util::sync::CancellationToken,
}

#[async_trait]
impl tools::published::execution::CancellationSignal for CombinedCancellationSignal {
    fn is_cancelled(&self) -> bool {
        self.external.is_cancelled() || self.token.is_cancelled()
    }

    async fn cancelled(&self) {
        // Race: whichever fires first wakes us.
        tokio::select! {
            _ = self.external.cancelled() => {},
            _ = self.token.cancelled() => {},
        }
    }

    fn child_signal(&self) -> Arc<dyn tools::published::execution::CancellationSignal> {
        // Child tools get the same combined signal.
        Arc::new(Self {
            external: self.external.clone(),
            token: self.token.clone(),
        })
    }
}

/// Derive a sub-run [`RunSpec`], [`RuntimeContext`], isolated
/// [`RuntimeWorkspaceAccess`], and resolved model/role metadata from the
/// parent's capabilities.
///
/// # Rules (per #1385)
///
/// - **cancel**: `parent.child_scope()` — parent cancels child, child does NOT cancel parent.
/// - **tool catalog**: restricted `sub-agent/sub-agent-restricted` snapshot from parent.
/// - **memory**: `NoOpMemory` by default; not the parent's `Arc`.
/// - **context**: skills-wired [`ContextPort`] using the derived workspace query factory.
/// - **policy**: same `Arc` as parent (or stricter in future).
/// - **interaction**: disabled bridge (sub-agents are non-interactive).
///   Returns `InteractionCommandOutcome::NotFound` on any register/reply/cancel attempt.
/// - **provider**: built fresh from role config via factory; does NOT reuse parent transport.
/// - **task/hook/reflection/config**: shared from parent.
/// - **reasoning**: Inherit mode via factory (`workflow::inherited_reasoning`) — independent port.
/// - **workspace**: isolated via `parent_workspace.derive_isolated()` — used exactly once here;
///   all downstream access comes from the returned `DerivedRun.instance`.
///   **Never call `derive_isolated` a second time.**
///
/// #1397 P6.2: Uses the pure-value RunFactory entry; context creation stays factory-private.
pub fn derive_sub_run(
    parent_spec: &RunSpec,
    parent_context: &RuntimeContext,
    parent_workspace: &RuntimeWorkspaceAccess,
    parent_run_id: crate::domain::agent_run::RunId,
    request: &SubRunRequest,
    provider_factory: Arc<dyn crate::ports::ProviderFactory>,
    skill_catalog: Arc<dyn tools::published::skill::SkillCatalogPort>,
    runtime_context_factory: Arc<RuntimeContextFactory>,
) -> Result<DerivedRun, crate::application::client::RuntimeContextAssemblyError> {
    use crate::application::client::RuntimeContextAssemblyError;

    // 1. Derive the RunSpec from parent.
    let spec = parent_spec
        .derive_sub(&request.agent_name, request.timeout)
        .map_err(|e| RuntimeContextAssemblyError::SubDerivationFailed {
            reason: e.to_string(),
        })?;

    // 2. RuntimeContextFactory binds the derived workspace and live capabilities.
    let config_snapshot = parent_context.config().clone();
    let available = config_snapshot.config().agents().enabled_instance_names();
    let resolved = match config_snapshot
        .config()
        .agents()
        .resolve_agent(&request.agent_name)
    {
        Some(share::config::ResolveAgentOutcome::Agent(agent)) => agent,
        Some(share::config::ResolveAgentOutcome::Disabled { instance_name }) => {
            return Err(RuntimeContextAssemblyError::SubAgentDisabled {
                agent: instance_name,
                available,
            })
        }
        None => {
            return Err(RuntimeContextAssemblyError::SubAgentNotFound {
                agent: request.agent_name.clone(),
                available,
            })
        }
    };
    let resolved_spec = resolved.model.clone();
    let isolated_session_id = sdk::SessionId::new_v7().to_string();
    let session = SessionState::new(
        isolated_session_id,
        parent_workspace.views().read().current_workspace_root(),
        resolved_spec.clone(),
        config_snapshot.config().clone(),
    );
    let parent_facts = ParentRunFacts::new(parent_run_id.clone(), parent_spec.clone())
        .with_workflow_binding(request.workflow_binding.clone());
    let parent_bindings = ParentRunBindings::from_active_run(
        Arc::new(parent_context.clone()),
        parent_workspace.clone(),
    );
    let creation_request =
        RunCreationRequest::new(spec.clone(), session.snapshot_for_run(), Some(parent_facts))
            .map_err(|error| RuntimeContextAssemblyError::SubDerivationFailed {
                reason: error.to_string(),
            })?;
    let runtime_context_factory =
        Arc::new(runtime_context_factory.with_derived_bindings(provider_factory, skill_catalog));
    let run_factory = crate::application::run::factory::RunFactory::for_parent(
        runtime_context_factory,
        parent_bindings,
    );
    let mut run_instance = run_factory.create(creation_request).map_err(|error| {
        RuntimeContextAssemblyError::SubDerivationFailed {
            reason: error.to_string(),
        }
    })?;
    run_instance.initialize(Vec::new(), 0);
    run_instance
        .workspace()
        .ok_or_else(|| RuntimeContextAssemblyError::SubDerivationFailed {
            reason: "子 Run workspace 未完成绑定".to_string(),
        })?;
    let provider = run_instance.context().provider();
    let model_display = resolved.model.clone();
    let model_name = resolved.model.clone();
    let max_tokens = provider.max_tokens;
    let reasoning_level = provider.requested_reasoning;

    Ok(DerivedRun {
        session_id: run_instance.session().session_id().to_string(),
        instance: run_instance,
        resolved_agent: resolved,
        model_display,
        model_name,
        max_tokens,
        reasoning_level,
        skill_load_scope: tools::published::skill::SkillLoadScope::new_subagent_instance(),
    })
}

#[async_trait]
impl AgentRunner for CliAgentRunner {
    async fn run_agent(
        &self,
        request: AgentRunRequest<'_>,
    ) -> tools::published::agent::AgentRunTerminal {
        let prompt = request.prompt;
        let system = request.system;
        let identity = request.identity;
        // ── #1385: external cancellation signal from tools layer ──
        let external_cancel = request.cancellation.child_signal();
        let request_progress = request.progress;
        // #1385: request catalog/memory are NOT used for child;
        // all catalog/memory access comes from derived.instance.context().
        let guidance = request.guidance;
        let timeout = request.timeout;
        let agent_name = request.agent_name;
        let progress_sink = request_progress.clone();

        // ── #1385: Read the parent frame from the shared RAII source ──
        let parent_frame = match self.parent_context.get() {
            Some(frame) => frame,
            None => {
                return tools::published::agent::AgentRunTerminal::Failed {
                    error: "no parent run context — sub-agent invoked outside Main Run".to_string(),
                };
            }
        };

        // 角色兼容校验必须先于任何 workflow 状态写入：不兼容或未知实例被拒绝时，
        // 当前 attempt 不能留下空草稿占位。
        let workflow_binding = self
            .workflow_probe
            .as_ref()
            .and_then(|probe| probe.serving_node());
        if self.workflow_probe.is_some() && workflow_binding.is_none() {
            return tools::published::agent::AgentRunTerminal::Failed {
                error: "没有唯一可服务的 Active work 节点；请先 query/serve，或收口旧图后创建新图"
                    .to_owned(),
            };
        }
        if self.workflow_probe.is_some() {
            let agents = parent_frame.context.config().config().agents();
            let resolved = match agents.resolve_agent(agent_name) {
                Some(share::config::ResolveAgentOutcome::Agent(agent)) => agent,
                Some(share::config::ResolveAgentOutcome::Disabled { instance_name }) => {
                    return tools::published::agent::AgentRunTerminal::Failed {
                        error: format!("sub-agent `{instance_name}` is disabled"),
                    };
                }
                None => {
                    return tools::published::agent::AgentRunTerminal::Failed {
                        error: format!(
                            "unknown sub-agent `{agent_name}`; available: {}",
                            agents.enabled_instance_names().join(", ")
                        ),
                    };
                }
            };
            if let Some(serving) = workflow_binding.as_ref() {
                let required_role = serving.role.subagent_role();
                let compatible_instances = required_role
                    .map(|required| {
                        agents
                            .enabled_instance_names()
                            .into_iter()
                            .filter(|name| {
                                matches!(
                                    agents.resolve_agent(name),
                                    Some(share::config::ResolveAgentOutcome::Agent(agent))
                                        if agent.role_name == required
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if let Some(error) = role_compatibility_error(
                    serving,
                    agent_name,
                    &resolved.role_name,
                    &compatible_instances,
                ) {
                    return tools::published::agent::AgentRunTerminal::Failed { error };
                }
            }
        }

        let sub_request = SubRunRequest {
            agent_name: agent_name.to_string(),
            timeout,
            workflow_binding: workflow_binding.clone(),
        };
        let mut derived = match derive_sub_run(
            &parent_frame.spec,
            &parent_frame.context,
            &self.workspace,
            parent_frame.run_id.clone(),
            &sub_request,
            self.factory.clone(),
            self.skill_catalog.clone(),
            self.runtime_context_factory.clone(),
        ) {
            Ok(d) => d,
            Err(error) => {
                return tools::published::agent::AgentRunTerminal::Failed {
                    error: error.to_string(),
                };
            }
        };

        // ── #1385: Every value below comes from `derived` or `derived.instance.context()` ──
        // No `config_reader` snapshot, no `self.tool_catalog`, no second
        // `derive_isolated()`, no separate `self.policy`/`self.tool_context_binding`.

        let runtime_token = derived.instance.context().cancel().token().clone();
        // Combined cancellation for ToolExecutionPorts: external (tools-layer)
        // OR runtime token cancelling stops executing tools.
        let combined_cancel: Arc<dyn tools::published::execution::CancellationSignal> =
            Arc::new(CombinedCancellationSignal {
                external: external_cancel,
                token: runtime_token.clone(),
            });

        // Resolved metadata from derived (no config re-parse needed).
        let resolved_agent = &derived.resolved_agent;
        let agent_name_for_log = agent_name.to_string();
        let model_display = derived.model_display.clone();
        let model_name = derived.model_name.clone();
        let max_tokens = derived.max_tokens;
        // #1248 TaskData 7: reasoning level from RuntimeContext's ReasoningPort,
        // not a duplicate static field. DerivedRun.reasoning_level is
        // still available for diagnostics but no longer used at construction.
        let _reasoning_level = derived.reasoning_level;
        let binding = derived.instance.context().provider();

        let session_id = identity
            .parent_run_id()
            .map(ToString::to_string)
            .or_else(|| {
                derived
                    .instance
                    .workspace()
                    .expect("DerivedRun must retain workspace")
                    .views()
                    .read()
                    .current_workspace_root()
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "subagent".to_string());

        let sub_run_context = super::loop_run::sub_run_log_context(
            &logging::capture(),
            &session_id,
            derived.instance.run().id().as_ref(),
            &model_name,
            &binding.model.provider,
            &agent_name_for_log,
        );

        logging::instrument(sub_run_context, async move {
            // ── Logging ──
            log::info!(target: crate::LOG_TARGET,
                "[SubAgent] derived run_spec={} role={} model={} max_tokens={}",
                derived.instance.run().spec().name, agent_name_for_log, model_display, max_tokens
            );

            let hook_port = derived.instance.context().hooks();

            // #2208：sub 的实际 system 由 context 装配（sub static prompt 按角色 +
            // 内置 tool guidance + model.guidance，见 `specs/3.5-tools.md`）；此处仅
            // 保留 hook 可见的简短标识（agent_tool 传入），NEVER 再拼接 provider 内容。
            let system = system.to_string();

            let source_context = AgentProgressSourceContext::new(
                agent_name_for_log.clone(),
                derived.instance.run().id().to_string(),
            )
            .with_sub_session_id(derived.session_id.clone());
            // Call SubagentStart hook — workspace root from derived workspace.
            let workspace_root = derived
                .instance
                .workspace()
                .expect("DerivedRun must retain workspace")
                .views()
                .read()
                .current_workspace_root();
            let hook_dispatch = crate::application::loop_engine::chat::hook_ui::dispatch_hook(
                &hook_port,
                derived.instance.context().activities(),
                &sdk::RunStepId::new(format!(
                    "{}:sub-run-start",
                    derived.instance.run().id().as_ref()
                )),
                hook::HookInvocationData::SubRunStart {
                    prompt: prompt.to_string(),
                    system: system.clone(),
                    model_spec: Some(model_display.clone()),
                },
                &workspace_root,
                derived.instance.context().main_session_id(),
                &tokio_util::sync::CancellationToken::new(),
            )
            .await;
            for msg in &hook_dispatch.messages {
                if let crate::application::hook::outcome_mapper::RuntimeHookDisplayMessageKind::SystemMessage = msg.kind {
                    if let Some(ref sink) = progress_sink {
                        sink.emit(super::progress::build_progress_event(
                            source_context.clone(),
                            0,
                            AgentProgressKind::Message {
                                text: format!("[hook] {}", msg.text),
                            },
                        ));
                    }
                }
            }

            // Helper to emit progress
            let progress_role = agent_name_for_log.clone();
            let progress_model = model_display.clone();
            let progress = move |run_step: Option<usize>, msg: &str| {
                let turn_str = run_step
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| "-".to_string());
                log::debug!(
                    target: crate::LOG_TARGET,
                    "[role:{} model:{} step:{}] {}",
                    progress_role,
                    progress_model,
                    turn_str,
                    msg
                );
            };

            // ── #1385: Catalog from derived.instance.context() (NOT from self.tool_catalog) ──
            let sub_catalog = match derived.instance.context().tool_catalog().snapshot_with_backgrounding(
                &tools::RegistryScopeName::new("sub-agent"),
                &tools::ToolProfileName::new("sub-agent-restricted"),
                crate::application::run::config::background_threshold_from_context(
                    derived.instance.context(),
                )
                .is_some(),
            ) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    return tools::published::agent::AgentRunTerminal::Failed {
                        error: error.to_string(),
                    }
                }
            };
            let tool_schemas = sub_catalog.model_schemas();

            // ── #1385: Execution scope from derived workspace (the single source) ──
            let sub_views = derived
                .instance
                .workspace()
                .expect("DerivedRun must retain workspace")
                .views();
            let sub_scope = tools::ExecutionScope::builder(
                derived.instance.run().id().to_string(),
                sub_views.read().workspace_id(),
                sub_views.read().current_workspace_root(),
            )
            .parent_run_id(identity.run_id())
            .invocation_source(tools::published::execution::InvocationSource::SubAgent)
            .registry_scope(tools::RegistryScopeName::new("sub-agent"))
            .profile(tools::ToolProfileName::new("sub-agent-restricted"))
            .build();

            // #1385: Read access and persist from the SAME derived workspace.
            // Never call derive_isolated() a second time.
            let runtime_provider = config::resolve_provider_runtime_for_selection(
                derived.instance.context().config_ref().config(),
                &derived.model_name,
                None,
            );
            let sub_ctx = ToolExecutionContext::new(
                sub_scope,
                tools::published::execution::ToolExecutionPorts::new(
                    combined_cancel.clone(),
                    derived
                        .instance
                        .workspace()
                        .expect("DerivedRun must retain workspace")
                        .read_access(),
                    Arc::new(tools::MutexReadSet(Arc::new(std::sync::Mutex::new(
                        std::collections::HashSet::new(),
                    )))),
                    derived.instance.context().memory(),
                    guidance,
                )
                .with_user_agent(&runtime_provider.user_agent)
                .with_memory_context(
                    Some(parent_frame.context.skill_load_session_id().to_string()),
                )
                .with_skill_load_state(
                    derived.skill_load_scope.clone(),
                    derived.instance.context().skill_load_state(),
                )
                .with_catalog(Some(Arc::new(sub_catalog.clone())))
                // #1835：skill_match 开关开启且评分端口装配时注入（与 main run
                // 同判定；读 skill_match 专属槽位，与 memory recall 槽互不串用）。
                .with_scoring(
                    derived.instance.context().scoring_for_skill_match().filter(|_| {
                        derived
                            .instance
                            .context()
                            .config_ref()
                            .config()
                            .scoring()
                            .skill_match
                    }),
                )
                .with_progress(progress_sink.clone()),
            );
            let agent = Agent {
                catalog: sub_catalog,
                execution: derived.instance.context().tool_execution(),
                context: crate::application::context::coordination::ContextCoordinator::new(
                    derived.instance.context().context().clone(),
                ),
                session_id: share::ids::SessionId::new(&derived.session_id),
                ctx: sub_ctx,
                max_tool_concurrency: self.max_tool_concurrency,
                agent_semaphore: self.agent_semaphore.clone(),
                // #1385: workspace_persist from the same derived workspace.
                workspace_persist: derived
                    .instance
                    .workspace()
                    .expect("DerivedRun must retain workspace")
                    .persist(),
                tool_result_materializer: self.tool_result_materializer.clone(),
                committed_side_effects:
                    crate::application::loop_engine::chat::committed_side_effect::task_dispatcher(
                        derived.instance.context(),
                        derived.session_id.clone(),
                        derived
                            .instance
                            .workspace()
                            .expect("DerivedRun must retain workspace")
                            .views()
                            .read()
                            .current_workspace_root(),
                    ),
                runtime_cancellation: runtime_token.clone(),
                workflow_binding: workflow_binding.clone(),
                workflow_probe: self.workflow_probe.clone(),
                // Sub Run 禁用自动转后台（#252 D14）：子代理收口后其占位
                // 无处回注、通知无法语义路由；子代理整体已作为父侧后台
                // 任务的执行体，内部保持同步语义。
                background_threshold: None,
                background_processes: None,
            };

            if let Some(ref sink) = progress_sink {
                sink.emit(super::progress::build_progress_event(
                    source_context.clone(),
                    0,
                    AgentProgressKind::Started {
                        role: Some(agent_name_for_log.clone()),
                        model: model_display.clone(),
                    },
                ));
            }
            progress(
                None,
                &format!("Sub-agent started with model: {}", model_display),
            );

            let progress: super::loop_run::ProgressReporter = Arc::new(progress);

            let config_snapshot = derived.instance.context().config_ref().config().clone();
            // #1686：sub-agent 的窗口基数必须对齐 agent 模型的 registry 真实
            // 窗口，与主装配（composition）同语义；查不到条目时传 0 走
            // fail-closed fallback，NEVER 凭空放大窗口。
            let registry_window = config_snapshot
                .models()
                .find_model(&model_name)
                .map(|(_, _, model_entry)| model_entry.context_window)
                .filter(|window| *window > 0)
                .unwrap_or(0);
            let context_size = config_snapshot.resolve_context_size(None, registry_window);
            let language = config_snapshot.language().to_string();
            let agent_roles = config_snapshot
                .agents()
                .merged_roles()
                .iter()
                .map(|(name, role)| (name.clone(), role.clone()))
                .collect();
            let run_id = derived.instance.run().id().clone();
            let session_id = derived.session_id;
            let runtime_context = derived.instance.context().clone();
            let tool_execution_context = agent.ctx.clone();
            let workspace_read = agent.ctx.workspace_read();
            // 派生 Run 与父会话共享工作区事实：Context 组装系统提示的输入。
            let workspace_root = workspace_read.current_workspace_root();
            // 派生 Run 占比低，直接探测一次即可；主 Run 由装配期事实注入。
            let workspace_is_git =
                crate::application::prompt::build::git_context::is_git_repo(&workspace_root).await;
            let turn_context = crate::application::loop_engine::chat::RuntimeRunContext::new(
                sdk::ChatId::from_legacy_or_new(&session_id),
                sdk::ChatRunId::new_v7(),
            );
            let input =
                crate::application::loop_engine::input_strategy::FixedInputAdapter::new(prompt);
            let events = super::loop_run::DerivedEventPort {
                progress: progress.clone(),
            };
            let model = crate::application::loop_engine::run_services::RuntimeModelInvocation::new(
                super::loop_run::DerivedModelObserver {
                    runtime_context: runtime_context.clone(),
                    progress_sink: progress_sink.clone(),
                    source_context: source_context.clone(),
                    runtime_cancellation: runtime_token.clone(),
                    role_name: agent_name_for_log.clone(),
                    model_name: model_name.clone(),
                    context_size,
                    progress: progress.clone(),
                },
            );
            // Reminder 统一管线（07-reminder-pipeline.md）：sub run 与 main 同一
            // 机制。#2146 数据化接口：Runtime 推送事实，句柄随 derived run 销毁。
            let task_progress_source =
                crate::application::loop_engine::chat::reminder_sources::TaskProgressReminderSource::new(
                    runtime_context.task(),
                    share::config::TaskListConfig::default().max_lines,
                );
            let mut derived_allowed: Vec<context::ReminderKind> =
                vec![context::ReminderKind::task_progress()];
            let mut derived_facts: Vec<context::ReminderFactData> = Vec::new();
            if let Some(fact) = task_progress_source.fact() {
                derived_facts.push(fact);
            }
            if model_name != parent_frame.context.provider_ref().model.model {
                log::debug!(
                    target: crate::LOG_TARGET,
                    "reminder_fact_registered kind=model_guidance_mismatch session_model={} run_model={} scope=derived",
                    parent_frame.context.provider_ref().model.model,
                    model_name,
                );
                derived_facts.push(
                    crate::application::loop_engine::chat::reminder_sources::RunStartFactReminderSource::model_guidance_mismatch(
                        parent_frame.context.provider_ref().model.model.clone(),
                        model_name.clone(),
                    )
                    .fact(),
                );
            }
            let derived_context_port = runtime_context.context();
            derived_context_port.reminders.create_reminder_pipeline(
                run_id.clone(),
                std::mem::take(&mut derived_allowed),
            );
            for fact in derived_facts {
                derived_context_port
                    .reminders
                    .push_reminder_fact(&run_id, fact);
            }
            derived_context_port.reminders.reminder_run_started(&run_id);
            let persistence =
                crate::application::loop_engine::run_services::RuntimeStepPersistence::new(
                    run_id.clone(),
                    crate::application::loop_engine::run_services::ContextRequest {
                        runtime_context: &runtime_context,
                        session_id: &session_id,
                        workspace_root: &workspace_root,
                        workspace_is_git,
                        model_id: &model_name,
                        language: &language,
                        agent_roles,
                        config: runtime_context.config_ref(),
                        context_size,
                        max_output_tokens: max_tokens as usize,
                        raw_tool_schemas: tool_schemas,
                        // #2208：sub static prompt 按 role 分化；sub 的实际 system 由
                        // context 装配（含 role working_style 与 system_suffix）。
                        sub_agent: Some(context::SubAgentPromptData {
                            role: resolved_agent.role_name.clone(),
                            timeout_secs: timeout.as_secs(),
                            system_suffix: resolved_agent.system_suffix.clone(),
                            workflow: workflow_binding.as_ref().map(|binding| {
                                context::SubAgentWorkflowOwnershipData {
                                    workflow_id: binding.workflow_id.clone(),
                                    node_id: binding.node_id.to_string(),
                                    attempt: binding.attempt,
                                    node_role: format!("{:?}", binding.role),
                                }
                            }),
                        }),
                    },
                    None,
                    crate::application::loop_engine::step_persistence::NoopAcceptedInputObserver,
                );
            let compaction = crate::application::loop_engine::run_services::RuntimeCompaction::new(
                &runtime_context,
                crate::application::loop_engine::compaction::NoopCompactionObserver,
            );
            let interaction =
                crate::application::loop_engine::run_services::RuntimeInteraction::new(
                    crate::application::loop_engine::run_services::ProgressInteractionPublisher {
                        runtime_context: &runtime_context,
                        tool_context: tool_execution_context.clone(),
                        session_id: &session_id,
                        materializer: self.tool_result_materializer.as_ref(),
                        progress: progress.as_ref(),
                    },
                );
            let stop_hook = crate::application::loop_engine::run_services::RuntimeStopHook::new(
                crate::application::hook::stop_coordination::StopHookExecutionContext::new(
                    runtime_context.hooks(),
                    workspace_read.clone(),
                    session_id.clone(),
                    language.clone(),
                ),
                crate::application::hook::stop_coordination::NoopStopHookObserver,
            );
            let tool_context = crate::application::tool::coordination::ToolRoundContext {
                runtime_context: &runtime_context,
                agent,
                turn_context,
                language: &language,
                workspace_read,
                session_id: &session_id,
                materializer: self.tool_result_materializer.as_ref(),
                log_patch: logging::LogContextPatch::default(),
            };
            let tools =
                crate::application::loop_engine::run_services::RuntimeToolOrchestration::new(
                    tool_context,
                    super::loop_run::ProgressToolRoundObserver {
                        progress_sink: progress_sink.clone(),
                        source_context: source_context.clone(),
                        progress: progress.clone(),
                        role_name: agent_name_for_log.clone(),
                    },
                );
            let stuck = super::loop_run::DerivedStuckObserver {
                progress: progress.clone(),
            };
            let finalizer = super::loop_run::SubRunFinalizer {
                role_name: agent_name_for_log,
                model_name: model_name.clone(),
                runtime_context: runtime_context.clone(),
                workspace_root: workspace_root.clone(),
                session_id: session_id.clone(),
                prompt: prompt.to_string(),
                system: system.clone(),
                model_spec: Some(model_display),
                progress_sink,
                source_context,
            };
            // #2160 D4：所有可失败准备完成、真正启动前才占用 attempt。
            // 启动准备失败不得留下空草稿占位。
            if let Some(binding) = workflow_binding.as_ref() {
                let Some(sink) = self.workflow_draft_sink.as_ref() else {
                    return tools::published::agent::AgentRunTerminal::Failed {
                        error: "workflow 草稿写入口未装配，拒绝无归属派发".to_owned(),
                    };
                };
                if let Err(error) = sink.begin_dispatch(binding) {
                    return tools::published::agent::AgentRunTerminal::Failed {
                        error: error.to_string(),
                    };
                }
            }
            let sub_run_terminal = super::loop_run::launch_sub_run(
                &mut derived.instance,
                self.active_run.clone(),
                tool_execution_context,
                input,
                events,
                model,
                persistence,
                compaction,
                interaction,
                stop_hook,
                tools,
                stuck,
                finalizer,
            )
            .await;
            // Reminder 管线句柄随 derived run 销毁；事实数据驻留 session 级
            // store，跨 Run 存活（#2146 方案 A）。derived 白名单不含 OneShot
            // kind（后台完成只走主 Run），因此无需收口回滚。
            runtime_context.context().reminders.drop_reminder_pipeline(&run_id);
            // #2160 D4：agent 完成时把结论写入 main 当前服务节点的草稿位。
            // 只写草稿、**不改节点状态**；Completed 仍由 main 显式提交。
            // 全链 fail-open：workflow 关闭或写入失败都不影响 sub run 结果。
            let evidence = derived.instance.run().steps().last().map(|step| workflow::EvidenceRef {
                locator: workflow::EvidenceLocator {
                    session_id: share::ids::SessionId::new(&session_id),
                    run_id: run_id.clone(),
                    step_id: step.id().clone(),
                    message_index: 0,
                },
                kind: workflow::EvidenceKind::SubAgentOutput,
            });
            write_workflow_draft(
                workflow_binding.as_ref(),
                self.workflow_draft_sink.as_ref(),
                &sub_run_terminal,
                &evidence.into_iter().collect::<Vec<_>>(),
            );
            sub_run_terminal
        })
        .await
    }
}

/// 纯函数：当前节点与所选 Agent 实例的角色不兼容时生成可恢复错误。
pub(super) fn role_compatibility_error(
    serving: &workflow::ServingNodeHint,
    agent_name: &str,
    agent_role: &str,
    compatible_instances: &[String],
) -> Option<String> {
    let required_role = serving.role.subagent_role();
    if required_role == Some(agent_role) {
        return None;
    }
    Some(format!(
        "workflow node {} has role {:?} and requires sub-agent role `{}`; `{agent_name}` has role `{agent_role}`. Compatible instances: {}",
        serving.node_id,
        serving.role,
        required_role.unwrap_or("none"),
        if compatible_instances.is_empty() {
            "none".to_owned()
        } else {
            compatible_instances.join(", ")
        }
    ))
}

/// 终态只回写派发入口捕获的归属，不重新探测服务节点。
/// 关闭/重派后的晚到结果保留 canonical，sink 返回 orphan/abandoned 诊断。
fn write_workflow_draft(
    binding: Option<&workflow::ServingNodeHint>,
    sink: Option<&Arc<dyn workflow::WorkflowDraftSink>>,
    terminal: &tools::published::agent::AgentRunTerminal,
    evidence: &[workflow::EvidenceRef],
) {
    let (Some(binding), Some(sink)) = (binding, sink) else {
        return;
    };
    let terminal_state = match terminal {
        tools::published::agent::AgentRunTerminal::Completed { .. } => {
            workflow::AttemptTerminal::Returned
        }
        tools::published::agent::AgentRunTerminal::Failed { .. } => {
            workflow::AttemptTerminal::Failed
        }
        tools::published::agent::AgentRunTerminal::Cancelled => {
            workflow::AttemptTerminal::Cancelled
        }
    };
    if let Err(error) = sink.finish_dispatch(binding, &terminal.output(), evidence, terminal_state)
    {
        log::warn!(target: crate::LOG_TARGET,
            "workflow_orphan_result workflow_id={} node_id={} attempt={} error={error}",
            binding.workflow_id, binding.node_id, binding.attempt);
    }
}
