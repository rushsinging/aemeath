//! Hook 配置定义
//!
//! 参考 Claude Code hook 系统，定义 Aemeath 可解析的 Hook 配置 surface。
//! HookEvent / HookInvocationData 的稳定 PL 存在不等于生产触发已接线；实际 emit 与消费状态
//! 以 `docs/design/02-modules/hook/README.md` 的 production reachability 矩阵为准。
//!
//! ## 事件类型（26 个）
//! - `PreToolUse` — 工具执行前（可阻止/修改输入）
//! - `PostToolUse` — 工具执行后（可注入上下文）
//! - `PostToolUseFailure` — 工具执行失败后（可注入修复指导）
//! - `UserPromptSubmit` — 用户输入处理前（可修改/拒绝）
//! - `Stop` — agent 循环结束（可阻止停止）
//! - `StopFailure` — API 错误导致结束（观察性）
//! - `SessionStart` — 会话开始（注入上下文）
//! - `SessionEnd` — 会话结束（发送消息/清理）
//! - `PreCompact` — 上下文压缩前（可阻止）
//! - `PostCompact` — 上下文压缩后（可注入上下文）
//! - `PostToolBatch` — 批量工具后汇总
//! - `SubagentStart` / `SubagentStop` — Sub-agent 生命周期
//! - `TaskCreated` / `TaskCompleted` — 任务生命周期
//! - P2: `PermissionRequest` / `PermissionDenied` / `Notification` / `InstructionsLoaded` / `ConfigChange` / `Elicitation` / `ElicitationResult`
//! - P3: `UserPromptExpansion` / `CwdChanged` / `FileChanged` / `TeammateIdle`
//!
//! ## 配置格式（在 config.json 中）
//! ```json
//! {
//!   "hooks": {
//!     "PreToolUse": [
//!       { "matcher": "Bash", "command": "echo 'about to run bash'" }
//!     ],
//!     "PostToolUse": [
//!       { "matcher": "", "command": "notify-send 'tool done'" }
//!     ]
//!   }
//! }
//! ```
//!
//! ## Exit Code + JSON 输出协议
//!
//! exit 0 = 成功。stdout 可包含结构化 JSON directive。
//! 任意非零 exit（含 1/2/127）= 阻止操作。stderr 作为结构化 Block reason 的来源。
//! spawn / wait / IO / timeout 等执行故障 = ExecutionFailed，由 Hook Dispatcher 按策略重试。
//!
//! exit 0 时 JSON 支持的字段：
//! - `continue: false` + `stopReason` — 全局停止
//! - `decision: "block"` + `reason` — 阻止操作
//! - `additionalContext` — 注入额外上下文到 LLM 对话
//! - `systemMessage` — 系统警告消息
//! - `hookSpecificOutput` — 事件特定控制（PreToolUse 用）

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSettingsConfig {
    #[serde(default)]
    pub hooks: HashMap<HookEvent, Vec<ClaudeHookMatcher>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeHookMatcher {
    #[serde(default)]
    pub matcher: String,
    #[serde(default)]
    pub hooks: Vec<ClaudeHookCommand>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeHookCommand {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub timeout: Option<u64>,
    #[serde(default, rename = "type")]
    pub command_type: String,
}

/// Hook 事件类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum HookEvent {
    /// 工具执行前触发（可阻止/修改输入）
    PreToolUse,
    /// 工具执行后触发（可注入上下文）
    PostToolUse,
    /// 工具执行失败后触发（可注入修复指导）
    PostToolUseFailure,
    /// 用户提交输入时触发（可修改/拒绝 prompt）
    UserPromptSubmit,
    /// Agent 循环结束时触发（可阻止停止）
    Stop,
    /// API 错误导致结束（观察性事件）
    StopFailure,
    /// 会话开始时触发（可注入上下文）
    SessionStart,
    /// 会话结束时触发（发送消息/清理）
    SessionEnd,
    /// 上下文压缩前触发（可阻止压缩）
    PreCompact,
    /// 上下文压缩后触发（可注入上下文/发送消息）
    PostCompact,
    /// 批量工具调用完成后触发（汇总注入上下文）
    PostToolBatch,
    /// Sub-agent 启动时触发
    SubagentStart,
    /// Sub-agent 结束时触发
    SubagentStop,
    /// TaskCreate 工具执行成功后触发（可注入上下文）
    TaskCreated,
    /// TaskUpdate 将任务标记为 completed 时触发（可注入上下文）
    TaskCompleted,
    // ========== P2 事件 ==========
    /// 权限审批弹窗前触发（可阻止/修改输入）
    PermissionRequest,
    /// 自动模式拒绝时触发（观察性）
    PermissionDenied,
    /// Claude 发送通知时触发（可注入上下文）
    Notification,
    /// CLAUDE.md / guidance 加载到上下文时触发（可注入上下文）
    InstructionsLoaded,
    /// 会话中配置文件变更时触发（观察性）
    ConfigChange,
    /// MCP 服务器请求用户输入前触发（可阻止/修改输入）
    Elicitation,
    /// 用户响应 MCP elicitation 后触发（可注入上下文）
    ElicitationResult,
    // ========== P3 事件 ==========
    /// 用户输入展开为提示时触发（可修改/拒绝）
    UserPromptExpansion,
    /// 工作目录改变时触发（观察性）
    CwdChanged,
    /// 监视文件在磁盘改变时触发（观察性）
    FileChanged,
    /// 团队队友空闲时触发（观察性）
    TeammateIdle,
}

/// 单个 hook 条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookEntry {
    /// 工具名匹配模式（空字符串匹配所有工具）
    /// 对于 PreToolUse/PostToolUse/PostToolUseFailure 有效，对其他事件忽略
    #[serde(default)]
    pub matcher: String,

    /// 要执行的 shell 命令
    pub command: String,

    /// 超时（秒），默认 60
    #[serde(default = "default_timeout_secs")]
    pub timeout: u64,
}

pub fn default_timeout_secs() -> u64 {
    60
}

/// 所有 hook 配置
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HooksConfig {
    /// 单个 Hook subscription 发生 ExecutionFailed 时的最大执行次数（含首次）。
    #[serde(default)]
    pub max_attempts: Option<u8>,

    /// 同一个 Run 可继续处理的 Stop Hook Block 次数。
    #[serde(default)]
    pub max_stop_hook_blocks: Option<usize>,

    /// 额外透传给 hook 子进程的父环境变量 glob 模式（如 `CMUX_*`）。
    /// 默认空 = 仅基础白名单（PATH/HOME/SHELL/LANG/LC_ALL/TERM）；
    /// `AEMEATH_*` 按次变量恒为权威注入，父环境同名值不透传。
    #[serde(default, alias = "envPassthrough")]
    pub env_passthrough: Vec<String>,

    /// 需要以「上层整体替换」而非追加处理的事件集合。
    ///
    /// 默认（空）= 叠加：下层（全局）entries 在前，上层（项目/环境/CLI）entries 追加在后。
    /// 列出的事件改为覆盖语义：上层列表完整替换下层列表。
    #[serde(
        default,
        rename = "replace_events",
        alias = "replaceEvents",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub replace_events: Vec<HookEvent>,

    /// 按事件类型分组的 hook 列表
    #[serde(flatten)]
    pub events: HashMap<HookEvent, Vec<HookEntry>>,
}

#[cfg(test)]
#[path = "hooks_tests.rs"]
mod tests;
