//! RuntimeContext —— per-Run 活契约容器。
//!
//! 对应设计：`docs/design/02-modules/runtime/01-domain-model.md` S6。
//!
//! 按 RunSpec 装配出的执行资源容器：运行时构造，注入 Loop Engine。
//! 不可序列化，不进 Run 聚合。
//!
//! #1385：冻结生产契约 —— 只持当前生产可用的 per-Run 活契约；
//! WorkspacePort / MainSessionWiring / SessionQueryPort / ConfigReader / ConfigWriter 不进入。
//! Main 由 Composition 提供父能力装配；Sub 从父收缩派生。
//!
//! #1248 TaskData 3 refactor —— 生命周期拆分：
//! - [`RuntimeServices`]：跨 Run 稳定共享（tool/policy/reflection/task/hooks + 未来 adapter factories）。
//! - [`RunCapabilityBindings`]：按 model / I/O / lifecycle 分组的 per-Run 构造输入，
//!   不是 Snapshot（含活契约），装配后不可变。
//! - [`RuntimeContext`]：装配产物，私有字段 + 只读 accessor。

use std::sync::{Arc, Mutex};

use sdk::ChatInputEvent;
use tokio_util::sync::CancellationToken;

use crate::application::activity::ActivityCoordinator;
use crate::application::constants::{CALIBRATION_CLAMP, CALIBRATION_EMA_ALPHA};
use crate::application::interaction::port::InteractionPort;
use crate::application::loop_engine::chat::run_input_buffer::RunInputBuffer;
use crate::application::loop_engine::chat::ChatEventSinkHandle;
use crate::application::run::config::RunConfigSnapshot;
use crate::domain::agent_run::RunSpec;
use crate::ports::{Policy, ProviderBindingData};
use context::ContextPorts;
use hook::HookDispatcher;
use memory::api::{MemoryPort, ReflectionHistoryStore};
use task::TaskAccess;
use tools::published::execution::ToolExecutionPort;
use tools::ToolCatalogPort;

/// per-Run 协作式取消作用域；属于 RuntimeContext 活资源，不持久化。
///
/// ## Cancellation propagation
///
/// | Operation              | Propagation          | Use case                  |
/// |------------------------|----------------------|---------------------------|
/// | [`clone()`]            | bidirectional shared | general sharing           |
/// | [`child_scope()`]      | parent → child only  | sub-run derivation        |
///
/// [`clone()`] creates a clone that shares the same [`CancellationToken`]
/// (Arc-based internally).  Cancelling either clone cancels both — symmetric.
///
/// [`child_scope()`] creates a one-way link: parent cancellation propagates
/// to children, but child cancellation does not propagate upward.
/// This is the intended method for [`derive_sub_run`] so a cancelled sub-run
/// does not affect the Main Run.
#[derive(Clone)]
pub struct RunCancellationScope {
    token: CancellationToken,
}

impl RunCancellationScope {
    /// 创建根作用域。
    pub fn new() -> Self {
        Self {
            token: CancellationToken::new(),
        }
    }

    /// 从既有 Runtime token 建立同一取消作用域的 capability view。
    pub(crate) fn from_token(token: CancellationToken) -> Self {
        Self { token }
    }

    /// 从父作用域派生子作用域——父取消传播到子。
    pub fn child_scope(&self) -> Self {
        Self {
            token: self.token.child_token(),
        }
    }

    /// 获取底层 CancellationToken。
    pub fn token(&self) -> &CancellationToken {
        &self.token
    }
}

#[async_trait::async_trait]
impl tools::published::execution::CancellationSignal for RunCancellationScope {
    fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    async fn cancelled(&self) {
        self.token.cancelled().await
    }

    fn child_signal(&self) -> Arc<dyn tools::published::execution::CancellationSignal> {
        Arc::new(self.child_scope())
    }
}

impl Default for RunCancellationScope {
    fn default() -> Self {
        Self::new()
    }
}

struct ToolProgressSink {
    agent_tx: Option<tokio::sync::mpsc::Sender<tools::published::agent::AgentProgressEvent>>,
    tool_tx: Option<tokio::sync::mpsc::Sender<tools::published::execution::ToolProgressEvent>>,
}

impl tools::published::execution::ProgressSink for ToolProgressSink {
    fn emit(&self, event: tools::published::agent::AgentProgressEvent) {
        if let Some(tx) = &self.agent_tx {
            let _ = tx.try_send(event);
        }
    }
    fn emit_tool_stream(&self, event: tools::published::execution::ToolProgressEvent) {
        if let Some(tx) = &self.tool_tx {
            let _ = tx.try_send(event);
        }
    }
}

pub(crate) fn tool_progress_sink(
    tx: tokio::sync::mpsc::Sender<tools::published::agent::AgentProgressEvent>,
) -> Arc<dyn tools::published::execution::ProgressSink> {
    Arc::new(ToolProgressSink {
        agent_tx: Some(tx),
        tool_tx: None,
    })
}

/// 为 Bash 等长输出工具构造 progress sink，仅转发 [`ToolProgressEvent`]。
pub(crate) fn tool_stream_progress_sink(
    tx: tokio::sync::mpsc::Sender<tools::published::execution::ToolProgressEvent>,
) -> Arc<dyn tools::published::execution::ProgressSink> {
    Arc::new(ToolProgressSink {
        agent_tx: None,
        tool_tx: Some(tx),
    })
}

// ── I/O seams (#1385 TaskData 11) ──

/// Per-Run usage tracker — shares `last_api_total_tokens` across all
/// clones of the same Run so the loop engine and observers see a
/// consistent view.
///
/// ## Poison strategy
///
/// Uses `std::sync::RwLock` (not `tokio::sync::RwLock`) because all
/// critical sections are pointer swaps / integer writes, never cross
/// `.await`, and must be callable from both sync and async contexts.
///
/// All access points use [`PoisonError::into_inner`] to recover the
/// inner data when the lock is poisoned, instead of panicking.  A
/// permanent poison would make usage tracking unavailable for the
/// remainder of the Run.
#[derive(Clone)]
pub struct RunUsageTracker {
    last_api_total_tokens: Arc<std::sync::RwLock<Option<u64>>>,
    /// Heuristic 估算滑动校准系数（#1626）：provider 上报值 / heuristic
    /// 估算值的 EMA，初始 1.0；compact reset 后保留（估算偏差与 compact 无关）。
    heuristic_calibration: Arc<std::sync::RwLock<f64>>,
}

impl RunUsageTracker {
    /// Create a new tracker with no recorded usage.
    pub fn new() -> Self {
        Self {
            last_api_total_tokens: Arc::new(std::sync::RwLock::new(None)),
            heuristic_calibration: Arc::new(std::sync::RwLock::new(1.0)),
        }
    }

    /// Record the latest API total tokens value.
    pub fn update(&self, tokens: u64) {
        match self.last_api_total_tokens.write() {
            Ok(mut guard) => *guard = Some(tokens),
            Err(poison) => *poison.into_inner() = Some(tokens),
        }
    }

    /// Record the latest API total tokens and feed the heuristic calibration
    /// EMA with `reported / estimated` from the same request (#1626).
    ///
    /// 只有同一次请求的 provider 上报值与 heuristic 估算值才可比；
    /// 估算为 0，或 api/heuristic 落在可信区间 CALIBRATION_CLAMP（[0.5, 2.0]）
    /// 外时，既不写入 usage 也不更新校准，避免脏值跨 Run 残留误触发 auto compact。
    pub fn update_with_heuristic(&self, tokens: u64, heuristic_estimate: u64) {
        if heuristic_estimate == 0 {
            return;
        }
        let observed = tokens as f64 / heuristic_estimate as f64;
        if !CALIBRATION_CLAMP.contains(&observed) {
            return;
        }
        self.update(tokens);
        let clamped_observed = observed.clamp(*CALIBRATION_CLAMP.start(), *CALIBRATION_CLAMP.end());
        let mut guard = match self.heuristic_calibration.write() {
            Ok(guard) => guard,
            Err(poison) => poison.into_inner(),
        };
        *guard = (*guard * (1.0 - CALIBRATION_EMA_ALPHA)
            + clamped_observed * CALIBRATION_EMA_ALPHA)
            .clamp(*CALIBRATION_CLAMP.start(), *CALIBRATION_CLAMP.end());
    }

    /// Test-only fault injection used by the poison-recovery unit tests.
    #[cfg(test)]
    pub(crate) fn poison_for_test(&self) {
        let inner = self.last_api_total_tokens.clone();
        let handle = std::thread::spawn(move || {
            let _guard = inner.write().unwrap();
            panic!("deliberate poison");
        });
        assert!(handle.join().is_err());
    }

    /// Return the most recently recorded token count, if any.
    pub fn get(&self) -> Option<u64> {
        match self.last_api_total_tokens.read() {
            Ok(guard) => *guard,
            Err(poison) => *poison.into_inner(),
        }
    }

    /// Current heuristic calibration factor (#1626); starts at 1.0 and only
    /// moves when provider usage observations are available.
    pub fn calibration_factor(&self) -> f64 {
        match self.heuristic_calibration.read() {
            Ok(guard) => *guard,
            Err(poison) => *poison.into_inner(),
        }
    }

    /// Reset usage to `None` (e.g. after compaction invalidates the count).
    /// The calibration factor survives: it captures estimator bias for the
    /// model, which compaction does not change.
    pub fn reset(&self) {
        match self.last_api_total_tokens.write() {
            Ok(mut guard) => *guard = None,
            Err(poison) => *poison.into_inner() = None,
        }
    }
}

impl Default for RunUsageTracker {
    fn default() -> Self {
        Self::new()
    }
}

// Safety: inner RwLock is Send + Sync, Arc handles sharing.
// The type is Clone (via Arc), Send, and Sync.

/// Handle to the per-Run input buffer — exposes only the **push side**
/// of [`RunInputBuffer`]; drain / epoch methods remain on the owning
/// Main session input strategy so per-step execution state never leaks into
/// [`RuntimeContext`].
///
/// The inner [`RunInputBuffer`] is guarded by a `std::sync::Mutex`
/// (not `tokio::sync::Mutex`) because all critical sections are short
/// and never cross `.await`.
#[derive(Clone)]
pub struct RunInputBufferHandle {
    inner: Arc<std::sync::Mutex<RunInputBuffer>>,
}

impl RunInputBufferHandle {
    /// Create a new handle wrapping a fresh `RunInputBuffer`.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(RunInputBuffer::new())),
        }
    }

    /// Push an event unconditionally into the buffer.
    pub fn push(&self, event: ChatInputEvent) {
        match self.inner.lock() {
            Ok(mut guard) => guard.push(event),
            Err(poison) => poison.into_inner().push(event),
        }
    }

    /// Push an event; if the buffer is sealed and the event is a
    /// `UserMessage`, returns the event to the caller instead of
    /// silently buffering it.
    pub fn push_or_reject(&self, event: ChatInputEvent) -> Option<ChatInputEvent> {
        match self.inner.lock() {
            Ok(mut guard) => guard.push_or_reject(event),
            Err(poison) => poison.into_inner().push_or_reject(event),
        }
    }

    /// Whether the buffer has been sealed.
    pub fn is_sealed(&self) -> bool {
        match self.inner.lock() {
            Ok(guard) => guard.is_sealed(),
            Err(poison) => poison.into_inner().is_sealed(),
        }
    }

    /// Crate-private closure access to the inner [`RunInputBuffer`].
    /// The closure runs synchronously; never hold any returned reference
    /// across an `.await` point.
    pub(crate) fn with_lock<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut RunInputBuffer) -> R,
    {
        match self.inner.lock() {
            Ok(mut guard) => f(&mut guard),
            Err(poison) => f(&mut poison.into_inner()),
        }
    }
}

impl Default for RunInputBufferHandle {
    fn default() -> Self {
        Self::new()
    }
}

// ── #1248 TaskData 3: 装配输入拆分 ──

/// 长生命周期共享端口与工厂——会话级作用域，跨 Run 共享。
///
/// 只持跨 Run 稳定的能力：tool catalog/execution/binding、policy、
/// reflection history、task、hooks，以及后续 adapter factories。
/// **不持** per-Run 已绑定的 context/provider/interaction/memory ——
/// 这些属于 [`RunCapabilityBindings`]。
///
/// 由 Composition Root 创建一次，通过 [`RuntimeContextFactory`]
/// 注入每次 Run 装配。所有字段均为 `Arc` 共享，Clone 即浅拷贝。
#[derive(Clone)]
pub struct RuntimeServices {
    /// Tool BC 只读目录端口。
    pub tool_catalog: Arc<dyn ToolCatalogPort>,
    /// Tool BC 执行端口。
    pub tool_execution: Arc<dyn ToolExecutionPort>,
    /// Policy BC 出站端口。
    pub policy: Arc<dyn Policy>,
    /// Reflection 历史存储（会话级）。
    pub reflection_history: Arc<dyn ReflectionHistoryStore>,
    /// TaskData BC 低权限访问端口（会话级）。
    pub task: Arc<dyn TaskAccess>,
    /// Runtime Published State（会话级，跨 Run 复用）。
    pub(crate) published_state: crate::application::published_state::PublishedStateRegistry,
    /// System One 评分端口槽位（场景开关开启时由 composition 装配；全关为
    /// None，零成本）。session 级共享；两槽独立注入、NEVER 串槽复用。
    pub scoring_for_recall: Option<std::sync::Arc<dyn systemone::ScoringPort>>,
    /// skill match 场景槽位（ToolSearch 语义重排）。
    pub scoring_for_skill_match: Option<std::sync::Arc<dyn systemone::ScoringPort>>,
    /// 权限/风险预筛（#1836）：policy Allow 后的单向加严评审器。
    pub policy_triage: Option<std::sync::Arc<crate::application::tool::PolicyTriage>>,
    /// compact 模型解析器（#2142）：session 级共享，主 Run 的 manual/自动
    /// 压缩经它按轮解析 LLM 绑定；`None` = 未装配（isolated/测试装配），
    /// compact 请求 `llm: None` 走本地压缩。
    pub(crate) compact_model_resolver:
        Option<std::sync::Arc<crate::application::client::CompactModelResolver>>,
    /// Workflow 状态查询端口（#2088）：六工具开关开启时为 Some，供
    /// reminder source 读取 Active Workflow 的 id 与模式；关闭为 None。
    pub workflow_probe: Option<Arc<dyn workflow::WorkflowStateProbe>>,
    /// Workflow Session reset 端口（#2089）：`/clear` 时清空本 Session 的
    /// Workflow 可见性（索引 + 内存表；实体保留）。关闭为 None。
    pub workflow_reset: Option<Arc<dyn workflow::WorkflowSessionReset>>,
    /// Session 级 Workflow 上下文端口（#2160 D1 / Selecting）：Selecting gate 与
    /// 默认建图判定只依赖它。关闭为 None（gate 与建图全部短路）。
    pub workflow_session_context: Option<Arc<dyn workflow::WorkflowSessionContextPort>>,
    /// Workflow Tool 后端（#2160 D1）：默认建图走既有 `create` 写入口。
    /// 开关关闭时为 None。
    pub workflow_backend: Option<Arc<dyn workflow::WorkflowToolBackend>>,
    /// Sub run 存档上下文工厂（#2163 P2）：装配后 sub run 全程 canonical 落盘；
    /// `None` 时保持 in-memory（测试 / 未装配）。与 workflow 开关无关。
    pub sub_run_context_factory: Option<Arc<dyn context::SubRunContextFactoryPort>>,
    /// Hook BC 出站端口。
    pub hooks: Arc<dyn HookDispatcher>,
    /// Audit Usage 事实的非阻塞出站端口。
    pub usage_sink: Arc<dyn crate::ports::UsageSink>,
}
#[derive(Clone)]
pub struct RunCapabilityBindings {
    pub model: ModelBindings,
    pub io: IoBindings,
    pub lifecycle: LifecycleBindings,
    pub skill_load_session_id: String,
}

#[derive(Clone)]
pub struct ModelBindings {
    pub context: ContextPorts,
    pub provider: Arc<ProviderBindingData>,
    pub interaction: Arc<dyn InteractionPort>,
    pub memory: Arc<dyn MemoryPort>,
    pub config: RunConfigSnapshot,
    pub reasoning: Arc<Mutex<crate::application::run::session_reasoning::SessionReasoningControl>>,
    pub tool_catalog: Option<Arc<dyn ToolCatalogPort>>,
}

#[derive(Clone)]
pub struct IoBindings {
    pub event_sink: ChatEventSinkHandle,
    pub input: RunInputBufferHandle,
}

#[derive(Clone)]
pub struct LifecycleBindings {
    pub cancel: RunCancellationScope,
    pub usage: RunUsageTracker,
}

///
/// 所有字段私有，仅暴露 accessor——消费方拿不到具体 Port 实现，
/// 无法绕过端口边界。
///
/// 装配规则由 `RunSpec` 驱动，Composition Root 提供具体 Port 实例。
/// 详见 `06-ports-and-adapters.md` §3。
///
/// #1385 变更：
/// - 移除 `WorkspacePort`（无生产实现，过期端口）。
/// - `task` 从旧空壳 `TaskPort` 校正为生产已使用的 `TaskAccess`。
/// - `provider` 收敛为 `ProviderBindingData`（含 port + model 约束）。
/// - 新增 `InteractionBridge` 与 `ReflectionHistoryStore`。
/// - 不含 `MainSessionWiring`、`Workspace`、`SessionQueryPort`、`ConfigReader`/`ConfigWriter`。
///
/// ## Clone & cancellation
///
/// [`Clone`] on [`RuntimeContext`] shares all `Arc<dyn Trait>` port fields
/// and the [`RunCancellationScope`] (which delegates to [`CancellationToken::clone()`] —
/// Arc-based sharing).  A cloned [`RuntimeContext`] therefore shares the
/// same cancellation token as the original: cancelling one cancels both.
/// For sub-run isolation where parent→child propagation is desired without
/// child→parent backflow, use [`RunCancellationScope::child_scope()`] via
/// [`derive_sub_run`].
#[derive(Clone)]
pub struct RuntimeContext {
    context: ContextPorts,
    provider: Arc<ProviderBindingData>,
    tool_catalog: Arc<dyn ToolCatalogPort>,
    tool_execution: Arc<dyn ToolExecutionPort>,
    policy: Arc<dyn Policy>,
    interaction: Arc<dyn InteractionPort>,
    memory: Arc<dyn MemoryPort>,
    reflection_history: Arc<dyn ReflectionHistoryStore>,
    task: Arc<dyn TaskAccess>,
    hooks: Arc<dyn HookDispatcher>,
    usage_sink: Arc<dyn crate::ports::UsageSink>,
    skill_load_state: Arc<dyn tools::published::skill::SkillLoadStatePort>,
    skill_load_session_id: String,
    reasoning: Arc<Mutex<crate::application::run::session_reasoning::SessionReasoningControl>>,
    config: RunConfigSnapshot,
    cancel: RunCancellationScope,
    /// 事件输出 sink。
    event_sink: ChatEventSinkHandle,
    /// per-Run token 用量追踪。
    usage: RunUsageTracker,
    /// per-Run 输入缓冲 handle（推入侧）。
    input: RunInputBufferHandle,
    /// per-Run Activity 观察注册表唯一 owner。
    activities: Arc<ActivityCoordinator>,
    /// SDK-facing full-state delivery registry；不拥有业务决策。
    published_state: crate::application::published_state::PublishedStateRegistry,
    /// Optional session lease held for the full Run lifetime.
    session_lease: Option<Arc<crate::OwnedSessionSharedPermit>>,
    /// System One 评分端口（session 级，来自 RuntimeServices，双槽独立）。
    scoring_for_recall: Option<Arc<dyn systemone::ScoringPort>>,
    /// skill match 场景槽位（session 级，来自 RuntimeServices）。
    scoring_for_skill_match: Option<Arc<dyn systemone::ScoringPort>>,
    /// 权限/风险预筛（#1836，session 级，来自 RuntimeServices）。
    policy_triage: Option<Arc<crate::application::tool::PolicyTriage>>,
    /// compact 模型解析器（#2142，session 级，来自 RuntimeServices）：
    /// 主 Run compact 的 LLM 绑定唯一解析入口。
    compact_model_resolver: Option<Arc<crate::application::client::CompactModelResolver>>,
    /// per-message 记忆召回 source 槽：run_launch 装配 pipeline 时一次性写入
    ///（recall 依赖 per-Run memory binding，Run 启动前不可得）。
    memory_recall: Arc<
        std::sync::OnceLock<
            Arc<
                crate::application::loop_engine::chat::reminder_sources::MemoryRecallReminderSource,
            >,
        >,
    >,
    /// Workflow 状态查询端口（#2088）：开关开启且装配后可用，供 reminder
    /// source 读取 Active Workflow 的 id 与模式；关闭时为 None（不注入）。
    workflow_probe: Option<Arc<dyn workflow::WorkflowStateProbe>>,
    /// Session 级 Workflow 上下文端口（#2160 D1 / Selecting；未装配为 None）。
    workflow_session_context: Option<Arc<dyn workflow::WorkflowSessionContextPort>>,
    /// Workflow Tool 后端（#2160 D1；未装配为 None）。
    workflow_backend: Option<Arc<dyn workflow::WorkflowToolBackend>>,
}

/// Token that gates [`RuntimeContext::new`] — only [`RuntimeContextFactory`]
/// can construct one, preventing sibling modules from bypassing the factory.
pub struct RuntimeContextAssemblyToken(());

impl RuntimeContextAssemblyToken {
    /// Construct the token used by the factory's production assembly path.
    pub(crate) fn new() -> Self {
        Self(())
    }
}

impl RuntimeContext {
    /// 仅 [`RuntimeContextFactory`](super::context_factory::RuntimeContextFactory)
    /// 可构造；外部通过 factory 装配。`_token` 由 factory 内部提供，
    /// 阻止 sibling 模块直接调用此构造函数。
    pub(super) fn new(
        services: RuntimeServices,
        bindings: impl Into<RunCapabilityBindings>,
        skill_load_state: Arc<dyn tools::published::skill::SkillLoadStatePort>,
        activities: Arc<ActivityCoordinator>,
        _token: RuntimeContextAssemblyToken,
    ) -> Self {
        let bindings = bindings.into();
        Self {
            context: bindings.model.context,
            provider: bindings.model.provider,
            tool_catalog: services.tool_catalog,
            tool_execution: services.tool_execution,
            policy: services.policy,
            interaction: bindings.model.interaction,
            memory: bindings.model.memory,
            reflection_history: services.reflection_history,
            task: services.task,
            hooks: services.hooks,
            usage_sink: services.usage_sink,
            skill_load_state,
            skill_load_session_id: bindings.skill_load_session_id,
            reasoning: bindings.model.reasoning,
            config: bindings.model.config,
            cancel: bindings.lifecycle.cancel,
            event_sink: bindings.io.event_sink,
            usage: bindings.lifecycle.usage,
            input: bindings.io.input,
            activities,
            published_state: services.published_state.clone(),
            session_lease: None,
            scoring_for_recall: services.scoring_for_recall.clone(),
            scoring_for_skill_match: services.scoring_for_skill_match.clone(),
            policy_triage: services.policy_triage.clone(),
            compact_model_resolver: services.compact_model_resolver.clone(),
            memory_recall: Arc::new(std::sync::OnceLock::new()),
            workflow_probe: services.workflow_probe.clone(),
            workflow_session_context: services.workflow_session_context.clone(),
            workflow_backend: services.workflow_backend.clone(),
        }
    }

    pub(super) fn hold_session_lease(mut self, lease: crate::OwnedSessionSharedPermit) -> Self {
        self.session_lease = Some(Arc::new(lease));
        self
    }

    // ── Arc clone accessor（RunLoop adapter 需要共享 ownership） ──

    /// Context Management BC 语义端口聚合。
    pub fn context(&self) -> &ContextPorts {
        &self.context
    }
    /// Provider 绑定，`Arc` clone。
    pub fn provider(&self) -> Arc<ProviderBindingData> {
        self.provider.clone()
    }
    /// Tool 目录端口（生产 `tools::ToolCatalogPort`），`Arc` clone。
    pub fn tool_catalog(&self) -> Arc<dyn ToolCatalogPort> {
        self.tool_catalog.clone()
    }
    /// Tool 执行端口（生产 `tools::published::execution::ToolExecutionPort`），`Arc` clone。
    pub fn tool_execution(&self) -> Arc<dyn ToolExecutionPort> {
        self.tool_execution.clone()
    }
    /// Policy 端口，`Arc` clone。
    pub fn policy(&self) -> Arc<dyn Policy> {
        self.policy.clone()
    }
    /// 交互桥，`Arc` clone。
    pub fn interaction(&self) -> Arc<dyn InteractionPort> {
        self.interaction.clone()
    }
    /// Memory 端口，`Arc` clone。
    pub fn memory(&self) -> Arc<dyn MemoryPort> {
        self.memory.clone()
    }
    /// memory recall 场景评分槽位（per-message 记忆召回 reminder 消费）。
    pub(crate) fn scoring_for_recall(&self) -> Option<Arc<dyn systemone::ScoringPort>> {
        self.scoring_for_recall.clone()
    }
    /// skill match 场景评分槽位（ToolSearch 语义重排消费）。
    pub(crate) fn scoring_for_skill_match(&self) -> Option<Arc<dyn systemone::ScoringPort>> {
        self.scoring_for_skill_match.clone()
    }
    /// 权限/风险预筛（#1836）：policy Allow 后单向加严；开关关闭为 None。
    pub(crate) fn policy_triage(&self) -> Option<Arc<crate::application::tool::PolicyTriage>> {
        self.policy_triage.clone()
    }

    /// compact 模型解析器（#2142）：主 Run compact 携带；isolated/子代理装配
    /// 为 `None`（走本地压缩）。`Arc` clone。
    pub(crate) fn compact_model_resolver(
        &self,
    ) -> Option<Arc<crate::application::client::CompactModelResolver>> {
        self.compact_model_resolver.clone()
    }

    /// per-message 记忆召回 source 槽（run_launch 一次性装配）。
    pub(crate) fn memory_recall_slot(
        &self,
    ) -> Arc<
        std::sync::OnceLock<
            Arc<
                crate::application::loop_engine::chat::reminder_sources::MemoryRecallReminderSource,
            >,
        >,
    > {
        self.memory_recall.clone()
    }

    /// Workflow 状态查询端口（#2088；未装配为 None）。
    pub(crate) fn workflow_probe(&self) -> Option<Arc<dyn workflow::WorkflowStateProbe>> {
        self.workflow_probe.clone()
    }

    /// Session 级 Workflow 上下文端口（#2160；未装配为 None）。
    pub(crate) fn workflow_session_context(
        &self,
    ) -> Option<Arc<dyn workflow::WorkflowSessionContextPort>> {
        self.workflow_session_context.clone()
    }

    /// Workflow Tool 后端（#2160 D1 默认建图；未装配为 None）。
    pub(crate) fn workflow_backend(&self) -> Option<Arc<dyn workflow::WorkflowToolBackend>> {
        self.workflow_backend.clone()
    }

    /// 已装配的记忆召回 source（未装配为 None）。
    pub(crate) fn memory_recall(
        &self,
    ) -> Option<
        Arc<crate::application::loop_engine::chat::reminder_sources::MemoryRecallReminderSource>,
    > {
        self.memory_recall.get().cloned()
    }
    /// Reflection 历史存储，`Arc` clone。
    pub fn reflection_history(&self) -> Arc<dyn ReflectionHistoryStore> {
        self.reflection_history.clone()
    }
    /// TaskData 访问端口，`Arc` clone。
    pub fn task(&self) -> Arc<dyn TaskAccess> {
        self.task.clone()
    }
    /// Hook 端口，`Arc` clone。
    pub fn hooks(&self) -> Arc<dyn HookDispatcher> {
        self.hooks.clone()
    }
    /// Audit Usage 事实的非阻塞出站端口，`Arc` clone。
    pub fn usage_sink(&self) -> Arc<dyn crate::ports::UsageSink> {
        self.usage_sink.clone()
    }
    /// Skill 加载状态端口，Sub-run 继承父级的 Context-owned durable backing。
    pub fn skill_load_state(&self) -> Arc<dyn tools::published::skill::SkillLoadStatePort> {
        self.skill_load_state.clone()
    }
    /// Skill 状态所属的 Main Session identity。
    pub fn skill_load_session_id(&self) -> &str {
        &self.skill_load_session_id
    }
    /// 当前 Main Session identity；Sub Run 继承父 Main 的同一 id。
    ///
    /// hook dispatch 等会话级集成经此获得可 resume 的 Main Session id，
    /// **NEVER** 使用 Sub Run 的 isolated session id 替代。
    pub fn main_session_id(&self) -> &str {
        &self.skill_load_session_id
    }
    /// Reasoning 端口，`Arc` clone。
    pub(crate) fn reasoning(
        &self,
    ) -> Arc<Mutex<crate::application::run::session_reasoning::SessionReasoningControl>> {
        self.reasoning.clone()
    } // ── 借用 accessor（Clone 类型） ──

    /// Run 级配置快照。
    pub fn config(&self) -> &RunConfigSnapshot {
        &self.config
    }
    /// per-Run ActivityCoordinator，只读共享引用。
    pub(crate) fn published_state(
        &self,
    ) -> crate::application::published_state::PublishedStateRegistry {
        self.published_state.clone()
    }

    pub(crate) fn activities(&self) -> &Arc<ActivityCoordinator> {
        &self.activities
    }
    /// per-Run 取消作用域。
    pub fn cancel(&self) -> &RunCancellationScope {
        &self.cancel
    }

    // ── Reference accessors (#1385): zero-clone borrow for loop adapter borrow sites ──

    /// Provider binding reference.
    pub fn provider_ref(&self) -> &Arc<ProviderBindingData> {
        &self.provider
    }
    /// Tool catalog port reference.
    pub fn tool_catalog_ref(&self) -> &Arc<dyn ToolCatalogPort> {
        &self.tool_catalog
    }
    /// Tool execution port reference.
    pub fn tool_execution_ref(&self) -> &Arc<dyn ToolExecutionPort> {
        &self.tool_execution
    }
    /// Policy port reference.
    pub fn policy_ref(&self) -> &Arc<dyn Policy> {
        &self.policy
    }
    /// Interaction port reference.
    pub fn interaction_ref(&self) -> &Arc<dyn InteractionPort> {
        &self.interaction
    }
    /// Memory port reference.
    pub fn memory_ref(&self) -> &Arc<dyn MemoryPort> {
        &self.memory
    }
    /// Reflection history store reference.
    pub fn reflection_history_ref(&self) -> &Arc<dyn ReflectionHistoryStore> {
        &self.reflection_history
    }
    /// TaskData access reference.
    pub fn task_ref(&self) -> &Arc<dyn TaskAccess> {
        &self.task
    }
    /// Hook port reference.
    pub fn hooks_ref(&self) -> &Arc<dyn HookDispatcher> {
        &self.hooks
    }
    /// Reasoning port reference.
    pub(crate) fn reasoning_ref(
        &self,
    ) -> &Arc<Mutex<crate::application::run::session_reasoning::SessionReasoningControl>> {
        &self.reasoning
    }
    /// Run config snapshot reference.
    pub fn config_ref(&self) -> &RunConfigSnapshot {
        &self.config
    }

    // ── I/O seam accessors (#1385 TaskData 11) ──

    /// 事件输出 sink，`Clone`。
    pub fn event_sink(&self) -> ChatEventSinkHandle {
        self.event_sink.clone()
    }
    /// per-Run token 用量追踪，`Clone`。
    pub fn usage(&self) -> RunUsageTracker {
        self.usage.clone()
    }
    /// per-Run 输入缓冲 handle，`Clone`。
    pub fn input(&self) -> RunInputBufferHandle {
        self.input.clone()
    }
}

// ── Parent-Run context source for sub-agent derivation ──

/// A single-source-of-truth snapshot of the parent Run that is available
/// to sub-agent derivation.  Carries both the parent [`RunSpec`] and
/// [`RuntimeContext`] so that [`derive_sub_run`] never needs a hard-coded
/// fallback.
#[derive(Clone)]
pub struct ParentRunFrame {
    pub run_id: crate::domain::agent_run::RunId,
    pub spec: RunSpec,
    pub context: Arc<RuntimeContext>,
}

/// RAII guard that clears the parent frame on drop — but ONLY if the
/// generation at install time still matches the source.  This prevents a
/// stale guard (from a cancelled/crashed run) from clearing a fresh frame
/// installed by a new Main Run.
///
/// #1385 TaskData 7: Single session has only one Main frame at a time (Agent tool
/// is non-recursive), so no stack is needed.  The Main loop holds the guard.
///
/// ## Poison resilience
///
/// If the underlying `RwLock` has been poisoned (e.g. a prior panic while
/// holding the write lock), [`Drop`] recovers the inner data via
/// [`PoisonError::into_inner`] rather than panicking.  A panic during
/// [`Drop`] would cause a double-panic / process abort, which is
/// unacceptable for a cleanup guard.
pub struct ParentRunFrameGuard {
    source: ParentRunContextSource,
    generation: u64,
}

impl Drop for ParentRunFrameGuard {
    fn drop(&mut self) {
        // Poison recovery: use into_inner() to get the guard even if the
        // lock is poisoned.  Never panic in Drop — a second panic is an abort.
        let mut inner = match self.source.inner.write() {
            Ok(guard) => guard,
            Err(poison) => poison.into_inner(),
        };
        if inner.generation == self.generation {
            inner.frame = None;
        }
    }
}

/// Per-source state: generation counter + optional parent frame.
#[derive(Default)]
struct ParentRunContextSourceInner {
    /// Monotonic generation counter (wrapping, never 0).
    generation: u64,
    frame: Option<Arc<ParentRunFrame>>,
}

/// Injectable shared cell that carries the current Main Run's [`ParentRunFrame`]
/// to the sub-agent runner for use by [`derive_sub_run`].
///
/// Written by the Main Run loop before tool execution via [`install`]; read by
/// each sub-agent run via [`get`].  The returned [`ParentRunFrameGuard`] RAII
/// guard clears the frame on drop — no manual `clear()` needed.
///
/// #1385 TaskData 7: Each source carries its own generation counter (no global
/// static).  GenerationData wraps on overflow but never hits 0, preventing
/// stale-guard / fresh-frame collisions.
///
/// ## Lock choice
///
/// Uses `std::sync::RwLock` (not `tokio::sync::RwLock`).  All critical
/// sections are short (pointer swaps + counter bumps), never cross `.await`,
/// and must be callable from both sync and async contexts.  `tokio::sync`
/// guards would also make [`Drop`] impossible — you cannot `.await` in
/// [`Drop`].
///
/// ## Poison strategy
///
/// All three access points ([`install`], [`get`], [`ParentRunFrameGuard::drop`])
/// use [`PoisonError::into_inner`] to recover the inner data when the lock is
/// poisoned, instead of panicking.  This keeps the source usable after a
/// panic — a permanent poison would make the sub-agent path unavailable for
/// the remainder of the session.
#[derive(Clone, Default)]
pub struct ParentRunContextSource {
    inner: Arc<std::sync::RwLock<ParentRunContextSourceInner>>,
}

impl ParentRunContextSource {
    pub fn new() -> Self {
        Self::default()
    }

    /// Install the parent frame for the duration of the current Main Run.
    /// Returns an RAII guard that clears only its own generation on drop.
    ///
    /// Each call bumps the per-source generation counter (wrapping, never 0),
    /// so a stale guard from a cancelled/panicked run will never clear a
    /// fresh frame.
    ///
    /// Recovers from a poisoned lock rather than panicking.
    pub fn install(&self, frame: Arc<ParentRunFrame>) -> ParentRunFrameGuard {
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poison) => poison.into_inner(),
        };
        inner.generation = inner.generation.checked_add(1).unwrap_or(1);
        inner.frame = Some(frame);
        ParentRunFrameGuard {
            source: self.clone(),
            generation: inner.generation,
        }
    }

    /// Test-only fault injection used by the poison-recovery unit tests.
    #[cfg(test)]
    pub(crate) fn poison_for_test(&self) {
        let inner = self.inner.clone();
        let handle = std::thread::spawn(move || {
            let _guard = inner.write().unwrap();
            panic!("deliberate poison");
        });
        assert!(handle.join().is_err());
    }

    /// Read the current parent frame (if set).  Sub-agent derivation MUST
    /// fail closed when this returns `None` — no fallback to `RunSpec::main()`.
    ///
    /// Recovers from a poisoned lock rather than panicking.
    pub fn get(&self) -> Option<Arc<ParentRunFrame>> {
        match self.inner.read() {
            Ok(guard) => guard.frame.clone(),
            Err(poison) => poison.into_inner().frame.clone(),
        }
    }
}
