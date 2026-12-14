pub type AgentArgs = sdk::ChatBootstrapArgs;

use std::sync::Arc;

use memory::api as memory_api;

use crate::app::FeatureGateways;

pub(crate) use runtime::AgentClientImpl;

/// #252 PR3：后台进程端口源（可换绑——session 创建后绑定真实实现）。
struct WiringBackgroundProcessSource {
    slot: std::sync::Arc<
        std::sync::RwLock<Option<std::sync::Arc<dyn tools::BackgroundProcessAccess>>>,
    >,
}

impl tools::BackgroundProcessAccessSource for WiringBackgroundProcessSource {
    fn current(&self) -> std::sync::Arc<dyn tools::BackgroundProcessAccess> {
        self.slot
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(UnboundBackgroundProcessAccess))
    }
}

/// workflow 级完成防线：本 session 任何 Agent 尚未终态时都拒绝提前收口。
struct AgentCompletionGuard {
    background: Arc<dyn tools::BackgroundProcessAccessSource>,
}

impl workflow::WorkflowCompletionGuard for AgentCompletionGuard {
    fn running_agent_task_ids(&self) -> Vec<String> {
        self.background
            .current()
            .list_tasks()
            .into_iter()
            .filter(|task| {
                task.tool_name == "Agent"
                    && !tools::types::background_processes::is_background_process_terminal_state(
                        &task.state,
                    )
            })
            .map(|task| task.task_id)
            .collect()
    }
}

/// 未绑定期的空实现（安全降级：空列表 / 未找到 / stop 报错）。
struct UnboundBackgroundProcessAccess;

impl tools::BackgroundProcessAccess for UnboundBackgroundProcessAccess {
    fn list_tasks(&self) -> Vec<tools::types::background_processes::BackgroundProcessSummaryData> {
        Vec::new()
    }
    fn task_status(
        &self,
        _task_id: &str,
    ) -> Option<tools::types::background_processes::BackgroundProcessDetailData> {
        None
    }
    fn read_task_log(
        &self,
        _task_id: &str,
        _cursor: Option<u64>,
        _max_bytes: usize,
    ) -> Option<tools::types::background_processes::BackgroundProcessLogData> {
        None
    }
    fn stop_task(
        &self,
        _task_id: &str,
    ) -> Result<tools::types::background_processes::BackgroundProcessStopData, String> {
        Err("background processes are not available in this session".to_string())
    }
}

struct WiringMemoryPortSource {
    session_switch: Arc<runtime::SessionSwitchCoordinator>,
}

impl tools::MemoryPortSource for WiringMemoryPortSource {
    fn current(&self) -> Arc<dyn memory::api::MemoryPort> {
        self.session_switch.committed_memory()
    }
}

/// #2160：workflow 相关运行时装配依赖（打包避免参数膨胀）。
#[derive(Clone)]
struct WorkflowRuntimeWiring {
    /// D5：窗口 summaries 区的数据源槽位（tools 装配完成后填充）。
    store_slot:
        std::sync::Arc<std::sync::OnceLock<std::sync::Arc<workflow::InMemoryWorkflowStore>>>,
    /// P3：canonical 原文只读访问。
    trace_content: Option<Arc<dyn workflow::WorkflowTraceContentPort>>,
}

struct RuntimeToolAssembly {
    catalog: Arc<dyn tools::ToolCatalogPort>,
    execution: Arc<dyn tools::published::execution::ToolExecutionPort>,
    tool_result_materializer: Arc<runtime::ToolResultMaterializer>,
    active_run: Arc<runtime::ActiveRunRegistry>,
    /// Workflow 状态查询端口（#2088）：开关关闭时为 None。
    workflow_probe: Option<Arc<dyn workflow::WorkflowStateProbe>>,
    /// Workflow Session reset 端口（#2089）：开关关闭时为 None。
    workflow_reset: Option<Arc<dyn workflow::WorkflowSessionReset>>,
    /// Session 级 Workflow 上下文端口（#2160 D1 / Selecting）：开关关闭时为 None。
    workflow_session_context: Option<Arc<dyn workflow::WorkflowSessionContextPort>>,
    /// Workflow Tool 后端（#2160 D1 默认建图）：开关关闭时为 None。
    workflow_backend: Option<Arc<dyn workflow::WorkflowToolBackend>>,
    /// agent 结论草稿写入口（#2160 D4）：开关关闭时为 None。
    workflow_draft_sink: Option<Arc<dyn workflow::WorkflowDraftSink>>,
}

/// 装配层聚合注入：端口依赖逐项平铺（对齐 `wire_builtin_catalog_execution`
/// 的既有装配形态），收敛参数包会隐藏依赖分组语义，故豁免参数数量 lint。
#[allow(clippy::too_many_arguments)]
fn wire_runtime_tool_assembly(
    task_access: Arc<dyn task::TaskAccess>,
    memory_source: Arc<dyn tools::MemoryPortSource>,
    workspace_control: Arc<dyn project::WorkspaceControl>,
    skill_loader: Arc<dyn tools::published::skill::SkillLoadPort>,
    skill_catalog: Arc<dyn tools::published::skill::SkillCatalogPort>,
    background_source: Arc<dyn tools::BackgroundProcessAccessSource>,
    snapshot: &share::config::domain::snapshot::ConfigSnapshot,
    agents_dir: &std::path::Path,
    project_dir: &std::path::Path,
    session_id: &str,
    context_size: usize,
    workflow_runtime: WorkflowRuntimeWiring,
) -> Result<RuntimeToolAssembly, sdk::SdkError> {
    // 合并内置与 config 定义的角色（config 同名整条覆盖），编译为
    // role:<name> 工具 profile；无 policy 的角色沿用 sub-agent-restricted。
    let role_policies = snapshot
        .agents()
        .merged_roles()
        .into_iter()
        .filter_map(|(role, config)| config.policy.map(|policy| (role, policy)))
        .collect::<Vec<_>>();
    // Workflow 总开关（#2085）：默认关闭，六工具不注册；开启后注入带
    // 持久化的 backend（#2083：Session 索引 + 实体快照 write-through）。
    let workflow_wiring = if snapshot.to_config().workflow.enabled {
        let built = (|| -> Result<_, sdk::SdkError> {
            let persistence = std::sync::Arc::new(workflow::FileWorkflowPersistence::new(
                share::config::paths::global_workflows_dir(),
            ));
            let store = std::sync::Arc::new(
                workflow::InMemoryWorkflowStore::try_with_persistence(
                    persistence,
                    session_id.to_owned(),
                )
                .map_err(|error| {
                    sdk::SdkError::Init(format!("workflow session load failed: {error}"))
                })?
                .with_project_dir(project_dir.to_string_lossy().into_owned()),
            );
            let probe: std::sync::Arc<dyn workflow::WorkflowStateProbe> = store.clone();
            let reset: std::sync::Arc<dyn workflow::WorkflowSessionReset> = store.clone();
            let session_context: std::sync::Arc<dyn workflow::WorkflowSessionContextPort> =
                store.clone();
            let draft_sink: std::sync::Arc<dyn workflow::WorkflowDraftSink> = store.clone();
            // #2160 D5：把 store 交给 summaries 区（OnceLock 仅首次成功设置）。
            let _ = workflow_runtime.store_slot.set(store.clone());
            // 执行轨迹索引（#2160 §15.9）：与实体快照同根，trace/{workflow_id}.jsonl。
            let trace: std::sync::Arc<dyn workflow::WorkflowTracePort> = std::sync::Arc::new(
                workflow::FileWorkflowTraceStore::new(share::config::paths::global_workflows_dir())
                    .with_project_dir(project_dir.to_string_lossy().into_owned()),
            );
            let backend = std::sync::Arc::new(
                workflow::InMemoryWorkflowBackend::new(
                    store,
                    Box::new(|| share::ids::new_typed_id("wfl")),
                    Box::new(|| chrono::Utc::now().to_rfc3339()),
                )
                .with_completion_guard(std::sync::Arc::new(AgentCompletionGuard {
                    background: background_source.clone(),
                }))
                .with_project_dir(project_dir.to_string_lossy().into_owned())
                .with_trace(trace.clone()),
            ) as std::sync::Arc<dyn workflow::WorkflowToolBackend>;
            Ok((backend, probe, reset, session_context, trace, draft_sink))
        })()?;
        Some(built)
    } else {
        None
    };
    let workflow_backend = workflow_wiring
        .as_ref()
        .map(|(backend, _, _, _, _, _)| backend.clone());
    let workflow_trace = workflow_wiring
        .as_ref()
        .map(|(_, _, _, _, trace, _)| trace.clone());
    let workflow_draft_sink = workflow_wiring
        .as_ref()
        .map(|(_, _, _, _, _, draft_sink)| draft_sink.clone());
    let workflow_backend_for_runtime = workflow_backend.clone();
    let workflow_probe = workflow_wiring
        .as_ref()
        .map(|(_, probe, _, _, _, _)| probe.clone());
    let workflow_reset = workflow_wiring
        .as_ref()
        .map(|(_, _, reset, _, _, _)| reset.clone());
    let workflow_session_context = workflow_wiring
        .as_ref()
        .map(|(_, _, _, session_context, _, _)| session_context.clone());
    let tools = tools::composition::wire_builtin_catalog_execution(
        task_access,
        memory_source,
        workspace_control,
        skill_loader,
        skill_catalog.clone(),
        background_source,
        tools::composition::WorkflowToolWiring {
            backend: workflow_backend,
            trace: workflow_trace,
            content: workflow_runtime.trace_content.clone(),
        },
        role_policies,
    )
    .map_err(|error| sdk::SdkError::Init(error.to_string()))?;
    // 截断阈值按窗口比例收紧：短窗口下单条大结果会直接顶到
    // auto-compact 阈值，配置值语义是"大窗口下的上限"。
    let policy = snapshot.tool_result_policy(context_size);
    let agents_dir_buf = agents_dir.to_path_buf();
    let blobs = Arc::new(runtime::AtomicBlobToolResultStore::new(
        storage::wire_file_system_blob(agents_dir_buf.clone())
            .map_err(|error| sdk::SdkError::Init(error.to_string()))?,
        agents_dir_buf,
    ));
    // Selecting gate（#2160）：包装唯一执行端口。未装配时零开销直通。
    let execution =
        wrap_execution_with_selecting_gate(tools.execution(), workflow_session_context.clone());
    Ok(RuntimeToolAssembly {
        catalog: tools.catalog(),
        execution,
        workflow_probe,
        workflow_reset,
        workflow_session_context,
        workflow_backend: workflow_backend_for_runtime,
        workflow_draft_sink,
        tool_result_materializer: Arc::new(runtime::ToolResultMaterializer::new(
            blobs,
            runtime::ToolResultMaterializationPolicyData::new(
                policy.threshold_chars(),
                policy.preview_head_chars(),
                policy.preview_tail_chars(),
            ),
        )),
        active_run: Arc::new(runtime::wire_active_run_registry()),
    })
}

// System One 评分端口装配入口已收窄到 `crate::systemone`（embedded 链 +
// typed startup outcome）：本文件只消费装配结果，NEVER 自行构造评分端口、
// NEVER 构造 HTTP 评分客户端作 fallback（HTTP 生产工厂已随设计 §4.3 退役）。

pub(crate) struct SessionRuntimeAssembly {
    pub client: AgentClientImpl,
    pub audit: Option<crate::audit::SessionAudit>,
    /// 启动期一次性提醒（System One 评分未生效等）：经 bootstrap 透传给
    /// CLI / TUI 渲染，不阻断主聊天。
    pub startup_notices: Vec<crate::systemone::StartupNotice>,
}

pub(crate) async fn from_args_with_gateways(
    args: AgentArgs,
    gateways: FeatureGateways,
    workspace: project::Workspace,
    config: config::ConfigWiring,
    agents_dir: &std::path::Path,
) -> Result<SessionRuntimeAssembly, sdk::SdkError> {
    // #2179：所有生产入口（TUI / chat / sessions / eval）都经过这里，迁移在此
    // 一次执行；测试与嵌入式调用传入临时 agents_dir 时跳过，避免触碰真实 home。
    if agents_dir == share::config::paths::global_agents_dir() {
        crate::state_layout_migration::ensure_state_layout()
            .map_err(|error| sdk::SdkError::Init(format!("运行时状态迁移失败：{error}")))?;
    }
    let identity = workspace.read().project_identity();
    let project_key = memory_api::ProjectMemoryKey::derive(
        &identity.initial_cwd,
        identity.git_common_dir.as_deref(),
    )
    .map_err(|error| sdk::SdkError::Init(error.to_string()))?;
    // StorageNamespaceData::Memory adds "memory" segment → adapter root is
    // agents_dir so the dataset lives at agents_dir/memory/{project}/...
    // (not agents_dir/memory/memory/...). Legacy memory still uses the
    // explicit agents_dir.join("memory") path via wire_legacy_memory_source_factory.
    // jsonl 根与 dataset 根同为 agents_dir（memory/{project}/reflection-history/…）；
    // legacy AtomicDataset 作为一次性导出源注入（无则传 None）。
    let reflection_legacy_dataset = storage::wire_file_system_dataset(agents_dir)
        .map_err(|error| sdk::SdkError::Init(error.to_string()))?;
    // 事件流 / reflection-history 日切 segment 保留天数来自配置
    //（`memory.event_retention_days`，默认 30；`0` = 禁用 GC）。
    let event_retention_days = config
        .reader()
        .committed_snapshot()
        .memory()
        .event_retention_days;
    let reflection_history: Arc<dyn memory_api::ReflectionHistoryStore> =
        memory::wire_reflection_history_store(
            storage::SafeStorageRoot::open(agents_dir)
                .map_err(|error| sdk::SdkError::Init(error.to_string()))?,
            project_key,
            event_retention_days,
            Some(reflection_legacy_dataset),
        );

    let task_wiring = task::wire_task();
    let hook_runner: Arc<dyn hook::HookDispatcher> =
        hook::wire_hook_dispatcher(&config.reader().committed_snapshot())
            .map_err(|errors| sdk::SdkError::Init(format!("Hook 配置初始化失败：{errors:?}")))?;
    let skill_wiring = tools::composition::wire_skills();
    let skill_catalog = skill_wiring.catalog();
    let skill_loader = skill_wiring.loader();
    // #2179：运行时状态根为 ~/.aemeath/state（启动期迁移未完成时回退旧 ~/.agents）。
    let state_root = crate::state_layout_migration::state_root_for(agents_dir);
    let session_dataset = storage::wire_file_system_dataset(&state_root)
        .map_err(|error| sdk::SdkError::Init(error.to_string()))?;
    let session_blob = storage::wire_file_system_blob(&state_root)
        .map_err(|error| sdk::SdkError::Init(error.to_string()))?;
    let session_management: Arc<dyn context::SessionManagementPort> = Arc::new(
        context::DatasetSessionManagement::new(session_dataset.clone(), session_blob.clone()),
    );
    // #2160 D5：store 在 tools 装配内部创建，用 OnceLock 解耦顺序。
    let workflow_summary_slot: std::sync::Arc<
        std::sync::OnceLock<std::sync::Arc<workflow::InMemoryWorkflowStore>>,
    > = std::sync::Arc::new(std::sync::OnceLock::new());
    // #2160 P2：main 与 sub 存档共用同一 canonical writer（同一 append 契约），
    // sub 由元数据 origin=SubRun 决定落 subruns/ 子空间。
    // #2160 §15.9：canonical 原文只读访问（`workflow_fetch_trace` 生产实现）。
    // 路线 1：跨 dataset 只读引用，不导入也不导出明文。
    let trace_content: Option<Arc<dyn workflow::WorkflowTraceContentPort>> = config
        .reader()
        .committed_snapshot()
        .to_config()
        .workflow
        .enabled
        .then(|| {
            Arc::new(runtime::CanonicalTraceContent::new(
                session_management.clone(),
                identity.clone(),
            )) as Arc<dyn workflow::WorkflowTraceContentPort>
        });
    let canonical_writer: Arc<context::DatasetCanonicalSessionWriter> =
        Arc::new(context::DatasetCanonicalSessionWriter::new(session_dataset));
    let sub_run_context_factory: Arc<dyn context::SubRunContextFactoryPort> = Arc::new(
        context::SubRunContextFactory::new(
            canonical_writer.clone(),
            task_wiring.persist(),
            workspace.persist(),
        )
        .with_skill_catalog(
            skill_catalog.clone(),
            Arc::new(context::WorkspaceSkillQueryFactory::new(workspace.read())),
        ),
    );
    // 后台一次性迁移存量平铺 session 到 project 目录段布局：串行逐个加载
    // （内存峰值 = 单个 session），不阻塞装配与用户消息；失败由下次启动自愈。
    {}

    let snapshot = config.reader().committed_snapshot();
    let session_model = load_resume_session_model(
        session_management.as_ref(),
        &identity,
        args.resume.as_deref(),
    )
    .await;
    let model_override = startup_model_override(args.model.as_deref(), session_model.as_deref());
    let runtime_model = match snapshot.resolve_runtime_model(model_override, args.max_tokens) {
        Ok(runtime_model) => runtime_model,
        Err(error)
            if args
                .model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .is_none()
                && session_model.is_some() =>
        {
            log::warn!(
                target: crate::LOG_TARGET,
                "resume session model 无效，回退 models.default: override={} error={error}",
                session_model.as_deref().unwrap_or("")
            );
            snapshot
                .resolve_runtime_model(None, args.max_tokens)
                .map_err(|error| sdk::SdkError::Init(error.to_string()))?
        }
        Err(error) => {
            return Err(sdk::SdkError::Init(error.to_string()));
        }
    };
    let resolved_model = runtime_model.resolved_model().clone();
    let runtime_settings =
        runtime::resolve_model_runtime_settings(runtime_model.max_tokens(), &resolved_model.model);
    let api_key = (!resolved_model.source_config.api_key.is_empty())
        .then(|| resolved_model.source_config.api_key.clone())
        .ok_or_else(|| {
            sdk::SdkError::Init(
                "API key not set. Use --api-key, set provider-specific env var, set LLM_API_KEY, or configure in ~/.aemeath/config.json".to_string(),
            )
        })?;
    let provider_spec = runtime::ProviderBuildSpecData {
        driver: resolved_model.driver.clone(),
        source_key: resolved_model.source_key.clone(),
        api_style: resolved_model.model.api_style.clone(),
        api_key,
        base_url: args.base_url.clone().or_else(|| {
            (!resolved_model.source_config.base_url.is_empty())
                .then(|| resolved_model.source_config.base_url.clone())
        }),
        model: resolved_model.model.id.clone(),
        max_tokens: runtime_model.max_tokens(),
        requested_reasoning: runtime_settings
            .reasoning_effort
            .as_deref()
            .and_then(share::reasoning::ReasoningLevel::parse)
            .unwrap_or(if runtime_settings.reasoning {
                share::reasoning::ReasoningLevel::Medium
            } else {
                share::reasoning::ReasoningLevel::Off
            }),
        context_window: (resolved_model.model.context_window > 0)
            .then_some(resolved_model.model.context_window),
        timeout: std::time::Duration::from_secs(snapshot.api_timeout_secs()),
        user_agent: snapshot.user_agent().to_string(),
    };
    let initial_binding = gateways
        .provider
        .build(provider_spec)
        .map_err(|error| sdk::SdkError::Init(error.to_string()))?;
    let compact_model_slot = runtime::SessionModelSlotData::new();
    // #2142：同一 slot 的共享句柄留给 compact resolver——未配置
    // `context.compact_model` 时 compact 跟随会话模型（`/model` 切换可见）。
    let compact_model_slot_for_resolver = compact_model_slot.clone();
    let initial_provider = runtime::InitialProviderAssemblyData::new(
        initial_binding,
        resolved_model,
        runtime_settings,
        compact_model_slot,
    );

    // #1486/#1621：compact 走 LLM 语义压缩，并按 `context.compact_model`
    // 动态解析调用模型（未配置时跟随当前会话模型）。context_factory 依赖
    // initial_binding，因此 MainSession 装配延后到 provider 构建之后。
    // System One 评分端口：全场景开关关闭时零成本（不读模型、不解析 manifest、
    // 不启动 worker）；开启时经 embedded 链装配并取 typed startup outcome——
    // 本 runtime 只消费该 outcome（日志），启动提醒透传由后续任务接手。
    let scoring_assembly = crate::systemone::assemble_scoring_ports(snapshot.scoring()).await;
    match &scoring_assembly.outcome {
        crate::systemone::ScoringStartupOutcome::Disabled => {}
        outcome => log::info!(
            target: crate::LOG_TARGET,
            "systemone scoring startup: {outcome}"
        ),
    }
    let scoring_ports = scoring_assembly.assignment;
    let mut startup_notices = crate::systemone::scoring_startup_notices(&scoring_assembly.outcome);
    // compact 模型配置启动期校验：非法配置在运行期只会 warn 并静默降级为本地
    // 压缩（无 LLM 阶段、TUI 无 compact 进度条），用户完全无感知；启动期给出
    // 可见提醒，与 scoring 配置失败共用同一通知通道。
    if let Some(notice) = compact_model_startup_notice(&config.reader().committed_snapshot()) {
        startup_notices.push(notice);
    }
    // #2208：会话级冻结的用户组件段（用户 tool_guidance + guardrails）由 composition
    // 读取并渲染后注入 Context assembly；Context **NEVER** 读组件文件。
    let components_workspace_root = workspace.read().current_workspace_root();
    let tool_guidance_body = crate::prompt_components::load_tool_guidance_section(
        &hook_runner,
        &components_workspace_root,
    )
    .await
    .unwrap_or_default();
    let guardrails_body =
        crate::prompt_components::load_guardrails_section(&hook_runner, &components_workspace_root)
            .await
            .unwrap_or_default();
    let deps = runtime::SessionSwitchDependencies {
        workspace: workspace.clone(),
        task_restore: std::sync::Arc::new(task::TaskRestoreAccessAdapter::new(
            task_wiring.persist(),
        )),
        config_reader: config.reader(),
        config_participant: config.participant(),
        memory_opener: memory::wire_memory_opener(
            storage::wire_file_system_dataset(state_root.clone())
                .map_err(|error| sdk::SdkError::Init(error.to_string()))?,
            memory::wire_legacy_memory_source_factory(agents_dir.join("memory")),
            scoring_ports.for_memory_rerank.clone(),
            // 事件 jsonl 根与 dataset 根同为新状态根（memory/{project}/events/…）；
            // retention 在 open_memory 时取 candidate `MemoryConfig`。
            storage::SafeStorageRoot::open(&state_root)
                .map_err(|error| sdk::SdkError::Init(error.to_string()))?,
        ),
        session_management: session_management.clone(),
        context_factory: Arc::new(
            context::MainContextFactory::new(canonical_writer.clone())
                // #2160 D5：窗口 summaries 区（workflow 开启时才有内容）。
                .with_workflow_summaries(Arc::new(context::WorkflowSummaryFn::new({
                    let slot = workflow_summary_slot.clone();
                    move || {
                        slot.get()
                            .map(|store| {
                                use workflow::WorkflowStateProbe as _;
                                store
                                    .completed_node_summaries()
                                    .into_iter()
                                    .map(|summary| context::NodeSummaryData {
                                        workflow_id: summary.workflow_id,
                                        node_id: summary.node_id.to_string(),
                                        attempt: summary.attempt,
                                        conclusion: summary.conclusion,
                                        evidence_ptrs: summary.evidence_ptrs,
                                        completion_seq: summary.completion_seq,
                                        completed_at: summary.completed_at,
                                        supersedes: summary.supersedes,
                                        retired_step_ids: summary.retired_step_ids,
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    }
                })))
                .with_skill_catalog(
                    skill_catalog.clone(),
                    Arc::new(context::WorkspaceSkillQueryFactory::new(workspace.read())),
                )
                .with_persistence(task_wiring.persist(), workspace.persist())
                // #2208：会话级冻结的用户组件段。
                .with_prompt_components(tool_guidance_body.clone(), guardrails_body.clone())
                // 指令加载通知端口：Context 组装系统提示时触发，Runtime 实现派发。
                .with_instructions_loaded(Arc::new(runtime::HookInstructionsNotifier::new(
                    hook_runner.clone(),
                    workspace.read().current_workspace_root(),
                ))),
        ),
    };
    let wiring = runtime::wire_session_switch_coordinator(deps)
        .await
        .map_err(|error| sdk::SdkError::Init(error.to_string()))?;

    // context window 需先于 tool assembly 解析：tool_result 截断阈值
    // 按窗口比例收紧，依赖此处解析出的最终 context_size。
    let context_size = snapshot.resolve_context_size(
        Some(args.context_size),
        initial_provider.resolved_model().model.context_window,
    );
    let background_slot: std::sync::Arc<
        std::sync::RwLock<Option<std::sync::Arc<dyn tools::BackgroundProcessAccess>>>,
    > = std::sync::Arc::new(std::sync::RwLock::new(None));
    let tool_assembly = wire_runtime_tool_assembly(
        task_wiring.access(),
        Arc::new(WiringMemoryPortSource {
            session_switch: wiring.clone(),
        }),
        workspace.control(),
        skill_loader.clone(),
        skill_catalog.clone(),
        Arc::new(WiringBackgroundProcessSource {
            slot: background_slot.clone(),
        }),
        &config.reader().committed_snapshot(),
        agents_dir,
        &components_workspace_root,
        wiring.committed_session().id.as_str(),
        context_size,
        WorkflowRuntimeWiring {
            store_slot: workflow_summary_slot.clone(),
            trace_content,
        },
    )?;

    let (usage_sink, session_audit): (
        Arc<dyn runtime::UsageSink>,
        Option<crate::audit::SessionAudit>,
    ) = match crate::audit::wire_session_audit(
        &crate::state_layout_migration::state_root_for(agents_dir),
        &snapshot,
    ) {
        Ok(session_audit) => (session_audit.usage_sink(), Some(session_audit)),
        Err(error) => {
            log::warn!(
                target: crate::LOG_TARGET,
                "Audit Usage worker 初始化失败，已降级为 unavailable sink：{error}"
            );
            (Arc::new(runtime::UnavailableUsageSink), None)
        }
    };

    // 构造一次基础 RuntimeContextFactory，并将同一 Arc 注入 Main bootstrap
    // 与 Derived Agent Runner；Derived 仅追加受限 binding，不重建基础服务。
    let runtime_context_factory = Arc::new(
        runtime::RuntimeContextFactory::new(
            tool_assembly.catalog.clone(),
            tool_assembly.execution.clone(),
            gateways.policy.clone(),
            reflection_history.clone(),
            task_wiring.access(),
            hook_runner.clone(),
            usage_sink,
            scoring_ports.for_memory_recall.clone(),
            scoring_ports.for_skill_match.clone(),
            scoring_ports
                .for_policy_triage
                .clone()
                .map(|scoring| std::sync::Arc::new(runtime::PolicyTriage::new(scoring))),
            tool_assembly.workflow_probe.clone(),
            tool_assembly.workflow_reset.clone(),
        )
        // #2163 P2：sub run 全程 canonical 落盘（与 workflow 开关无关）。
        .with_sub_run_context_factory(sub_run_context_factory)
        // #2160 P1：Selecting gate 与 D1 默认建图端口（开关关闭时全为 None）。
        .with_workflow_session_context_opt(tool_assembly.workflow_session_context.clone())
        .with_workflow_backend_opt(tool_assembly.workflow_backend.clone())
        // #2142：装配 compact 模型解析器——主 Run 的 manual/自动压缩经它按轮
        // 解析 LLM 绑定（未配置跟随会话模型；解析失败回退本地压缩并 warn）。
        .with_compact_resolver(std::sync::Arc::new(runtime::CompactModelResolver::new(
            wiring.gate_aware_config_reader(),
            gateways.provider.clone(),
            compact_model_slot_for_resolver,
        ))),
    );
    context::guidance::init_guidance_dir();
    let cwd = args
        .cwd
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let session_bootstrap = runtime::SessionBootstrapAssemblyData::new(
        cwd,
        context_size,
        args.allow_all,
        args.verbose,
        args.resume.clone(),
    );

    let prompt_root = std::path::PathBuf::from(&identity.initial_cwd);
    let prompt_context = runtime::PromptContextData::new(
        &prompt_root,
        Some(&initial_provider.binding().model.provider),
        Some(&initial_provider.binding().model.model),
        snapshot.permission_mode(),
        snapshot.tool_background_threshold_secs() > 0,
    );
    let prompt_parts =
        runtime::build_system_prompt_parts(&prompt_context, &hook_runner, snapshot.language())
            .await;
    let workspace_is_git = runtime::workspace_is_git(&prompt_root).await;
    let static_prompt = runtime::build_static_prompt(
        &prompt_root,
        &initial_provider.binding().model.model,
        initial_provider.runtime_settings().reasoning,
        Some(&snapshot),
        &hook_runner,
        workspace_is_git,
        tool_guidance_body,
        guardrails_body,
    )
    .await;
    let prompt = runtime::PromptAssemblyData {
        system_prompt_text: static_prompt,
        initial_git_context: prompt_parts.initial_git_context,
        user_context: prompt_parts.claude_md,
        model_id: initial_provider.binding().model.model.clone(),
        workspace_is_git,
        // #2208：/clear 重组端口（复用同一组装路径）。
        prompt_rebuild: Some(Arc::new(
            crate::prompt_rebuild::CompositionPromptRebuild::new(
                prompt_root.clone(),
                hook_runner.clone(),
            ),
        )),
    };

    let available_tools = tool_assembly
        .catalog
        .snapshot(
            &tools::RegistryScopeName::new("main"),
            &tools::ToolProfileName::new("main-full"),
        )
        .map_err(|error| sdk::SdkError::Init(error.to_string()))?
        .tools
        .iter()
        .map(|descriptor| descriptor.name.as_str().to_string())
        .collect();
    let skill_query = tools::published::skill::SkillQuery::new(
        prompt_root.clone(),
        snapshot.skills().dirs.clone(),
        available_tools,
    );
    let skills = runtime::SkillBootstrapAssemblyData::new(
        skill_catalog.clone(),
        workspace.clone(),
        skill_query,
    );

    let (max_tool_concurrency, max_agent_concurrency) = runtime::resolve_concurrency_limits(
        args.max_tool_concurrency,
        args.max_agent_concurrency,
        &snapshot,
    );
    let agent_runner = runtime::wire_agent_runner(
        gateways.provider.clone(),
        tool_assembly.active_run.clone(),
        max_tool_concurrency,
        Arc::new(tokio::sync::Semaphore::new(max_agent_concurrency)),
        tool_assembly.tool_result_materializer.clone(),
        workspace.clone(),
        skill_catalog.clone(),
        runtime::ParentRunContextSource::new(),
        runtime_context_factory.clone(),
        tool_assembly.workflow_probe.clone(),
        tool_assembly.workflow_draft_sink.clone(),
    );

    let dependencies = runtime::RuntimeBootstrapDependenciesData::new(
        runtime::RuntimeCoreDependenciesData::new(
            workspace,
            wiring,
            gateways.provider,
            session_management,
        ),
        runtime::RuntimeToolAssemblyDependenciesData::new(
            tool_assembly.catalog,
            skill_catalog,
            tool_assembly.tool_result_materializer,
            tool_assembly.active_run,
        )
        .with_background_slot(background_slot)
        .with_background_ledger_blob(
            storage::wire_file_system_blob(agents_dir)
                .map_err(|error| sdk::SdkError::Init(error.to_string()))?,
        ),
        runtime::composition::wire_sdk_chat_ingress(),
        initial_provider,
        session_bootstrap,
        prompt,
        skills,
        agent_runner,
    );
    let client = runtime::wire_agent_client_from_args(args, dependencies).await?;
    Ok(SessionRuntimeAssembly {
        client,
        audit: session_audit,
        startup_notices,
    })
}

/// 启动模型选型优先级：CLI `--model` > session `metadata.model` > 配置默认。
pub(crate) fn startup_model_override<'a>(
    cli_model: Option<&'a str>,
    session_model: Option<&'a str>,
) -> Option<&'a str> {
    cli_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .or_else(|| {
            session_model
                .map(str::trim)
                .filter(|model| !model.is_empty())
        })
}

async fn load_resume_session_model(
    session_management: &dyn context::SessionManagementPort,
    project: &share::session_types::ProjectIdentityData,
    resume_id: Option<&str>,
) -> Option<String> {
    let resume_id = resume_id.map(str::trim).filter(|id| !id.is_empty())?;
    match session_management
        .load_for_project(resume_id, project)
        .await
    {
        Ok(session) => session
            .metadata
            .model
            .map(|model| model.trim().to_string())
            .filter(|model| !model.is_empty()),
        Err(error) => {
            log::debug!(
                target: crate::LOG_TARGET,
                "resume session model peek skipped: session={resume_id} error={error}"
            );
            None
        }
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;

/// compact 模型配置的启动期校验（`context.compact_model`）。
///
/// 未配置/空串 = 跟随会话模型，不提醒；仅当显式配置但无法解析时提醒。
pub(crate) fn compact_model_startup_notice(
    snapshot: &share::config::domain::snapshot::ConfigSnapshot,
) -> Option<crate::systemone::StartupNotice> {
    let selection = snapshot.context_compact_model()?;
    if selection.trim().is_empty() {
        return None;
    }
    match snapshot.resolve_runtime_model(Some(selection), None) {
        Ok(_) => None,
        Err(error) => Some(crate::systemone::StartupNotice {
            message: format!(
                "compact 模型配置无效（{error}）：auto compact 将降级为本地压缩（无 LLM 阶段、无 compact 进度条）。请修正 context.compact_model（当前值：{selection}）"
            ),
        }),
    }
}

/// 按开关决定是否包装 Selecting gate（#2160）。
///
/// `workflow.enabled=false`（上下文端口为 `None`）时**返回原始端口实例**，
/// 保证行为与底层化之前逐字节一致——这是「开关兼容」的实现落点。
fn wrap_execution_with_selecting_gate(
    execution: std::sync::Arc<dyn tools::published::execution::ToolExecutionPort>,
    context: Option<std::sync::Arc<dyn workflow::WorkflowSessionContextPort>>,
) -> std::sync::Arc<dyn tools::published::execution::ToolExecutionPort> {
    match context {
        Some(context) => std::sync::Arc::new(
            tools::published::execution::WorkflowGateExecution::new(execution, context),
        ),
        None => execution,
    }
}

#[cfg(test)]
mod compact_model_notice_tests {
    use super::compact_model_startup_notice;
    use share::config::domain::snapshot::ConfigSnapshot;

    #[test]
    fn invalid_compact_model_selection_produces_startup_notice() {
        let config: share::config::Config =
            serde_json::from_str(r#"{"context":{"compact_model":"/deepseek-v4.1-flash-1017"}}"#)
                .expect("配置解析");
        let notice = compact_model_startup_notice(&ConfigSnapshot::new(config))
            .expect("非法 selection 必须产生启动提醒");
        assert!(notice.message.contains("compact 模型配置无效"));
        assert!(notice.message.contains("context.compact_model"));
    }

    #[test]
    fn missing_compact_model_selection_is_silent() {
        let snapshot = ConfigSnapshot::new(share::config::Config::default());
        assert!(
            compact_model_startup_notice(&snapshot).is_none(),
            "未配置时跟随会话模型，不应提醒"
        );
    }
}

#[cfg(test)]
mod selecting_gate_wiring_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    struct CountingContextPort {
        mode: workflow::SessionWorkflowMode,
        candidates: Vec<String>,
        reconcile_calls: Arc<AtomicUsize>,
    }

    impl workflow::WorkflowSessionContextPort for CountingContextPort {
        fn session_context(&self) -> workflow::SessionWorkflowContext {
            workflow::SessionWorkflowContext::new("ses_test")
        }
        fn reconcile_session_context(&self) -> workflow::SessionWorkflowMode {
            self.reconcile_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.mode
        }
        fn selecting_candidates(&self) -> Vec<String> {
            self.candidates.clone()
        }
    }

    fn passthrough_execution() -> Arc<dyn tools::published::execution::ToolExecutionPort> {
        tools::composition::TestCatalogExecutionFactory::empty().execution()
    }

    #[test]
    fn disabled_switch_returns_original_execution_port() {
        let execution = passthrough_execution();
        let before = Arc::as_ptr(&execution);
        let wrapped = wrap_execution_with_selecting_gate(execution, None);
        assert_eq!(
            Arc::as_ptr(&wrapped),
            before,
            "开关关闭时必须原样返回同一执行端口实例"
        );
    }

    #[test]
    fn enabled_switch_wraps_execution_port() {
        let execution = passthrough_execution();
        let before = Arc::as_ptr(&execution);
        let port: Arc<dyn workflow::WorkflowSessionContextPort> = Arc::new(CountingContextPort {
            mode: workflow::SessionWorkflowMode::Selecting,
            candidates: vec!["wfl_a".to_owned()],
            reconcile_calls: Arc::new(AtomicUsize::new(0)),
        });
        let wrapped = wrap_execution_with_selecting_gate(execution, Some(port));
        assert_ne!(Arc::as_ptr(&wrapped), before, "开关开启时必须包一层 gate");
    }
}
