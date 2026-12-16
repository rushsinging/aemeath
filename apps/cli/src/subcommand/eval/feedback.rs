//! 生产实际反馈指标：只读真实 session，度量「压缩有没有让真实使用变差」。
//!
//! 评测边界（MUST 如实呈现）：
//! - 全部是**趋势/代理指标**，不做单点因果断言：压缩后重问也可能是任务本身需要。
//! - 只统计「压缩点之后（tail）」与「被摘要覆盖的早期历史（early）」的对比，
//!   不读取压缩实现内部状态，也不重新跑压缩。
//! - 未压缩的 session 直接跳过：没有 tail/early 对比就没有指标。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use super::constants::{
    DISSATISFACTION_MARKERS, INJECTION_PREFIXES, REQUERY_MIN_CHARS, REQUERY_SIMILARITY_THRESHOLD,
    REQUERY_WINDOW_TURNS, TOOL_READ_NAMES,
};
use super::dataset::{iter_datasets, load_session, SessionSnapshot, SessionStepMeta};
use super::telemetry::write_or_print;

#[derive(Debug, Default, Clone, Serialize)]
pub(crate) struct DatasetLoadFailure {
    dataset: String,
    reason: String,
}

/// 延迟窗口统计：单位毫秒，最近秩百分位（nearest-rank）。
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub(crate) struct LatencyStats {
    sample_count: usize,
    expected_steps: usize,
    mean_ms: Option<f64>,
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    unmeasurable_reason: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub(crate) struct SessionFeedback {
    session_id: String,
    has_compact: bool,
    /// 样本完整（所有预计 Step/内容/outcome 均加载）且 Compact 游标有效时，Compact 专项指标才可测。
    compact_metrics_valid: bool,
    compact_metrics_unmeasurable_reason: Option<String>,
    expected_steps: usize,
    loaded_steps: usize,
    missing_step_blobs: usize,
    malformed_references: usize,
    missing_outcomes: usize,
    malformed_step_contents: usize,
    attribution_complete: bool,
    compacted_messages: usize,
    tail_messages: usize,
    tail_user_turns: usize,
    tail_short_turns: usize,
    requery_candidates: usize,
    requery_hits: usize,
    requery_rate: Option<f64>,
    requery_unmeasurable_reason: Option<String>,
    repeated_read_paths: Option<usize>,
    repeated_read_unmeasurable_reason: Option<String>,
    tail_reads_total: Option<usize>,
    tail_reads_unique: Option<usize>,
    extra_reads_total: Option<usize>,
    tail_history_reread_rate: Option<f64>,
    tail_extra_reads_per_path: Option<f64>,
    tail_reads_unmeasurable_reason: Option<String>,
    run_attribution_available: bool,
    full_reads_total: usize,
    full_first_reads: usize,
    full_extra_reads: usize,
    full_extra_reads_per_path: Option<f64>,
    full_duplicate_read_rate: Option<f64>,
    tail_within_run_repeated: Option<usize>,
    tool_calls_early: usize,
    tool_errors_early: usize,
    error_rate_early: Option<f64>,
    tool_calls_tail: usize,
    tool_errors_tail: usize,
    error_rate_tail: Option<f64>,
    interrupted_steps_tail: Option<usize>,
    dissatisfaction_signals: Option<usize>,
    api_input_tokens_early: Option<u64>,
    api_input_tokens_early_observed_steps: usize,
    api_input_tokens_early_expected_steps: usize,
    api_input_tokens_early_unmeasurable_reason: Option<String>,
    api_input_tokens_tail: Option<u64>,
    api_input_tokens_tail_observed_steps: usize,
    api_input_tokens_tail_expected_steps: usize,
    api_input_tokens_tail_unmeasurable_reason: Option<String>,
    latency_early: LatencyStats,
    latency_tail: LatencyStats,
    #[serde(skip)]
    duration_early_ms: Vec<u64>,
    #[serde(skip)]
    duration_tail_ms: Vec<u64>,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct FeedbackReport {
    sessions_considered: usize,
    sessions_load_failed: usize,
    load_failures: Vec<DatasetLoadFailure>,
    sessions_with_compaction: usize,
    compact_sessions_valid: usize,
    compact_sessions_excluded: usize,
    compact_excluded_reasons: BTreeMap<String, usize>,
    requery_rate_mean: Option<f64>,
    requery_hits_total: usize,
    requery_candidates_total: usize,
    requery_rate_weighted: Option<f64>,
    requery_valid_sessions: usize,
    requery_excluded_sessions: usize,
    requery_excluded_reasons: BTreeMap<String, usize>,
    repeated_read_paths_total: Option<usize>,
    tail_reads_total: Option<usize>,
    tail_reads_unique_total: Option<usize>,
    extra_reads_total: Option<usize>,
    tail_history_reread_rate: Option<f64>,
    tail_extra_reads_per_path: Option<f64>,
    tail_metrics_valid_sessions: usize,
    full_read_sessions_valid: usize,
    full_read_sessions_excluded: usize,
    full_read_excluded_reasons: BTreeMap<String, usize>,
    full_reads_total: usize,
    full_first_reads_total: usize,
    full_extra_reads_total: usize,
    full_duplicate_read_rate: Option<f64>,
    full_extra_reads_per_path: Option<f64>,
    steps_expected_total: usize,
    steps_loaded_total: usize,
    missing_step_blobs_total: usize,
    malformed_references_total: usize,
    missing_outcomes_total: usize,
    malformed_step_contents_total: usize,
    error_rate_early: Option<f64>,
    error_rate_tail: Option<f64>,
    interrupted_steps_total: Option<usize>,
    dissatisfaction_signals_total: Option<usize>,
    api_input_tokens_early_total: Option<u64>,
    api_input_tokens_early_observed_steps: usize,
    api_input_tokens_early_expected_steps: usize,
    api_input_tokens_early_coverage: Option<f64>,
    api_input_tokens_tail_total: Option<u64>,
    api_input_tokens_tail_observed_steps: usize,
    api_input_tokens_tail_expected_steps: usize,
    api_input_tokens_tail_coverage: Option<f64>,
    latency_early: LatencyStats,
    latency_tail: LatencyStats,
    sessions: Vec<SessionFeedback>,
}

/// 字符 bigram 集合（过滤空白）：中英混合文本的稳定相似度基元。
pub(crate) fn bigrams(text: &str) -> BTreeSet<(char, char)> {
    let chars: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    chars.windows(2).map(|pair| (pair[0], pair[1])).collect()
}

/// Jaccard 相似度；任一侧为空返回 0.0（无基元可比，不算相似）。
pub(crate) fn jaccard(left: &str, right: &str) -> f64 {
    let left = bigrams(left);
    let right = bigrams(right);
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let intersection = left.intersection(&right).count() as f64;
    let union = left.union(&right).count() as f64;
    intersection / union
}

/// 用户文本消息（排除 tool_result 载体与系统注入的提醒块）。
pub(crate) fn user_text(message: &Value) -> Option<String> {
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let mut parts = Vec::new();
    for block in message.get("content").and_then(Value::as_array)? {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(text) = block.get("text").and_then(Value::as_str) else {
            continue;
        };
        // 系统 reminder / hook feedback 是注入内容，模板化且高频，
        // 计入相似度会让重问率虚高。
        if INJECTION_PREFIXES
            .iter()
            .any(|prefix| text.trim_start().starts_with(prefix))
        {
            continue;
        }
        parts.push(text.to_string());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn is_read_tool(name: &str) -> bool {
    TOOL_READ_NAMES.contains(&name)
}

fn tool_read_path(block: &Value) -> Option<String> {
    if block.get("type").and_then(Value::as_str) != Some("tool_use") {
        return None;
    }
    let name = block
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !is_read_tool(name) {
        return None;
    }
    let input = block.get("input")?;
    for key in ["file_path", "path", "glob"] {
        if let Some(value) = input.get(key).and_then(Value::as_str) {
            return Some(value.to_string());
        }
    }
    None
}

/// 按 step.message_count 把 committed messages 归属到 Run；任何不一致都视为不可恢复。
fn run_owners(steps: &[SessionStepMeta], total_messages: usize) -> Option<Vec<String>> {
    let total: usize = steps.iter().map(|step| step.message_count).sum();
    if steps.is_empty() || total != total_messages {
        return None;
    }
    let mut owners = Vec::with_capacity(total_messages);
    for step in steps {
        owners.extend(std::iter::repeat_n(step.run_id.clone(), step.message_count));
    }
    Some(owners)
}

fn count_tool_results(messages: &[Value]) -> (usize, usize) {
    let mut total = 0usize;
    let mut errors = 0usize;
    for message in messages {
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                total += 1;
                if block
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    errors += 1;
                }
            }
        }
    }
    (total, errors)
}

fn rate(numerator: usize, denominator: usize) -> Option<f64> {
    if denominator == 0 {
        None
    } else {
        Some(numerator as f64 / denominator as f64)
    }
}

/// 最近秩百分位：排序后取第 ceil(q * n) 个样本（1-based）。
fn nearest_rank_percentile(sorted: &[u64], quantile: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = ((quantile * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    Some(sorted[rank - 1] as f64)
}

fn latency_stats(
    samples: &[u64],
    expected_steps: usize,
    reason_when_empty: Option<String>,
) -> LatencyStats {
    if samples.is_empty() {
        return LatencyStats {
            sample_count: 0,
            expected_steps,
            mean_ms: None,
            p50_ms: None,
            p95_ms: None,
            unmeasurable_reason: Some(
                reason_when_empty.unwrap_or_else(|| "no duration samples".to_owned()),
            ),
        };
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let mean = sorted.iter().sum::<u64>() as f64 / sorted.len() as f64;
    LatencyStats {
        sample_count: sorted.len(),
        expected_steps,
        mean_ms: Some(mean),
        p50_ms: nearest_rank_percentile(&sorted, 0.50),
        p95_ms: nearest_rank_percentile(&sorted, 0.95),
        unmeasurable_reason: None,
    }
}

/// 按压缩点切分 steps：返回 (early_steps, tail_steps)。
fn split_steps<'a>(
    steps: &'a [SessionStepMeta],
    compact_start: &(String, String),
) -> (&'a [SessionStepMeta], &'a [SessionStepMeta]) {
    let index = steps
        .iter()
        .position(|step| &(step.run_id.clone(), step.step_id.clone()) == compact_start)
        .unwrap_or(steps.len());
    // 按 step 边界切分（Vec 索引，非文本切片）。
    let early = &steps[..index]; // allow unsafe_text_op: Vec slice
    let tail = &steps[index..]; // allow unsafe_text_op: Vec slice
    (early, tail)
}

fn is_interrupted(step: &SessionStepMeta) -> bool {
    step.finalize_cause
        .as_deref()
        .is_some_and(|cause| cause != "Completed")
}

pub(crate) fn evaluate(session: &SessionSnapshot) -> Option<SessionFeedback> {
    let raw_has_compact = session.compact_start.is_some();
    let compact_cursor_loaded = session
        .completeness
        .as_ref()
        .is_none_or(|completeness| completeness.compact_cursor_loaded);
    let completeness_ok = session
        .completeness
        .as_ref()
        .is_none_or(|completeness| completeness.complete());
    let has_compact = raw_has_compact && compact_cursor_loaded;
    let compact_metric_reason = if !raw_has_compact {
        Some("no compact".to_owned())
    } else if !compact_cursor_loaded {
        Some("compact cursor step missing".to_owned())
    } else if !completeness_ok {
        Some("incomplete sample".to_owned())
    } else {
        None
    };
    let compact_metrics_valid = compact_metric_reason.is_none();
    let split = if has_compact {
        session.compacted_message_count.min(session.messages.len())
    } else {
        0
    };
    let early = &session.messages[..split]; // allow unsafe_text_op: Vec slice
    let tail = &session.messages[split..]; // allow unsafe_text_op: Vec slice

    // 只比较实质请求：短指令（继续/好/ok）之间相似度不可靠，会虚高重问率。
    let early_users: Vec<String> = early
        .iter()
        .filter_map(user_text)
        .filter(|text| text.chars().count() >= REQUERY_MIN_CHARS)
        .collect();
    let tail_users: Vec<String> = tail
        .iter()
        .filter_map(user_text)
        .filter(|text| text.chars().count() >= REQUERY_MIN_CHARS)
        .collect();

    // 重问：只看压缩后最近 N 个 user turn，与早期任一 user 消息高度相似即命中。
    let tail_all_users: Vec<String> = tail.iter().filter_map(user_text).collect();
    let candidates: Vec<&String> = tail_users.iter().rev().take(REQUERY_WINDOW_TURNS).collect();
    let mut requery_hits = 0usize;
    for candidate in &candidates {
        let similar = early_users
            .iter()
            .any(|earlier| jaccard(candidate, earlier) >= REQUERY_SIMILARITY_THRESHOLD);
        if similar {
            requery_hits += 1;
        }
    }
    let (requery_rate, requery_unmeasurable_reason) =
        if let Some(reason) = compact_metric_reason.clone() {
            (None, Some(reason))
        } else if early_users.is_empty() {
            (None, Some("no early reference requests".to_owned()))
        } else if candidates.is_empty() {
            (None, Some("no qualified tail requests".to_owned()))
        } else {
            (rate(requery_hits, candidates.len()), None)
        };

    // 读取统计：tail 是压缩后窗口诊断；全程与历史重读按 Run 归属，跨 Run 不合并。
    let tail_read_paths: Vec<String> = tail
        .iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
        .filter_map(tool_read_path)
        .collect();
    let tail_reads_total_count = tail_read_paths.len();

    let owners = run_owners(&session.steps, session.messages.len());
    let run_attribution_available = owners.is_some() && completeness_ok;
    let mut full_reads_total = 0usize;
    let mut full_first_reads = 0usize;
    let mut full_extra_reads = 0usize;
    let mut tail_within_run_repeated_count = 0usize;
    let mut tail_unique_per_run = 0usize;
    let mut per_run_history = 0usize;
    if run_attribution_available {
        let owners = owners.as_ref().expect("run attribution requires owners");
        let mut full_by_run: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
        let mut tail_by_run: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
        let mut early_by_run: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        for (index, message) in session.messages.iter().enumerate() {
            let Some(paths) = message
                .get("content")
                .and_then(Value::as_array)
                .map(|blocks| blocks.iter().filter_map(tool_read_path).collect::<Vec<_>>())
            else {
                continue;
            };
            if paths.is_empty() {
                continue;
            }
            let run = owners[index].as_str();
            let is_early = index < split;
            for path in paths {
                *full_by_run
                    .entry(run)
                    .or_default()
                    .entry(path.clone())
                    .or_default() += 1;
                if is_early {
                    early_by_run.entry(run).or_default().insert(path);
                } else {
                    if early_by_run
                        .get(run)
                        .is_some_and(|early_set| early_set.contains(&path))
                    {
                        per_run_history += 1;
                    }
                    *tail_by_run.entry(run).or_default().entry(path).or_default() += 1;
                }
            }
        }
        for counts in full_by_run.values() {
            full_reads_total += counts.values().sum::<usize>();
            full_first_reads += counts.len();
        }
        full_extra_reads = full_reads_total - full_first_reads;
        for counts in tail_by_run.values() {
            tail_unique_per_run += counts.len();
            tail_within_run_repeated_count += counts
                .values()
                .map(|count| count.saturating_sub(1))
                .sum::<usize>();
        }
    }
    let full_extra_reads_per_path = rate(full_extra_reads, full_first_reads);
    let full_duplicate_read_rate = rate(full_extra_reads, full_reads_total);
    let (early_steps, tail_steps): (&[SessionStepMeta], &[SessionStepMeta]) =
        match session.compact_start.as_ref() {
            Some(compact_start) if has_compact => split_steps(&session.steps, compact_start),
            _ => (&[], &[]),
        };
    let (tool_calls_early, tool_errors_early, tool_calls_tail, tool_errors_tail) =
        if compact_metrics_valid {
            let (early_calls, early_errors) = count_tool_results(early);
            let (tail_calls, tail_errors) = count_tool_results(tail);
            (early_calls, early_errors, tail_calls, tail_errors)
        } else {
            (0, 0, 0, 0)
        };
    let dissatisfaction_signals = if compact_metrics_valid {
        Some(
            tail_users
                .iter()
                .filter(|text| {
                    DISSATISFACTION_MARKERS
                        .iter()
                        .any(|marker| text.contains(marker))
                })
                .count(),
        )
    } else {
        None
    };
    let interrupted_steps_tail = if compact_metrics_valid {
        Some(
            tail_steps
                .iter()
                .filter(|step| is_interrupted(step))
                .count(),
        )
    } else {
        None
    };

    let tail_metric_reason = if compact_metric_reason.is_some() {
        compact_metric_reason.clone()
    } else if !run_attribution_available {
        Some("run attribution unavailable".to_owned())
    } else {
        None
    };
    let run_attributed_compact = compact_metrics_valid && run_attribution_available;
    let tail_reads_unmeasurable_reason = if tail_metric_reason.is_some() {
        tail_metric_reason.clone()
    } else if tail_reads_total_count == 0 {
        Some("no tail reads".to_owned())
    } else {
        None
    };
    let repeated_read_unmeasurable_reason = tail_metric_reason;
    let repeated_read_paths = run_attributed_compact.then_some(per_run_history);
    let tail_within_run_repeated = run_attributed_compact.then_some(tail_within_run_repeated_count);
    let tail_reads_total = run_attributed_compact.then_some(tail_reads_total_count);
    let tail_reads_unique = run_attributed_compact.then_some(tail_unique_per_run);
    let extra_reads_total = run_attributed_compact.then_some(tail_within_run_repeated_count);
    let tail_history_reread_rate = if run_attributed_compact && tail_reads_total_count > 0 {
        rate(per_run_history, tail_reads_total_count)
    } else {
        None
    };
    let tail_extra_reads_per_path = if run_attributed_compact {
        rate(tail_within_run_repeated_count, tail_unique_per_run)
    } else {
        None
    };

    let observed_early_tokens: Vec<u64> = if compact_metrics_valid {
        early_steps
            .iter()
            .filter_map(|step| step.api_input_tokens)
            .collect()
    } else {
        Vec::new()
    };
    let observed_tail_tokens: Vec<u64> = if compact_metrics_valid {
        tail_steps
            .iter()
            .filter_map(|step| step.api_input_tokens)
            .collect()
    } else {
        Vec::new()
    };
    let api_input_tokens_early = if observed_early_tokens.is_empty() {
        None
    } else {
        Some(observed_early_tokens.iter().sum())
    };
    let api_input_tokens_tail = if observed_tail_tokens.is_empty() {
        None
    } else {
        Some(observed_tail_tokens.iter().sum())
    };
    let token_reason = |window_steps: usize, observed: usize| -> Option<String> {
        if let Some(reason) = compact_metric_reason.clone() {
            Some(reason)
        } else if observed == 0 {
            Some(if window_steps == 0 {
                "no steps in window".to_owned()
            } else {
                "no usage records".to_owned()
            })
        } else if observed < window_steps {
            Some("partial usage records".to_owned())
        } else {
            None
        }
    };
    let api_input_tokens_early_unmeasurable_reason =
        token_reason(early_steps.len(), observed_early_tokens.len());
    let api_input_tokens_tail_unmeasurable_reason =
        token_reason(tail_steps.len(), observed_tail_tokens.len());
    let duration_early_ms: Vec<u64> = if compact_metrics_valid {
        early_steps
            .iter()
            .filter_map(|step| step.duration_ms)
            .collect()
    } else {
        Vec::new()
    };
    let duration_tail_ms: Vec<u64> = if compact_metrics_valid {
        tail_steps
            .iter()
            .filter_map(|step| step.duration_ms)
            .collect()
    } else {
        Vec::new()
    };
    let latency_early = latency_stats(
        &duration_early_ms,
        early_steps.len(),
        compact_metric_reason.clone(),
    );
    let latency_tail = latency_stats(
        &duration_tail_ms,
        tail_steps.len(),
        compact_metric_reason.clone(),
    );

    Some(SessionFeedback {
        session_id: session.session_id.clone(),
        has_compact,
        compact_metrics_valid,
        compact_metrics_unmeasurable_reason: compact_metric_reason.clone(),
        expected_steps: session
            .completeness
            .as_ref()
            .map_or(session.steps.len(), |c| c.expected_steps),
        loaded_steps: session
            .completeness
            .as_ref()
            .map_or(session.steps.len(), |c| c.loaded_steps),
        missing_step_blobs: session
            .completeness
            .as_ref()
            .map_or(0, |c| c.missing_step_blobs),
        malformed_references: session
            .completeness
            .as_ref()
            .map_or(0, |c| c.malformed_references),
        missing_outcomes: session
            .completeness
            .as_ref()
            .map_or(0, |c| c.missing_outcomes),
        malformed_step_contents: session
            .completeness
            .as_ref()
            .map_or(0, |c| c.malformed_step_contents),
        attribution_complete: run_attribution_available,
        compacted_messages: split,
        tail_messages: tail.len(),
        tail_user_turns: tail_all_users.len(),
        tail_short_turns: tail_all_users
            .iter()
            .filter(|text| text.chars().count() < REQUERY_MIN_CHARS)
            .count(),
        requery_candidates: candidates.len(),
        requery_hits,
        requery_rate,
        requery_unmeasurable_reason,
        repeated_read_paths,
        repeated_read_unmeasurable_reason,
        tail_reads_total,
        tail_reads_unique,
        extra_reads_total,
        tail_history_reread_rate,
        tail_extra_reads_per_path,
        tail_reads_unmeasurable_reason,
        run_attribution_available,
        full_reads_total,
        full_first_reads,
        full_extra_reads,
        full_extra_reads_per_path,
        full_duplicate_read_rate,
        tail_within_run_repeated,
        tool_calls_early,
        tool_errors_early,
        error_rate_early: rate(tool_errors_early, tool_calls_early),
        tool_calls_tail,
        tool_errors_tail,
        error_rate_tail: rate(tool_errors_tail, tool_calls_tail),
        interrupted_steps_tail,
        dissatisfaction_signals,
        api_input_tokens_early,
        api_input_tokens_early_observed_steps: observed_early_tokens.len(),
        api_input_tokens_early_expected_steps: early_steps.len(),
        api_input_tokens_early_unmeasurable_reason,
        api_input_tokens_tail,
        api_input_tokens_tail_observed_steps: observed_tail_tokens.len(),
        api_input_tokens_tail_expected_steps: tail_steps.len(),
        api_input_tokens_tail_unmeasurable_reason,
        latency_early,
        latency_tail,
        duration_early_ms,
        duration_tail_ms,
    })
}

#[cfg(test)]
pub(crate) fn summarize(sessions: &[SessionFeedback], considered: usize) -> FeedbackReport {
    summarize_with_failures(sessions, considered, &[])
}

fn bump_reason(map: &mut BTreeMap<String, usize>, reason: Option<&str>, fallback: &str) {
    let key = reason.unwrap_or(fallback).to_owned();
    *map.entry(key).or_default() += 1;
}

fn summarize_with_failures(
    sessions: &[SessionFeedback],
    considered: usize,
    load_failures: &[DatasetLoadFailure],
) -> FeedbackReport {
    let requery: Vec<f64> = sessions
        .iter()
        .filter_map(|item| item.requery_rate)
        .collect();
    let mean = |values: &[f64]| {
        if values.is_empty() {
            None
        } else {
            Some(values.iter().sum::<f64>() / values.len() as f64)
        }
    };
    let sessions_with_compaction: Vec<&SessionFeedback> =
        sessions.iter().filter(|item| item.has_compact).collect();
    let valid_compact: Vec<&SessionFeedback> = sessions
        .iter()
        .filter(|item| item.has_compact && item.compact_metrics_valid)
        .collect();
    let compact_total = |selector: fn(&SessionFeedback) -> usize| {
        valid_compact
            .iter()
            .map(|item| selector(item))
            .sum::<usize>()
    };
    let all_total =
        |selector: fn(&SessionFeedback) -> usize| sessions.iter().map(selector).sum::<usize>();
    let early_errors = compact_total(|item| item.tool_errors_early);
    let early_calls = compact_total(|item| item.tool_calls_early);
    let tail_errors = compact_total(|item| item.tool_errors_tail);
    let tail_calls = compact_total(|item| item.tool_calls_tail);
    let valid_requery: Vec<&SessionFeedback> = sessions
        .iter()
        .filter(|item| item.requery_rate.is_some())
        .collect();
    let requery_hits_total: usize = valid_requery.iter().map(|item| item.requery_hits).sum();
    let requery_candidates_total: usize = valid_requery
        .iter()
        .map(|item| item.requery_candidates)
        .sum();
    let requery_valid_sessions = valid_requery.len();
    let valid_full: Vec<&SessionFeedback> = sessions
        .iter()
        .filter(|item| item.run_attribution_available)
        .collect();
    let full_reads_total: usize = valid_full.iter().map(|item| item.full_reads_total).sum();
    let full_first_reads_total: usize = valid_full.iter().map(|item| item.full_first_reads).sum();
    let full_extra_reads_total: usize = valid_full.iter().map(|item| item.full_extra_reads).sum();

    let mut compact_excluded_reasons = BTreeMap::new();
    for item in sessions
        .iter()
        .filter(|item| !(item.has_compact && item.compact_metrics_valid))
    {
        let fallback = if item.has_compact {
            "incomplete sample"
        } else {
            "no compact"
        };
        bump_reason(
            &mut compact_excluded_reasons,
            item.compact_metrics_unmeasurable_reason.as_deref(),
            fallback,
        );
    }
    let mut requery_excluded_reasons = BTreeMap::new();
    for item in sessions.iter().filter(|item| item.requery_rate.is_none()) {
        bump_reason(
            &mut requery_excluded_reasons,
            item.requery_unmeasurable_reason.as_deref(),
            "unmeasurable",
        );
    }
    let mut full_read_excluded_reasons = BTreeMap::new();
    let full_read_excluded = sessions
        .iter()
        .filter(|item| !item.run_attribution_available)
        .count();
    if full_read_excluded > 0 {
        full_read_excluded_reasons
            .insert("run attribution unavailable".to_owned(), full_read_excluded);
    }

    let tail_sessions: Vec<&SessionFeedback> = valid_compact
        .iter()
        .copied()
        .filter(|item| item.tail_reads_total.is_some())
        .collect();
    let sum_optional = |selector: fn(&SessionFeedback) -> Option<usize>| -> Option<usize> {
        if tail_sessions.is_empty() {
            None
        } else {
            Some(tail_sessions.iter().filter_map(|item| selector(item)).sum())
        }
    };
    let repeated_read_paths_total = sum_optional(|item| item.repeated_read_paths);
    let tail_reads_total = sum_optional(|item| item.tail_reads_total);
    let tail_reads_unique_total = sum_optional(|item| item.tail_reads_unique);
    let extra_reads_total = sum_optional(|item| item.extra_reads_total);
    let tail_extra_reads_per_path = match (extra_reads_total, tail_reads_unique_total) {
        (Some(extra), Some(unique)) => rate(extra, unique),
        _ => None,
    };
    let tail_history_repeated: usize = tail_sessions
        .iter()
        .filter(|item| item.tail_history_reread_rate.is_some())
        .filter_map(|item| item.repeated_read_paths)
        .sum();
    let tail_history_reads: usize = tail_sessions
        .iter()
        .filter(|item| item.tail_history_reread_rate.is_some())
        .filter_map(|item| item.tail_reads_total)
        .sum();
    let tail_history_reread_rate = rate(tail_history_repeated, tail_history_reads);

    let early_observed_tokens: usize = valid_compact
        .iter()
        .map(|item| item.api_input_tokens_early_observed_steps)
        .sum();
    let early_expected_tokens: usize = valid_compact
        .iter()
        .map(|item| item.api_input_tokens_early_expected_steps)
        .sum();
    let tail_observed_tokens: usize = valid_compact
        .iter()
        .map(|item| item.api_input_tokens_tail_observed_steps)
        .sum();
    let tail_expected_tokens: usize = valid_compact
        .iter()
        .map(|item| item.api_input_tokens_tail_expected_steps)
        .sum();
    let early_token_sum: u64 = valid_compact
        .iter()
        .filter_map(|item| item.api_input_tokens_early)
        .sum();
    let tail_token_sum: u64 = valid_compact
        .iter()
        .filter_map(|item| item.api_input_tokens_tail)
        .sum();
    let api_input_tokens_early_total = if early_observed_tokens == 0 {
        None
    } else {
        Some(early_token_sum)
    };
    let api_input_tokens_tail_total = if tail_observed_tokens == 0 {
        None
    } else {
        Some(tail_token_sum)
    };
    let coverage = |observed: usize, expected: usize| -> Option<f64> {
        if expected == 0 {
            None
        } else {
            Some(observed as f64 / expected as f64)
        }
    };
    let api_input_tokens_early_coverage = coverage(early_observed_tokens, early_expected_tokens);
    let api_input_tokens_tail_coverage = coverage(tail_observed_tokens, tail_expected_tokens);

    let duration_early: Vec<u64> = valid_compact
        .iter()
        .flat_map(|item| item.duration_early_ms.iter().copied())
        .collect();
    let duration_tail: Vec<u64> = valid_compact
        .iter()
        .flat_map(|item| item.duration_tail_ms.iter().copied())
        .collect();
    let latency_reason = if valid_compact.is_empty() {
        Some("no valid compact sessions".to_owned())
    } else {
        None
    };
    let latency_early = latency_stats(
        &duration_early,
        early_expected_tokens,
        latency_reason.clone(),
    );
    let latency_tail = latency_stats(&duration_tail, tail_expected_tokens, latency_reason);

    let interrupted_steps_total = if valid_compact.is_empty() {
        None
    } else {
        let values: Vec<usize> = valid_compact
            .iter()
            .filter_map(|item| item.interrupted_steps_tail)
            .collect();
        if values.is_empty() {
            None
        } else {
            Some(values.iter().sum())
        }
    };
    let dissatisfaction_signals_total = if valid_compact.is_empty() {
        None
    } else {
        let values: Vec<usize> = valid_compact
            .iter()
            .filter_map(|item| item.dissatisfaction_signals)
            .collect();
        if values.is_empty() {
            None
        } else {
            Some(values.iter().sum())
        }
    };

    FeedbackReport {
        sessions_considered: considered,
        sessions_load_failed: load_failures.len(),
        load_failures: load_failures.to_vec(),
        sessions_with_compaction: sessions_with_compaction.len(),
        compact_sessions_valid: valid_compact.len(),
        compact_sessions_excluded: sessions.len().saturating_sub(valid_compact.len()),
        compact_excluded_reasons,
        requery_rate_mean: mean(&requery),
        requery_hits_total,
        requery_candidates_total,
        requery_rate_weighted: rate(requery_hits_total, requery_candidates_total),
        requery_valid_sessions,
        requery_excluded_sessions: sessions.len().saturating_sub(requery_valid_sessions),
        requery_excluded_reasons,
        repeated_read_paths_total,
        tail_reads_total,
        tail_reads_unique_total,
        extra_reads_total,
        tail_history_reread_rate,
        tail_extra_reads_per_path,
        tail_metrics_valid_sessions: tail_sessions.len(),
        full_read_sessions_valid: valid_full.len(),
        full_read_sessions_excluded: sessions.len().saturating_sub(valid_full.len()),
        full_read_excluded_reasons,
        full_reads_total,
        full_first_reads_total,
        full_extra_reads_total,
        full_duplicate_read_rate: rate(full_extra_reads_total, full_reads_total),
        full_extra_reads_per_path: rate(full_extra_reads_total, full_first_reads_total),
        steps_expected_total: all_total(|item| item.expected_steps),
        steps_loaded_total: all_total(|item| item.loaded_steps),
        missing_step_blobs_total: all_total(|item| item.missing_step_blobs),
        malformed_references_total: all_total(|item| item.malformed_references),
        missing_outcomes_total: all_total(|item| item.missing_outcomes),
        malformed_step_contents_total: all_total(|item| item.malformed_step_contents),
        error_rate_early: rate(early_errors, early_calls),
        error_rate_tail: rate(tail_errors, tail_calls),
        interrupted_steps_total,
        dissatisfaction_signals_total,
        api_input_tokens_early_total,
        api_input_tokens_early_observed_steps: early_observed_tokens,
        api_input_tokens_early_expected_steps: early_expected_tokens,
        api_input_tokens_early_coverage,
        api_input_tokens_tail_total,
        api_input_tokens_tail_observed_steps: tail_observed_tokens,
        api_input_tokens_tail_expected_steps: tail_expected_tokens,
        api_input_tokens_tail_coverage,
        latency_early,
        latency_tail,
        sessions: sessions.to_vec(),
    }
}

pub(crate) fn build_report(root: PathBuf, limit: usize) -> FeedbackReport {
    let datasets = iter_datasets(&root);
    let mut considered = 0usize;
    let mut sessions = Vec::new();
    let mut load_failures = Vec::new();
    for dataset in datasets.into_iter().take(limit) {
        match load_session(&dataset) {
            Ok(session) => {
                considered += 1;
                if let Some(feedback) = evaluate(&session) {
                    sessions.push(feedback);
                }
            }
            Err(reason) => load_failures.push(DatasetLoadFailure {
                dataset: dataset.display().to_string(),
                reason,
            }),
        }
    }
    summarize_with_failures(&sessions, considered, &load_failures)
}

pub(crate) fn run(root: PathBuf, limit: usize, output: Option<PathBuf>) -> Result<(), String> {
    if !root.is_dir() {
        return Err(format!(
            "session 根目录不存在或不是目录：{}",
            root.display()
        ));
    }
    let report = build_report(root, limit);
    let json = serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
    write_or_print(output.as_deref(), &json)
}

#[cfg(test)]
#[path = "feedback_tests.rs"]
mod feedback_tests;
