use std::borrow::Cow;

use crate::tui::model::conversation::ids::{ChatId, ChatRunId, ToolCallId};

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct TimelineRuntimeContext {
    pub chat_id: ChatId,
    pub run_id: ChatRunId,
}

impl TimelineRuntimeContext {
    pub fn new(chat_id: ChatId, run_id: ChatRunId) -> Self {
        Self { chat_id, run_id }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct TimelineToolCallRef {
    pub context: TimelineRuntimeContext,
    pub tool_call_id: ToolCallId,
}

impl TimelineToolCallRef {
    pub fn new(chat_id: ChatId, run_id: ChatRunId, tool_call_id: ToolCallId) -> Self {
        Self {
            context: TimelineRuntimeContext::new(chat_id, run_id),
            tool_call_id,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OutputTimelineItem {
    UserMessage {
        id: String,
        text: String,
    },
    AssistantText {
        id: String,
        context: Option<TimelineRuntimeContext>,
        text: String,
    },
    Thinking {
        id: String,
        context: Option<TimelineRuntimeContext>,
        text: String,
    },
    ToolCall {
        reference: TimelineToolCallRef,
    },
    ToolResult {
        reference: TimelineToolCallRef,
    },
    HookNotice {
        id: String,
        title: String,
        text: String,
        kind: crate::tui::adapter::runtime_view::TuiHookNoticeKind,
    },
    System {
        id: String,
        text: String,
    },
    Error {
        id: String,
        text: String,
    },
    QueuedUserMessage {
        id: String,
        input_id: String,
        text: String,
    },
    OrphanToolResult {
        id: String,
        tool_name: String,
        output: String,
        content: serde_json::Value,
        is_error: bool,
        /// runtime supervisor 测量的工具执行耗时（毫秒，#1666）；
        /// result 先于 call 到达时暂存于此，promote 时读回。
        duration_ms: Option<u64>,
    },
    AskUserBatch {
        id: String,
        request_id: Option<crate::tui::model::conversation::interaction::UiInteractionRequestId>,
        slots: Vec<crate::tui::model::conversation::block::AskUserSlot>,
        selections: Vec<Option<crate::tui::model::conversation::block::AskUserSelection>>,
        active_index: usize,
        phase: crate::tui::model::conversation::block::AskUserPhase,
        cursor: usize,
        selected: Vec<bool>,
        chat_input_active: bool,
        chat_input_text: String,
        /// Type something 输入框的光标位置（byte offset，0..=text.len()）。
        chat_input_cursor: usize,
        confirm_cursor: usize,
        completion: crate::tui::model::conversation::block::AskUserCompletion,
    },
}

#[cfg(test)]
std::thread_local! {
    pub(super) static ID_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl OutputTimelineItem {
    pub fn id(&self) -> Cow<'_, str> {
        #[cfg(test)]
        ID_READS.set(ID_READS.get() + 1);
        match self {
            OutputTimelineItem::UserMessage { id, .. }
            | OutputTimelineItem::AssistantText { id, .. }
            | OutputTimelineItem::Thinking { id, .. }
            | OutputTimelineItem::HookNotice { id, .. }
            | OutputTimelineItem::System { id, .. }
            | OutputTimelineItem::Error { id, .. }
            | OutputTimelineItem::QueuedUserMessage { id, .. }
            | OutputTimelineItem::OrphanToolResult { id, .. }
            | OutputTimelineItem::AskUserBatch { id, .. } => Cow::Borrowed(id),
            OutputTimelineItem::ToolCall { reference } => Cow::Owned(tool_call_item_id(reference)),
            OutputTimelineItem::ToolResult { reference } => {
                Cow::Owned(tool_result_item_id(reference))
            }
        }
    }
}

pub(super) fn tool_call_item_id(reference: &TimelineToolCallRef) -> String {
    format!(
        "tool-call-{}/{}/{}",
        reference.context.chat_id.as_ref(),
        reference.context.run_id.as_ref(),
        reference.tool_call_id.as_ref()
    )
}

pub(super) fn tool_result_item_id(reference: &TimelineToolCallRef) -> String {
    format!(
        "tool-result-{}/{}/{}",
        reference.context.chat_id.as_ref(),
        reference.context.run_id.as_ref(),
        reference.tool_call_id.as_ref()
    )
}
