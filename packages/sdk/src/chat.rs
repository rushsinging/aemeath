//! Chat 输入 / 请求类型与重导出。

use crate::ChatInputEventPort;

pub use crate::activity::{
    ActivityAudienceView, ActivityChangeKind, ActivityDetailView, ActivityId, ActivityKindView,
    ActivitySnapshotView, ActivitySourceView, ActivityStateView, ActivityTimingView, ActivityView,
    CompactStageView, HookPointView, InteractionKindView, ModelStreamStateView, RunPhaseKindView,
    RunPurposeView,
};
pub use crate::chat_event::{
    ChatEvent, ChatEventContext, MemoryCategoryView, MemoryLayerView, MemorySuggestionView,
    ReflectionApplyStatusView, ReflectionErrorCategoryView, ReflectionHistoryView,
    ReflectionStatusView, ReflectionTokenUsageView, ReflectionTriggerView, ResumedSessionStep,
    ResumedStepFinalizeCause, RunStatusView, RunTimingView, ToolCallStatusView,
};
pub use crate::chat_result::{ChatInputImage, ChatResult, ChatStream, ToolResultImage};
pub use crate::chat_view::{
    AgentProgressEventView, AgentProgressKindView, AgentToolCallProgressView, OptionItem,
    SubRunActivityEventView, SubRunActivityKindView, SubRunHistoryMessageView, SubRunHistoryView,
    SubRunIdentityView, SubRunStartedEventView, SubRunTerminalOutcomeView, ToolProgressEventView,
    WorkspaceContextView, WorkspaceStackEntryView,
};

/// 用户发送给 Agent 的一次 Chat 输入。
#[derive(Debug, Clone)]
pub struct ChatInput {
    pub text: String,
    /// 附加图片路径（可选）。
    pub image_paths: Vec<String>,
}

/// TUI 请求 Runtime 将一次 Skill 调用意图交给 LLM。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRequest {
    pub input_id: crate::InputId,
    pub skill: String,
    pub arguments: String,
    pub raw_input: String,
}

/// `/think` 的 reasoning 档位调节请求。
///
/// - `Toggle` / `On` / `Off` 保留旧 `/think`（无参 / on / off）三形态；
/// - `Level` 为显式档位选择（`/think high` 或档位对话框），最终生效档位
///   仍会被 provider 能力上限 clamp（见 `share::reasoning::ReasoningLevel`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingRequest {
    /// 在开/关之间切换（开 = `Medium`）。
    Toggle,
    /// 开启（= `Medium`），等价旧 `/think on`。
    On,
    /// 关闭（= `Off`），等价旧 `/think off`。
    Off,
    /// 显式档位（`off`..`max`）。
    Level(crate::ReasoningLevel),
}

/// Chat 运行期间追加到 runtime 的输入事件。
#[derive(Debug, Clone)]
pub enum ChatInputEvent {
    /// 普通用户消息，延展当前 Chat 为新的 Run。
    ///
    /// `id` 是唯一标识本次输入的 UUIDv7（#390 A2）。
    /// `images` 携带图片数据（`ChatInputImage` 含 `id` 占位符），使内联/粘贴/文件
    /// 图片均能经事件通道存活到达 LLM（#402 + #fix-tui-image-input-output）：
    /// `text` 中出现的 `[Image #N]` ↔ `images[i].id == "[Image #N]"`（1-based ↔ 0-based）。
    UserMessage {
        id: crate::InputId,
        text: String,
        images: Vec<crate::ChatInputImage>,
    },
    SkillRequest(SkillRequest),
    /// 忙碌期间输入的 slash/control command，永不作为 user message 发给 LLM。
    ControlCommand {
        raw: String,
    },
    /// 整段会话重置：清空 messages + pending 输入，通知 TUI。
    ///
    /// 由 `/clear` 触发（idle 立即执行 / busy 排队等当前run自然结束回 idle gate 后执行），
    /// **不打断当前run**（NEVER 调 CancellationToken）。
    Reset,
    /// 批量撤回所有 pending 输入：清空 PendingInputBuffer + 回传 texts 还原输入框。
    ///
    /// 由 busy 态 Up 键触发（#391 S3）。
    WithdrawAll,
    /// 用户请求手动 compact：idle 时立即执行，busy 时排队等run结束后执行。
    ///
    /// 由 `/compact` 触发，走 runtime 事件流（#497），不再调 `compact_messages()` trait。
    Compact,
    /// 用户请求立即执行一次 Reflection（Manual trigger）。
    ///
    /// 由 `/reflect-now` 触发（#1289）：idle 时受理为 PendingCommand 并冻结当前
    /// 可见历史快照提交共享单槽；busy 时直接提示跳过，**NEVER** 排队。
    /// 结果只写入 Memory-owned reflection history（`/reflect` 查询），不投影正文。
    ReflectNow,
    /// 用户请求切换模型：idle 时立即执行，busy 时排队等run结束后执行。
    ///
    /// 由 `/model` 触发，走 runtime 事件流（#567）。`selection` 是用户输入的
    /// `Provider/Model` 字符串，由 runtime 侧 `resolve_model_selection` 解析。
    /// 结果通过 `ModelSwitched` 事件回传 TUI。
    SwitchModel {
        selection: String,
    },
    /// 用户请求调节 reasoning 档位：idle 时立即执行，busy 时排队等run结束后执行。
    ///
    /// 由 `/think` 触发，走 runtime 事件流（#497）。`ThinkingRequest` 覆盖旧
    /// toggle/on/off 三形态与显式档位（`/think high` 或对话框选择）。
    /// runtime idle 分支更新会话级 reasoning 状态，后续调用通过不可变 InvocationScopeData 读取；
    /// 结果通过 `ThinkingChanged` 事件回传 TUI。
    SetThinking {
        request: ThinkingRequest,
    },
    /// 初始化项目。由 `/init` 触发。
    /// force = true 时强制重新初始化
    InitProject {
        force: bool,
    },
    /// 管理会话。由 `/session` 触发。
    /// args: "" / "list" / "new" / "rename <id> <name>" / "delete <id>" / "export <id>" / "import <file>"
    ManageSession {
        args: String,
    },
    /// 恢复指定会话。由 `/resume <id>` 触发。
    /// 需要走 idle gate（替换 loop messages）。
    ResumeSession {
        id: String,
    },
    /// 查询最近的 reflection 历史。由 `/reflect [limit]` 触发；不运行或应用 reflection。
    QueryReflectionHistory {
        limit: usize,
    },
    /// 查询可用模型列表。由 TUI 启动时或 `/model` 触发。
    ListModels,
}

// #567: 手动实现 PartialEq/Eq，不比较变体内数据（测试只检查是否产生了事件）。
impl PartialEq for ChatInputEvent {
    fn eq(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}
impl Eq for ChatInputEvent {}

impl ChatInputEvent {
    pub fn user_message(text: impl Into<String>, images: Vec<crate::ChatInputImage>) -> Self {
        Self::UserMessage {
            id: crate::InputId::new_v7(),
            text: text.into(),
            images,
        }
    }

    pub fn classify_text(text: impl Into<String>, images: Vec<crate::ChatInputImage>) -> Self {
        let text = text.into();
        if text.trim_start().starts_with('/') {
            Self::ControlCommand { raw: text }
        } else {
            Self::UserMessage {
                id: crate::InputId::new_v7(),
                text,
                images,
            }
        }
    }

    /// 排队展示文本：控制类事件在队列里回显给用户的样子（#1816）。
    ///
    /// 它是排队回显的唯一真相：runtime 派生、SDK 透传、TUI 只渲染，
    /// NEVER 由 TUI 另建一套文本映射（否则两处必然漂移）。
    /// 用户消息、技能请求与撤回指令不进入命令队列，返回 `None`。
    pub fn queue_display_text(&self) -> Option<String> {
        let command = match self {
            Self::ControlCommand { raw } => return Some(raw.clone()),
            Self::Reset => "/clear",
            Self::Compact => "/compact",
            Self::ReflectNow => "/reflect-now",
            Self::ListModels => "/model",
            Self::SwitchModel { selection } => {
                return Some(with_argument("/model", selection));
            }
            Self::SetThinking { request } => {
                return Some(match request {
                    ThinkingRequest::On => "/think on".to_string(),
                    ThinkingRequest::Off => "/think off".to_string(),
                    ThinkingRequest::Toggle => "/think".to_string(),
                    ThinkingRequest::Level(level) => format!("/think {level}"),
                });
            }
            Self::InitProject { force } => {
                return Some(if *force {
                    "/init --force".to_string()
                } else {
                    "/init".to_string()
                });
            }
            Self::ManageSession { args } => return Some(with_argument("/session", args)),
            Self::ResumeSession { id } => return Some(with_argument("/resume", id)),
            Self::QueryReflectionHistory { limit } => {
                return Some(with_argument("/reflect", &limit.to_string()));
            }
            Self::UserMessage { .. } | Self::SkillRequest(_) | Self::WithdrawAll => return None,
        };
        Some(command.to_string())
    }
}

/// 拼接命令与其参数，参数为空时只保留命令本身。
fn with_argument(command: &str, argument: &str) -> String {
    let argument = argument.trim();
    if argument.is_empty() {
        command.to_string()
    } else {
        format!("{command} {argument}")
    }
}

/// TUI 发起的一次 Chat 请求。
#[derive(Clone)]
pub struct ChatRequest {
    /// Session 唯一 typed ingress；首次、后续、命令和 Skill 输入均走此端口。
    pub ingress: std::sync::Arc<dyn ChatInputEventPort>,
}

#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;
