//! Compact 模型协议与适配器入口。
//!
//! 普通生成编排、窗口切分、本地降级与重试已迁至 `application::compact_generation`
//! 与 `application::compact_retry`；本模块只负责 provider 请求构造、调用与输出解码，
//! 并保留既有公开路径的兼容转出。
//!
//! 本地与 LLM 压缩共用冻结窗口，按同一切分点生成摘要和保留消息。

#[path = "compact_retry.rs"]
mod compact_retry;
use compact_retry::CompactRetry;

#[allow(unused_imports)]
pub use crate::application::compact_generation::{
    build_summary_text, compact_window, compact_window_with_budget, CompactResult, CompactTail,
    CompactWindow,
};
#[cfg(test)]
use crate::application::compact_generation::{
    checkpoint_to_fact_batch, percentile_ms, reduce_facts_with_objective_fallback,
    reduce_facts_with_objective_fallback_with_metrics,
};
#[allow(unused_imports)]
pub(crate) use crate::application::compact_generation::{
    compact_frozen_window, emit_progress, frozen_compact_cut, latest_main_user_request,
};

use super::constants::{
    COMPACT_PROMPT, COMPACT_REFRESH_PROMPT, FALLBACK_PREVIOUS_SUMMARY_CAP, REFRESH_BUDGET_RATIO,
};
use crate::application::compact_generation::CompactModel;
use crate::domain::compact::llm_error::CompactLlmError;
#[cfg(test)]
use crate::domain::compact::{CompactStageData, CompactWorkData};
#[cfg(test)]
use crate::domain::CompactSummaryQuality;
use share::message::{ContentBlock, Message, MessageSource, Role};
use share::string_idx::slice_head;
use tokio_util::sync::CancellationToken;

/// 构建再压提示词：硬预算 + 激进压缩指令。
///
/// `budget` 为真实 summary 预算；提示词内按 `× REFRESH_BUDGET_RATIO` 缩减，
/// 为 LLM 实际输出超出提示预算留余量，保证真实输出落在 `budget` 内。
pub(crate) fn build_refresh_prompt(
    checkpoint: &crate::domain::compact::ContinuationCheckpoint,
    budget: usize,
) -> String {
    let prompt_budget = budget * REFRESH_BUDGET_RATIO / 10;
    let wire = checkpoint.to_wire();
    let patch_json = serde_json::to_string(&crate::domain::compact::CheckpointCompressionPatch {
        committed_facts: wire.committed_facts,
        uncommitted_working_set: wire.uncommitted_working_set,
        resume_context: checkpoint.unprotected_resume_context(),
        required_revalidation: wire.required_revalidation,
        archived_milestones: wire.archived_milestones,
    })
    .expect("typed checkpoint compression patch must serialize");
    format!(
        "{COMPACT_REFRESH_PROMPT}\n<unprotected_checkpoint_details>\n{patch_json}\n</unprotected_checkpoint_details>"
    )
    .replace("{BUDGET}", &prompt_budget.to_string())
}

/// 调用 LLM 对当前 typed checkpoint 再压一次。
async fn llm_refresh(
    binding: &crate::domain::CompactLlmBinding,
    checkpoint: &crate::domain::compact::ContinuationCheckpoint,
    budget: usize,
    retry: &CompactRetry<'_>,
) -> Result<crate::domain::compact::ContinuationCheckpoint, CompactLlmError> {
    let prompt = build_refresh_prompt(checkpoint, budget);
    let refreshed = generate_and_validate_typed(
        binding,
        "refresh",
        vec![Message::user(prompt)],
        retry,
        |response| {
            let patch: crate::domain::compact::CheckpointCompressionPatch =
                decode_typed_json("refresh", response)?;
            checkpoint
                .clone()
                .apply_compression_patch(patch)
                .map_err(|error| {
                    CompactLlmError::InvalidSummary(format!("refresh compact patch 无效：{error}"))
                })
        },
    )
    .await?;
    Ok(refreshed)
}

/// 从早期对话历史构建 LLM 压缩请求消息。
///
/// `previous_summary_budget` 是 previous checkpoint 嵌入本次请求的 token 上限，
/// 由 compact 调用模型的输入窗口决定。
pub fn build_compact_request(
    early_messages: &[Message],
    previous_summary: Option<&str>,
    previous_summary_budget: usize,
) -> Vec<Message> {
    let mut conversation_text = String::new();
    for (index, msg) in early_messages.iter().enumerate() {
        let role = match msg.role {
            Role::User
                if msg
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

        for block in &msg.content {
            match block {
                ContentBlock::Text { text } => {
                    // LLM 视图为真实用户输入渲染时间前缀；摘要只吸收对话
                    // 语义，进入请求前按 role 剥离（幂等，未渲染文本原样）。
                    let text = if msg.role == Role::User {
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
                        serde_json::Value::String(s) => s.clone(),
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
                ContentBlock::Thinking { .. } => {
                    // 思考块是内部的，在压缩摘要中跳过
                }
                ContentBlock::Reminder {
                    kind,
                    version,
                    at,
                    seq,
                    body,
                } => {
                    // 与 Text 同路径（旧 system_reminder Text 语义）：
                    // 出站 envelope 文本原样进入摘要语料。
                    let envelope =
                        ContentBlock::reminder_to_llm_envelope(kind, *version, at, *seq, body);
                    conversation_text.push_str(&format!("[{role}]: {envelope}\n\n"));
                }
            }
        }
    }

    let previous_summary = previous_summary
        .filter(|summary| !summary.trim().is_empty())
        .map(|summary| {
            let checkpoint = crate::domain::compact::CanonicalCompactSummary::decode(summary)
                .map(crate::domain::compact::CanonicalCompactSummary::into_checkpoint)
                .unwrap_or_else(|_| {
                    let (checkpoint_text, _) =
                        crate::domain::compact::split_checkpoint_and_task_state(summary);
                    crate::domain::compact::ContinuationCheckpoint::from_legacy_summary(
                        checkpoint_text,
                    )
                });
            let previous_budget = previous_summary_budget.min(FALLBACK_PREVIOUS_SUMMARY_CAP / 4);
            let checkpoint = checkpoint
                .normalize_to_budget(previous_budget)
                .unwrap_or_else(|error| {
                    log::warn!(
                        target: crate::LOG_TARGET,
                        "[compact] previous checkpoint 无法收敛到预算：{error}",
                    );
                    crate::domain::compact::ContinuationCheckpoint::from_legacy_summary(
                        "## User Requests\n- Revalidate the previous compact checkpoint before continuing.\n\n## Next Action\n- Revalidate prior constraints and current objective.\n\n## Continuation Status\nWaiting for User — protected checkpoint content exceeded its budget.",
                    )
                })
                .render();
            format!(
                "<previous_checkpoint>\n{checkpoint}\n</previous_checkpoint>\n\n\
                 <previous_checkpoint> is read-only context already preserved by the host. \
                 Do NOT re-emit unchanged constraints, decisions, or facts from <previous_checkpoint>. \
                 Emit ONLY facts grounded in the numbered blocks of the conversation history below, using \
                 <previous_checkpoint> to keep the current active objective coherent, to copy exact \
                 \"target\" text when revoking/superseding an earlier constraint, and optionally to \
                 list resolved prior Open Decisions / Risks entries in \"resolved_risks\".\n\n"
            )
        })
        .unwrap_or_default();
    let prompt = format!(
        "{COMPACT_PROMPT}\n{previous_summary}<conversation_history>\n{conversation_text}</conversation_history>\n\nExtract the typed fact batch now.",
    );

    vec![Message::user(prompt)]
}

/// 使用 LLM 进行语义化压缩（对早期消息生成结构化摘要）。
///
/// 模型不可用时可生成本地摘要。取消、没有安全切分点或保护分区超额时返回具体原因。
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

/// 底层 LLM 调用：通过 `CompactGenerator` 发送 request 消息列表并收集非空文本。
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
    let output = retry.send(|| async {
        let started = std::time::Instant::now();
        let result = binding
            .invoker
            .invoke_text(&binding.model, &wire_request)
            .await;
        // 单次 LLM 调用耗时按模型记录：区分「块数多」与「模型慢」。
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
    }).await?;
    // token 用量：成本可见——开思考的代价经 usage 统计，而不是关思考。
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
        log::warn!(target: crate::LOG_TARGET,
            "[compact] failure=empty_response text_deltas={} non_text_deltas={} completed={} usage_present={}",
            output.text_delta_count, output.non_text_delta_count, output.stream_completed, output.token_usage.is_some());
        return Err(CompactLlmError::EmptyResponse);
    }
    Ok(output)
}

async fn llm_generate_with_empty_retry(
    binding: &crate::domain::CompactLlmBinding,
    stage: &str,
    request: Vec<Message>,
    retry: &CompactRetry<'_>,
) -> Result<provider::LlmTextOutputData, CompactLlmError> {
    retry
        .retry_empty_response(
            stage,
            request,
            build_empty_output_retry_request,
            move |request| llm_generate(binding, request, retry),
        )
        .await
}

fn build_empty_output_retry_request(mut request: Vec<Message>) -> Vec<Message> {
    request.push(Message::user(
        "The previous attempt returned no text. Re-read the same original history above and return exactly one valid typed compact JSON object. Do not return Markdown, prose, reasoning, or an empty response.",
    ));
    request
}

fn decode_typed_json<T: serde::de::DeserializeOwned>(
    stage: &str,
    response: &str,
) -> Result<T, CompactLlmError> {
    let trimmed = response.trim();
    let json = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|body| body.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    serde_json::from_str(json).map_err(|error| {
        CompactLlmError::InvalidJson(format!("{stage} compact JSON 无效：{error}"))
    })
}

fn build_typed_output_repair_request(
    stage: &str,
    invalid_response: &str,
    validation_error: &CompactLlmError,
) -> Vec<Message> {
    let invalid_response = slice_head(invalid_response, FALLBACK_PREVIOUS_SUMMARY_CAP);
    vec![Message::user(format!(
        "You are repairing the {stage} typed compact output after schema validation failed.\n\
         Return only one corrected JSON object. Do not use Markdown fences, XML, headings, or prose.\n\
         Preserve every supported fact, source, sequence, authority, scope, lifecycle, constraint action, objective, evidence, working-set item, risk, and resume intent from the invalid output. Do not invent facts or authority.\n\
         Repairing MUST NOT change a fact's kind semantics: an objective MUST stay kind=objective and MUST NOT be downgraded to working_set, committed_fact, risk, or resume_candidate. Move a misplaced kind value into the \"kind\" field instead of dropping it.\n\
         Validation error: {}\n\n<invalid_typed_output>\n{}\n</invalid_typed_output>",
        validation_error, invalid_response
    ))]
}

async fn generate_and_validate_typed<Decoded, Validate>(
    binding: &crate::domain::CompactLlmBinding,
    stage: &str,
    request: Vec<Message>,
    retry: &CompactRetry<'_>,
    validate: Validate,
) -> Result<Decoded, CompactLlmError>
where
    Validate: Fn(&str) -> Result<Decoded, CompactLlmError>,
{
    let response = llm_generate_with_empty_retry(binding, stage, request, retry).await?;
    retry
        .validate_or_repair(stage, response.text, validate, |text, error| {
            llm_generate(
                binding,
                build_typed_output_repair_request(stage, text, error),
                retry,
            )
        })
        .await
}

async fn generate_and_decode_typed<Decoded: serde::de::DeserializeOwned>(
    binding: &crate::domain::CompactLlmBinding,
    stage: &str,
    request: Vec<Message>,
    retry: &CompactRetry<'_>,
) -> Result<Decoded, CompactLlmError> {
    generate_and_validate_typed(binding, stage, request, retry, |response| {
        decode_typed_json(stage, response)
    })
    .await
}

async fn llm_extract_facts(
    binding: &crate::domain::CompactLlmBinding,
    early_messages: &[Message],
    previous_summary: Option<&str>,
    budgets: crate::domain::compact::CompactBudgetSources,
    retry: &CompactRetry<'_>,
) -> Result<
    (
        crate::domain::compact::CompactFactBatch,
        crate::domain::compact::SourceVerificationStats,
    ),
    CompactLlmError,
> {
    let request = build_compact_request(
        early_messages,
        previous_summary,
        budgets.previous_summary_budget(),
    );
    generate_and_decode_typed(binding, "map", request, retry)
        .await
        .map(|batch| crate::domain::compact::verify_sources_with_stats(batch, early_messages))
}

fn compact_failure_class(error: &CompactLlmError) -> String {
    match error {
        CompactLlmError::Provider(provider) => format!("{:?}", provider.kind),
        _ => compact_failure_detail(error),
    }
}

/// 只记录可枚举的错误类型。JSON 校验错误可能带有模型返回的原文。
fn compact_failure_detail(error: &CompactLlmError) -> String {
    match error {
        CompactLlmError::Provider(provider) => {
            format!("kind={:?} retryable={}", provider.kind, provider.retryable)
        }
        CompactLlmError::EmptyResponse => "empty_response".into(),
        CompactLlmError::InvalidJson(_) => "invalid_json".into(),
        CompactLlmError::ProtectedBudgetExceeded => "budget_convergence".into(),
        CompactLlmError::InvalidSummary(_) => "invalid_summary".into(),
    }
}

/// provider 协议实现：只做请求构造、调用与解码，不做生成编排。
pub(crate) struct ProviderCompactModel;

impl CompactModel for ProviderCompactModel {
    async fn extract(
        binding: &crate::domain::CompactLlmBinding,
        messages: &[Message],
        previous_summary: Option<&str>,
        budgets: crate::domain::compact::CompactBudgetSources,
        retry: &CompactRetry<'_>,
    ) -> Result<
        (
            crate::domain::compact::CompactFactBatch,
            crate::domain::compact::SourceVerificationStats,
        ),
        CompactLlmError,
    > {
        llm_extract_facts(binding, messages, previous_summary, budgets, retry).await
    }

    async fn refresh(
        binding: &crate::domain::CompactLlmBinding,
        checkpoint: &crate::domain::compact::ContinuationCheckpoint,
        budget: usize,
        retry: &CompactRetry<'_>,
    ) -> Result<crate::domain::compact::ContinuationCheckpoint, CompactLlmError> {
        llm_refresh(binding, checkpoint, budget, retry).await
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

/// 组 compact LLM 调用请求（Off reasoning；取消由调用方 token 传入）。
///
/// `model` MUST 取自 [`crate::domain::CompactLlmBinding`]：provider 侧按
/// `request.model` 校验非空并直接作为调用模型，空串会在发请求前被
/// `invocation model must not be empty` 拦下，静默降级为本地压缩。
fn compact_invoke_request(
    model: &str,
    messages: Vec<Message>,
    max_output_tokens: u32,
    reasoning: share::reasoning::ReasoningLevel,
) -> provider::ProviderRequestData {
    // request.model 参与 InvocationScope 校验（非空），
    // 必须携带 binding 的模型 id，否则所有 compact LLM 调用必失败并静默降级。
    // reasoning 来自 binding（config context.compact_reasoning，默认 High）。
    provider::ProviderRequestData::new(model.to_string(), messages, max_output_tokens, reasoning)
}
