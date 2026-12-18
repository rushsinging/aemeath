//! 历史回放中 AskUserQuestion 的恢复解析。
//!
//! 历史记录保存工具调用参数与对应调用的工具结果。恢复必须按调用 ID 和题目顺序
//! 还原完整题面、选项与回答；缺失、错位或截断的结果不能伪造成已答。

use serde_json::{Map, Value};

use super::block::{AskUserCompletion, AskUserPhase, AskUserSlot};
use super::history_parse::HistoryToolResult;
use crate::tui::model::output_timeline::OutputTimelineItem;

/// 索引窗口与直接回放共享只读状态，不创建可回复的交互。
pub(crate) fn answered_item(id: String, slots: Vec<AskUserSlot>) -> OutputTimelineItem {
    OutputTimelineItem::AskUserBatch {
        id,
        request_id: None,
        selections: Vec::new(),
        confirm_cursor: slots.len(),
        slots,
        active_index: 0,
        phase: AskUserPhase::Answering,
        cursor: 0,
        selected: Vec::new(),
        chat_input_active: false,
        chat_input_text: String::new(),
        chat_input_cursor: 0,
        completion: AskUserCompletion::Answered,
    }
}

/// 还原单次 AskUserQuestion 调用的全部已答槽位。
///
/// `call_id` 为 ToolUse 的调用 ID，对应结果的 `tool_use_id`；任一题目、回答缺失或
/// 结构不符时返回 `None`，由调用方跳过该批次。
pub(crate) fn restored_ask_user_batch(
    call_id: &str,
    input: &Value,
    result: Option<HistoryToolResult<'_>>,
) -> Option<Vec<AskUserSlot>> {
    let questions = restored_questions(input)?;
    let answers = restored_answers(result?, questions.len())?;
    Some(
        questions
            .into_iter()
            .zip(answers)
            .enumerate()
            .map(|(question_seq, (question, answer))| AskUserSlot {
                id: call_id.to_string(),
                question_seq,
                question: question.prompt,
                options: question.options,
                llm_option_count: question.llm_option_count,
                multi_select: question.multi_select,
                default: question.default,
                answer: Some(answer),
            })
            .collect(),
    )
}

struct RestoredQuestion {
    prompt: String,
    options: Vec<sdk::OptionItem>,
    llm_option_count: usize,
    multi_select: bool,
    default: Option<String>,
}

fn restored_questions(input: &Value) -> Option<Vec<RestoredQuestion>> {
    let fields = input.as_object()?;
    match fields.get("questions") {
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return None;
            }
            items
                .iter()
                .map(|item| restored_question(item.as_object()?))
                .collect()
        }
        Some(Value::Null) | None => restored_question(fields).map(|question| vec![question]),
        Some(_) => None,
    }
}

fn restored_question(fields: &Map<String, Value>) -> Option<RestoredQuestion> {
    let prompt = fields
        .get("question")
        .and_then(Value::as_str)
        .filter(|question| !question.trim().is_empty())?
        .to_string();
    let options = match fields.get("options") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| serde_json::from_value::<sdk::OptionItem>(value.clone()).ok())
            .collect::<Option<Vec<_>>>()?,
        Some(_) => return None,
    };
    let llm_option_count = options.len();
    let multi_select = fields
        .get("multi_select")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let default = fields
        .get("default")
        .and_then(Value::as_str)
        .filter(|default| !default.trim().is_empty())
        .map(ToOwned::to_owned);
    Some(RestoredQuestion {
        prompt,
        options,
        llm_option_count,
        multi_select,
        default,
    })
}

fn restored_answers(result: HistoryToolResult<'_>, question_count: usize) -> Option<Vec<String>> {
    if result.is_error {
        return None;
    }
    match result.content {
        Value::Object(fields) => restored_answers_from_fields(fields, result.text, question_count),
        Value::String(answer) => fallback_single_answer(answer, question_count),
        Value::Array(items) => {
            let text = items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            fallback_single_answer(&text, question_count)
        }
        Value::Null => legacy_text_answer(result.text, question_count),
        _ => None,
    }
}

fn restored_answers_from_fields(
    fields: &Map<String, Value>,
    visible_text: Option<&str>,
    question_count: usize,
) -> Option<Vec<String>> {
    if is_materialized_result_metadata(fields) {
        return None;
    }
    if let Some(value) = fields.get("answers") {
        let answers = value.as_array()?;
        if answers.len() != question_count {
            return None;
        }
        return answers
            .iter()
            .map(|answer| {
                answer
                    .as_str()
                    .filter(|answer| !answer.trim().is_empty())
                    .map(ToOwned::to_owned)
            })
            .collect();
    }
    if let Some(answer) = fields
        .get("answer")
        .and_then(Value::as_str)
        .filter(|answer| !answer.trim().is_empty())
    {
        return single_question_answer(answer, question_count);
    }
    if let Some(text) = fields.get("text").and_then(Value::as_str) {
        return fallback_single_answer(text, question_count);
    }
    legacy_text_answer(visible_text, question_count)
}

fn single_question_answer(answer: &str, question_count: usize) -> Option<Vec<String>> {
    if question_count != 1 || answer.trim().is_empty() {
        return None;
    }
    Some(vec![answer.to_string()])
}

fn fallback_single_answer(answer: &str, question_count: usize) -> Option<Vec<String>> {
    if looks_like_question_answer_summary(answer) {
        return None;
    }
    single_question_answer(answer, question_count)
}

fn legacy_text_answer(text: Option<&str>, question_count: usize) -> Option<Vec<String>> {
    fallback_single_answer(text?, question_count)
}

/// 判断可见文本是否是 Runtime 生成的 `Q1: ...` 回答摘要。
///
/// 摘要可能被截断，不能反推出原始回答。
fn looks_like_question_answer_summary(text: &str) -> bool {
    text.trim_start().starts_with("Q1: ")
}

/// 工具结果过长时 Runtime 会把 `content` 替换成分页元数据，此时答案已不可得。
fn is_materialized_result_metadata(fields: &Map<String, Value>) -> bool {
    fields.contains_key("truncated")
        || fields.contains_key("omitted_chars")
        || fields.contains_key("original_chars")
        || fields.contains_key("blob")
}
