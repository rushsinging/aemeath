//! 历史回放中 AskUserQuestion 的恢复回归测试。
//!
//! 均经 `ResumeConversation` 与 `ConversationModel` 的生产恢复路径构造。

use super::*;
use crate::tui::adapter::runtime_view::{
    TuiChatMessage, TuiContentBlock, TuiMessageSource, TuiResumedSessionStep,
};
use crate::tui::model::conversation::block::{AskUserCompletion, AskUserSlot};
use crate::tui::model::output_timeline::OutputTimelineItem;

fn assistant_message(content: Vec<TuiContentBlock>) -> TuiChatMessage {
    TuiChatMessage {
        role: "assistant".to_string(),
        content,
        input_id: None,
        source: TuiMessageSource::User,
        hook_notice: None,
        skill_request: None,
    }
}

fn ask_tool_use(id: &str, input: serde_json::Value) -> TuiContentBlock {
    TuiContentBlock::ToolUse {
        id: id.to_string(),
        name: "AskUserQuestion".to_string(),
        input,
    }
}

fn tool_result_message(
    results: Vec<(&str, serde_json::Value, Option<&str>, bool)>,
) -> TuiChatMessage {
    TuiChatMessage {
        role: "user".to_string(),
        content: results
            .into_iter()
            .map(
                |(tool_use_id, content, text, is_error)| TuiContentBlock::ToolResult {
                    tool_use_id: tool_use_id.to_string(),
                    content,
                    is_error,
                    text: text.map(ToOwned::to_owned),
                },
            )
            .collect(),
        input_id: None,
        source: TuiMessageSource::User,
        hook_notice: None,
        skill_request: None,
    }
}

fn resume_model(messages: Vec<TuiChatMessage>) -> ConversationModel {
    let mut model = ConversationModel::default();
    ResumeConversation {
        steps: vec![TuiResumedSessionStep {
            agent_sub_sessions: Default::default(),
            run_id: "history-run".into(),
            step_id: "history-step".into(),
            messages,
            finalize_cause: None,
            duration_ms: None,
        }],
    }
    .update(&mut model);
    model
}

fn answered_batches(model: &ConversationModel) -> Vec<(String, Vec<AskUserSlot>)> {
    model
        .timeline
        .items()
        .iter()
        .filter_map(|item| match item {
            OutputTimelineItem::AskUserBatch {
                id,
                slots,
                completion: AskUserCompletion::Answered,
                ..
            } => Some((id.clone(), slots.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn resume_restores_complete_multi_question_batch_in_order() {
    let input = serde_json::json!({
        "questions": [
            {
                "question": "第一题：**完整**题面\n第二行仍在题面中",
                "options": [
                    {"title": "甲", "description": "甲说明"},
                    {"title": "乙", "description": "乙说明"}
                ],
                "multi_select": true,
                "default": "甲"
            },
            {
                "question": "第二题：开放回答",
                "options": [],
                "multi_select": false
            },
            {
                "question": "第三题",
                "options": [{"title": "丙"}]
            }
        ]
    });
    let model = resume_model(vec![
        assistant_message(vec![ask_tool_use("ask-multi", input)]),
        tool_result_message(vec![(
            "ask-multi",
            serde_json::json!({
                "status": "ok",
                "answers": ["甲、乙", "自由回答文本", "丙"]
            }),
            Some("Q1: 甲、乙\nQ2: 自由回答文本\nQ3: 丙"),
            false,
        )]),
    ]);

    let batches = answered_batches(&model);
    assert_eq!(batches.len(), 1);
    let (block_id, slots) = &batches[0];
    assert_eq!(block_id, "ask-user-ask-multi");
    assert_eq!(
        slots
            .iter()
            .map(|slot| (
                slot.id.as_str(),
                slot.question_seq,
                slot.question.as_str(),
                slot.answer.as_deref(),
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                "ask-multi",
                0,
                "第一题：**完整**题面\n第二行仍在题面中",
                Some("甲、乙"),
            ),
            ("ask-multi", 1, "第二题：开放回答", Some("自由回答文本")),
            ("ask-multi", 2, "第三题", Some("丙")),
        ]
    );
    assert_eq!(
        slots[0]
            .options
            .iter()
            .map(|option| (option.title.as_str(), option.description.as_deref()))
            .collect::<Vec<_>>(),
        vec![("甲", Some("甲说明")), ("乙", Some("乙说明"))]
    );
    assert_eq!(slots[0].llm_option_count, 2);
    assert!(slots[0].multi_select);
    assert_eq!(slots[0].default.as_deref(), Some("甲"));
    assert!(slots[1].options.is_empty());
    assert_eq!(slots[1].llm_option_count, 0);
    assert!(!slots[1].multi_select);
    assert_eq!(slots[1].default, None);
    assert_eq!(slots[2].options.len(), 1);
    assert_eq!(slots[2].llm_option_count, 1);
    assert_eq!(slots[2].options[0].title, "丙");
    assert_eq!(slots[2].options[0].description, None);
}

#[test]
fn resume_restores_legacy_single_question_answers_by_call_id() {
    let model = resume_model(vec![
        assistant_message(vec![
            ask_tool_use(
                "ask-old-object",
                serde_json::json!({"question": "旧对象题"}),
            ),
            ask_tool_use(
                "ask-old-string",
                serde_json::json!({"question": "旧字符串题"}),
            ),
            ask_tool_use("ask-old-text", serde_json::json!({"question": "旧文本题"})),
        ]),
        tool_result_message(vec![
            (
                "ask-old-text",
                serde_json::Value::Null,
                Some("旧文本答案"),
                false,
            ),
            (
                "ask-old-string",
                serde_json::json!("旧字符串答案"),
                None,
                false,
            ),
            (
                "ask-old-object",
                serde_json::json!({"answer": "旧对象答案"}),
                None,
                false,
            ),
        ]),
    ]);

    let batches = answered_batches(&model);
    assert_eq!(
        batches
            .iter()
            .map(|(id, slots)| (
                id.as_str(),
                slots[0].id.as_str(),
                slots[0].question_seq,
                slots.len(),
                slots[0].question.as_str(),
                slots[0].answer.as_deref(),
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                "ask-user-ask-old-object",
                "ask-old-object",
                0,
                1,
                "旧对象题",
                Some("旧对象答案"),
            ),
            (
                "ask-user-ask-old-string",
                "ask-old-string",
                0,
                1,
                "旧字符串题",
                Some("旧字符串答案"),
            ),
            (
                "ask-user-ask-old-text",
                "ask-old-text",
                0,
                1,
                "旧文本题",
                Some("旧文本答案"),
            ),
        ]
    );
}

#[test]
fn resume_restores_single_question_array_with_legacy_option_shapes() {
    let input = serde_json::json!({
        "questions": [{
            "question": "单题数组题面",
            "options": ["纯文本选项", {"title": "对象选项"}],
            "multi_select": true,
            "default": "纯文本选项"
        }]
    });
    let model = resume_model(vec![
        assistant_message(vec![ask_tool_use("ask-array", input)]),
        tool_result_message(vec![(
            "ask-array",
            serde_json::json!({"status": "ok", "answers": ["对象选项"]}),
            Some("Q1: 对象选项"),
            false,
        )]),
    ]);

    let batches = answered_batches(&model);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].0, "ask-user-ask-array");
    let slots = &batches[0].1;
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].id, "ask-array");
    assert_eq!(slots[0].question_seq, 0);
    assert_eq!(slots[0].question, "单题数组题面");
    assert_eq!(slots[0].answer.as_deref(), Some("对象选项"));
    assert_eq!(slots[0].options.len(), 2);
    assert_eq!(slots[0].options[0].title, "纯文本选项");
    assert_eq!(slots[0].options[0].description, None);
    assert_eq!(slots[0].options[1].title, "对象选项");
    assert_eq!(slots[0].options[1].description, None);
    assert_eq!(slots[0].llm_option_count, 2);
    assert!(slots[0].multi_select);
    assert_eq!(slots[0].default.as_deref(), Some("纯文本选项"));
}

#[test]
fn resume_single_question_uses_structured_answer_not_visible_summary_text() {
    let model = resume_model(vec![
        assistant_message(vec![ask_tool_use(
            "ask-single-new",
            serde_json::json!({"question": "单题新格式"}),
        )]),
        tool_result_message(vec![(
            "ask-single-new",
            serde_json::json!({"status": "ok", "answers": ["真实答案"]}),
            Some("Q1: 真实答案"),
            false,
        )]),
    ]);

    let batches = answered_batches(&model);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].1[0].answer.as_deref(), Some("真实答案"));
}

#[test]
fn resume_restores_each_ask_user_call_as_its_own_batch_in_block_order() {
    let model = resume_model(vec![
        assistant_message(vec![
            TuiContentBlock::Text {
                text: "先说明".to_string(),
            },
            ask_tool_use(
                "ask-first",
                serde_json::json!({"questions": [
                    {"question": "第一问甲"},
                    {"question": "第一问乙"}
                ]}),
            ),
            ask_tool_use(
                "ask-second",
                serde_json::json!({"question": "第二调用问题"}),
            ),
        ]),
        tool_result_message(vec![(
            "ask-second",
            serde_json::json!({"answers": ["第二调用答案"]}),
            Some("Q1: 第二调用答案"),
            false,
        )]),
        tool_result_message(vec![(
            "ask-first",
            serde_json::json!({"answers": ["甲答案", "乙答案"]}),
            Some("Q1: 甲答案\nQ2: 乙答案"),
            false,
        )]),
    ]);

    let batches = answered_batches(&model);
    assert_eq!(
        batches
            .iter()
            .map(|(id, slots)| (id.as_str(), slots.len()))
            .collect::<Vec<_>>(),
        vec![("ask-user-ask-first", 2), ("ask-user-ask-second", 1)]
    );
    assert_eq!(
        batches[0]
            .1
            .iter()
            .map(|slot| (
                slot.question_seq,
                slot.question.as_str(),
                slot.answer.as_deref(),
            ))
            .collect::<Vec<_>>(),
        vec![
            (0, "第一问甲", Some("甲答案")),
            (1, "第一问乙", Some("乙答案")),
        ]
    );
    assert_eq!(batches[1].1[0].id, "ask-second");
    assert_eq!(batches[1].1[0].question_seq, 0);
    assert_eq!(batches[1].1[0].question, "第二调用问题");
    assert_eq!(batches[1].1[0].answer.as_deref(), Some("第二调用答案"));
}

#[test]
fn resume_ask_user_truncation_takes_precedence_over_structured_answers() {
    for content in [
        serde_json::json!({"truncated":true,"answers":["片段"]}),
        serde_json::json!({"omitted_chars":20,"answer":"片段"}),
    ] {
        let model = resume_model(vec![
            assistant_message(vec![ask_tool_use(
                "partial",
                serde_json::json!({"question":"问题"}),
            )]),
            tool_result_message(vec![("partial", content, Some("片段"), false)]),
        ]);
        assert!(answered_batches(&model).is_empty());
    }
}

#[test]
fn resume_does_not_fabricate_answered_ask_batches_from_missing_or_invalid_answers() {
    let truncated = serde_json::json!({
        "text": "Q1: 可见片段",
        "truncated": true,
        "original_chars": 512,
        "original_bytes": 512,
        "omitted_chars": 400,
        "blob": {"status": "persisted", "locator": "blob://x"}
    });
    let model = resume_model(vec![
        assistant_message(vec![
            ask_tool_use(
                "ask-valid",
                serde_json::json!({"questions": [
                    {"question": "有效一"},
                    {"question": "有效二"}
                ]}),
            ),
            ask_tool_use(
                "ask-missing",
                serde_json::json!({"questions": [
                    {"question": "缺失一"},
                    {"question": "缺失二"}
                ]}),
            ),
            ask_tool_use(
                "ask-short",
                serde_json::json!({"questions": [
                    {"question": "短答一"},
                    {"question": "短答二"}
                ]}),
            ),
            ask_tool_use(
                "ask-blank",
                serde_json::json!({"questions": [
                    {"question": "空白一"},
                    {"question": "空白二"}
                ]}),
            ),
            ask_tool_use(
                "ask-empty-answers",
                serde_json::json!({"question": "空答案题"}),
            ),
            ask_tool_use("ask-error", serde_json::json!({"question": "错误题"})),
            ask_tool_use("ask-truncated", serde_json::json!({"question": "截断题"})),
            ask_tool_use(
                "ask-empty-legacy",
                serde_json::json!({"question": "空旧题"}),
            ),
            ask_tool_use(
                "ask-summary-only",
                serde_json::json!({"question": "摘要题"}),
            ),
        ]),
        tool_result_message(vec![
            (
                "ask-valid",
                serde_json::json!({
                    "status": "ok",
                    "answers": ["有效答案一", "有效答案二"]
                }),
                Some("Q1: 有效答案一\nQ2: 有效答案二"),
                false,
            ),
            (
                "ask-short",
                serde_json::json!({"status": "ok", "answers": ["只有第一题"]}),
                Some("Q1: 只有第一题"),
                false,
            ),
            (
                "ask-blank",
                serde_json::json!({"status": "ok", "answers": ["空白题答案", "   "]}),
                Some("Q1: 空白题答案\nQ2:    "),
                false,
            ),
            (
                "ask-empty-answers",
                serde_json::json!({"status": "ok", "answers": []}),
                Some(""),
                false,
            ),
            (
                "ask-error",
                serde_json::json!({"status": "ok", "answers": ["错误答案"]}),
                Some("Q1: 错误答案"),
                true,
            ),
            ("ask-truncated", truncated, Some("Q1: 可见片段"), false),
            (
                "ask-empty-legacy",
                serde_json::json!({"answer": "  "}),
                None,
                false,
            ),
            (
                "ask-summary-only",
                serde_json::Value::Null,
                Some("Q1: 仅可见摘要"),
                false,
            ),
        ]),
    ]);

    let batches = answered_batches(&model);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].0, "ask-user-ask-valid");
    assert_eq!(
        batches[0]
            .1
            .iter()
            .map(|slot| (slot.question_seq, slot.answer.as_deref()))
            .collect::<Vec<_>>(),
        vec![(0, Some("有效答案一")), (1, Some("有效答案二"))]
    );
}
