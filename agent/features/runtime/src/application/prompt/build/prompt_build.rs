use std::path::{Path, PathBuf};
use std::sync::Arc;

use hook::{HookDispatchContextData, HookDispatcher, HookInvocationData};
use share::config::paths;
use share::config::PermissionModeConfig;

use super::git_context::{collect_git_context, is_git_repo};
use crate::application::constants::INSTRUCTION_SEARCH_DEPTH;

/// 会话启动期 prompt 组装产物（#2208）。
///
/// stable 段（static prompt / 内置 tool guidance / 用户 tool_guidance / guardrails /
/// model.guidance / agent 名册）由 Context `SystemPromptAssembly` 组装；本结构只保留
/// 一次性 git 上下文与 overlay。
#[derive(Clone)]
pub struct SystemPromptParts {
    /// Git context captured once at session startup; Runtime sends it as an ordinary message.
    pub initial_git_context: String,
    /// AGENTS.md / CLAUDE.md overlay，拼到 system prompt 尾部（`user_context`）。
    pub claude_md: String,
}

#[derive(Debug, Clone)]
pub struct PromptContextData {
    pub cwd: PathBuf,
    pub provider_name: Option<String>,
    pub model_name: Option<String>,
    pub permission_mode: PermissionModeConfig,
    /// 会话是否启用后台化（`tool_background_threshold_secs > 0`）。
    /// 决定 `timeout` 预算 guidance 的档位；system prompt 会话级冻结，
    /// 配置变更要等下个会话或 compact 后重组才生效。
    pub backgrounding_enabled: bool,
}

impl PromptContextData {
    pub fn new(
        cwd: &Path,
        provider_name: Option<&str>,
        model_name: Option<&str>,
        permission_mode: PermissionModeConfig,
        backgrounding_enabled: bool,
    ) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            provider_name: provider_name.map(str::to_string),
            model_name: model_name.map(str::to_string),
            permission_mode,
            backgrounding_enabled,
        }
    }
}

/// Build commit guidance with provider/model trailer. 文案模板迁自 `share::i18n::prompt::commit`。
#[cfg(test)]
fn build_commit_guidance(
    provider_name: Option<&str>,
    model_name: Option<&str>,
    lang: &str,
) -> String {
    use share::i18n::prompt::commit::commit_guidance_template;
    let provider = provider_name
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("unknown");
    let model = model_name
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("unknown");
    let trailer =
        format!("Co-Authored-By: Aemeath ({provider}/{model}) <github:rushsinging/aemeath>");
    commit_guidance_template(lang).replace("{trailer}", &trailer)
}

pub async fn build_system_prompt_parts(
    context: &PromptContextData,
    hook_port: &Arc<dyn HookDispatcher>,
    lang: &str,
) -> SystemPromptParts {
    let cwd = &context.cwd;
    let is_git = is_git_repo(cwd).await;

    // --- One-time Git context: injected as a regular message, never system prompt ---
    let initial_git_context = if is_git {
        collect_git_context(cwd, lang).await
    } else {
        // cwd 缺失时不静默跳过：向会话注入归因，让 LLM 立即知情。
        utils::describe_cwd_gone(cwd, "git 上下文").unwrap_or_default()
    };

    // --- Project instructions (overlay)：拼到 system prompt 尾部（`user_context`）。
    // #2208：guardrails 与 tool_guidance 改由 composition 读取后传入 Context stable 段，
    // 不再拼接进 overlay。 ---
    let claude_md = load_agents_md(cwd, hook_port, cwd).await;

    SystemPromptParts {
        initial_git_context,
        claude_md,
    }
}

fn project_instruction_walk(cwd: &Path, depth: u32) -> Vec<PathBuf> {
    // #2179：每层给 [AGENTS.md, CLAUDE.md] 两个候选，由读取侧按顺序取第一个
    // 可读者——AGENTS 存在即用 AGENTS，仅在其不可读时 fallback 到 CLAUDE。
    let mut dirs = paths::project_instruction_dirs(cwd, depth);
    dirs.reverse();
    dirs.into_iter()
        .flat_map(|dir| [dir.join(paths::AGENTS_MD), dir.join(paths::CLAUDE_MD)])
        .collect()
}

#[derive(Debug)]
struct UserGuidanceFile {
    path: PathBuf,
    content: String,
}

async fn read_preferred_user_guidance_layers(
    candidate_paths: &[PathBuf],
    hook_port: &Arc<dyn HookDispatcher>,
    workspace_root: &Path,
) -> Vec<UserGuidanceFile> {
    let mut files = Vec::new();
    for candidates in candidate_paths.chunks(2) {
        for path in candidates {
            match tokio::fs::read_to_string(path).await {
                Ok(content) => {
                    hook_port
                        .dispatch_at(
                            HookInvocationData::InstructionsLoaded {
                                file_path: path.to_string_lossy().to_string(),
                                instruction_type: "agents_md".to_string(),
                            },
                            HookDispatchContextData::new(workspace_root),
                            &tokio_util::sync::CancellationToken::new(),
                        )
                        .await;
                    files.push(UserGuidanceFile {
                        path: path.clone(),
                        content,
                    });
                    break;
                }
                Err(error) if path.exists() => {
                    log::warn!(target: crate::LOG_TARGET, "Failed to read user guidance {}: {}", path.display(), error);
                }
                Err(_) => {}
            }
        }
    }
    files
}

fn escape_xml_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render_user_guidance(files: &[UserGuidanceFile]) -> String {
    files
        .iter()
        .map(|file| {
            let source = escape_xml_attribute(&file.path.to_string_lossy());
            format!(
                "<guidance source=\"{}\">\n{}\n</guidance>",
                source,
                truncate_guidance_content(&file.content, &file.path.to_string_lossy())
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// overlay 单文件注入预算（#2063）：超预算时 **NEVER 腰斩正文**
/// （指令是语义整体，截断会丢关键规则）——改为不注入正文，仅留
/// 引导行让模型按需 Read 全文（全文可达、语义完整、常驻成本 O(1)）。
fn truncate_guidance_content(content: &str, source_path: &str) -> String {
    let budget = crate::constants::GUIDANCE_FILE_MAX_TOKENS;
    if share::token_budget::estimate_tokens(content) <= budget {
        return content.to_string();
    }
    format!(
        "（本 guidance 文件 {source_path} 超过注入预算 {budget} tokens，正文未注入——         需要其内容时用 Read 工具读取完整文件，NEVER 凭猜测假设其内容）"
    )
}

async fn load_agents_md_from_paths(
    global_paths: &[PathBuf],
    project_paths: &[PathBuf],
    hook_port: &Arc<dyn HookDispatcher>,
    workspace_root: &Path,
) -> String {
    let mut files =
        read_preferred_user_guidance_layers(global_paths, hook_port, workspace_root).await;
    files.extend(
        read_preferred_user_guidance_layers(project_paths, hook_port, workspace_root).await,
    );

    let mut seen_paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    files.retain(|file| {
        let canonical = std::fs::canonicalize(&file.path).unwrap_or_else(|_| file.path.clone());
        seen_paths.insert(canonical)
    });

    scan_user_guidance(render_user_guidance(&files))
}

fn scan_user_guidance(user_guidance: String) -> String {
    let assessment = context::guidance::assess_guidance("AGENTS.md", &user_guidance);
    for warning in &assessment.warnings {
        log::warn!(target: crate::LOG_TARGET,
            "[Security] {} in {} line {}: {}",
            warning.threat_type,
            warning.filename,
            warning.line_number,
            warning.matched_text
        );
    }

    assessment.content
}

pub async fn load_agents_md(
    cwd: &Path,
    hook_port: &Arc<dyn HookDispatcher>,
    workspace_root: &Path,
) -> String {
    let global_paths = [
        paths::global_agents_md_path(),
        paths::old_global_claude_md_path(),
    ];
    let project_paths = project_instruction_walk(cwd, INSTRUCTION_SEARCH_DEPTH);

    load_agents_md_from_paths(&global_paths, &project_paths, hook_port, workspace_root).await
}

#[cfg(test)]
#[path = "prompt_build_tests.rs"]
mod prompt_build_tests;
