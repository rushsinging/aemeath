//! 系统提示组装（Context-owned，#1863 W4）。
//!
//! 本模块接管原本散在 Runtime 的系统提示拼装职责：静态提示、guidance 正文、
//! agent 名册段、后台进程段、execution discipline 全部在此组装为 `SystemBlock`，
//! Runtime 只负责把窗口交给 provider。`initial_git_context` 与 AGENTS.md 不在
//! 此列——它们是作为普通消息注入的会话材料，不属于系统提示。
//!
//! guidance 加载是磁盘 IO，按 (model, language, reasoning, guidance config)
//! 缓存最近一次结果；每个实际加载的文件经 Hook BC 定义的通知端口上报一次。

use std::sync::{Arc, Mutex};

use share::config::domain::snapshot::ConfigSnapshot;
use share::config::PermissionModeConfig;
use share::i18n::prompt::sections::{agent_roles_footer, agent_roles_header};
use share::i18n::prompt::system::static_system_prompt;
use share::reasoning::ReasoningLevel;

use crate::domain::{ContextRequestData, SystemBlock};

/// 会话级系统提示组装的输入事实（会话启动时冻结一次）。
#[derive(Debug, Clone)]
pub struct SessionPromptInputsData {
    pub workspace_root: std::path::PathBuf,
    pub workspace_is_git: bool,
    pub model_id: String,
    pub reasoning: bool,
    pub language: String,
    pub config_snapshot: ConfigSnapshot,
}

/// guidance 解析缓存键：影响 guidance 文件选择的全部输入。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GuidanceCacheKey {
    model_id: String,
    language: &'static str,
    reasoning: bool,
    guidance_config: Vec<(String, String)>,
}

/// 已解析的 guidance 正文。
#[derive(Debug, Clone, Default)]
struct GuidanceText {
    body: String,
}

/// 系统提示组装器：把会话事实变成 cacheable system blocks。
pub struct SystemPromptAssembly {
    instructions_loaded: Option<Arc<dyn share::instructions::InstructionsLoadedNotifier>>,
    guidance_cache: Mutex<Option<(GuidanceCacheKey, GuidanceText)>>,
    /// #2208：会话级冻结的用户可定义 tool_guidance 段（composition 读取渲染后注入）。
    tool_guidance_body: String,
    /// #2208：会话级冻结的用户 guardrails 段（composition 读取渲染后注入）。
    guardrails_body: String,
}

impl SystemPromptAssembly {
    /// 构造组装器；`instructions_loaded` 为 Hook BC 定义的通知端口，
    /// 由 Runtime 在装配期注入实现。组件段为空（无用户组件文件）。
    pub fn new(
        instructions_loaded: Option<Arc<dyn share::instructions::InstructionsLoadedNotifier>>,
    ) -> Self {
        Self::with_components(instructions_loaded, String::new(), String::new())
    }

    /// 构造组装器并注入会话级冻结的用户组件段（#2208）。
    ///
    /// `tool_guidance_body` / `guardrails_body` 由 composition 读取 `~/.aemeath`
    /// 下组件文件并渲染（含 source 标签与预算截断）；Context **NEVER** 读组件文件。
    pub fn with_components(
        instructions_loaded: Option<Arc<dyn share::instructions::InstructionsLoadedNotifier>>,
        tool_guidance_body: String,
        guardrails_body: String,
    ) -> Self {
        Self {
            instructions_loaded,
            guidance_cache: Mutex::new(None),
            tool_guidance_body,
            guardrails_body,
        }
    }

    /// 组装本轮全部 cacheable 系统提示块。
    ///
    /// 顺序即 cache prefix 顺序（#2208）：
    /// - main：静态提示 → 内置 tool guidance → 用户 tool_guidance → guardrails →
    ///   model.guidance → agent 名册。除静态提示与内置 tool guidance 外每段都可能为空。
    /// - sub：sub static prompt（按角色，含 role working_style 与 `system_suffix`）→
    ///   内置 tool guidance → model.guidance。**不含** agent 名册、用户 tool_guidance、
    ///   guardrails（用户组件段是否注入 sub 见 #2210）。
    pub async fn materialize(&self, request: &ContextRequestData) -> Vec<SystemBlock> {
        let language = request.language.as_str();
        let backgrounding_enabled = request.config_snapshot.tool_background_threshold_secs() > 0;
        let is_sub_agent = request.sub_agent.is_some();
        let static_text = match &request.sub_agent {
            Some(sub) => share::i18n::prompt::sub_agent_static::sub_agent_static_prompt(
                language,
                &request.workspace_root.to_string_lossy(),
                request.workspace_is_git,
                sub.timeout_secs,
                &sub.role,
                sub.system_suffix.as_deref(),
            ),
            None => {
                let mut text = static_prompt_for(
                    &request.workspace_root,
                    request.workspace_is_git,
                    request.config_snapshot.permission_mode(),
                    language,
                );
                // #2208：工具超时预算 guidance 移入真链路（原只在已删除的 runtime 死路径 append）。
                text.push_str(share::i18n::prompt::system::tool_timeout_guidance(
                    language,
                    backgrounding_enabled,
                ));
                text
            }
        };
        let mut blocks = vec![SystemBlock {
            kind: "system_prompt".to_string(),
            content: static_text,
            cacheable: true,
            cache_break: false,
        }];

        blocks.push(SystemBlock {
            kind: "tool_guidance".to_string(),
            content: builtin_tool_guidance_text(language, backgrounding_enabled),
            cacheable: true,
            cache_break: false,
        });

        // #2160 D4：sub 的 workflow 归属必须在 system prompt 内显式声明，
        // 不能只藏在 sub-run 元数据里；归属在派发时捕获，sub 内只读。
        if let Some(ownership) = request
            .sub_agent
            .as_ref()
            .and_then(|sub| sub.workflow.as_ref())
        {
            let content = if language == "zh" {
                format!(
                    "## Workflow 归属\n本 sub run 绑定 Workflow {} 的节点 {}（attempt {}，Node Role {}）。结论与证据只属于该节点 attempt；完成后回报结论、证据与产物路径。摘要不足或冲突时可用 workflow_locate_trace / workflow_fetch_trace 回查原文，回查不等于 replan。",
                    ownership.workflow_id,
                    ownership.node_id,
                    ownership.attempt,
                    ownership.node_role
                )
            } else {
                format!(
                    "## Workflow ownership\nThis sub run is bound to workflow {} node {} (attempt {}, Node Role {}). Your conclusion and evidence belong only to that node attempt; report the conclusion, evidence and artifact paths when done. When a summary is insufficient or contradictory, use workflow_locate_trace / workflow_fetch_trace to read the source; lookup is not a replan.",
                    ownership.workflow_id,
                    ownership.node_id,
                    ownership.attempt,
                    ownership.node_role
                )
            };
            blocks.push(SystemBlock {
                kind: "workflow_ownership".to_string(),
                content,
                cacheable: true,
                cache_break: false,
            });
        }

        // 用户组件段（tool_guidance / guardrails）只注入 main（#2208 / #2210）。
        if !is_sub_agent {
            if !self.tool_guidance_body.is_empty() {
                blocks.push(SystemBlock {
                    kind: "user_tool_guidance".to_string(),
                    content: self.tool_guidance_body.clone(),
                    cacheable: true,
                    cache_break: false,
                });
            }

            if !self.guardrails_body.is_empty() {
                blocks.push(SystemBlock {
                    kind: "guardrails".to_string(),
                    content: self.guardrails_body.clone(),
                    cacheable: true,
                    cache_break: false,
                });
            }
        }

        let guidance = self
            .guidance_for(
                &request.model_id,
                &request.config_snapshot,
                reasoning_enabled(request.effective_reasoning),
                language,
            )
            .await;
        if !guidance.body.is_empty() {
            blocks.push(SystemBlock {
                kind: "guidance".to_string(),
                content: guidance.body,
                cacheable: true,
                cache_break: false,
            });
        }

        // agent 名册只对 main 有意义（sub 不能派发 agent）。
        if !is_sub_agent {
            if let Some(roles) = agent_roles_section_for(&request.config_snapshot, language) {
                blocks.push(SystemBlock {
                    kind: "agent_roles".to_string(),
                    content: roles,
                    cacheable: true,
                    cache_break: false,
                });
            }
        }

        blocks
    }

    /// 组装会话级静态系统提示全文（块间空行拼接）。
    ///
    /// 与每轮 `materialize` 同源同序（#2208）：静态提示 → 内置 tool guidance →
    /// 用户 tool_guidance → guardrails → model.guidance → agent 名册。
    /// 会话启动（或 `/clear` 重组）调用一次，产物冻结进 prompt 装配数据。
    pub async fn materialize_session_prompt(&self, inputs: &SessionPromptInputsData) -> String {
        let language = inputs.language.as_str();
        let backgrounding_enabled = inputs.config_snapshot.tool_background_threshold_secs() > 0;
        let mut static_text = static_prompt_for(
            &inputs.workspace_root,
            inputs.workspace_is_git,
            inputs.config_snapshot.permission_mode(),
            language,
        );
        // #2208：工具超时预算 guidance 移入真链路（与 per-run `materialize` 同源）。
        static_text.push_str(share::i18n::prompt::system::tool_timeout_guidance(
            language,
            backgrounding_enabled,
        ));
        let mut sections: Vec<String> = vec![static_text];

        sections.push(builtin_tool_guidance_text(language, backgrounding_enabled));
        if !self.tool_guidance_body.is_empty() {
            sections.push(self.tool_guidance_body.clone());
        }
        if !self.guardrails_body.is_empty() {
            sections.push(self.guardrails_body.clone());
        }
        let guidance = self
            .guidance_for(
                &inputs.model_id,
                &inputs.config_snapshot,
                inputs.reasoning,
                language,
            )
            .await;
        if !guidance.body.is_empty() {
            sections.push(guidance.body);
        }
        if let Some(roles) = agent_roles_section_for(&inputs.config_snapshot, language) {
            sections.push(roles);
        }
        // 段间分隔固定为单个空行：各段（尤其磁盘 guidance 文件）可能自带
        // 尾部换行，直接 join 会叠出连续三空行，故逐段裁掉尾部空白。
        sections
            .into_iter()
            .map(|section| section.trim_end().to_owned())
            .filter(|section| !section.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// guidance 正文：按输入指纹缓存；每个实际加载的文件经通知端口上报一次。
    async fn guidance_for(
        &self,
        model_id: &str,
        config_snapshot: &ConfigSnapshot,
        reasoning: bool,
        language: &str,
    ) -> GuidanceText {
        let guidance_config = config_snapshot.models().guidance.clone();
        let mut pairs: Vec<(String, String)> = guidance_config
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        pairs.sort();
        let key = GuidanceCacheKey {
            model_id: model_id.to_string(),
            language: language_static(language),
            reasoning,
            guidance_config: pairs,
        };

        if let Some((cached_key, cached)) = self
            .guidance_cache
            .lock()
            .expect("guidance cache lock poisoned")
            .as_ref()
        {
            if cached_key == &key {
                return cached.clone();
            }
        }

        let (body, sources) = crate::adapters::prompt::guidance::resolve_guidance_with_sources(
            model_id,
            &guidance_config,
            reasoning,
            language,
        );
        if let Some(notifier) = &self.instructions_loaded {
            for path in &sources {
                notifier.instructions_loaded(path, "guidance");
            }
        }
        let text = GuidanceText { body };
        *self
            .guidance_cache
            .lock()
            .expect("guidance cache lock poisoned") = Some((key, text.clone()));
        text
    }
}

/// 是否启用推理：`Off` 之外的所有档位都视为启用（决定 `_reasoning.md` 注入）。
fn reasoning_enabled(level: ReasoningLevel) -> bool {
    level != ReasoningLevel::Off
}

/// 语言只在已知两种之间收敛，用于缓存键稳定比较。
fn language_static(language: &str) -> &'static str {
    match language {
        "zh" => "zh",
        _ => "en",
    }
}

/// 静态提示组装：i18n 正文 + cwd / git 占位替换 + allow_all 模式改写。
pub fn static_prompt_for(
    workspace_root: &std::path::Path,
    workspace_is_git: bool,
    permission_mode: PermissionModeConfig,
    language: &str,
) -> String {
    let cwd_str = workspace_root.to_string_lossy();
    let prompt = static_system_prompt(language)
        .replace("{cwd_str}", &cwd_str)
        .replace("{is_git}", &workspace_is_git.to_string());
    let prompt = match permission_mode {
        PermissionModeConfig::AllowAll => allow_all_rewrite(prompt, language),
        PermissionModeConfig::Ask | PermissionModeConfig::AutoRead => prompt,
    };
    // #2208：execution discipline 并入 static prompt 前部（原为 materialize 末尾独立段）。
    // 单一真相源仍是 `share::i18n::prompt::discipline`，此处只做前置拼接。
    format!(
        "{}\n\n{}",
        share::i18n::prompt::discipline::universal_execution_discipline(language),
        prompt
    )
}

/// agent 名册段：枚举 enabled 具名实例，标注角色、描述、模型与可用性。
pub fn agent_roles_section_for(config_snapshot: &ConfigSnapshot, language: &str) -> Option<String> {
    let agents = config_snapshot.agents();
    let merged_roles = agents.merged_roles();
    let role_lines: Vec<String> = agents
        .names
        .iter()
        .filter(|(_, instance)| instance.enabled)
        .map(|(name, instance)| {
            let description = if instance.description.is_empty() {
                merged_roles
                    .get(&instance.role)
                    .map(|role| role.description.as_str())
                    .unwrap_or("")
            } else {
                instance.description.as_str()
            };
            let desc = if description.is_empty() {
                String::new()
            } else {
                format!(": {}", description)
            };
            let model_info = if instance.model.is_empty() {
                String::new()
            } else {
                format!(" (model: {})", instance.model)
            };
            // 可用性口径与 AgentsConfig::resolve_agent 一致：空 model → default_model。
            let effective_model = if instance.model.trim().is_empty() {
                agents.default_model.as_str()
            } else {
                instance.model.as_str()
            };
            let availability = if effective_model.trim().is_empty() {
                " [no model configured]".to_string()
            } else if config_snapshot
                .models()
                .find_model(effective_model)
                .is_none()
            {
                format!(" [model unavailable: {effective_model}]")
            } else {
                String::new()
            };
            format!(
                "- `{}` [{}]{}{}{}",
                name, instance.role, desc, model_info, availability
            )
        })
        .collect();
    if role_lines.is_empty() {
        return None;
    }
    Some(format!(
        "{}{}{}",
        agent_roles_header(language),
        role_lines.join("\n"),
        agent_roles_footer(language)
    ))
}

/// allow_all 模式改写：放宽 workspace 边界表述。
fn allow_all_rewrite(prompt: String, lang: &str) -> String {
    let (workspace_boundary, relative_path_guidance, worktree_guidance) = match lang {
        "zh" => (
            "path_base 是相对路径解析基（相对路径会与 path_base 拼接成绝对路径）。在 allow_all 模式下，workspace_root 仅用于提供上下文信息；路径无需限制在 workspace_root 内。",
            "工作目录内的操作优先使用相对路径；必要时允许使用当前工作区外的绝对路径。",
            "当 EnterWorktree 或 ExitWorktree 的工具结果返回新的 path_base/workspace_root 时，应使用最新的工作区上下文。",
        ),
        _ => (
            "path_base is the base for resolving relative paths (relative paths are joined to path_base to form absolute paths). In allow-all mode, workspace_root is informational: paths are not required to stay within workspace_root.",
            "Prefer relative paths for operations in the working directory. Absolute paths may be used outside the current workspace when required.",
            "When EnterWorktree or ExitWorktree returns a new path_base/workspace_root in its tool result, use that latest tool result as the current workspace context.",
        ),
    };

    prompt
        .replace(
            "path_base is the base for resolving relative paths; workspace_root is the safety boundary.",
            workspace_boundary,
        )
        .replace(
            "path_base 是相对路径解析基；workspace_root 是安全边界。",
            workspace_boundary,
        )
        .replace(
            "Prefer relative paths. Absolute paths must remain inside the current workspace.",
            relative_path_guidance,
        )
        .replace(
            "优先使用相对路径；绝对路径必须位于当前 workspace 内。",
            relative_path_guidance,
        )
        .replace(
            "After EnterWorktree or ExitWorktree, use the latest path_base/workspace_root returned by the tool and do not reuse paths from another checkout.",
            worktree_guidance,
        )
        .replace(
            "EnterWorktree 或 ExitWorktree 后，以工具返回的最新 path_base/workspace_root 为准，禁止复用其他 checkout 的路径。",
            worktree_guidance,
        )
}

/// 内置 system tool guidance 正文（#2208）：基础工具纪律 + 条件后台进程纪律。
///
/// 单一真相源为 `share::i18n::prompt::tool_guidance`；后台进程纪律仅在
/// `tool_background_threshold_secs > 0` 时附加。
fn builtin_tool_guidance_text(language: &str, backgrounding_enabled: bool) -> String {
    let mut text = share::i18n::prompt::tool_guidance::system_tool_guidance(language).to_string();
    if backgrounding_enabled {
        text.push_str("\n\n");
        text.push_str(share::i18n::prompt::tool_guidance::background_processes_guidance(language));
    }
    text
}
