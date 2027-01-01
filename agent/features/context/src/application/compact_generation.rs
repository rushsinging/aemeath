//! 压缩生成编排：窗口切分、单阶段直出、多块并行 Map + LLM Reduce、预算精简与本地降级。
//!
//! 模型协议由适配器实现 [`CompactModel`]；本模块只编排冻结窗口、并发控制、
//! 机械原话轨迹拼接与降级指标，不直接构造 provider 请求。

use super::compact_fallback::{build_summary_text, local_chunk_fallback_markdown};
use super::constants::{MAX_REDUCE_REFRESH_ROUNDS, MECHANICAL_FRAMING_RESERVE_TOKENS};
use crate::application::compact_retry::CompactRetry;
use crate::domain::compact::llm_error::CompactLlmError;
use crate::domain::compact::{
    merge_chunk_narratives_by_section, sanitize_tool_pairs, CompactBudgetSources,
    CompactMetricsData, CompactProgressFn, CompactStageData, CompactSummaryDocument,
    CompactWorkData, UserTurnTrail,
};
use crate::domain::{CompactLlmBinding, CompactSummaryQuality};
use futures_util::StreamExt;
use share::message::{ContentBlock, Message};
use std::future::Future;
use tokio_util::sync::CancellationToken;

/// 每次调用只处理一个纯 Markdown 协议阶段。所有段共享本轮的取消信号、传输冷却和用量统计。
pub(crate) trait CompactModel {
    fn summarize_chunk(
        binding: &CompactLlmBinding,
        messages: &[Message],
        previous_summary: Option<&str>,
        budgets: CompactBudgetSources,
        retry: &CompactRetry<'_>,
    ) -> impl Future<Output = Result<String, CompactLlmError>> + Send;

    fn reduce_chunks(
        binding: &CompactLlmBinding,
        chunk_summaries: &[String],
        budgets: CompactBudgetSources,
        retry: &CompactRetry<'_>,
    ) -> impl Future<Output = Result<String, CompactLlmError>> + Send;

    fn condense(
        binding: &CompactLlmBinding,
        narrative: &str,
        budget: usize,
        retry: &CompactRetry<'_>,
    ) -> impl Future<Output = Result<String, CompactLlmError>> + Send;

    fn failure_detail(error: &CompactLlmError) -> String;
    fn failure_class(error: &CompactLlmError) -> String;
}

fn placeholder_tool_results(messages: &mut [Message]) {
    for message in messages.iter_mut() {
        for block in message.content.iter_mut() {
            if let ContentBlock::ToolResult {
                text: Some(text),
                tool_use_id,
                ..
            } = block
            {
                if !text.is_empty() {
                    *text = "[tool result omitted during compaction]".to_owned();
                    log::debug!(
                        target: crate::LOG_TARGET,
                        "compact placeholder ToolResult {tool_use_id}",
                    );
                }
            }
        }
    }
}

pub(crate) fn emit_progress(progress: Option<&dyn CompactProgressFn>, stage: CompactStageData) {
    if let Some(progress) = progress {
        progress.emit(stage, CompactWorkData::Indeterminate);
    }
}

fn emit_progress_completed(
    progress: Option<&dyn CompactProgressFn>,
    stage: CompactStageData,
    completed: usize,
    total: usize,
) {
    if let Some(progress) = progress {
        progress.emit(stage, CompactWorkData::Determinate { completed, total });
    }
}

struct PipelineCompactOutput {
    summary: String,
    degraded_chunks: usize,
    reduce_failed: bool,
    degradation_failure: Option<String>,
    locally_degraded_to_budget: bool,
    metrics: CompactMetricsData,
}

impl PipelineCompactOutput {
    fn quality(&self) -> CompactSummaryQuality {
        match &self.degradation_failure {
            Some(failure)
                if self.degraded_chunks == self.metrics.chunk_count
                    || (self.reduce_failed && self.degraded_chunks == 0) =>
            {
                CompactSummaryQuality::LocalFallback(failure.clone())
            }
            Some(failure) => CompactSummaryQuality::PartialMapFallback {
                degraded_chunks: self.degraded_chunks,
                failure: failure.clone(),
            },
            None if self.locally_degraded_to_budget => {
                CompactSummaryQuality::LlmWithLocalBudgetDegradation
            }
            None => CompactSummaryQuality::Llm,
        }
    }
}

/// compact 结果：summary 走 system 通道，recent_messages 作为新链的消息。
#[derive(Debug, Clone)]
pub struct CompactResult {
    pub summary: String,
    pub recent_messages: Vec<Message>,
    pub quality: CompactSummaryQuality,
    pub metrics: CompactMetricsData,
}

impl CompactResult {
    /// 与生产请求使用相同的历史视图，评测调用不直接注入存储文本。
    pub fn historical_context(&self) -> String {
        crate::domain::compact::historical_context(&self.summary)
    }
}

/// compact tail 保留的窗口预算输入。
#[derive(Debug, Clone, Copy)]
pub struct CompactTail<'a> {
    pub step_boundaries: &'a [usize],
    pub token_cap: usize,
}

impl<'a> CompactTail<'a> {
    pub fn from_context(step_boundaries: &'a [usize], context_size: usize) -> Self {
        Self {
            step_boundaries,
            token_cap: crate::domain::token_budget::compact_tail_token_cap(context_size),
        }
    }

    #[cfg(test)]
    pub fn unbounded() -> Self {
        Self {
            step_boundaries: &[],
            token_cap: usize::MAX / 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactWindow {
    pub head_protect: usize,
    pub split_point: usize,
    pub keep_recent: usize,
}

pub fn compact_window(total: usize) -> Option<CompactWindow> {
    if total <= 4 {
        return None;
    }
    let head_protect = 2usize.min(total);
    let tail_budget = total * 10 / 100;
    let keep_recent = tail_budget.max(4).min(total - head_protect);
    let split_point = (total - keep_recent).max(head_protect);
    if split_point <= head_protect {
        return None;
    }
    Some(CompactWindow {
        head_protect,
        split_point,
        keep_recent,
    })
}

/// 带 token 预算封顶的 compact 窗口（软阶段对齐 Step 边界）。
pub fn compact_window_with_budget(
    messages: &[Message],
    step_boundaries: &[usize],
    token_cap: usize,
) -> Option<CompactWindow> {
    let total = messages.len();
    let base = compact_window(total)?;
    let soft_cap = token_cap + token_cap / 10;
    let tail_tokens = |start: usize| -> usize {
        let tail = messages.get(start..).unwrap_or(&[]);
        crate::domain::token_budget::estimate_messages_tokens(tail)
    };

    let mut split_point = base.split_point;
    if let Some(&boundary) = step_boundaries
        .iter()
        .filter(|&&boundary| boundary >= split_point && boundary < total)
        .min()
    {
        split_point = boundary;
    }

    let floor_start = total - 4;
    while tail_tokens(split_point) > soft_cap && split_point < floor_start {
        let next_boundary = step_boundaries
            .iter()
            .filter(|&&boundary| boundary > split_point && boundary <= floor_start)
            .copied()
            .min();
        let candidate = next_boundary.unwrap_or(split_point + 1).min(floor_start);
        split_point = candidate;
    }

    while split_point < total
        && messages[split_point]
            .content
            .iter()
            .any(|block| block.is_tool_result())
    {
        split_point += 1;
    }

    if split_point <= base.head_protect || split_point >= total {
        return None;
    }
    Some(CompactWindow {
        head_protect: base.head_protect,
        split_point,
        keep_recent: total - split_point,
    })
}

pub(crate) fn frozen_compact_cut(
    messages: &[Message],
    tail: CompactTail<'_>,
) -> Option<CompactWindow> {
    let mut window = compact_window_with_budget(messages, tail.step_boundaries, tail.token_cap)?;
    if !tail.step_boundaries.is_empty() {
        let mut usable = tail.step_boundaries.iter().copied().filter(|&boundary| {
            boundary > window.head_protect
                && messages.get(boundary).is_some_and(|message| {
                    !message.content.iter().any(|block| block.is_tool_result())
                })
        });
        let boundary = usable
            .clone()
            .find(|&position| position >= window.split_point)
            .or_else(|| usable.next_back())?;
        window.split_point = boundary;
        window.keep_recent = messages.len() - boundary;
    }
    Some(window)
}

pub(crate) fn percentile_ms(sorted: &[u64], quantile: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = ((sorted.len() as f64 - 1.0) * quantile).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn split_messages_into_chunks(messages: &[Message], target_tokens: usize) -> Vec<Vec<Message>> {
    use crate::domain::token_budget::estimate_message_tokens;

    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_tokens = 0usize;

    for message in messages {
        let message_tokens = estimate_message_tokens(message);
        if current_tokens + message_tokens > target_tokens && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            current_tokens = 0;
        }
        current.push(message.clone());
        current_tokens += message_tokens;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// 计算扣除历史视图 framing 头额外 token 后的有效持久化预算，确保新快照落盘后
/// 经 `historical_context` 渲染仍不超过 `summary_budget(context_size)`。
pub(crate) fn effective_summary_budget(
    context_size: usize,
    document: &CompactSummaryDocument,
) -> usize {
    let stored = document.render_stored();
    let stored_tokens = crate::domain::token_budget::estimate_tokens(&stored);
    let history_tokens = crate::domain::token_budget::estimate_tokens(
        &crate::domain::compact::historical_context(&stored),
    );
    crate::domain::token_budget::summary_budget(context_size)
        .saturating_sub(history_tokens.saturating_sub(stored_tokens))
}

/// 将 typed TaskData snapshot 确定性渲染为非权威 companion，并将完整 summary
/// 收敛到同一 Context-owned summary budget。
///
/// 返回 `(rendered_summary, summary_trimmed)`：`summary_trimmed == true` 表示为了
/// 满足预算而触发了 `fit_within_budget` 本地裁剪（仅缩减任务项条数不算摘要降级）。
pub(crate) fn apply_task_snapshot_companion(
    mut document: CompactSummaryDocument,
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    budget: usize,
) -> (String, bool) {
    let Some(snapshot) = task_snapshot.filter(|snapshot| !snapshot.items().is_empty()) else {
        let already_fit = document.fit_within_budget(budget);
        return (document.render_stored(), !already_fit);
    };

    let mut item_limit = snapshot.items().len();
    loop {
        let companion = snapshot.render_companion_with_limit(item_limit);
        let mut candidate = document.clone().with_task_companion(Some(companion));
        if crate::domain::token_budget::estimate_tokens(&candidate.render_stored()) <= budget {
            return (candidate.render_stored(), false);
        }
        if item_limit == 0 {
            let already_fit = candidate.fit_within_budget(budget);
            return (candidate.render_stored(), !already_fit);
        }
        item_limit -= 1;
    }
}

pub(crate) async fn compact_messages_with_llm<Model: CompactModel>(
    messages: &[Message],
    previous_summary: Option<&str>,
    context_size: usize,
    binding: Option<&CompactLlmBinding>,
    progress: Option<&dyn CompactProgressFn>,
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    cancel: &CancellationToken,
    tail: CompactTail<'_>,
) -> Result<CompactResult, crate::domain::CompactSkipReason> {
    let window = frozen_compact_cut(messages, tail)
        .ok_or(crate::domain::CompactSkipReason::ResumeProtection)?;
    let mut result = compact_frozen_window::<Model>(
        messages,
        previous_summary,
        context_size,
        binding,
        progress,
        cancel,
        &window,
    )
    .await?;
    if task_snapshot.is_some() {
        let document = CompactSummaryDocument::parse_stored(&result.summary);
        let budget = effective_summary_budget(context_size, &document);
        let (summary, trimmed) = apply_task_snapshot_companion(document, task_snapshot, budget);
        result.summary = summary;
        if trimmed {
            if result.quality == CompactSummaryQuality::Llm {
                result.quality = CompactSummaryQuality::LlmWithLocalBudgetDegradation;
            }
            *result
                .metrics
                .degradation_reasons
                .entry("budget_convergence".to_owned())
                .or_default() += 1;
        }
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn compact_frozen_window<Model: CompactModel>(
    messages: &[Message],
    previous_summary: Option<&str>,
    context_size: usize,
    binding: Option<&CompactLlmBinding>,
    progress: Option<&dyn CompactProgressFn>,
    cancel: &CancellationToken,
    window: &CompactWindow,
) -> Result<CompactResult, crate::domain::CompactSkipReason> {
    let budgets = match binding {
        Some(binding) => {
            CompactBudgetSources::resolve(context_size, binding.compact_context_window)
        }
        None => CompactBudgetSources::same(context_size),
    };
    let total = messages.len();
    if cancel.is_cancelled() {
        return Err(crate::domain::CompactSkipReason::Cancelled);
    }

    emit_progress(progress, CompactStageData::Preparing);
    let early_messages = &messages[..window.split_point]; // allow unsafe_text_op: Vec slice

    let started = std::time::Instant::now();
    let early_tokens = crate::domain::token_budget::estimate_messages_tokens(early_messages);
    let previous_len = previous_summary.map(str::len).unwrap_or(0);
    let model_label = binding
        .map(|binding| format!("{}/{}", binding.model.provider, binding.model.model))
        .unwrap_or_else(|| "local".to_owned());
    log::info!(
        target: crate::LOG_TARGET,
        "[compact] 开始：messages={total} early={} early_tokens={early_tokens} previous_summary={previous_len} chars mode={} model={model_label}",
        early_messages.len(),
        if binding.is_some() { "llm" } else { "local" },
    );

    let retry = CompactRetry::new(cancel);
    let (summary, quality, stage_metrics) = match binding {
        Some(binding) => {
            match run_llm_pipeline::<Model>(
                binding,
                early_messages,
                previous_summary,
                progress,
                budgets,
                &retry,
            )
            .await
            {
                Ok(output) => {
                    let quality = output.quality();
                    (output.summary, quality, output.metrics)
                }
                Err(error) if matches!(&error, CompactLlmError::Provider(prov) if prov.is_cancelled()) =>
                {
                    log::debug!(
                        target: crate::LOG_TARGET,
                        "[compact] stage=generation outcome=skipped reason=cancelled",
                    );
                    return Err(crate::domain::CompactSkipReason::Cancelled);
                }
                Err(error) => {
                    log::warn!(
                        target: crate::LOG_TARGET,
                        "[compact] LLM 摘要失败，回退本地路径：{}",
                        Model::failure_detail(&error),
                    );
                    let mut fallback = CompactSummaryDocument::parse_stored(&build_summary_text(
                        early_messages,
                        previous_summary,
                    ));
                    fallback.fit_within_budget(budgets.summary_budget());
                    (
                        fallback.render_stored(),
                        CompactSummaryQuality::LocalFallback(error.kind_label().to_owned()),
                        CompactMetricsData {
                            degradation_reasons: [(Model::failure_class(&error), 1)].into(),
                            ..Default::default()
                        },
                    )
                }
            }
        }
        None => {
            let mut local = CompactSummaryDocument::parse_stored(&build_summary_text(
                early_messages,
                previous_summary,
            ));
            local.fit_within_budget(budgets.summary_budget());
            (
                local.render_stored(),
                CompactSummaryQuality::LocalOnly,
                CompactMetricsData::default(),
            )
        }
    };

    let mut metrics = stage_metrics;
    metrics.provider = retry.into_metrics();
    metrics.model =
        binding.map(|binding| format!("{}/{}", binding.model.provider, binding.model.model));
    metrics.max_output_tokens = binding.map(|binding| binding.max_output_tokens);
    metrics.total_messages = total;
    metrics.early_messages = early_messages.len();
    metrics.early_tokens = early_tokens;
    metrics.total_ms = started.elapsed().as_millis() as u64;

    emit_progress(progress, CompactStageData::Finalizing);
    if cancel.is_cancelled() {
        return Err(crate::domain::CompactSkipReason::Cancelled);
    }

    let mut recent = messages[window.split_point..].to_vec();
    sanitize_tool_pairs(&mut recent);
    placeholder_tool_results(&mut recent);

    log::info!(
        target: crate::LOG_TARGET,
        "[compact] generated summary_chars={} recent_messages={} quality={} model={model_label} elapsed_ms={} metrics={}",
        summary.chars().count(),
        recent.len(),
        quality.label(),
        metrics.total_ms,
        serde_json::to_string(&metrics).unwrap_or_default(),
    );

    Ok(CompactResult {
        summary,
        recent_messages: recent,
        quality,
        metrics,
    })
}

async fn run_llm_pipeline<Model: CompactModel>(
    binding: &CompactLlmBinding,
    early_messages: &[Message],
    previous_summary: Option<&str>,
    progress: Option<&dyn CompactProgressFn>,
    budgets: CompactBudgetSources,
    retry: &CompactRetry<'_>,
) -> Result<PipelineCompactOutput, CompactLlmError> {
    use crate::domain::token_budget::estimate_tokens;

    let chunk_target = budgets.chunk_target_tokens();
    let chunks = split_messages_into_chunks(early_messages, chunk_target);
    let total_chunks = chunks.len();
    if total_chunks == 1 {
        emit_progress(progress, CompactStageData::Generating);
    }
    let concurrency = binding
        .max_concurrency
        .clamp(1, 10)
        .min(total_chunks.max(1));
    let waves = total_chunks.div_ceil(concurrency);

    let map_started = std::time::Instant::now();
    let futures = chunks
        .iter()
        .enumerate()
        .map(|(chunk_index, chunk)| async move {
            let chunk_started = std::time::Instant::now();
            let chunk_previous = (chunk_index == 0).then_some(previous_summary).flatten();
            match Model::summarize_chunk(binding, chunk, chunk_previous, budgets, retry).await {
                Ok(narrative) => Ok((
                    chunk_index,
                    narrative,
                    chunk_started.elapsed().as_millis() as u64,
                )),
                Err(error) => Err((
                    chunk_index,
                    error,
                    chunk_started.elapsed().as_millis() as u64,
                )),
            }
        })
        .collect::<Vec<_>>();

    let mut in_flight = futures_util::stream::iter(futures).buffer_unordered(concurrency);
    let mut chunk_outputs: Vec<(usize, String, Option<String>)> = Vec::with_capacity(total_chunks);
    let mut failed_chunks: Vec<(usize, CompactLlmError)> = Vec::new();
    let mut chunk_durations_ms: Vec<u64> = Vec::with_capacity(total_chunks);
    let mut completed_chunks = 0usize;

    while let Some(result) = in_flight.next().await {
        match result {
            Ok((chunk_index, narrative, elapsed_ms)) => {
                chunk_durations_ms.push(elapsed_ms);
                chunk_outputs.push((chunk_index, narrative, None));
            }
            Err((_, error, _)) if matches!(&error, CompactLlmError::Provider(prov) if prov.is_cancelled()) =>
            {
                return Err(error);
            }
            Err((chunk_index, error, elapsed_ms)) => {
                chunk_durations_ms.push(elapsed_ms);
                failed_chunks.push((chunk_index, error));
            }
        }
        completed_chunks += 1;
        if total_chunks > 1 {
            emit_progress_completed(
                progress,
                CompactStageData::Mapping,
                completed_chunks,
                total_chunks,
            );
        }
    }

    let mut degradation_reasons = std::collections::BTreeMap::<String, usize>::new();
    for (chunk_index, error) in failed_chunks {
        *degradation_reasons
            .entry(Model::failure_class(&error))
            .or_default() += 1;
        log::warn!(
            target: crate::LOG_TARGET,
            "[compact] stage=map chunk={}/{} outcome=local_chunk_fallback failure={:?} detail={:?}",
            chunk_index + 1,
            total_chunks,
            error.kind_label(),
            Model::failure_detail(&error),
        );
        chunk_outputs.push((
            chunk_index,
            local_chunk_fallback_markdown(&chunks[chunk_index]),
            Some(error.kind_label().to_owned()),
        ));
    }
    chunk_outputs.sort_by_key(|(chunk_index, _, _)| *chunk_index);

    let degraded_chunks = chunk_outputs
        .iter()
        .filter(|(_, _, degradation)| degradation.is_some())
        .count();
    let mut degradation_failure = chunk_outputs
        .iter()
        .find_map(|(_, _, degradation)| degradation.clone());

    chunk_durations_ms.sort_unstable();
    let map_ms = map_started.elapsed().as_millis() as u64;
    let mut metrics = CompactMetricsData {
        degradation_reasons,
        chunk_count: total_chunks,
        concurrency,
        waves,
        chunk_ms_sum: chunk_durations_ms.iter().sum(),
        chunk_ms_p50: percentile_ms(&chunk_durations_ms, 0.50),
        chunk_ms_p95: percentile_ms(&chunk_durations_ms, 0.95),
        chunk_ms_max: chunk_durations_ms.last().copied().unwrap_or(0),
        map_ms,
        degraded_chunks,
        ..Default::default()
    };

    let reduce_started = std::time::Instant::now();
    let mut reduce_failed = false;
    let narrative = if total_chunks == 1 {
        chunk_outputs
            .into_iter()
            .next()
            .map(|(_, text, _)| text)
            .unwrap_or_default()
    } else if degraded_chunks == total_chunks {
        CompactSummaryDocument::parse_stored(&build_summary_text(early_messages, previous_summary))
            .narrative
    } else {
        emit_progress(progress, CompactStageData::Reducing);
        let ordered = chunk_outputs
            .into_iter()
            .map(|(_, text, _)| text)
            .collect::<Vec<_>>();
        match Model::reduce_chunks(binding, &ordered, budgets, retry).await {
            Ok(merged) => merged,
            Err(error) if matches!(&error, CompactLlmError::Provider(prov) if prov.is_cancelled()) =>
            {
                return Err(error);
            }
            Err(error) => {
                reduce_failed = true;
                *metrics
                    .degradation_reasons
                    .entry(Model::failure_class(&error))
                    .or_default() += 1;
                if degradation_failure.is_none() {
                    degradation_failure = Some(error.kind_label().to_owned());
                }
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[compact] reduce 调用失败，按五段标题本地归并各分块叙事：{}",
                    Model::failure_detail(&error),
                );
                merge_chunk_narratives_by_section(&ordered)
            }
        }
    };

    let mut trail = UserTurnTrail::from_summary(previous_summary);
    trail.observe(early_messages);
    let mut document = trail.attach(CompactSummaryDocument::from_narrative(&narrative));

    // 超预算时最多精简 MAX_REDUCE_REFRESH_ROUNDS 轮纯 Markdown；为提交前附带的
    // 工具回执、历史视图 framing 头和 Task Companion 预留余量，未收敛则本地裁剪。
    let budget = budgets.summary_budget();
    let framing_reserve = MECHANICAL_FRAMING_RESERVE_TOKENS.min(budget / 4);
    let condense_budget = budget.saturating_sub(framing_reserve).max(64);
    let mut refresh_ms_total = 0u64;
    let mut refresh_rounds_done = 0usize;
    for round in 1..=MAX_REDUCE_REFRESH_ROUNDS {
        let tokens_before = estimate_tokens(&document.render_stored());
        let narrative_tokens = estimate_tokens(&document.narrative);
        let mechanical_tokens = tokens_before.saturating_sub(narrative_tokens);
        let target_narrative_budget = condense_budget.saturating_sub(mechanical_tokens);
        if tokens_before <= condense_budget
            || target_narrative_budget < 64
            || narrative_tokens <= target_narrative_budget
        {
            break;
        }
        emit_progress_completed(
            progress,
            CompactStageData::Refreshing,
            round - 1,
            MAX_REDUCE_REFRESH_ROUNDS,
        );
        let round_started = std::time::Instant::now();
        match Model::condense(binding, &document.narrative, target_narrative_budget, retry).await {
            Ok(condensed) => {
                refresh_ms_total += round_started.elapsed().as_millis() as u64;
                refresh_rounds_done += 1;
                emit_progress_completed(
                    progress,
                    CompactStageData::Refreshing,
                    round,
                    MAX_REDUCE_REFRESH_ROUNDS,
                );
                let mut candidate = document.clone();
                candidate.narrative = CompactSummaryDocument::from_narrative(&condensed).narrative;
                let tokens_after = estimate_tokens(&candidate.render_stored());
                if tokens_after < tokens_before {
                    document = candidate;
                } else {
                    break;
                }
            }
            Err(error) if matches!(&error, CompactLlmError::Provider(prov) if prov.is_cancelled()) =>
            {
                return Err(error);
            }
            Err(error) => {
                *metrics
                    .degradation_reasons
                    .entry(Model::failure_class(&error))
                    .or_default() += 1;
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[compact] refresh 精简失败，进入确定性预算裁剪：{}",
                    Model::failure_detail(&error),
                );
                break;
            }
        }
    }

    let locally_degraded_to_budget = !document.fit_within_budget(budget);
    if locally_degraded_to_budget {
        *metrics
            .degradation_reasons
            .entry("budget_convergence".to_owned())
            .or_default() += 1;
    }

    Ok(PipelineCompactOutput {
        summary: document.render_stored(),
        degraded_chunks,
        reduce_failed,
        degradation_failure,
        locally_degraded_to_budget,
        metrics: CompactMetricsData {
            reduce_ms: reduce_started.elapsed().as_millis() as u64,
            refresh_rounds: refresh_rounds_done,
            refresh_ms: refresh_ms_total,
            ..metrics
        },
    })
}
