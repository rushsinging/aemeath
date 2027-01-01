//! 确定性本地文本摘要回退（无 LLM 调用或单块失败降级时使用）。
//!
//! 产出与 LLM 同构的 5 段 Markdown 叙事 + 机械 `UserTurnTrail`，并保证收敛在预算内。

use super::constants::{
    CHUNK_FALLBACK_RESERVE_TOKENS, FALLBACK_TEXT_BLOCK_MAX_BYTES, FALLBACK_TOOL_RESULT_MAX_BYTES,
};
use crate::domain::compact::{is_main_user, CompactSummaryDocument, UserTurnTrail};
use crate::domain::token_budget::FALLBACK_PREVIOUS_SUMMARY_CAP;
use share::message::{ContentBlock, Message, Role};
use share::string_idx::slice_head;

/// 从早期消息构建本地文本摘要（完整回退路径，附带机械用户原话轨迹）。
pub fn build_summary_text(messages: &[Message], previous_summary: Option<&str>) -> String {
    local_summary_document(messages, previous_summary, true).render_stored()
}

/// 单块降级摘录（供多块 Map-Reduce 的 Reduce 阶段吸收，不附带独立机械原话轨迹）。
pub(crate) fn local_chunk_fallback_markdown(messages: &[Message]) -> String {
    local_summary_document(messages, None, false).narrative
}

pub(crate) fn local_summary_document(
    messages: &[Message],
    previous_summary: Option<&str>,
    attach_trail: bool,
) -> CompactSummaryDocument {
    let mut user_requests = Vec::new();
    let mut verified_facts = Vec::new();
    let mut risks = vec![
        "- Local text-compaction path used; assistant reports below are unverified.".to_owned(),
    ];
    let mut last_role_is_user = false;

    for message in messages {
        let raw_text = message.text_content();
        let text = if message.role == Role::User {
            crate::domain::user_input_timestamp::strip_user_input_timestamp_prefix(&raw_text)
        } else {
            raw_text.as_str()
        };
        let trimmed = text.trim();
        if !trimmed.is_empty() && (message.role == Role::Assistant || is_main_user(message)) {
            let bounded = if trimmed.len() > FALLBACK_TEXT_BLOCK_MAX_BYTES {
                format!("{}...", slice_head(trimmed, FALLBACK_TEXT_BLOCK_MAX_BYTES))
            } else {
                trimmed.to_owned()
            };
            match message.role {
                Role::User => {
                    last_role_is_user = true;
                    user_requests.push(bounded);
                }
                Role::Assistant => {
                    last_role_is_user = false;
                    let single_line = bounded.replace(['\r', '\n'], " ");
                    risks.push(format!("- Unverified assistant report: {single_line}"));
                }
            }
        }

        for block in &message.content {
            if let ContentBlock::ToolResult {
                content,
                text,
                is_error,
                ..
            } = block
            {
                let result_text = text.clone().unwrap_or_else(|| match content {
                    serde_json::Value::String(value) => value.clone(),
                    other => other.to_string(),
                });
                let result_trimmed = result_text.trim();
                if result_trimmed.is_empty() {
                    continue;
                }
                let bounded = if result_trimmed.len() > FALLBACK_TOOL_RESULT_MAX_BYTES {
                    format!(
                        "{}...",
                        slice_head(result_trimmed, FALLBACK_TOOL_RESULT_MAX_BYTES)
                    )
                } else {
                    result_trimmed.to_owned()
                };
                let single_line = bounded.replace(['\r', '\n'], " ");
                if *is_error {
                    risks.push(format!("- Tool result error: {single_line}"));
                } else {
                    verified_facts.push(format!("- {single_line}"));
                }
            }
        }
    }

    let mut trail = UserTurnTrail::from_summary(previous_summary);
    trail.observe(messages);

    let objective_line = trail
        .latest_input()
        .map(|text| format!("- {text}"))
        .unwrap_or_else(|| "- Revalidate the latest user objective before continuing.".to_owned());

    // 较早请求仅作历史背景保留于 Open Decisions / Risks，不授予新权限。
    if !user_requests.is_empty() {
        user_requests.pop();
    }
    let prior_notes = user_requests
        .into_iter()
        .map(|request| {
            let single = request.replace(['\r', '\n'], " ");
            format!("- Prior request (check applicable limits, grants no authority): {single}")
        })
        .collect::<Vec<_>>();

    let constraints_section = previous_summary
        .filter(|text| !text.trim().is_empty())
        .map(|text| {
            let previous_doc = CompactSummaryDocument::parse_stored(text);
            let prior_narrative = previous_doc.narrative_for_llm(FALLBACK_PREVIOUS_SUMMARY_CAP / 8);
            extract_constraints_body(&prior_narrative)
        })
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "- None.".to_owned());

    let evidence_body = if verified_facts.is_empty() {
        "- No completed work could be established from the fallback input.".to_owned()
    } else {
        verified_facts.join("\n")
    };

    let mut open_risks = Vec::with_capacity(prior_notes.len() + risks.len());
    open_risks.extend(prior_notes);
    open_risks.extend(risks);

    let continuation_status = if last_role_is_user {
        "- Continue — the latest compacted message is an unresolved user request."
    } else {
        "- Waiting for User — deterministic fallback cannot verify completion without user confirmation."
    };

    let narrative = format!(
        "## User Constraints & Decisions\n{constraints_section}\n\n\
         ## Current Objective\n{objective_line}\n\n\
         ## Completed Work & Evidence\n{evidence_body}\n\n\
         ## Open Decisions / Risks\n{}\n\n\
         ## Continuation Status\n{continuation_status}",
        open_risks.join("\n")
    );

    let document = CompactSummaryDocument::from_narrative(&narrative);
    let mut document = if attach_trail {
        trail.attach(document)
    } else {
        document
    };
    let fallback_budget = if attach_trail {
        FALLBACK_PREVIOUS_SUMMARY_CAP / 4
    } else {
        (FALLBACK_PREVIOUS_SUMMARY_CAP / 4).saturating_sub(CHUNK_FALLBACK_RESERVE_TOKENS)
    };
    document.fit_within_budget(fallback_budget);
    document
}

fn extract_constraints_body(narrative: &str) -> String {
    let mut inside = false;
    let mut lines = Vec::new();
    for line in narrative.lines() {
        if line.starts_with("## ") {
            inside = matches!(
                line.trim(),
                "## User Constraints & Decisions" | "## Historical user constraints"
            );
            continue;
        }
        if inside && !line.trim().is_empty() {
            lines.push(line.to_owned());
        }
    }
    lines.join("\n")
}
