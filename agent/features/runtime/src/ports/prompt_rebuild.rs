//! `/clear` 重组会话级 system prompt 的出站端口（#2208）。
//!
//! 会话启动时 prompt 冻结；`/clear` 开启新会话 epoch，**MUST** 重新组装
//! （重新读取组件文件与 guidance）。实现由 composition 提供，**MUST** 复用
//! bootstrap 同一组装函数，NEVER 另立分叉实现。

use async_trait::async_trait;
use share::config::domain::snapshot::ConfigSnapshot;

/// 重组输入：当前 committed 配置快照与当前模型事实。
#[derive(Debug, Clone)]
pub struct PromptRebuildInputs {
    pub model_id: String,
    pub reasoning: bool,
    pub config_snapshot: ConfigSnapshot,
}

/// 重组产物：与 bootstrap 冻结产物同构。
#[derive(Debug, Clone)]
pub struct PromptRebuildOutcome {
    pub system_prompt_text: String,
    pub user_context: String,
    pub initial_git_context: String,
    pub prompt_model_id: String,
    pub workspace_is_git: bool,
}

/// `/clear` 重组端口。
#[async_trait]
pub trait PromptRebuildPort: Send + Sync {
    /// 重新组装会话级 prompt；失败时调用方保留旧冻结产物继续运行。
    async fn rebuild(&self, inputs: PromptRebuildInputs) -> Option<PromptRebuildOutcome>;
}
