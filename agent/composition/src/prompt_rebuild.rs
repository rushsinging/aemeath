//! `/clear` 重组会话级 system prompt 的端口实现（#2208）。
//!
//! 复用 bootstrap 同一组装路径：composition 读取用户组件段（guardrails 与
//! 用户 tool_guidance），再经 `runtime::build_static_prompt`（Context 组装 stable 段）
//! 与 `runtime::build_system_prompt_parts`（overlay 与一次性 git 上下文）组装。
//! **NEVER** 另立分叉实现。

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use hook::HookDispatcher;
use runtime::{PromptRebuildInputs, PromptRebuildOutcome, PromptRebuildPort};

/// composition 侧的重组实现：持有 prompt 根与 Hook 通知端口。
pub(crate) struct CompositionPromptRebuild {
    prompt_root: PathBuf,
    hook_runner: Arc<dyn HookDispatcher>,
}

impl CompositionPromptRebuild {
    pub(crate) fn new(prompt_root: PathBuf, hook_runner: Arc<dyn HookDispatcher>) -> Self {
        Self {
            prompt_root,
            hook_runner,
        }
    }
}

#[async_trait]
impl PromptRebuildPort for CompositionPromptRebuild {
    async fn rebuild(&self, inputs: PromptRebuildInputs) -> Option<PromptRebuildOutcome> {
        let snapshot = inputs.config_snapshot;
        let tool_guidance_body = crate::prompt_components::load_tool_guidance_section(
            &self.hook_runner,
            &self.prompt_root,
        )
        .await
        .unwrap_or_default();
        let guardrails_body =
            crate::prompt_components::load_guardrails_section(&self.hook_runner, &self.prompt_root)
                .await
                .unwrap_or_default();
        let workspace_is_git = runtime::workspace_is_git(&self.prompt_root).await;

        let system_prompt_text = runtime::build_static_prompt(
            &self.prompt_root,
            &inputs.model_id,
            inputs.reasoning,
            Some(&snapshot),
            &self.hook_runner,
            workspace_is_git,
            tool_guidance_body,
            guardrails_body,
        )
        .await;

        let prompt_context = runtime::PromptContextData::new(
            &self.prompt_root,
            None,
            Some(&inputs.model_id),
            snapshot.permission_mode(),
            snapshot.tool_background_threshold_secs() > 0,
        );
        let parts = runtime::build_system_prompt_parts(
            &prompt_context,
            &self.hook_runner,
            snapshot.language(),
        )
        .await;

        Some(PromptRebuildOutcome {
            system_prompt_text,
            user_context: parts.claude_md,
            initial_git_context: parts.initial_git_context,
            prompt_model_id: inputs.model_id,
            workspace_is_git,
        })
    }
}
