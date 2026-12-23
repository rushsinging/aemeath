//! AgentClientImpl / RuntimeHandle 结构体定义与公共访问器。

use std::sync::Arc;

use crate::application::loop_engine::chat::ChatEventSinkHandle;
use crate::application::loop_engine::input_strategy::SessionInputPort;
use crate::application::run::context::ParentRunContextSource;
use crate::application::run::context_factory::RuntimeContextFactory;
use sdk::ChatEvent;
use share::config::models::ResolvedModel;
use share::config::MemoryConfig;
use tools::published::agent::AgentRunner;

trait DynSessionInput: Send + Sync {
    fn defer(&self, event: sdk::ChatInputEvent);
    fn drain_input_events<'a>(
        &'a self,
    ) -> crate::application::loop_engine::chat::InputEventFuture<'a>;
    fn recv_next_input<'a>(
        &'a self,
    ) -> crate::application::loop_engine::chat::InputEventOptFuture<'a>;
}

impl<T> DynSessionInput for T
where
    T: SessionInputPort + Send + Sync,
{
    fn defer(&self, event: sdk::ChatInputEvent) {
        SessionInputPort::defer(self, event);
    }

    fn drain_input_events<'a>(
        &'a self,
    ) -> crate::application::loop_engine::chat::InputEventFuture<'a> {
        crate::application::loop_engine::chat::InputEventDrainPort::drain_input_events(self)
    }

    fn recv_next_input<'a>(
        &'a self,
    ) -> crate::application::loop_engine::chat::InputEventOptFuture<'a> {
        crate::application::loop_engine::chat::InputEventDrainPort::recv_next_input(self)
    }
}

#[derive(Clone)]
pub(crate) struct SessionInputHandle {
    inner: Arc<dyn DynSessionInput>,
}

impl SessionInputHandle {
    pub(crate) fn new<T>(input: T) -> Self
    where
        T: SessionInputPort + Send + Sync,
    {
        Self {
            inner: Arc::new(input),
        }
    }
}

impl crate::application::loop_engine::chat::InputEventDrainPort for SessionInputHandle {
    fn drain_input_events<'a>(
        &'a self,
    ) -> crate::application::loop_engine::chat::InputEventFuture<'a> {
        self.inner.drain_input_events()
    }

    fn recv_next_input<'a>(
        &'a self,
    ) -> crate::application::loop_engine::chat::InputEventOptFuture<'a> {
        self.inner.recv_next_input()
    }
}

impl SessionInputPort for SessionInputHandle {
    fn defer(&self, event: sdk::ChatInputEvent) {
        self.inner.defer(event);
    }
}

pub(crate) type InputPortFactory =
    dyn Fn(Arc<dyn sdk::ChatInputEventPort>) -> SessionInputHandle + Send + Sync;

pub(crate) type EventSinkFactory =
    dyn Fn(tokio::sync::mpsc::UnboundedSender<ChatEvent>) -> ChatEventSinkHandle + Send + Sync;

#[derive(Clone)]
pub struct SessionModelState {
    current: Arc<std::sync::RwLock<BoundSessionModel>>,
    pub(crate) overrides: super::trait_model::MainModelOverrides,
}

struct BoundSessionModel {
    resolved: ResolvedModel,
    binding: Arc<crate::ports::ProviderBindingData>,
}

impl SessionModelState {
    pub(crate) fn new(
        resolved: ResolvedModel,
        binding: Arc<crate::ports::ProviderBindingData>,
    ) -> Self {
        Self {
            current: Arc::new(std::sync::RwLock::new(BoundSessionModel {
                resolved,
                binding,
            })),
            overrides: Default::default(),
        }
    }

    pub(crate) fn resolved(&self) -> ResolvedModel {
        self.current.read().unwrap().resolved.clone()
    }

    pub(crate) fn binding(&self) -> Arc<crate::ports::ProviderBindingData> {
        self.current.read().unwrap().binding.clone()
    }

    pub(crate) fn publish(
        &self,
        resolved: ResolvedModel,
        binding: Arc<crate::ports::ProviderBindingData>,
    ) {
        *self.current.write().unwrap() = BoundSessionModel { resolved, binding };
    }
}

// ─── SessionRuntime — session-level state per §2.2 ───

/// Session-level runtime container that holds state live across all runs.
///
/// Session state is separated from per-Run [`RuntimeContext`] so that each Run
/// gets its own frozen provider binding, cancellation scope, and bound
/// context/memory ports through [`crate::application::run::factory::RunFactory::create`], which
/// delegates Context assembly to the held `runtime_context_factory`.
///
/// Fields are grouped by §2.2 categories:
/// - Session identity, session switch coordinator, workspace
/// - Config query/writer, session management
/// - Model switching (provider factory, current binding)
/// - Prompt bootstrap (system blocks, git context, user guidance, skills)
/// - Agent infrastructure (runner, semaphore, materializer, concurrency)
/// - Parent capability ports (shared Arc, cloned into per-Run RuntimeContext)
#[derive(Clone)]
pub struct SessionRuntime {
    // ── Session identity & workspace ──
    pub(crate) session_state:
        Arc<std::sync::RwLock<crate::application::run::creation::SessionState>>,
    pub workspace: project::Workspace,
    pub session_switch: Arc<crate::application::client::session_switch::SessionSwitchCoordinator>,

    // ── Config ──
    pub config_query: Arc<dyn config::ports::ConfigReader>,
    pub config_writer: Arc<dyn config::ports::ConfigWriter>,
    pub session_management: Arc<dyn context::SessionManagementPort>,

    // ── Model switching ──
    pub(crate) provider_factory: Arc<dyn crate::ports::ProviderFactory>,
    pub(crate) model_state: SessionModelState,

    // ── Concurrency ──
    pub max_tool_concurrency: usize,
    pub max_agent_concurrency: usize,
    pub(crate) agent_semaphore: Arc<tokio::sync::Semaphore>,

    // ── Prompt bootstrap (static, session-life) ──
    pub system_prompt_text: String,
    pub initial_git_context: String,
    pub user_context: String,
    pub prompt_model_id: String,
    /// 工作区是否为 git 仓库：Context 组装系统提示的输入事实。
    pub workspace_is_git: bool,
    /// #2208：`/clear` 重组 system prompt 的端口（composition 实现）。
    pub prompt_rebuild: Option<Arc<dyn crate::ports::PromptRebuildPort>>,

    // ── Skills ──
    pub skill_catalog: Arc<dyn tools::published::skill::SkillCatalogPort>,
    pub initial_skill_snapshot: tools::published::skill::SkillCatalogSnapshot,
    /// 轮次边界重扫；新 Run 启动前调用以刷新 TUI slash 目录。
    pub skill_refresh: crate::application::client::SkillCatalogRefresh,

    // ── Config values ──
    pub memory_config: MemoryConfig,
    pub context_size: usize,
    pub language: String,
    pub allow_all: bool,
    /// Session-owned verbose flag.
    pub verbose: bool,
    /// Session resume identifier.
    pub resume: Option<String>,
    /// 启动 `--resume` 已完成的单次恢复投影；供 Composition/TUI 初始化历史。
    pub startup_resume: Option<sdk::LocalSessionResumeBacking>,

    // ── Cross-run shared resources ──
    pub(crate) agent_runner: Arc<dyn AgentRunner>,
    /// #1385 TaskData 6: shared parent context source — written by the Main Run
    /// loop before tool execution, read by sub-agent derivation.
    pub(crate) parent_context_source: ParentRunContextSource,
    pub(crate) tool_result_materializer:
        Arc<crate::application::tool::tool_result_materializer::ToolResultMaterializer>,
    pub(crate) active_run: Arc<crate::application::run::active_registry::ActiveRunRegistry>,
    pub(crate) interaction_bridge: Arc<crate::application::interaction::port::InteractionBridge>,
    pub(crate) session_ingress: Arc<crate::application::session::ingress::SessionIngress>,
    /// 后台进程运行时（#252 PR2）：session 级监督器 + 唤醒信箱。
    pub(crate) background_processes:
        Arc<crate::application::background_process::session_runtime::BackgroundProcessRuntime>,

    // ── Event/Input factories ──
    pub(crate) event_sink_factory: Arc<EventSinkFactory>,
    pub(crate) input_port_factory: Arc<InputPortFactory>,

    // ── Parent capability ports (cloned into per-Run RuntimeContext) ──
    // #1248 TaskData 3: These ports are held in RuntimeContextFactory → RuntimeServices.
    // Access them via shell.runtime_context_factory.services() rather than
    // duplicating the Arc references here.
    //
    // Tool, Hook and other per-Run services remain accessible only through
    // RuntimeContextFactory during Run creation.

    // ── #1248 TaskData 3: RuntimeContextFactory (constructed once from static ports) ──
    pub(crate) runtime_context_factory: Arc<RuntimeContextFactory>,
}

impl SessionRuntime {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        session_state: Arc<std::sync::RwLock<crate::application::run::creation::SessionState>>,
        workspace: project::Workspace,
        session_switch: Arc<crate::application::client::session_switch::SessionSwitchCoordinator>,
        config_query: Arc<dyn config::ports::ConfigReader>,
        config_writer: Arc<dyn config::ports::ConfigWriter>,
        session_management: Arc<dyn context::SessionManagementPort>,
        provider_factory: Arc<dyn crate::ports::ProviderFactory>,
        model_state: SessionModelState,
        max_tool_concurrency: usize,
        max_agent_concurrency: usize,
        agent_semaphore: Arc<tokio::sync::Semaphore>,
        system_prompt_text: String,
        initial_git_context: String,
        user_context: String,
        prompt_model_id: String,
        workspace_is_git: bool,
        prompt_rebuild: Option<Arc<dyn crate::ports::PromptRebuildPort>>,
        skill_catalog: Arc<dyn tools::published::skill::SkillCatalogPort>,
        initial_skill_snapshot: tools::published::skill::SkillCatalogSnapshot,
        skill_refresh: crate::application::client::SkillCatalogRefresh,
        memory_config: MemoryConfig,
        context_size: usize,
        language: String,
        allow_all: bool,
        verbose: bool,
        resume: Option<String>,
        startup_resume: Option<sdk::LocalSessionResumeBacking>,
        agent_runner: Arc<dyn AgentRunner>,
        parent_context_source: ParentRunContextSource,
        tool_result_materializer: Arc<
            crate::application::tool::tool_result_materializer::ToolResultMaterializer,
        >,
        active_run: Arc<crate::application::run::active_registry::ActiveRunRegistry>,
        event_sink_factory: Arc<EventSinkFactory>,
        input_port_factory: Arc<InputPortFactory>,
        runtime_context_factory: Arc<RuntimeContextFactory>,
    ) -> Self {
        let interaction_bridge =
            Arc::new(crate::application::interaction::port::InteractionBridge::new());
        let session_ingress = Arc::new(crate::application::session::ingress::SessionIngress::new(
            interaction_bridge.clone(),
        ));
        let background_processes = Arc::new(
            crate::application::background_process::session_runtime::BackgroundProcessRuntime::new(
            ),
        );
        background_processes.bind_active_run(active_run.clone());
        Self {
            session_state,
            workspace,
            session_switch,
            config_query,
            config_writer,
            session_management,
            provider_factory,
            model_state,
            max_tool_concurrency,
            max_agent_concurrency,
            agent_semaphore,
            system_prompt_text,
            initial_git_context,
            user_context,
            prompt_model_id,
            workspace_is_git,
            prompt_rebuild,
            skill_catalog,
            initial_skill_snapshot,
            skill_refresh,
            memory_config,
            context_size,
            language,
            allow_all,
            verbose,
            resume,
            startup_resume,
            agent_runner,
            parent_context_source,
            tool_result_materializer,
            active_run,
            interaction_bridge,
            session_ingress,
            background_processes,
            event_sink_factory,
            input_port_factory,
            runtime_context_factory,
        }
    }

    /// 取走后台进程唤醒等待端（#252 PR2）：session driver idle 等待点接线。
    /// 仅首个 driver 有效（一个 session 一个等待端）。
    pub(crate) fn take_background_wakeup_waiter(
        &self,
    ) -> Option<crate::application::session::wakeup::WakeupWaiter> {
        self.background_processes.take_wakeup_waiter()
    }

    /// 后台进程监督器（session 级共享）。
    pub(crate) fn background_process_supervisor(
        &self,
    ) -> std::sync::Arc<
        crate::application::background_process::supervisor::BackgroundProcessSupervisor,
    > {
        self.background_processes.supervisor()
    }

    #[cfg(test)]
    pub(crate) fn set_test_session_id(&self, session_id: impl Into<String>) {
        let mut state = self.session_state.write().unwrap();
        let config = state
            .snapshot_for_run(self.workspace.read().current_workspace_root())
            .config()
            .clone();
        state.update_session(session_id, config);
    }

    pub(crate) fn session_snapshot(&self) -> crate::application::run::creation::SessionItem {
        let root = self.workspace.read().current_workspace_root();
        self.session_state.read().unwrap().snapshot_for_run(root)
    }
}

/// 子 Run 派生 façade 的错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[allow(clippy::enum_variant_names)] // Sub* 前缀统一表达子 Run 派生域
pub enum RuntimeContextAssemblyError {
    #[error("子 agent 实例 `{agent}` 不存在；可用 agent 名单：{}", crate::application::run::creation::format_agent_roster(.available))]
    SubAgentNotFound {
        agent: String,
        available: Vec<String>,
    },
    #[error("子 agent 实例 `{agent}` 已禁用；可用 agent 名单：{}", crate::application::run::creation::format_agent_roster(.available))]
    SubAgentDisabled {
        agent: String,
        available: Vec<String>,
    },
    #[error("子 Run 派生失败：{reason}")]
    SubDerivationFailed { reason: String },
}

// ─── 结构体定义 ───

/// AgentClient 的 runtime 实现。
///
/// 持有全部运行时状态（LLM client、tool registry、session 等），
/// CLI 通过 sdk::AgentClient trait 与之交互。
#[derive(Clone)]
pub struct AgentClientImpl {
    pub(crate) inner: Arc<RuntimeHandle>,
}

/// Runtime 内部状态。
///
/// #1385 TaskData 4-7: `shell` is the single session-level state source.
/// All fields formerly duplicated here have been removed.
pub struct RuntimeHandle {
    pub shell: SessionRuntime,
}

// ─── 公共访问器（CLI runtime.rs 需要） ───

impl AgentClientImpl {
    pub fn session_id(&self) -> String {
        self.inner.shell.session_snapshot().session_id().to_string()
    }

    pub fn cwd(&self) -> std::path::PathBuf {
        self.inner.shell.workspace.read().current_workspace_root()
    }

    pub fn resolved_model(&self) -> ResolvedModel {
        self.inner.shell.model_state.resolved()
    }

    /// Returns the session shell (session-level state) — #1385.
    pub fn shell(&self) -> &SessionRuntime {
        &self.inner.shell
    }

    pub fn max_tool_concurrency(&self) -> usize {
        self.inner.shell.max_tool_concurrency
    }

    pub fn max_agent_concurrency(&self) -> usize {
        self.inner.shell.max_agent_concurrency
    }

    pub fn startup_snapshot(&self) -> sdk::TuiLaunchContext {
        let shell = &self.inner.shell;
        let workspace =
            super::mapping::workspace_context_to_sdk(shell.workspace.persist().snapshot());
        let resolved_model = shell.model_state.resolved();
        sdk::TuiLaunchContext {
            session_id: self.session_id(),
            cwd: workspace.workspace_root.clone(),
            workspace,
            model_display: super::mapping::model_display(&resolved_model),
            memory_config: super::mapping::memory_config_to_sdk(shell.memory_config.clone()),
            skill_snapshot: super::mapping::skill_snapshot_to_sdk(
                shell.initial_skill_snapshot.clone(),
            ),
            initial_resume_id: shell.resume.clone(),
        }
    }

    pub fn startup_resume(&self) -> Option<sdk::LocalSessionResumeBacking> {
        self.inner.shell.startup_resume.clone()
    }

    pub fn allow_all(&self) -> bool {
        self.inner.shell.allow_all
    }

    pub fn context_size(&self) -> usize {
        self.inner.shell.context_size
    }

    /// 启动时生效的 reasoning 映射档位（#1616 TUI 状态栏初始展示）：
    /// resume 会话 metadata 的 `reasoning_effort` 优先，模型默认档兜底
    /// （#2032），再统一 clamp 到当前模型能力上限——显示口径与
    /// `ThinkingChanged.effective` 一致。
    pub fn effective_reasoning(&self) -> share::reasoning::ReasoningLevel {
        let shell = &self.inner.shell;
        let binding = shell.model_state.binding();
        let requested = shell
            .session_switch
            .committed_reasoning_control(binding.requested_reasoning)
            .requested();
        binding.model.resolve_reasoning(requested)
    }

    /// 当前模型全档映射表（#2032：/think 对话框逐档映射标注的单一真相源
    /// 计算；TUI 只渲染）。每项 (requested, effective)。
    pub fn reasoning_effort_map(
        &self,
    ) -> Vec<(
        share::reasoning::ReasoningLevel,
        share::reasoning::ReasoningLevel,
    )> {
        self.inner
            .shell
            .model_state
            .binding()
            .model
            .reasoning_effort_map()
    }
}

#[cfg(test)]
impl SessionModelState {
    // 测试可独立替换脚本化调用端，生产切换总是同时发布解析值和绑定。
    pub(crate) fn update_binding(&self, binding: Arc<crate::ports::ProviderBindingData>) {
        self.current.write().unwrap().binding = binding;
    }
}
