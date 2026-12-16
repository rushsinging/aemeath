//! 只接受有完整模型成功证据的评测样本。旧报告可能将降级也标为 succeeded。
use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

/// 旧版 Debug 字符串可能附有 provider 错误。只保留已知标签。
pub(super) fn label(raw: &str) -> &'static str {
    match raw.split(['(', '{']).next().unwrap_or_default().trim() {
        "Llm" if raw == "Llm" => "Llm",
        "LocalOnly" => "LocalOnly",
        "LocalFallback" => "LocalFallback",
        "PartialMapFallback" => "PartialMapFallback",
        "LlmWithLocalBudgetDegradation" => "LlmWithLocalBudgetDegradation",
        _ => "unknown",
    }
}

pub(super) fn classify(quality: Option<&str>, degraded_chunks: Option<u64>) -> &'static str {
    match label(quality.unwrap_or_default()) {
        _ if degraded_chunks.is_some_and(|count| count > 0) => "degraded",
        "Llm" if degraded_chunks == Some(0) => "succeeded",
        "Llm" | "unknown" => "unknown",
        _ => "degraded",
    }
}

#[derive(Default, Deserialize)]
pub(super) struct RunCase {
    case_id: String,
    status: Option<String>,
    pub(super) quality: Option<String>,
    pub(super) recent_messages: Option<usize>,
    pub(super) metrics: Option<serde_json::Value>,
}

impl RunCase {
    pub(super) fn degraded_chunks(&self) -> Option<u64> {
        self.metrics.as_ref()?.get("degraded_chunks")?.as_u64()
    }

    pub(super) fn classification(&self) -> &'static str {
        match self.status.as_deref() {
            Some("failed") => "failed",
            Some("degraded") => "degraded",
            Some("succeeded") => classify(self.quality.as_deref(), self.degraded_chunks()),
            _ => "unknown",
        }
    }
}

#[derive(Deserialize)]
struct Manifest {
    cases: Vec<RunCase>,
}

/// 缺少清单时不采信目录中可能残留的摘要。损坏或重复的记录显式报错。
pub(super) fn load(dir: &Path) -> Result<BTreeMap<String, RunCase>, String> {
    let data = match std::fs::read(dir.join("run_summary.json")) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(format!("读取 run_summary.json 失败: {error}")),
    };
    let manifest: Manifest = serde_json::from_slice(&data)
        .map_err(|error| format!("解析 run_summary.json 失败: {error}"))?;
    let mut cases = BTreeMap::new();
    for case in manifest.cases {
        if cases.insert(case.case_id.clone(), case).is_some() {
            return Err("run_summary.json 含重复 case_id".to_owned());
        }
    }
    Ok(cases)
}
