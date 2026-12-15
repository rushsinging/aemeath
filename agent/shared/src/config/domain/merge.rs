//! Priority-chain merge strategy for config patches.
//!
//! Overlays sparse `ConfigPatch` layers onto a full `Config`, producing a
//! merged result.  Pure domain logic — no I/O.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{
    audit::AuditConfig,
    context::ContextConfig,
    harness::HarnessConfig,
    hooks::HooksConfig,
    legacy::{ApiConfig, ModelConfig},
    logging::{LoggingConfig, SubAgentLogConfig},
    memory::{MemoryConfig, ReflectionConfig},
    models::{ModelsConfig, ProviderModelsConfig},
    permissions::{PermissionConfig, PermissionModeConfig},
    runtime::RuntimeConfig,
    skills::SkillsConfig,
    storage::StorageConfig,
    tools::{
        AgentInstanceConfig, AgentRoleDefinition, AgentsConfig, ToolResultConfig, ToolsConfig,
    },
    ui::{
        ElementSpacingOverride, MarkdownSpacingMode, MarkdownSpacingOverrides, TaskLifecycleConfig,
        TaskListConfig, UiConfig,
    },
    Config, GuidanceConfig, GuidanceReloadPolicy,
};
use std::{collections::HashMap, path::PathBuf};

// ---------------------------------------------------------------------------
// Patch structs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ConfigPatch {
    /// 语言偏好（`"en"` / `"zh"`）：决定面向 LLM 的 guidance 与用户可见 i18n 文案。
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub api: Option<ApiConfigPatch>,
    #[serde(default)]
    pub model: Option<ModelConfigPatch>,
    #[serde(default)]
    pub models: Option<ModelsConfigPatch>,
    #[serde(default)]
    pub context: Option<ContextConfigPatch>,
    #[serde(default)]
    pub tools: Option<ToolsConfigPatch>,
    #[serde(default)]
    pub agents: Option<AgentsConfigPatch>,
    #[serde(default)]
    pub ui: Option<UiConfigPatch>,
    #[serde(default)]
    pub permissions: Option<PermissionConfigPatch>,
    #[serde(default)]
    pub skills: Option<SkillsConfigPatch>,
    #[serde(default)]
    pub audit: Option<AuditConfigPatch>,
    #[serde(default)]
    pub cleanup: Option<crate::config::cleanup::CleanupConfig>,
    #[serde(default)]
    pub storage: Option<StorageConfigPatch>,
    #[serde(default)]
    pub scoring: Option<ScoringConfigPatch>,
    pub workflow: Option<WorkflowConfigPatch>,
    #[serde(default)]
    pub hooks: Option<HooksConfig>,
    #[serde(default)]
    pub memory: Option<MemoryConfigPatch>,
    #[serde(default)]
    pub harness: Option<HarnessConfigPatch>,
    #[serde(default)]
    pub logging: Option<LoggingConfigPatch>,
    #[serde(default)]
    pub guidance: Option<GuidanceConfigPatch>,
    #[serde(default)]
    pub runtime: Option<RuntimeConfigPatch>,
}

impl ConfigPatch {
    /// Create a patch that only overrides the hooks section.
    pub fn with_hooks(hooks: HooksConfig) -> Self {
        Self {
            hooks: Some(hooks),
            ..Default::default()
        }
    }

    /// Returns true if no field is set (all None).
    pub fn is_empty(&self) -> bool {
        self.language.is_none()
            && self.api.is_none()
            && self.model.is_none()
            && self.models.is_none()
            && self.context.is_none()
            && self.tools.is_none()
            && self.agents.is_none()
            && self.ui.is_none()
            && self.permissions.is_none()
            && self.skills.is_none()
            && self.audit.is_none()
            && self.cleanup.is_none()
            && self.storage.is_none()
            && self.scoring.is_none()
            && self.workflow.is_none()
            && self.memory.is_none()
            && self.harness.is_none()
            && self.logging.is_none()
            && self.guidance.is_none()
            && self.hooks.is_none()
            && self.runtime.is_none()
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ApiConfigPatch {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub timeout: Option<u64>,
    #[serde(default)]
    pub retries: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ModelConfigPatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub context_size: Option<usize>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub top_k: Option<u32>,
    #[serde(default)]
    pub top_p: Option<f32>,
    #[serde(default)]
    pub stop_sequences: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ModelsConfigPatch {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub providers: Option<HashMap<String, ProviderModelsConfig>>,
    #[serde(default)]
    pub provider_api_keys: Option<HashMap<String, String>>,
    #[serde(default)]
    pub fallback_api_key: Option<String>,
    #[serde(default)]
    pub guidance: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContextConfigPatch {
    #[serde(default)]
    pub snip_enabled: Option<bool>,
    #[serde(default)]
    pub microcompact_enabled: Option<bool>,
    #[serde(default)]
    pub auto_compact_failure_limit: Option<u8>,
    /// 覆盖 auto-compact 触发阈值比例；未指定保留现值。
    /// 存储原值，读取经 `ConfigSnapshot::auto_compact_threshold_ratio` 归一化。
    #[serde(default, alias = "autoCompactThresholdRatio")]
    pub auto_compact_threshold_ratio: Option<f64>,
    /// `Some("")`（或纯空白）表示清除已配置的 compact 模型。
    #[serde(default, alias = "compactModel")]
    pub compact_model: Option<String>,
    #[serde(default, alias = "compactReasoning")]
    pub compact_reasoning: Option<String>,
    #[serde(default, alias = "compactMaxOutputTokens")]
    pub compact_max_output_tokens: Option<u32>,
    #[serde(default, alias = "compactConcurrency")]
    pub compact_concurrency: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ToolsConfigPatch {
    #[serde(default)]
    pub enabled: Option<Vec<String>>,
    #[serde(default)]
    pub disabled: Option<Vec<String>>,
    #[serde(default)]
    pub settings: Option<HashMap<String, Value>>,
    #[serde(default, alias = "maxConcurrency")]
    pub max_concurrency: Option<usize>,
    #[serde(default)]
    pub tool_result: Option<ToolResultConfigPatch>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ToolResultConfigPatch {
    #[serde(default)]
    pub threshold_chars: Option<usize>,
    #[serde(default)]
    pub preview_head_chars: Option<usize>,
    #[serde(default)]
    pub preview_tail_chars: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct AgentsConfigPatch {
    #[serde(default, alias = "maxConcurrency")]
    pub max_concurrency: Option<usize>,
    #[serde(default)]
    pub roles: Option<HashMap<String, AgentRoleDefinition>>,
    #[serde(default)]
    pub names: Option<HashMap<String, AgentInstanceConfig>>,
    #[serde(default, alias = "defaultModel")]
    pub default_model: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UiConfigPatch {
    #[serde(default)]
    pub markdown: Option<bool>,
    #[serde(default)]
    pub syntax_highlight: Option<bool>,
    #[serde(default)]
    pub progress: Option<bool>,
    #[serde(default)]
    pub color: Option<bool>,
    #[serde(default)]
    pub verbose: Option<bool>,
    #[serde(default)]
    pub tui: Option<bool>,
    #[serde(default)]
    pub markdown_spacing: Option<MarkdownSpacingMode>,
    #[serde(default)]
    pub markdown_spacing_overrides: Option<MarkdownSpacingOverridesPatch>,
    #[serde(default)]
    pub task_list: Option<TaskListConfigPatch>,
    #[serde(default)]
    pub task_lifecycle: Option<TaskLifecycleConfigPatch>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ElementSpacingOverridePatch {
    #[serde(default)]
    pub before: Option<crate::config::ui::SpacingLines>,
    #[serde(default)]
    pub after: Option<crate::config::ui::SpacingLines>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MarkdownSpacingOverridesPatch {
    #[serde(default)]
    pub paragraph: Option<ElementSpacingOverridePatch>,
    #[serde(default)]
    pub heading: Option<ElementSpacingOverridePatch>,
    #[serde(default)]
    pub list: Option<ElementSpacingOverridePatch>,
    #[serde(default)]
    pub code_block: Option<ElementSpacingOverridePatch>,
    #[serde(default)]
    pub table: Option<ElementSpacingOverridePatch>,
    #[serde(default)]
    pub blockquote: Option<ElementSpacingOverridePatch>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TaskListConfigPatch {
    #[serde(default)]
    pub max_lines: Option<usize>,
    #[serde(default)]
    pub fold_hint_format: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TaskLifecycleConfigPatch {
    #[serde(default)]
    pub auto_clear_completed_on_new_turn: Option<bool>,
    #[serde(default)]
    pub interrupt_prompt_enabled: Option<bool>,
    #[serde(default)]
    pub interrupt_default_action: Option<String>,
    #[serde(default)]
    pub stale_remind_after_run_steps: Option<usize>,
    #[serde(default)]
    pub stale_remind_repeat_interval: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PermissionConfigPatch {
    #[serde(default)]
    pub mode: Option<PermissionModeConfig>,
    #[serde(default)]
    pub auto_approve: Option<Vec<String>>,
    #[serde(default)]
    pub deny: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SkillsConfigPatch {
    #[serde(default)]
    pub dirs: Option<Vec<PathBuf>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct AuditConfigPatch {
    #[serde(default)]
    pub usage_queue_capacity: Option<usize>,
    #[serde(default)]
    pub usage_shutdown_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct StorageConfigPatch {
    #[serde(default)]
    pub sessions_dir: Option<PathBuf>,
    #[serde(default)]
    pub worktrees_dir: Option<PathBuf>,
    #[serde(default)]
    pub persist_sessions: Option<bool>,
    #[serde(default)]
    pub max_sessions: Option<usize>,
    #[serde(default)]
    pub history: Option<bool>,
    #[serde(default)]
    pub history_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct HarnessConfigPatch {
    #[serde(default)]
    pub rsi: Option<RsiConfigPatch>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RsiConfigPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub interval_secs: Option<u64>,
    #[serde(default)]
    pub chunk_max_components: Option<usize>,
    #[serde(default)]
    pub evidence_initial_window_days: Option<u64>,
    #[serde(default, alias = "evidence_max_sessions_per_cycle")]
    pub evidence_max_runs_per_cycle: Option<usize>,
    #[serde(default, alias = "evidence_block_sessions")]
    pub evidence_block_runs: Option<usize>,
    #[serde(default)]
    pub execution_mode: Option<crate::config::RsiExecutionMode>,
    #[serde(default)]
    pub reasoning: Option<crate::reasoning::ReasoningLevel>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct MemoryConfigPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub max_entries: Option<usize>,
    #[serde(default)]
    pub similarity_threshold: Option<f64>,
    /// #1777：条数上限已随比例化移除；patch 侧保留该键以容忍旧配置
    /// （解析后忽略，不产生任何效果）。
    #[serde(default)]
    pub inject_count: Option<usize>,
    #[serde(default)]
    pub inject_token_budget: Option<usize>,
    /// 事件流 / reflection-history 日切 segment 保留天数（`0` = 禁用 GC）。
    #[serde(default)]
    pub event_retention_days: Option<u32>,
    /// #2007：全局默认 TTL（秒）覆盖；`0` = 禁用。
    #[serde(default)]
    pub default_ttl_secs: Option<u64>,
    #[serde(default)]
    pub reflection: Option<ReflectionConfigPatch>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ReflectionConfigPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub interval_runs: Option<usize>,
    #[serde(default)]
    pub auto_apply_suggestions: Option<bool>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub clear_model: bool,
    /// 反思专用推理深度覆盖；缺省保留低层配置。
    #[serde(default)]
    pub reasoning: Option<crate::reasoning::ReasoningLevel>,
    /// 反思专用单次输出预算覆盖；缺省保留低层配置。
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// 反思执行超时（秒）覆盖。
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Reflect 收敛目标 active 条数覆盖。
    #[serde(default)]
    pub target_active_entries: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct LoggingConfigPatch {
    #[serde(default, alias = "default_level")]
    pub level: Option<String>,
    #[serde(default)]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    pub max_backups: Option<usize>,
    #[serde(default)]
    pub retention_days: Option<u64>,
    #[serde(default)]
    pub sub_agent_log: Option<SubAgentLogConfigPatch>,
    #[serde(default)]
    pub logs_dir: Option<String>,
    #[serde(default)]
    pub role_logs_enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SubAgentLogConfigPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub include_request_payload: Option<bool>,
    #[serde(default)]
    pub max_payload_bytes: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct GuidanceConfigPatch {
    #[serde(default)]
    pub reload_policy: Option<String>,
}

// ---------------------------------------------------------------------------
// Top-level apply
// ---------------------------------------------------------------------------

/// Apply a sparse config patch onto a full `Config`.
///
/// Only fields explicitly present in `patch` overwrite the corresponding
/// `base` values; missing fields keep the base values.
pub fn apply_patch(mut base: Config, patch: ConfigPatch) -> Config {
    if let Some(language) = patch.language {
        base.language = language;
    }
    if let Some(api) = patch.api {
        base.api = apply_api_patch(base.api, api);
    }
    if let Some(model) = patch.model {
        base.model = apply_model_patch(base.model, model);
    }
    if let Some(models) = patch.models {
        base.models = apply_models_patch(base.models, models);
    }
    if let Some(context) = patch.context {
        base.context = apply_context_patch(base.context, context);
    }
    if let Some(tools) = patch.tools {
        base.tools = apply_tools_patch(base.tools, tools);
    }
    if let Some(agents) = patch.agents {
        base.agents = apply_agents_patch(base.agents, agents);
    }
    if let Some(ui) = patch.ui {
        base.ui = apply_ui_patch(base.ui, ui);
    }
    if let Some(permissions) = patch.permissions {
        base.permissions = apply_permission_patch(base.permissions, permissions);
    }
    if let Some(skills) = patch.skills {
        base.skills = apply_skills_patch(base.skills, skills);
    }
    if let Some(audit) = patch.audit {
        base.audit = apply_audit_patch(base.audit, audit);
    }
    if let Some(cleanup) = patch.cleanup {
        base.cleanup = cleanup;
    }
    if let Some(storage) = patch.storage {
        base.storage = apply_storage_patch(base.storage, storage);
    }
    if let Some(scoring) = patch.scoring {
        base.scoring = apply_scoring_patch(base.scoring, scoring);
    }
    if let Some(workflow) = patch.workflow {
        if let Some(enabled) = workflow.enabled {
            base.workflow.enabled = enabled;
        }
    }
    if let Some(hooks) = patch.hooks {
        base.hooks = merge_hooks(base.hooks, hooks);
    }
    if let Some(memory) = patch.memory {
        base.memory = apply_memory_patch(base.memory, memory);
    }
    if let Some(harness) = patch.harness {
        base.harness = apply_harness_patch(base.harness, harness);
    }
    if let Some(logging) = patch.logging {
        base.logging = apply_logging_patch(base.logging, logging);
    }
    if let Some(guidance) = patch.guidance {
        base.guidance = apply_guidance_patch(base.guidance, guidance);
    }
    if let Some(runtime) = patch.runtime {
        base.runtime = apply_runtime_patch(base.runtime, runtime);
    }
    base
}

// ---------------------------------------------------------------------------
// Section-level helpers
// ---------------------------------------------------------------------------

pub(crate) fn apply_runtime_patch(
    mut base: RuntimeConfig,
    patch: RuntimeConfigPatch,
) -> RuntimeConfig {
    if let Some(secs) = patch.tool_background_threshold_secs {
        base.tool_background_threshold_secs = secs;
    }
    base
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RuntimeConfigPatch {
    #[serde(default, alias = "toolBackgroundThresholdSecs")]
    pub tool_background_threshold_secs: Option<u64>,
}

pub(crate) fn apply_api_patch(mut base: ApiConfig, patch: ApiConfigPatch) -> ApiConfig {
    if let Some(v) = patch.provider {
        base.provider = Some(v);
    }
    if let Some(v) = patch.key {
        base.key = Some(v);
    }
    if let Some(v) = patch.base_url {
        base.base_url = Some(v);
    }
    if let Some(v) = patch.user_agent {
        base.user_agent = v;
    }
    if let Some(v) = patch.timeout {
        base.timeout = v;
    }
    if let Some(v) = patch.retries {
        base.retries = v;
    }
    base
}

pub(crate) fn apply_model_patch(mut base: ModelConfig, patch: ModelConfigPatch) -> ModelConfig {
    if let Some(v) = patch.name {
        base.name = v;
    }
    if let Some(v) = patch.max_tokens {
        base.max_tokens = v;
    }
    if let Some(v) = patch.context_size {
        base.context_size = v;
    }
    if let Some(v) = patch.temperature {
        base.temperature = Some(v);
    }
    if let Some(v) = patch.top_k {
        base.top_k = Some(v);
    }
    if let Some(v) = patch.top_p {
        base.top_p = Some(v);
    }
    if let Some(v) = patch.stop_sequences {
        base.stop_sequences = v;
    }
    base
}

pub(crate) fn apply_models_patch(mut base: ModelsConfig, patch: ModelsConfigPatch) -> ModelsConfig {
    if let Some(v) = patch.mode {
        base.mode = v;
    }
    if let Some(v) = patch.default {
        base.default = v;
    }
    if let Some(providers) = patch.providers {
        for (k, v) in providers {
            base.providers.insert(k, v);
        }
    }
    if let Some(key) = patch.fallback_api_key {
        for provider in base.providers.values_mut() {
            provider.api_key = key.clone();
        }
    }
    if let Some(keys) = patch.provider_api_keys {
        for (driver, key) in keys {
            for provider in base
                .providers
                .values_mut()
                .filter(|provider| provider.driver.eq_ignore_ascii_case(&driver))
            {
                provider.api_key = key.clone();
            }
        }
    }
    if let Some(guidance) = patch.guidance {
        for (k, v) in guidance {
            base.guidance.insert(k, v);
        }
    }
    base
}

pub(crate) fn apply_context_patch(
    mut base: ContextConfig,
    patch: ContextConfigPatch,
) -> ContextConfig {
    if let Some(value) = patch.snip_enabled {
        base.snip_enabled = value;
    }
    if let Some(value) = patch.microcompact_enabled {
        base.microcompact_enabled = value;
    }
    if let Some(value) = patch.auto_compact_failure_limit {
        base.auto_compact_failure_limit = value;
    }
    if let Some(value) = patch.auto_compact_threshold_ratio {
        base.auto_compact_threshold_ratio = value;
    }
    if let Some(value) = patch.compact_model {
        base.compact_model = crate::config::context::normalize_compact_model_selection(value);
    }
    base.compact_reasoning = patch.compact_reasoning.or(base.compact_reasoning);
    base.compact_max_output_tokens = patch
        .compact_max_output_tokens
        .or(base.compact_max_output_tokens);
    base.compact_concurrency = patch.compact_concurrency.or(base.compact_concurrency);
    base
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct WorkflowConfigPatch {
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ScoringConfigPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default, alias = "memoryRerank")]
    pub memory_rerank: Option<bool>,
    #[serde(default, alias = "skillMatch")]
    pub skill_match: Option<bool>,
    #[serde(default, alias = "policyTriage")]
    pub policy_triage: Option<bool>,
    #[serde(default, alias = "memoryRecall")]
    pub memory_recall: Option<bool>,
    #[serde(default, alias = "eventRetentionDays")]
    pub event_retention_days: Option<u32>,
    #[serde(default, alias = "httpListen")]
    pub http_listen: Option<String>,
    #[serde(default, alias = "httpEndpoint")]
    pub http_endpoint: Option<String>,
    #[serde(default, alias = "connectTimeoutSecs")]
    pub connect_timeout_secs: Option<u64>,
    #[serde(default, alias = "inferTimeoutSecs")]
    pub infer_timeout_secs: Option<u64>,
    #[serde(default)]
    pub backend: Option<super::scoring::ScoringBackend>,
    #[serde(default)]
    pub bailian: Option<SystemOneCloudScoringConfigPatch>,
    #[serde(default)]
    pub volcengine: Option<SystemOneCloudScoringConfigPatch>,
}

/// 云端 System One 连接配置的分层合并 patch（bailian / volcengine 同构）：
/// 仅覆盖显式设置的字段。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemOneCloudScoringConfigPatch {
    #[serde(default, alias = "apiKey")]
    pub api_key: Option<String>,
    #[serde(default, alias = "baseUrl")]
    pub base_url: Option<String>,
    #[serde(default, alias = "fullUrl")]
    pub full_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

/// 历史名称：bailian 连接配置 patch。
pub type BailianScoringConfigPatch = SystemOneCloudScoringConfigPatch;

pub(crate) fn apply_tools_patch(mut base: ToolsConfig, patch: ToolsConfigPatch) -> ToolsConfig {
    if let Some(v) = patch.enabled {
        base.enabled = v;
    }
    if let Some(v) = patch.disabled {
        base.disabled = v;
    }
    if let Some(settings) = patch.settings {
        for (k, v) in settings {
            base.settings.insert(k, v);
        }
    }
    if let Some(v) = patch.max_concurrency {
        base.max_concurrency = v;
    }
    if let Some(v) = patch.tool_result {
        base.tool_result = apply_tool_result_patch(base.tool_result, v);
    }
    base
}

pub(crate) fn apply_scoring_patch(
    mut base: super::scoring::ScoringConfig,
    patch: ScoringConfigPatch,
) -> super::scoring::ScoringConfig {
    if let Some(v) = patch.enabled {
        base.enabled = v;
    }
    if let Some(v) = patch.memory_rerank {
        base.memory_rerank = v;
    }
    if let Some(v) = patch.skill_match {
        base.skill_match = v;
    }
    if let Some(v) = patch.policy_triage {
        base.policy_triage = v;
    }
    if let Some(v) = patch.memory_recall {
        base.memory_recall = v;
    }
    if let Some(v) = patch.event_retention_days {
        // `0` 是合法覆盖值（禁用 GC），不得与「未设置」混淆。
        base.event_retention_days = v;
    }
    if let Some(v) = patch.http_listen {
        base.http_listen = v;
    }
    if let Some(v) = patch.http_endpoint {
        base.http_endpoint = Some(v);
    }
    if let Some(v) = patch.connect_timeout_secs {
        base.connect_timeout_secs = v;
    }
    if let Some(v) = patch.infer_timeout_secs {
        base.infer_timeout_secs = v;
    }
    if let Some(v) = patch.backend {
        base.backend = v;
    }
    if let Some(bailian_patch) = patch.bailian {
        let bailian = &mut base.bailian;
        if let Some(v) = bailian_patch.api_key {
            bailian.api_key = Some(v);
        }
        if let Some(v) = bailian_patch.base_url {
            bailian.base_url = Some(v);
        }
        if let Some(v) = bailian_patch.full_url {
            bailian.full_url = Some(v);
        }
        if let Some(v) = bailian_patch.model {
            bailian.model = v;
        }
    }
    if let Some(volcengine_patch) = patch.volcengine {
        let volcengine = &mut base.volcengine;
        if let Some(v) = volcengine_patch.api_key {
            volcengine.api_key = Some(v);
        }
        if let Some(v) = volcengine_patch.base_url {
            volcengine.base_url = Some(v);
        }
        if let Some(v) = volcengine_patch.full_url {
            volcengine.full_url = Some(v);
        }
        if let Some(v) = volcengine_patch.model {
            volcengine.model = v;
        }
    }
    base
}

fn apply_tool_result_patch(
    mut base: ToolResultConfig,
    patch: ToolResultConfigPatch,
) -> ToolResultConfig {
    if let Some(v) = patch.threshold_chars {
        base.threshold_chars = v;
    }
    if let Some(v) = patch.preview_head_chars {
        base.preview_head_chars = v;
    }
    if let Some(v) = patch.preview_tail_chars {
        base.preview_tail_chars = v;
    }
    base
}

pub(crate) fn apply_agents_patch(mut base: AgentsConfig, patch: AgentsConfigPatch) -> AgentsConfig {
    if let Some(v) = patch.max_concurrency {
        base.max_concurrency = v;
    }
    if let Some(roles) = patch.roles {
        for (k, v) in roles {
            base.roles.insert(k, v);
        }
    }
    if let Some(names) = patch.names {
        for (k, v) in names {
            base.names.insert(k, v);
        }
    }
    if let Some(v) = patch.default_model {
        base.default_model = v;
    }
    base
}

pub(crate) fn apply_ui_patch(mut base: UiConfig, patch: UiConfigPatch) -> UiConfig {
    if let Some(v) = patch.markdown {
        base.markdown = v;
    }
    if let Some(v) = patch.syntax_highlight {
        base.syntax_highlight = v;
    }
    if let Some(v) = patch.progress {
        base.progress = v;
    }
    if let Some(v) = patch.color {
        base.color = v;
    }
    if let Some(v) = patch.verbose {
        base.verbose = v;
    }
    if let Some(v) = patch.tui {
        base.tui = v;
    }
    if let Some(v) = patch.markdown_spacing {
        base.markdown_spacing = v;
    }
    if let Some(v) = patch.markdown_spacing_overrides {
        base.markdown_spacing_overrides =
            apply_markdown_spacing_overrides_patch(base.markdown_spacing_overrides, v);
    }
    if let Some(v) = patch.task_list {
        base.task_list = apply_task_list_patch(base.task_list, v);
    }
    if let Some(v) = patch.task_lifecycle {
        base.task_lifecycle = apply_task_lifecycle_patch(base.task_lifecycle, v);
    }
    base
}

fn apply_markdown_spacing_overrides_patch(
    mut base: MarkdownSpacingOverrides,
    patch: MarkdownSpacingOverridesPatch,
) -> MarkdownSpacingOverrides {
    macro_rules! apply_element {
        ($field:ident) => {
            if let Some(value) = patch.$field {
                base.$field = Some(apply_element_spacing_patch(
                    base.$field.unwrap_or_default(),
                    value,
                ));
            }
        };
    }

    apply_element!(paragraph);
    apply_element!(heading);
    apply_element!(list);
    apply_element!(code_block);
    apply_element!(table);
    apply_element!(blockquote);
    base
}

fn apply_element_spacing_patch(
    mut base: ElementSpacingOverride,
    patch: ElementSpacingOverridePatch,
) -> ElementSpacingOverride {
    if let Some(value) = patch.before {
        base.before = Some(value);
    }
    if let Some(value) = patch.after {
        base.after = Some(value);
    }
    base
}

pub(crate) fn apply_task_list_patch(
    mut base: TaskListConfig,
    patch: TaskListConfigPatch,
) -> TaskListConfig {
    if let Some(v) = patch.max_lines {
        base.max_lines = v;
    }
    if let Some(v) = patch.fold_hint_format {
        base.fold_hint_format = v;
    }
    base
}

pub(crate) fn apply_task_lifecycle_patch(
    mut base: TaskLifecycleConfig,
    patch: TaskLifecycleConfigPatch,
) -> TaskLifecycleConfig {
    if let Some(v) = patch.auto_clear_completed_on_new_turn {
        base.auto_clear_completed_on_new_turn = v;
    }
    if let Some(v) = patch.interrupt_prompt_enabled {
        base.interrupt_prompt_enabled = v;
    }
    if let Some(v) = patch.interrupt_default_action {
        base.interrupt_default_action = v;
    }
    if let Some(v) = patch.stale_remind_after_run_steps {
        base.stale_remind_after_run_steps = v;
    }
    if let Some(v) = patch.stale_remind_repeat_interval {
        base.stale_remind_repeat_interval = v;
    }
    base
}

pub(crate) fn apply_permission_patch(
    mut base: PermissionConfig,
    patch: PermissionConfigPatch,
) -> PermissionConfig {
    if let Some(v) = patch.mode {
        base.mode = v;
    }
    if let Some(v) = patch.auto_approve {
        base.auto_approve = v;
    }
    if let Some(v) = patch.deny {
        base.deny = v;
    }
    base
}

pub(crate) fn apply_skills_patch(mut base: SkillsConfig, patch: SkillsConfigPatch) -> SkillsConfig {
    if let Some(v) = patch.dirs {
        base.dirs = v;
    }
    base
}

pub(crate) fn apply_audit_patch(mut base: AuditConfig, patch: AuditConfigPatch) -> AuditConfig {
    if let Some(value) = patch.usage_queue_capacity {
        base.usage_queue_capacity = value;
    }
    if let Some(value) = patch.usage_shutdown_timeout_ms {
        base.usage_shutdown_timeout_ms = value;
    }
    base
}

pub(crate) fn apply_storage_patch(
    mut base: StorageConfig,
    patch: StorageConfigPatch,
) -> StorageConfig {
    if let Some(v) = patch.sessions_dir {
        base.sessions_dir = Some(v);
    }
    if let Some(v) = patch.worktrees_dir {
        base.worktrees_dir = Some(v);
    }
    if let Some(v) = patch.persist_sessions {
        base.persist_sessions = v;
    }
    if let Some(v) = patch.max_sessions {
        base.max_sessions = v;
    }
    if let Some(v) = patch.history {
        base.history = v;
    }
    if let Some(v) = patch.history_file {
        base.history_file = Some(v);
    }
    base
}

pub(crate) fn merge_hooks(base: HooksConfig, overlay: HooksConfig) -> HooksConfig {
    let mut events = base.events;
    for (event, entries) in overlay.events {
        if overlay.replace_events.contains(&event) {
            // 显式覆盖：上层列表完整替换下层同名事件列表。
            events.insert(event, entries);
        } else {
            // 默认叠加：下层（全局）在前，上层（项目/环境/CLI）追加在后。
            events.entry(event).or_default().extend(entries);
        }
    }
    let mut replace_events = base.replace_events;
    for event in overlay.replace_events {
        if !replace_events.contains(&event) {
            replace_events.push(event);
        }
    }
    HooksConfig {
        max_attempts: overlay.max_attempts.or(base.max_attempts),
        max_stop_hook_blocks: overlay.max_stop_hook_blocks.or(base.max_stop_hook_blocks),
        // Vec 空 = 未设置：overlay 设置了透传模式则覆盖，否则继承 base（全局层）。
        env_passthrough: if overlay.env_passthrough.is_empty() {
            base.env_passthrough
        } else {
            overlay.env_passthrough
        },
        replace_events,
        events,
    }
}

pub(crate) fn apply_harness_patch(
    mut base: HarnessConfig,
    patch: HarnessConfigPatch,
) -> HarnessConfig {
    if let Some(rsi) = patch.rsi {
        if let Some(v) = rsi.enabled {
            base.rsi.enabled = v;
        }
        if let Some(v) = rsi.model {
            base.rsi.model = v;
        }
        if let Some(v) = rsi.interval_secs {
            base.rsi.interval_secs = v;
        }
        if let Some(v) = rsi.chunk_max_components {
            base.rsi.chunk_max_components = v;
        }
        if let Some(v) = rsi.evidence_initial_window_days {
            base.rsi.evidence_initial_window_days = v;
        }
        if let Some(v) = rsi.evidence_max_runs_per_cycle {
            base.rsi.evidence_max_runs_per_cycle = v;
        }
        if let Some(v) = rsi.evidence_block_runs {
            base.rsi.evidence_block_runs = v;
        }
        if let Some(v) = rsi.execution_mode {
            base.rsi.execution_mode = v;
        }
        if let Some(v) = rsi.reasoning {
            base.rsi.reasoning = v;
        }
        if let Some(v) = rsi.max_tokens {
            base.rsi.max_tokens = v;
        }
    }
    base
}

pub(crate) fn apply_memory_patch(mut base: MemoryConfig, patch: MemoryConfigPatch) -> MemoryConfig {
    if let Some(v) = patch.enabled {
        base.enabled = v;
    }
    if let Some(v) = patch.max_entries {
        base.max_entries = v;
    }
    if let Some(v) = patch.similarity_threshold {
        base.similarity_threshold = v;
    }
    // `inject_count` 已移除（#1777）：旧 patch 里的该键被容忍并忽略。
    let _ = patch.inject_count;
    if let Some(v) = patch.inject_token_budget {
        base.inject_token_budget = Some(v);
    }
    if let Some(v) = patch.event_retention_days {
        base.event_retention_days = v;
    }
    if let Some(v) = patch.default_ttl_secs {
        base.default_ttl_secs = v;
    }
    if let Some(v) = patch.reflection {
        base.reflection = apply_reflection_patch(base.reflection, v);
    }
    base
}

pub(crate) fn apply_reflection_patch(
    mut base: ReflectionConfig,
    patch: ReflectionConfigPatch,
) -> ReflectionConfig {
    if let Some(v) = patch.enabled {
        base.enabled = v;
    }
    if let Some(v) = patch.interval_runs {
        base.interval_runs = v;
    }
    if let Some(v) = patch.auto_apply_suggestions {
        base.auto_apply_suggestions = v;
    }
    if patch.clear_model {
        base.model = None;
    } else if let Some(v) = patch.model {
        base.model = Some(v);
    }
    if let Some(reasoning) = patch.reasoning {
        base.reasoning = Some(reasoning);
    }
    if let Some(max_tokens) = patch.max_tokens {
        base.max_tokens = Some(max_tokens);
    }
    if let Some(v) = patch.timeout_secs {
        base.timeout_secs = v;
    }
    if let Some(v) = patch.target_active_entries {
        base.target_active_entries = v;
    }
    base
}

pub(crate) fn apply_logging_patch(
    mut base: LoggingConfig,
    patch: LoggingConfigPatch,
) -> LoggingConfig {
    if let Some(v) = patch.level {
        base.level = v;
    }
    if let Some(v) = patch.max_bytes {
        base.max_bytes = v;
    }
    if let Some(v) = patch.max_backups {
        base.max_backups = v;
    }
    if let Some(v) = patch.retention_days {
        base.retention_days = v;
    }
    if let Some(v) = patch.sub_agent_log {
        base.sub_agent_log = apply_sub_agent_log_patch(base.sub_agent_log, v);
    }
    if let Some(v) = patch.logs_dir {
        base.logs_dir = Some(v);
    }
    if let Some(v) = patch.role_logs_enabled {
        base.role_logs_enabled = v;
    }
    base
}

pub(crate) fn apply_sub_agent_log_patch(
    mut base: SubAgentLogConfig,
    patch: SubAgentLogConfigPatch,
) -> SubAgentLogConfig {
    if let Some(v) = patch.enabled {
        base.enabled = v;
    }
    if let Some(v) = patch.include_request_payload {
        base.include_request_payload = v;
    }
    if let Some(v) = patch.max_payload_bytes {
        base.max_payload_bytes = v;
    }
    base
}

pub(crate) fn apply_guidance_patch(
    mut base: GuidanceConfig,
    patch: GuidanceConfigPatch,
) -> GuidanceConfig {
    if let Some(v) = patch.reload_policy {
        base.reload_policy = match v.as_str() {
            "inject" => GuidanceReloadPolicy::Inject,
            "remind" => GuidanceReloadPolicy::Remind,
            "confirm" => GuidanceReloadPolicy::Confirm,
            _ => {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[config] unknown guidance.reload_policy '{}', keeping default",
                    v
                );
                base.reload_policy
            }
        };
    }
    base
}

// ---------------------------------------------------------------------------
// PriorityChain — ordered merge of multiple patches
// ---------------------------------------------------------------------------

/// An ordered list of [`ConfigPatch`]es that are merged in sequence.
///
/// Patches pushed earlier have **lower** priority; patches pushed later
/// overwrite earlier values.  Call [`merge`](Self::merge) to produce a
/// final [`Config`].
#[derive(Debug, Clone, Default)]
pub struct PriorityChain {
    patches: Vec<ConfigPatch>,
}

impl PriorityChain {
    /// Create an empty chain.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a patch layer (later pushes = higher priority).
    pub fn push(&mut self, patch: ConfigPatch) {
        self.patches.push(patch);
    }

    /// Consume the chain and merge all patches onto `base`, returning
    /// the final [`Config`].
    pub fn merge(self, base: Config) -> Config {
        self.patches.into_iter().fold(base, apply_patch)
    }
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
