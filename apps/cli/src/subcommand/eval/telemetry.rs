//! 压缩遥测基线：读 `context.log` 出压缩画像。
//!
//! 评测边界（MUST 如实呈现）：
//! - 只描述「发生过什么」——频率、耗时、分块形状、降级与模型标识，
//!   不评价摘要内容质量。
//! - 旧日志没有提交终态，单列为历史生成记录。新日志区分触发方式与真实提交。
//! - 仅可核实的纯模型提交计入模型成功数及其耗时分布。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset};
use serde::Serialize;

use super::constants::{DONE_RE, MAP_DONE_RE, MAP_REDUCE_RE, REDUCE_DONE_RE, REFRESH_RE, START_RE};

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub(crate) struct Percentiles {
    pub(crate) p50: Option<u64>,
    pub(crate) p95: Option<u64>,
    pub(crate) max: Option<u64>,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct ModelStats {
    count: usize,
    duration_ms_p50: Option<u64>,
    duration_ms_p95: Option<u64>,
    duration_ms_max: Option<u64>,
    early_tokens_p50: Option<u64>,
    early_tokens_p95: Option<u64>,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct ChunkShape {
    compactions_with_map: usize,
    chunks_p50: Option<u64>,
    chunks_p95: Option<u64>,
    chunks_max: Option<u64>,
    chunk_ms_p50_median: Option<u64>,
    map_ms_p95: Option<u64>,
    reduce_ms_p95: Option<u64>,
    refresh_compactions: usize,
    refresh_ms_max: Option<u64>,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct Notes {
    unmatched_sessions: usize,
    generated: usize,
    generated_provider: ProviderCounts,
    legacy_generated: usize,
    outcomes: BTreeMap<String, usize>,
    reasons: BTreeMap<String, usize>,
    triggers: BTreeMap<String, usize>,
}

/// 分开汇总生成与持久化两种日志。同一次压缩可以各有一条，不能相加。
#[derive(Debug, Default, Serialize)]
struct ProviderCounts {
    provider_calls: u64,
    provider_retries: u64,
    rate_limits: u64,
    retry_wait_ms: u64,
    shared_wait_ms: u64,
    retry_limit_exhausted: u64,
    retry_budget_exhausted: u64,
}

impl ProviderCounts {
    fn add(&mut self, metrics: &serde_json::Value) {
        let count = |key: &str| metrics[key].as_u64().unwrap_or_default();
        self.provider_calls += count("provider_calls");
        self.provider_retries += count("provider_retries");
        self.rate_limits += count("rate_limits");
        self.retry_wait_ms += count("retry_wait_ms");
        self.shared_wait_ms += count("shared_wait_ms");
        self.retry_limit_exhausted += count("retry_limit_exhausted");
        self.retry_budget_exhausted += count("retry_budget_exhausted");
    }
}

#[derive(Debug, Default, Serialize)]
struct SemanticCounts {
    source_rejected: u64,
    matched_user_constraints: u64,
    active_user_constraints: u64,
    constraint_sets_observed: usize,
    matched_without_active: usize,
    constraint_conflicts: u64,
    objective_restored: usize,
    objective_matched: usize,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct Source {
    log: String,
    since: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct TelemetryReport {
    total_compactions: usize,
    model_successes: usize,
    model_success_duration_ms: Percentiles,
    degraded_cases: usize,
    committed_provider: ProviderCounts,
    semantic: SemanticCounts,
    degradation_reasons: BTreeMap<String, u64>,
    per_day: BTreeMap<String, usize>,
    duration_ms: Percentiles,
    early_tokens: Percentiles,
    by_model: BTreeMap<String, ModelStats>,
    chunk_shape: ChunkShape,
    quality: BTreeMap<String, usize>,
    degraded_chunks_total: u64,
    notes: Notes,
    source: Source,
}

#[derive(Debug, Default)]
pub(crate) struct CompactionRecord {
    started_at: Option<DateTime<FixedOffset>>,
    finished_at: Option<DateTime<FixedOffset>>,
    early_tokens: u64,
    model: Option<String>,
    chunks: Option<u64>,
    waves: Option<u64>,
    chunk_ms_p50: Option<u64>,
    map_ms: Option<u64>,
    reduce_ms: Option<u64>,
    refresh_rounds: usize,
    refresh_ms: u64,
    degraded_chunks: Option<u64>,
    quality: Option<String>,
    elapsed_ms: Option<u64>,
    committed: bool,
    metrics: serde_json::Value,
}

impl CompactionRecord {
    /// 优先用日志里的 elapsed_ms；旧日志缺失时按开始/完成时间戳推算。
    fn duration_ms(&self) -> Option<u64> {
        if let Some(elapsed) = self.elapsed_ms {
            return Some(elapsed);
        }
        let started = self.started_at?;
        let finished = self.finished_at?;
        (finished - started).num_milliseconds().try_into().ok()
    }
}

pub(crate) fn percentile(values: &[u64], quantile: f64) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let index = ((sorted.len() as f64 * quantile) as usize).min(sorted.len() - 1);
    Some(sorted[index])
}

fn percentiles(values: &[u64]) -> Percentiles {
    Percentiles {
        p50: percentile(values, 0.50),
        p95: percentile(values, 0.95),
        max: values.iter().copied().max(),
    }
}

fn parse_time(value: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value).ok()
}

/// 终态自带本次提交的指标，日志轮转或同会话的重叠请求不会把另一轮的生成当作提交。
fn terminal_record(message: &str, ts: &str, notes: &mut Notes) -> Option<CompactionRecord> {
    let (fields, json) = message.split_once(" metrics=").unwrap_or((message, "null"));
    let field = |key: &str| {
        fields
            .split_ascii_whitespace()
            .find_map(|s| s.strip_prefix(key))
    };
    let outcome = field("outcome=")?;
    if !matches!(outcome, "committed" | "skipped" | "failed") {
        return None;
    }
    *notes.outcomes.entry(outcome.to_owned()).or_default() += 1;
    if let Some(trigger @ ("manual" | "automatic")) = field("trigger=") {
        *notes.triggers.entry(trigger.to_owned()).or_default() += 1;
    }
    if outcome != "committed" {
        let reason = field("reason=")
            .filter(|reason| {
                matches!(
                    *reason,
                    "cancelled"
                        | "circuit_breaker_open"
                        | "revision_conflict"
                        | "resume_protection"
                        | "hook_blocked"
                        | "budget_convergence_failed"
                        | "summary_decode_failed"
                        | "semantic_validation_failed"
                        | "session_not_found"
                        | "session_repository"
                        | "durable_commit"
                        | "memory_materialization"
                        | "prompt_materialization"
                )
            })
            .unwrap_or("unknown");
        *notes.reasons.entry(reason.to_owned()).or_default() += 1;
        return None;
    }
    let metrics: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let positive = |key: &str| metrics[key].as_u64().filter(|n| *n > 0);
    Some(CompactionRecord {
        committed: true,
        finished_at: parse_time(ts),
        elapsed_ms: field("elapsed_ms=").and_then(|s| s.parse().ok()),
        quality: field("quality=").map(|s| super::quality::label(s).to_owned()),
        model: metrics["model"].as_str().map(str::to_owned),
        early_tokens: metrics["early_tokens"].as_u64().unwrap_or_default(),
        chunks: positive("chunk_count"),
        waves: positive("waves"),
        chunk_ms_p50: positive("chunk_ms_p50"),
        map_ms: positive("map_ms"),
        reduce_ms: positive("reduce_ms"),
        refresh_rounds: metrics["refresh_rounds"].as_u64().unwrap_or_default() as usize,
        refresh_ms: metrics["refresh_ms"].as_u64().unwrap_or_default(),
        degraded_chunks: metrics["degraded_chunks"].as_u64(),
        metrics,
        ..Default::default()
    })
}

/// 保留旧版生成时长，单独汇总可验证的提交终态。
pub(crate) fn parse_log(
    lines: impl Iterator<Item = String>,
    since: Option<&str>,
) -> (Vec<CompactionRecord>, Notes) {
    let mut notes = Notes::default();
    let mut pending: BTreeMap<String, CompactionRecord> = BTreeMap::new();
    // 兼容旧「完成」紧跟新终态的过渡日志。先暂存，终态优先，绝不双计。
    let mut legacy = BTreeMap::new();
    let mut records: Vec<CompactionRecord> = Vec::new();

    for line in lines {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let ts = entry.get("ts").and_then(|v| v.as_str()).unwrap_or_default();
        if let Some(since) = since {
            if ts < since {
                continue;
            }
        }
        let session = entry
            .get("session")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let message = entry
            .get("msg")
            .and_then(|v| v.as_str())
            .unwrap_or_default();

        if message.starts_with("[compact] generated ") {
            notes.generated += 1;
            if let Some((_, json)) = message.split_once(" metrics=") {
                if let Ok(metrics) = serde_json::from_str(json) {
                    notes.generated_provider.add(&metrics);
                }
            }
            continue;
        }
        if message.starts_with("[compact] terminal ") {
            pending.remove(&session);
            legacy.remove(&session);
            if let Some(record) = terminal_record(message, ts, &mut notes) {
                records.push(record);
            }
            continue;
        }
        if let Some(captures) = START_RE.captures(message) {
            if let Some(previous) = legacy.remove(&session) {
                records.push(previous);
            }
            // 同 session 连续压缩：旧未配对记录直接丢弃（日志截断/崩溃）。
            let mut record = CompactionRecord {
                started_at: parse_time(ts),
                ..Default::default()
            };
            record.early_tokens = captures[3].parse().unwrap_or_default();
            record.model = captures.get(6).map(|m| m.as_str().to_string());
            pending.insert(session, record);
            continue;
        }

        let Some(record) = pending.get_mut(&session) else {
            continue;
        };

        if let Some(captures) = MAP_REDUCE_RE.captures(message) {
            record.chunks = captures[1].parse().ok();
            if record.model.is_none() {
                record.model = captures.get(4).map(|m| m.as_str().to_string());
            }
            if let Some(waves) = captures.get(3) {
                record.waves = waves.as_str().parse().ok();
            }
        } else if let Some(captures) = MAP_DONE_RE.captures(message) {
            record.chunks = captures[1].parse().ok();
            record.degraded_chunks = captures[3].parse().ok();
            if let Some(waves) = captures.get(4) {
                record.waves = waves.as_str().parse().ok();
            }
            if let Some(p50) = captures.get(5) {
                record.chunk_ms_p50 = p50.as_str().parse().ok();
            }
            if let Some(map_ms) = captures.get(8) {
                record.map_ms = map_ms.as_str().parse().ok();
            }
        } else if let Some(captures) = REDUCE_DONE_RE.captures(message) {
            if let Some(reduce_ms) = captures.get(2) {
                record.reduce_ms = reduce_ms.as_str().parse().ok();
            }
        } else if let Some(captures) = REFRESH_RE.captures(message) {
            record.refresh_rounds += 1;
            if let Some(refresh_ms) = captures.get(4) {
                record.refresh_ms += refresh_ms.as_str().parse::<u64>().unwrap_or_default();
            }
        } else if let Some(captures) = DONE_RE.captures(message) {
            record.finished_at = parse_time(ts);
            if let Some(quality) = captures.get(3) {
                record.quality = Some(super::quality::label(quality.as_str()).to_owned());
            }
            if record.model.is_none() {
                record.model = captures.get(4).map(|m| m.as_str().to_string());
            }
            if let Some(elapsed) = captures.get(5) {
                record.elapsed_ms = elapsed.as_str().parse().ok();
            }
            let finished = pending.remove(&session).unwrap_or_default();
            notes.legacy_generated += 1;
            legacy.insert(session, finished);
        }
    }

    records.extend(legacy.into_values());
    notes.unmatched_sessions = pending.len();
    (records, notes)
}

pub(crate) fn summarize(records: &[CompactionRecord]) -> TelemetryReport {
    let durations: Vec<u64> = records
        .iter()
        .filter_map(CompactionRecord::duration_ms)
        .collect();
    let early: Vec<u64> = records.iter().map(|r| r.early_tokens).collect();
    let chunks: Vec<u64> = records.iter().filter_map(|r| r.chunks).collect();
    let chunk_p50: Vec<u64> = records.iter().filter_map(|r| r.chunk_ms_p50).collect();
    let map_ms: Vec<u64> = records.iter().filter_map(|r| r.map_ms).collect();
    let reduce_ms: Vec<u64> = records.iter().filter_map(|r| r.reduce_ms).collect();

    let mut per_day: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_model: BTreeMap<String, (Vec<u64>, Vec<u64>)> = BTreeMap::new();
    let mut quality: BTreeMap<String, usize> = BTreeMap::new();
    let mut degraded_chunks_total = 0u64;
    let mut model_successes = 0;
    let mut model_durations = Vec::new();
    let mut degraded_cases = 0;
    let mut degradation_reasons = BTreeMap::<String, u64>::new();
    let mut semantic = SemanticCounts::default();
    let mut committed_provider = ProviderCounts::default();

    for record in records {
        if let Some(started) = record.started_at.or(record.finished_at) {
            *per_day
                .entry(started.format("%Y-%m-%d").to_string())
                .or_default() += 1;
        }
        let model = record
            .model
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        let bucket = by_model.entry(model).or_default();
        if let Some(duration) = record.duration_ms() {
            bucket.0.push(duration);
        }
        bucket.1.push(record.early_tokens);
        let label = super::quality::label(record.quality.as_deref().unwrap_or_default());
        *quality.entry(label.to_owned()).or_default() += 1;
        let degraded = record.degraded_chunks.unwrap_or_default();
        degraded_chunks_total += degraded;
        match super::quality::classify(Some(label), record.degraded_chunks) {
            "succeeded" if record.committed => {
                model_successes += 1;
                model_durations.extend(record.duration_ms());
            }
            "degraded" => degraded_cases += 1,
            _ => {}
        }
        let metrics = &record.metrics;
        if record.committed {
            committed_provider.add(metrics);
        }
        if let Some(reasons) = metrics["degradation_reasons"].as_object() {
            for (key, count) in reasons {
                let reason = match key.as_str() {
                    "Authentication"
                    | "PermissionDenied"
                    | "RateLimited"
                    | "ContextTooLong"
                    | "InvalidRequest"
                    | "ModelUnavailable"
                    | "UpstreamUnavailable"
                    | "Network"
                    | "Timeout"
                    | "Protocol"
                    | "StreamTruncated"
                    | "Configuration"
                    | "InvalidSummary"
                    | "empty_response"
                    | "invalid_json"
                    | "invalid_summary"
                    | "budget_convergence" => key.as_str(),
                    _ => "unknown",
                };
                *degradation_reasons.entry(reason.to_owned()).or_default() +=
                    count.as_u64().unwrap_or_default();
            }
        }
        semantic.source_rejected += metrics["source_rejected"].as_u64().unwrap_or_default();
        let matched = metrics["matched_user_constraints"]
            .as_u64()
            .unwrap_or_default();
        semantic.matched_user_constraints += matched;
        if let Some(active) = metrics["active_user_constraints"].as_u64() {
            semantic.constraint_sets_observed += 1;
            semantic.active_user_constraints += active;
            // 临时限制、撤销和证据不完整都可能使最终集合为空，仅记录观测。
            if matched > 0 && active == 0 {
                semantic.matched_without_active += 1;
            }
        }
        semantic.constraint_conflicts +=
            metrics["constraint_conflicts"].as_u64().unwrap_or_default();
        match metrics["objective_restored"].as_bool() {
            Some(true) => semantic.objective_restored += 1,
            Some(false) => semantic.objective_matched += 1,
            None => {}
        }
    }

    let by_model = by_model
        .into_iter()
        .map(|(model, (durations, early))| {
            let stats = ModelStats {
                count: early.len(),
                duration_ms_p50: percentile(&durations, 0.50),
                duration_ms_p95: percentile(&durations, 0.95),
                duration_ms_max: durations.iter().copied().max(),
                early_tokens_p50: percentile(&early, 0.50),
                early_tokens_p95: percentile(&early, 0.95),
            };
            (model, stats)
        })
        .collect();

    TelemetryReport {
        total_compactions: records.len(),
        model_successes,
        model_success_duration_ms: percentiles(&model_durations),
        degraded_cases,
        degradation_reasons,
        committed_provider,
        semantic,
        per_day,
        duration_ms: percentiles(&durations),
        early_tokens: percentiles(&early),
        by_model,
        chunk_shape: ChunkShape {
            compactions_with_map: chunks.len(),
            chunks_p50: percentile(&chunks, 0.50),
            chunks_p95: percentile(&chunks, 0.95),
            chunks_max: chunks.iter().copied().max(),
            chunk_ms_p50_median: percentile(&chunk_p50, 0.50),
            map_ms_p95: percentile(&map_ms, 0.95),
            reduce_ms_p95: percentile(&reduce_ms, 0.95),
            refresh_compactions: records.iter().filter(|r| r.refresh_rounds > 0).count(),
            refresh_ms_max: records
                .iter()
                .map(|r| r.refresh_ms)
                .max()
                .filter(|v| *v > 0),
        },
        quality,
        degraded_chunks_total,
        notes: Notes::default(),
        source: Source::default(),
    }
}

pub(crate) fn run(
    log: PathBuf,
    since: Option<String>,
    output: Option<PathBuf>,
) -> Result<(), String> {
    let file = std::fs::File::open(&log)
        .map_err(|error| format!("打开日志失败 {}: {error}", log.display()))?;
    let lines =
        std::io::BufRead::lines(std::io::BufReader::new(file)).map(|line| line.unwrap_or_default());
    let (records, notes) = parse_log(lines, since.as_deref());
    let mut report = summarize(&records);
    report.notes = notes;
    report.source = Source {
        log: log.display().to_string(),
        since,
    };
    let json = serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
    write_or_print(output.as_deref(), &json)
}

pub(crate) fn write_or_print(output: Option<&Path>, content: &str) -> Result<(), String> {
    match output {
        Some(path) => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            std::fs::write(path, format!("{content}\n")).map_err(|error| error.to_string())
        }
        None => {
            println!("{content}");
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "telemetry_tests.rs"]
mod telemetry_tests;
