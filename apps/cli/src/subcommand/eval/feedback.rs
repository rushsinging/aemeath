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
pub(crate) struct SessionFeedback {
    session_id: String,
    has_compact: bool,
    expected_steps: usize,
    loaded_steps: usize,
    missing_step_blobs: usize,
    malformed_references: usize,
    missing_outcomes: usize,
    attribution_complete: bool,
    compacted_messages: usize,
    tail_messages: usize,
    tail_user_turns: usize,
    tail_short_turns: usize,
    requery_candidates: usize,
    requery_hits: usize,
    requery_rate: Option<f64>,
    requery_unmeasurable_reason: Option<String>,
    repeated_read_paths: usize,
    tail_reads_total: usize,
    tail_reads_unique: usize,
    extra_reads_total: usize,
    summary_trace_calls: usize,
    summary_trace_tool_uses: usize,
    summary_trace_rate: Option<f64>,
    summary_trace_unmeasurable_reason: Option<String>,
    run_attribution_available: bool,
    full_reads_total: usize,
    full_first_reads: usize,
    full_extra_reads: usize,
    full_extra_reads_per_path: Option<f64>,
    full_duplicate_read_rate: Option<f64>,
    tail_within_run_repeated: usize,
    tool_calls_early: usize,
    tool_errors_early: usize,
    error_rate_early: Option<f64>,
    tool_calls_tail: usize,
    tool_errors_tail: usize,
    error_rate_tail: Option<f64>,
    interrupted_steps_tail: usize,
    dissatisfaction_signals: usize,
    api_input_tokens_early: u64,
    api_input_tokens_tail: u64,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct FeedbackReport {
    sessions_considered: usize,
    sessions_with_compaction: usize,
    requery_rate_mean: Option<f64>,
    requery_hits_total: usize,
    requery_candidates_total: usize,
    requery_rate_weighted: Option<f64>,
    requery_valid_sessions: usize,
    requery_excluded_sessions: usize,
    repeated_read_paths_total: usize,
    tail_reads_total: usize,
    tail_reads_unique_total: usize,
    extra_reads_total: usize,
    summary_trace_calls_total: usize,
    summary_trace_tool_uses_total: usize,
    summary_trace_rate: Option<f64>,
    summary_trace_valid_sessions: usize,
    summary_trace_excluded_sessions: usize,
    full_read_sessions_valid: usize,
    full_read_sessions_excluded: usize,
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
    error_rate_early: Option<f64>,
    error_rate_tail: Option<f64>,
    interrupted_steps_total: usize,
    dissatisfaction_signals_total: usize,
    api_input_tokens_early_total: u64,
    api_input_tokens_tail_total: u64,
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

fn count_summary_trace_calls(messages: &[Value]) -> usize {
    messages
        .iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter(|block| {
            matches!(
                block.get("name").and_then(Value::as_str),
                Some("workflow_locate_trace" | "workflow_fetch_trace")
            )
        })
        .count()
}

fn count_tool_uses(messages: &[Value]) -> usize {
    messages
        .iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        .count()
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

fn is_trace_tool(name: &str) -> bool {
    matches!(name, "workflow_locate_trace" | "workflow_fetch_trace")
}

fn tail_trace_metrics(session: &SessionSnapshot, split: usize) -> (usize, usize, Option<String>) {
    let tail = &session.messages[split.min(session.messages.len())..];
    if session.steps.is_empty() {
        let calls = count_summary_trace_calls(tail);
        let tool_uses = count_tool_uses(tail);
        if tool_uses == 0 {
            return (calls, tool_uses, Some("no tail tool calls".to_owned()));
        }
        if calls > 0 {
            return (calls, tool_uses, None);
        }
        return match session.trace_tools_available {
            Some(true) => (calls, tool_uses, None),
            Some(false) => (calls, tool_uses, Some("trace tools unavailable".to_owned())),
            None => (
                calls,
                tool_uses,
                Some("trace tool capability unknown".to_owned()),
            ),
        };
    }
    let mut offset = 0usize;
    let mut tail_steps = 0usize;
    let mut capable_tool_uses = 0usize;
    let mut trace_calls = 0usize;
    let mut saw_capable = false;
    let mut saw_unavailable = false;
    let mut saw_unknown = false;
    for step in &session.steps {
        let start = offset;
        offset += step.message_count;
        if offset <= split {
            continue;
        }
        tail_steps += 1;
        let start = start.max(split).min(session.messages.len());
        let end = offset.min(session.messages.len());
        let mut step_tool_uses = 0usize;
        let mut step_trace = 0usize;
        for message in session
            .messages
            .iter()
            .skip(start)
            .take(end.saturating_sub(start))
        {
            let Some(blocks) = message.get("content").and_then(Value::as_array) else {
                continue;
            };
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                    continue;
                }
                step_tool_uses += 1;
                if block
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(is_trace_tool)
                {
                    step_trace += 1;
                }
            }
        }
        let actual_trace = step_trace > 0;
        let capable = step.trace_tools_available == Some(true) || actual_trace;
        if capable {
            saw_capable = true;
            capable_tool_uses += step_tool_uses;
            trace_calls += step_trace;
        } else {
            match step.trace_tools_available {
                Some(false) => saw_unavailable = true,
                _ => saw_unknown = true,
            }
        }
    }
    if capable_tool_uses > 0 {
        (trace_calls, capable_tool_uses, None)
    } else if saw_capable {
        (
            trace_calls,
            0,
            Some("no capable tail tool calls".to_owned()),
        )
    } else if tail_steps == 0 {
        (0, 0, Some("no tail tool calls".to_owned()))
    } else if saw_unavailable && !saw_unknown {
        (0, 0, Some("trace tools unavailable".to_owned()))
    } else if saw_unknown {
        (0, 0, Some("trace tool capability unknown".to_owned()))
    } else {
        (0, 0, Some("no tail tool calls".to_owned()))
    }
}

pub(crate) fn evaluate(session: &SessionSnapshot) -> Option<SessionFeedback> {
    let raw_has_compact = session.compact_start.is_some();
    let compact_cursor_loaded = session
        .completeness
        .as_ref()
        .is_none_or(|completeness| completeness.compact_cursor_loaded);
    let has_compact = raw_has_compact && compact_cursor_loaded;
    let compact_unmeasurable_reason = if !raw_has_compact {
        "no compact"
    } else if !compact_cursor_loaded {
        "compact cursor step missing"
    } else {
        ""
    };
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
    let (requery_rate, requery_unmeasurable_reason) = if !has_compact {
        (None, Some(compact_unmeasurable_reason.to_owned()))
    } else if early_users.is_empty() {
        (None, Some("no early reference requests".to_owned()))
    } else if candidates.is_empty() {
        (None, Some("no qualified tail requests".to_owned()))
    } else {
        (rate(requery_hits, candidates.len()), None)
    };

    // 读取统计：tail 是压缩后窗口诊断；run_* 是按 Run 归属的全程口径。
    let early_paths: BTreeSet<String> = early
        .iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
        .filter_map(tool_read_path)
        .collect();
    let tail_read_paths: Vec<String> = tail
        .iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
        .filter_map(tool_read_path)
        .collect();
    let mut tail_read_counts: BTreeMap<String, usize> = BTreeMap::new();
    for path in &tail_read_paths {
        *tail_read_counts.entry(path.clone()).or_default() += 1;
    }
    let tail_reads_total = tail_read_paths.len();
    let tail_reads_unique = tail_read_counts.len();
    let extra_reads_total: usize = tail_read_counts
        .values()
        .map(|count| count.saturating_sub(1))
        .sum();
    let session_repeated = tail_read_paths
        .iter()
        .filter(|path| early_paths.contains(*path))
        .count();

    let owners = run_owners(&session.steps, session.messages.len());
    let completeness_ok = session
        .completeness
        .as_ref()
        .is_none_or(|completeness| completeness.complete());
    let run_attribution_available = owners.is_some() && completeness_ok;
    let mut full_reads_total = 0usize;
    let mut full_first_reads = 0usize;
    let mut full_extra_reads = 0usize;
    let mut tail_within_run_repeated = 0usize;
    let mut repeated_read_paths = session_repeated;
    if let Some(owners) = owners.as_ref() {
        let mut full_by_run: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
        let mut tail_by_run: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
        let mut early_by_run: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        let mut per_run_history = 0usize;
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
            tail_within_run_repeated += counts
                .values()
                .map(|count| count.saturating_sub(1))
                .sum::<usize>();
        }
        repeated_read_paths = per_run_history;
    }
    let full_extra_reads_per_path = rate(full_extra_reads, full_first_reads);
    let full_duplicate_read_rate = rate(full_extra_reads, full_reads_total);
    let (summary_trace_calls, summary_trace_tool_uses, summary_trace_unmeasurable_reason) =
        if !has_compact {
            (0, 0, Some(compact_unmeasurable_reason.to_owned()))
        } else {
            tail_trace_metrics(session, split)
        };
    let summary_trace_rate = if summary_trace_unmeasurable_reason.is_none() {
        rate(summary_trace_calls, summary_trace_tool_uses)
    } else {
        None
    };
    let (tool_calls_early, tool_errors_early, tool_calls_tail, tool_errors_tail) = if has_compact {
        let (early_calls, early_errors) = count_tool_results(early);
        let (tail_calls, tail_errors) = count_tool_results(tail);
        (early_calls, early_errors, tail_calls, tail_errors)
    } else {
        (0, 0, 0, 0)
    };
    let (early_steps, tail_steps): (&[SessionStepMeta], &[SessionStepMeta]) =
        match session.compact_start.as_ref() {
            Some(compact_start) if has_compact => split_steps(&session.steps, compact_start),
            _ => (&[], &[]),
        };

    let dissatisfaction_signals = if has_compact {
        tail_users
            .iter()
            .filter(|text| {
                DISSATISFACTION_MARKERS
                    .iter()
                    .any(|marker| text.contains(marker))
            })
            .count()
    } else {
        0
    };

    let (
        repeated_read_paths,
        tail_reads_total,
        tail_reads_unique,
        extra_reads_total,
        tail_within_run_repeated,
    ) = if has_compact {
        (
            repeated_read_paths,
            tail_reads_total,
            tail_reads_unique,
            extra_reads_total,
            tail_within_run_repeated,
        )
    } else {
        (0, 0, 0, 0, 0)
    };

    Some(SessionFeedback {
        session_id: session.session_id.clone(),
        has_compact,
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
        tail_reads_total,
        tail_reads_unique,
        extra_reads_total,
        summary_trace_calls,
        summary_trace_tool_uses,
        summary_trace_rate,
        summary_trace_unmeasurable_reason,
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
        interrupted_steps_tail: tail_steps
            .iter()
            .filter(|step| is_interrupted(step))
            .count(),
        dissatisfaction_signals,
        api_input_tokens_early: if has_compact {
            early_steps.iter().map(|step| step.api_input_tokens).sum()
        } else {
            0
        },
        api_input_tokens_tail: if has_compact {
            tail_steps.iter().map(|step| step.api_input_tokens).sum()
        } else {
            0
        },
    })
}

pub(crate) fn summarize(sessions: &[SessionFeedback], considered: usize) -> FeedbackReport {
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
    let compact_sessions: Vec<&SessionFeedback> =
        sessions.iter().filter(|item| item.has_compact).collect();
    let compact_total = |selector: fn(&SessionFeedback) -> usize| {
        compact_sessions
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
    let trace_sessions: Vec<&SessionFeedback> = sessions
        .iter()
        .filter(|item| item.summary_trace_rate.is_some())
        .collect();
    let valid_full: Vec<&SessionFeedback> = sessions
        .iter()
        .filter(|item| item.run_attribution_available)
        .collect();
    let full_reads_total: usize = valid_full.iter().map(|item| item.full_reads_total).sum();
    let full_first_reads_total: usize = valid_full.iter().map(|item| item.full_first_reads).sum();
    let full_extra_reads_total: usize = valid_full.iter().map(|item| item.full_extra_reads).sum();
    let summary_trace_calls_total: usize = trace_sessions
        .iter()
        .map(|item| item.summary_trace_calls)
        .sum();
    let summary_trace_tool_uses_total: usize = trace_sessions
        .iter()
        .map(|item| item.summary_trace_tool_uses)
        .sum();

    FeedbackReport {
        sessions_considered: considered,
        sessions_with_compaction: compact_sessions.len(),
        requery_rate_mean: mean(&requery),
        requery_hits_total,
        requery_candidates_total,
        requery_rate_weighted: rate(requery_hits_total, requery_candidates_total),
        requery_valid_sessions,
        requery_excluded_sessions: sessions.len().saturating_sub(requery_valid_sessions),
        repeated_read_paths_total: compact_total(|item| item.repeated_read_paths),
        tail_reads_total: compact_total(|item| item.tail_reads_total),
        tail_reads_unique_total: compact_total(|item| item.tail_reads_unique),
        extra_reads_total: compact_total(|item| item.extra_reads_total),
        summary_trace_calls_total,
        summary_trace_tool_uses_total,
        summary_trace_rate: rate(summary_trace_calls_total, summary_trace_tool_uses_total),
        summary_trace_valid_sessions: trace_sessions.len(),
        summary_trace_excluded_sessions: sessions.len().saturating_sub(trace_sessions.len()),
        full_read_sessions_valid: valid_full.len(),
        full_read_sessions_excluded: sessions.len().saturating_sub(valid_full.len()),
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
        error_rate_early: rate(early_errors, early_calls),
        error_rate_tail: rate(tail_errors, tail_calls),
        interrupted_steps_total: compact_total(|item| item.interrupted_steps_tail),
        dissatisfaction_signals_total: compact_total(|item| item.dissatisfaction_signals),
        api_input_tokens_early_total: compact_sessions
            .iter()
            .map(|item| item.api_input_tokens_early)
            .sum(),
        api_input_tokens_tail_total: compact_sessions
            .iter()
            .map(|item| item.api_input_tokens_tail)
            .sum(),
        sessions: sessions.to_vec(),
    }
}

pub(crate) fn run(root: PathBuf, limit: usize, output: Option<PathBuf>) -> Result<(), String> {
    let datasets = iter_datasets(&root);
    let mut considered = 0usize;
    let mut sessions = Vec::new();
    for dataset in datasets {
        if considered >= limit {
            break;
        }
        let Ok(session) = load_session(&dataset) else {
            continue;
        };
        considered += 1;
        if let Some(feedback) = evaluate(&session) {
            sessions.push(feedback);
        }
    }
    let report = summarize(&sessions, considered);
    let json = serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
    write_or_print(output.as_deref(), &json)
}

#[cfg(test)]
#[path = "feedback_tests.rs"]
mod feedback_tests;
