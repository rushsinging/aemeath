//! Compact 模型协议与适配器入口。
//!
//! 负责 provider 请求构造、调用与纯 Markdown 叙事校验；
//! 窗口切分、多块 Map-Reduce、本地降级与重试编排由 `application::compact_generation` 承担。

#[path = "compact_retry.rs"]
mod compact_retry;
use compact_retry::CompactRetry;

#[allow(unused_imports)]
pub use crate::application::compact_fallback::build_summary_text;
#[cfg(test)]
use crate::application::compact_generation::percentile_ms;
#[allow(unused_imports)]
pub(crate) use crate::application::compact_generation::{
    compact_frozen_window, emit_progress, frozen_compact_cut,
};
#[allow(unused_imports)]
pub use crate::application::compact_generation::{
    compact_window, compact_window_with_budget, CompactResult, CompactTail, CompactWindow,
};

use super::constants::{
    COMPACT_CONDENSE_PROMPT, COMPACT_PROMPT, COMPACT_REDUCE_PROMPT, FALLBACK_PREVIOUS_SUMMARY_CAP,
    REFRESH_BUDGET_RATIO,
};
use crate::application::compact_generation::CompactModel;
use crate::domain::compact::llm_error::CompactLlmError;
use crate::domain::compact::CompactSummaryDocument;
#[cfg(test)]
use crate::domain::compact::{CompactStageData, CompactWorkData};
#[cfg(test)]
use crate::domain::CompactSummaryQuality;
use share::message::{ContentBlock, Message, MessageSource, Role};
use share::string_idx::slice_head;
use tokio_util::sync::CancellationToken;

/// 构建纯 Markdown 预算精简请求（提示预算按 `summary_budget × 0.8` 留余量）。
pub(crate) fn build_condense_request(narrative: &str, budget: usize) -> Vec<Message> {
    let prompt_budget = (budget * REFRESH_BUDGET_RATIO / 10).max(1);
    let instruction = COMPACT_CONDENSE_PROMPT.replace("{BUDGET}", &prompt_budget.to_string());
    let prompt =
        format!("{instruction}\n<summary_to_compress>\n{narrative}\n</summary_to_compress>");
    vec![Message::user(prompt)]
}

/// 构建多块归并请求：将按时间排序的块摘要合并为一份完整 5 段 Markdown 摘要。
pub(crate) fn build_reduce_request(chunk_summaries: &[String]) -> Vec<Message> {
    let mut joined = String::new();
    for (index, summary) in chunk_summaries.iter().enumerate() {
        joined.push_str(&format!(
            "<chunk_summary index=\"{}\">\n{}\n</chunk_summary>\n\n",
            index + 1,
            summary.trim()
        ));
    }
    let prompt = format!(
        "{COMPACT_REDUCE_PROMPT}\n{joined}Merge the chunk summaries into one complete five-section Markdown summary now."
    );
    vec![Message::user(prompt)]
}

/// 从早期对话历史构建单阶段 LLM 压缩请求消息。
///
/// `previous_summary_budget` 是 `<previous_summary>` 嵌入本次请求的 token 上限，
/// 由 compact 调用模型的输入窗口决定。
pub fn build_compact_request(
    early_messages: &[Message],
    previous_summary: Option<&str>,
    previous_summary_budget: usize,
) -> Vec<Message> {
    let mut conversation_text = String::new();
    for (index, message) in early_messages.iter().enumerate() {
        let role = match message.role {
            Role::User
                if message
                    .metadata
                    .as_ref()
                    .is_some_and(|meta| meta.source != MessageSource::User) =>
            {
                "SystemGenerated"
            }
            Role::User => "User",
            Role::Assistant => "Assistant",
        };
        conversation_text.push_str(&format!("[message {}]\n", index + 1));

        for block in &message.content {
            match block {
                ContentBlock::Text { text } => {
                    let text = if message.role == Role::User {
                        crate::domain::user_input_timestamp::strip_user_input_timestamp_prefix(text)
                    } else {
                        text.as_str()
                    };
                    conversation_text.push_str(&format!("[{role}]: {text}\n\n"));
                }
                ContentBlock::ToolUse { name, input, .. } => {
                    let input_str = input.to_string();
                    let truncated = if input_str.len() > 500 {
                        format!("{}...", slice_head(&input_str, 500))
                    } else {
                        input_str
                    };
                    conversation_text.push_str(&format!("[{role} calls {name}]: {truncated}\n\n"));
                }
                ContentBlock::ToolResult {
                    content, is_error, ..
                } => {
                    let label = if *is_error { "error" } else { "result" };
                    let content_str = match content {
                        serde_json::Value::String(text) => text.clone(),
                        _ => content.to_string(),
                    };
                    let limit = 1000;
                    let truncated = if content_str.len() > limit {
                        format!("{}...", slice_head(&content_str, limit))
                    } else {
                        content_str
                    };
                    conversation_text.push_str(&format!("[tool {label}]: {truncated}\n\n"));
                }
                ContentBlock::Image { .. } => {
                    conversation_text.push_str(&format!("[{role}]: [image]\n\n"));
                }
                ContentBlock::Thinking { .. } => {}
                ContentBlock::Reminder {
                    kind,
                    version,
                    at,
                    seq,
                    body,
                } => {
                    let envelope =
                        ContentBlock::reminder_to_llm_envelope(kind, *version, at, *seq, body);
                    conversation_text.push_str(&format!("[{role}]: {envelope}\n\n"));
                }
            }
        }
    }

    let previous_block = previous_summary
        .filter(|summary| !summary.trim().is_empty())
        .map(|summary| {
            let previous_budget = previous_summary_budget.min(FALLBACK_PREVIOUS_SUMMARY_CAP / 4);
            let narrative =
                CompactSummaryDocument::parse_stored(summary).narrative_for_llm(previous_budget);
            if narrative.trim().is_empty() {
                String::new()
            } else {
                format!(
                    "<previous_summary>\n{narrative}\n</previous_summary>\n\n\
                     Integrate `<previous_summary>` with the newer conversation history below into \
                     ONE complete, updated five-section Markdown summary.\n\n"
                )
            }
        })
        .unwrap_or_default();

    let prompt = format!(
        "{COMPACT_PROMPT}\n{previous_block}<conversation_history>\n{conversation_text}</conversation_history>\n\nWrite the complete five-section Markdown summary now."
    );
    vec![Message::user(prompt)]
}

/// 使用 LLM 进行语义化压缩（对早期消息生成结构化摘要）。
pub async fn compact_messages_with_llm(
    messages: &[Message],
    previous_summary: Option<&str>,
    context_size: usize,
    binding: Option<&crate::domain::CompactLlmBinding>,
    progress: Option<&dyn crate::domain::compact::CompactProgressFn>,
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    cancel: &CancellationToken,
    tail: CompactTail<'_>,
) -> Result<CompactResult, crate::domain::CompactSkipReason> {
    crate::application::compact_generation::compact_messages_with_llm::<ProviderCompactModel>(
        messages,
        previous_summary,
        context_size,
        binding,
        progress,
        task_snapshot,
        cancel,
        tail,
    )
    .await
}

async fn llm_generate(
    binding: &crate::domain::CompactLlmBinding,
    request: Vec<Message>,
    retry: &CompactRetry<'_>,
) -> Result<provider::LlmTextOutputData, CompactLlmError> {
    let request_messages = request.len();
    let request_tokens = crate::domain::token_budget::estimate_messages_tokens(&request);
    let mut wire_request = compact_invoke_request(
        &binding.model.model,
        request,
        binding.max_output_tokens,
        binding.reasoning,
    );
    wire_request.cancellation = retry.cancel.clone();
    let output = retry
        .send(|| async {
            let started = std::time::Instant::now();
            let result = binding
                .invoker
                .invoke_text(&binding.model, &wire_request)
                .await;
            log::debug!(
                target: crate::LOG_TARGET,
                "[compact] llm 调用：model={}/{} messages={request_messages} input_tokens={request_tokens} max_output={} reasoning={:?} elapsed_ms={} outcome={}",
                binding.model.provider,
                binding.model.model,
                binding.max_output_tokens,
                binding.reasoning,
                started.elapsed().as_millis(),
                if result.is_ok() { "ok" } else { "error" },
            );
            result
        })
        .await?;
    if let Some(usage) = output.token_usage.as_ref() {
        retry.record_usage(usage);
        log::info!(
            target: crate::LOG_TARGET,
            "[compact] llm 用量：model={}/{} reasoning={:?} input={:?} output={:?} thinking={:?} cache_read={:?} cache_write={:?}",
            binding.model.provider,
            binding.model.model,
            binding.reasoning,
            usage.input_tokens,
            usage.output_tokens,
            usage.reasoning_tokens,
            usage.cache_read_tokens,
            usage.cache_write_tokens,
        );
    }
    if output.text.trim().is_empty() {
        log::warn!(
            target: crate::LOG_TARGET,
            "[compact] failure=empty_response text_deltas={} non_text_deltas={} completed={} usage_present={}",
            output.text_delta_count,
            output.non_text_delta_count,
            output.stream_completed,
            output.token_usage.is_some(),
        );
        return Err(CompactLlmError::EmptyResponse);
    }
    Ok(output)
}

fn build_empty_output_retry_request(mut request: Vec<Message>) -> Vec<Message> {
    request.push(Message::user(
        "The previous attempt returned no text. Re-read the conversation above and return the five-section Markdown summary starting with `## User Constraints & Decisions` and including `## Current Objective`.",
    ));
    request
}

fn build_markdown_repair_request(
    stage: &str,
    invalid_response: &str,
    validation_error: &CompactLlmError,
) -> Vec<Message> {
    let invalid_response = slice_head(invalid_response, FALLBACK_PREVIOUS_SUMMARY_CAP);
    vec![Message::user(format!(
        "Reformat your {stage} compact summary into clean five-section Markdown using the exact headings:\n\
         `## User Constraints & Decisions`, `## Current Objective`, `## Completed Work & Evidence`, \
         `## Open Decisions / Risks`, `## Continuation Status`.\n\
         Preserve all supported details without inventing completion or authority. \
         Do not wrap in code fences or emit `## Resume Cursor` / `## Current Task State`.\n\
         Validation issue: {validation_error}\n\n<previous_output>\n{invalid_response}\n</previous_output>"
    ))]
}

async fn generate_validated_markdown(
    binding: &crate::domain::CompactLlmBinding,
    stage: &str,
    request: Vec<Message>,
    retry: &CompactRetry<'_>,
) -> Result<String, CompactLlmError> {
    let response = retry
        .retry_empty_response(
            stage,
            request,
            build_empty_output_retry_request,
            move |req| llm_generate(binding, req, retry),
        )
        .await?;
    retry
        .validate_or_repair(
            stage,
            response.text,
            CompactSummaryDocument::validate_llm_narrative,
            |text, error| {
                llm_generate(
                    binding,
                    build_markdown_repair_request(stage, text, error),
                    retry,
                )
            },
        )
        .await
}

fn compact_failure_class(error: &CompactLlmError) -> String {
    match error {
        CompactLlmError::Provider(provider) => format!("{:?}", provider.kind),
        _ => compact_failure_detail(error),
    }
}

fn compact_failure_detail(error: &CompactLlmError) -> String {
    match error {
        CompactLlmError::Provider(provider) => {
            format!("kind={:?} retryable={}", provider.kind, provider.retryable)
        }
        CompactLlmError::EmptyResponse => "empty_response".into(),
        CompactLlmError::InvalidSummary(_) => "invalid_summary".into(),
    }
}

/// provider 协议实现：只做请求构造、调用与纯 Markdown 校验。
pub(crate) struct ProviderCompactModel;

impl CompactModel for ProviderCompactModel {
    async fn summarize_chunk(
        binding: &crate::domain::CompactLlmBinding,
        messages: &[Message],
        previous_summary: Option<&str>,
        budgets: crate::domain::compact::CompactBudgetSources,
        retry: &CompactRetry<'_>,
    ) -> Result<String, CompactLlmError> {
        let request = build_compact_request(
            messages,
            previous_summary,
            budgets.previous_summary_budget(),
        );
        generate_validated_markdown(binding, "map", request, retry).await
    }

    async fn reduce_chunks(
        binding: &crate::domain::CompactLlmBinding,
        chunk_summaries: &[String],
        _budgets: crate::domain::compact::CompactBudgetSources,
        retry: &CompactRetry<'_>,
    ) -> Result<String, CompactLlmError> {
        let request = build_reduce_request(chunk_summaries);
        generate_validated_markdown(binding, "reduce", request, retry).await
    }

    async fn condense(
        binding: &crate::domain::CompactLlmBinding,
        narrative: &str,
        budget: usize,
        retry: &CompactRetry<'_>,
    ) -> Result<String, CompactLlmError> {
        let request = build_condense_request(narrative, budget);
        generate_validated_markdown(binding, "refresh", request, retry).await
    }

    fn failure_class(error: &CompactLlmError) -> String {
        compact_failure_class(error)
    }

    fn failure_detail(error: &CompactLlmError) -> String {
        compact_failure_detail(error)
    }
}

#[cfg(test)]
#[path = "compact_summary_tests.rs"]
mod compact_summary_tests;

fn compact_invoke_request(
    model: &str,
    messages: Vec<Message>,
    max_output_tokens: u32,
    reasoning: share::reasoning::ReasoningLevel,
) -> provider::ProviderRequestData {
    provider::ProviderRequestData::new(model.to_string(), messages, max_output_tokens, reasoning)
}
