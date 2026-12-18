use crate::tui::model::conversation::ids::{ChatId, ChatRunId, ToolCallId, ToolStreamKey};
use crate::tui::model::conversation::resumed_history::{
    ResumedHistoryItem, ResumedHistoryItemKind, ResumedHistoryStep,
};
use crate::tui::model::conversation::tool_call::{ToolCall, ToolCallStatus};
use crate::tui::model::conversation::tool_result_payload::ToolResultPayload;
use crate::tui::model::display_history::DisplayHistoryModel;
use crate::tui::view_assembler::output_tool_lookup::ToolCallLookup;
use crate::tui::view_model::output::HookNoticeBlockView;
use crate::tui::view_model::{BlockNode, OutputBlockKind, SemanticStyle, TextBlockView};
use sdk::LocalResumeContentBlock as ContentBlock;

pub(crate) fn assemble_resumed_history_item(
    display_history: &DisplayHistoryModel,
    item: &ResumedHistoryItem,
) -> Option<BlockNode> {
    let step = display_history.step(item.step_index)?;
    match item.kind {
        ResumedHistoryItemKind::UserMessage { message_index } => {
            let message = step.message(message_index)?;
            let text = if message.source() == sdk::LocalResumeMessageSource::SkillRequest {
                message
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.skill_request.as_ref())?
                    .raw_input
                    .clone()
            } else {
                message.text_content()
            };
            text_leaf(
                item.id.clone(),
                OutputBlockKind::UserMessage(TextBlockView {
                    key: item.id.clone(),
                    text,
                    style: SemanticStyle::Normal,
                }),
            )
        }
        ResumedHistoryItemKind::AssistantText {
            message_index,
            block_index,
        } => match step.message(message_index)?.content.get(block_index)? {
            ContentBlock::Text { text } => text_leaf(
                item.id.clone(),
                OutputBlockKind::AssistantMessage(TextBlockView {
                    key: item.id.clone(),
                    text: text.clone(),
                    style: SemanticStyle::Normal,
                }),
            ),
            _ => None,
        },
        ResumedHistoryItemKind::Thinking {
            message_index,
            block_index,
        } => match step.message(message_index)?.content.get(block_index)? {
            ContentBlock::Thinking { thinking, .. } => text_leaf(
                item.id.clone(),
                OutputBlockKind::ThinkingMessage(TextBlockView {
                    key: item.id.clone(),
                    text: thinking.clone(),
                    style: SemanticStyle::Muted,
                }),
            ),
            _ => None,
        },
        ResumedHistoryItemKind::ToolCall { .. } | ResumedHistoryItemKind::ToolResult { .. } => {
            materialize_tool_item(step, item)
        }
        ResumedHistoryItemKind::HookNotice {
            ref title,
            ref text,
            ref kind,
        } => text_leaf(
            item.id.clone(),
            OutputBlockKind::HookNotice(HookNoticeBlockView {
                key: item.id.clone(),
                title: title.clone(),
                body: text.clone(),
                kind: kind.clone(),
            }),
        ),
        ResumedHistoryItemKind::StepPlaceholder => None,
        ResumedHistoryItemKind::TerminalNotice => {
            let text = terminal_text(step.finalize_cause?, step.duration_ms);
            text_leaf(
                item.id.clone(),
                OutputBlockKind::SystemNotice(TextBlockView {
                    key: item.id.clone(),
                    text,
                    style: SemanticStyle::Muted,
                }),
            )
        }
    }
}

fn materialize_tool_item(
    step: &ResumedHistoryStep,
    item: &ResumedHistoryItem,
) -> Option<BlockNode> {
    let (message_index, block_index, result_item) = match item.kind {
        ResumedHistoryItemKind::ToolCall {
            message_index,
            block_index,
        } => (message_index, block_index, false),
        ResumedHistoryItemKind::ToolResult {
            message_index,
            block_index,
        } => (message_index, block_index, true),
        _ => return None,
    };
    let block = step.message(message_index)?.content.get(block_index)?;
    let (provider_id, tool_name, tool_input) = match block {
        ContentBlock::ToolUse { id, name, input } => (id.as_str(), name.as_str(), input),
        ContentBlock::ToolResult { tool_use_id, .. } => {
            let (name, input) = find_tool_use(step, tool_use_id)?;
            (tool_use_id.as_str(), name, input)
        }
        _ => return None,
    };
    let result = find_tool_result(step, provider_id);
    let tool_id = ToolCallId::from_legacy_or_new(provider_id);
    let mut call = ToolCall::pending(
        tool_id.clone(),
        ToolStreamKey::new(
            ChatId::from_legacy_or_new(&step.run_id),
            ChatRunId::from_legacy_or_new(&step.step_id),
            tool_name,
            block_index,
        ),
    );
    call.update_args(tool_input.to_string());
    call.status = if let Some((content, is_error, text)) = result {
        let output = text
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                crate::tui::model::conversation::history_parse::tool_result_content_to_string(
                    content,
                )
            });
        call.complete(ToolResultPayload::new(
            output,
            crate::tui::model::conversation::history_parse::normalize_tool_result_content(content),
            is_error,
            crate::tui::model::conversation::history_parse::tool_result_image_count(content),
        ));
        if is_error {
            ToolCallStatus::Error
        } else {
            ToolCallStatus::Success
        }
    } else {
        ToolCallStatus::Cancelled
    };
    let lookup = ResumedToolLookup {
        chat_id: &call.stream_key.chat_id,
        run_id: &call.stream_key.run_id,
        tool_id: &tool_id,
        call: &call,
    };
    // 题面和回执在同一步中按调用 ID 配对。只在调用位置展示一次完整问答。
    if tool_name == "AskUserQuestion" {
        use crate::tui::model::conversation::{ask_user_history, history_parse::HistoryToolResult};
        let reply = result.map(|(content, is_error, text)| HistoryToolResult {
            content,
            is_error,
            text,
        });
        if let Some(slots) =
            ask_user_history::restored_ask_user_batch(provider_id, tool_input, reply)
        {
            if result_item {
                return None;
            }
            let batch = ask_user_history::answered_item(item.id.clone(), slots);
            return super::output::OutputViewAssembler::assemble_item(&batch, &lookup, None);
        }
    }
    let source_item = if result_item {
        crate::tui::model::output_timeline::OutputTimelineItem::ToolResult {
            reference: crate::tui::model::output_timeline::TimelineToolCallRef::new(
                call.stream_key.chat_id.clone(),
                call.stream_key.run_id.clone(),
                tool_id.clone(),
            ),
        }
    } else {
        crate::tui::model::output_timeline::OutputTimelineItem::ToolCall {
            reference: crate::tui::model::output_timeline::TimelineToolCallRef::new(
                call.stream_key.chat_id.clone(),
                call.stream_key.run_id.clone(),
                tool_id.clone(),
            ),
        }
    };
    super::output::OutputViewAssembler::assemble_item(&source_item, &lookup, None)
}

fn find_tool_use<'a>(
    step: &'a ResumedHistoryStep,
    provider_id: &str,
) -> Option<(&'a str, &'a serde_json::Value)> {
    step.messages()
        .flat_map(|message| message.content.iter())
        .find_map(|block| match block {
            ContentBlock::ToolUse { id, name, input } if id == provider_id => {
                Some((name.as_str(), input))
            }
            _ => None,
        })
}

fn find_tool_result<'a>(
    step: &'a ResumedHistoryStep,
    provider_id: &str,
) -> Option<(&'a serde_json::Value, bool, Option<&'a str>)> {
    step.messages()
        .flat_map(|message| message.content.iter())
        .find_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                text,
            } if tool_use_id == provider_id => Some((content, *is_error, text.as_deref())),
            _ => None,
        })
}

struct ResumedToolLookup<'a> {
    chat_id: &'a ChatId,
    run_id: &'a ChatRunId,
    tool_id: &'a ToolCallId,
    call: &'a ToolCall,
}

impl ToolCallLookup for ResumedToolLookup<'_> {
    fn call<'a>(
        &'a self,
        chat_id: &ChatId,
        run_id: &ChatRunId,
        tool_id: &ToolCallId,
    ) -> Option<&'a ToolCall> {
        (self.chat_id == chat_id && self.run_id == run_id && self.tool_id == tool_id)
            .then_some(self.call)
    }
}

fn terminal_text(
    cause: crate::tui::adapter::runtime_view::TuiResumedStepFinalizeCause,
    duration_ms: Option<u64>,
) -> String {
    use crate::tui::model::conversation::terminal::{terminal_notice, TerminalCause};

    let cause = match cause {
        crate::tui::adapter::runtime_view::TuiResumedStepFinalizeCause::Completed => {
            TerminalCause::Completed
        }
        crate::tui::adapter::runtime_view::TuiResumedStepFinalizeCause::UserCancelledStep => {
            TerminalCause::UserCancelled
        }
        crate::tui::adapter::runtime_view::TuiResumedStepFinalizeCause::RunTerminated => {
            TerminalCause::RunTerminated
        }
    };
    terminal_notice(cause, duration_ms.map(std::time::Duration::from_millis)).unwrap_or_default()
}

fn text_leaf(block_id: String, kind: OutputBlockKind) -> Option<BlockNode> {
    let block_version = kind.cache_version();
    Some(BlockNode {
        block_id,
        block_version,
        kind,
        children: Vec::new(),
    })
}
