//! 组件段读取与渲染（#2208）：guardrails（c2）与用户可定义 tool_guidance（c4）。
//!
//! 二者进 system prompt stable 段（顺序见 `specs/3.7-prompt.md` 3.7.5），由
//! composition 读取、渲染并经 `SessionPromptInputsData` 传入 Context；Context
//! **NEVER** 直接读组件文件。正文预算与 RSI 产出预算同值（标签包裹在预算外）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hook::{HookDispatchContextData, HookDispatcher, HookInvocationData};
use share::config::paths;

use crate::constants::{GUARDRAILS_SECTION_MAX_TOKENS, TOOL_GUIDANCE_SECTION_MAX_TOKENS};

/// 渲染单个组件段（source 标签包裹 + token 预算截断）。
fn render_section(tag: &str, budget: usize, source_path: &str, content: &str) -> String {
    let body = share::token_budget::truncate_to_token_budget(content.trim(), budget, "…（截断）");
    format!("<{tag} source=\"{source_path}\">\n{body}\n</{tag}>")
}

/// 加载用户级组件文件并渲染；缺文件/空内容 → None，**NEVER** 产生空段。
async fn load_section(
    tag: &str,
    budget: usize,
    instruction_type: &str,
    path: PathBuf,
    hook_port: &Arc<dyn HookDispatcher>,
    workspace_root: &Path,
) -> Option<String> {
    match tokio::fs::read_to_string(&path).await {
        Ok(content) if !content.trim().is_empty() => {
            hook_port
                .dispatch_at(
                    HookInvocationData::InstructionsLoaded {
                        file_path: path.to_string_lossy().to_string(),
                        instruction_type: instruction_type.to_string(),
                    },
                    HookDispatchContextData::new(workspace_root),
                    &tokio_util::sync::CancellationToken::new(),
                )
                .await;
            Some(render_section(
                tag,
                budget,
                &path.to_string_lossy(),
                &content,
            ))
        }
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            log::warn!(
                target: crate::LOG_TARGET,
                "Failed to read {tag} {}: {}",
                path.display(),
                error
            );
            None
        }
    }
}

/// 加载用户级 guardrails 段（`~/.aemeath/guardrails.md`；#2208 起项目级取消）。
pub(crate) async fn load_guardrails_section(
    hook_port: &Arc<dyn HookDispatcher>,
    workspace_root: &Path,
) -> Option<String> {
    load_section(
        "guardrails",
        GUARDRAILS_SECTION_MAX_TOKENS,
        "guardrails",
        paths::global_guardrails_path(),
        hook_port,
        workspace_root,
    )
    .await
}

/// 加载用户级 tool_guidance 段（`~/.aemeath/tool_guidance.md`）。
pub(crate) async fn load_tool_guidance_section(
    hook_port: &Arc<dyn HookDispatcher>,
    workspace_root: &Path,
) -> Option<String> {
    load_section(
        "tool_guidance",
        TOOL_GUIDANCE_SECTION_MAX_TOKENS,
        "tool_guidance",
        paths::global_tool_guidance_path(),
        hook_port,
        workspace_root,
    )
    .await
}

#[cfg(test)]
#[path = "prompt_components_tests.rs"]
mod tests;
