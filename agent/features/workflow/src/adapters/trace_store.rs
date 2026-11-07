//! 执行轨迹索引的文件系统实现（#2160 §15.9）。
//!
//! 落点：`<root>/trace/{workflow_id}.jsonl`（root 由 composition 注入
//! `~/.aemeath/state/workflows`）。单行一个事件，append-only；读取时按序重放
//! 成 attempt 快照，因此**不需要独立的重建逻辑**——journal 自身即索引。
//!
//! 并发：单进程内为 `O_APPEND` 单行写（每行 < 4KB），跨进程并发写由同一
//! 用户目录下的实际使用场景兜底；损坏行（解析失败）跳过并记 warn，不中断读取。

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use crate::domain::{NodeAttemptTrace, NodeId, StepSpan, TraceEvent};
use crate::ports::{StepOwner, TraceError, WorkflowTracePort};

/// 文件系统轨迹索引；同一 root 可多实例共享。
pub struct FileWorkflowTraceStore {
    root: PathBuf,
}

impl FileWorkflowTraceStore {
    /// root 通常为 `~/.aemeath/state/workflows`（内部再拼 `trace/`）。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn trace_dir(&self) -> PathBuf {
        self.root.join("trace")
    }

    fn journal_path(&self, workflow_id: &str) -> PathBuf {
        self.trace_dir().join(format!("{workflow_id}.jsonl"))
    }

    /// 读取全部事件（损坏行跳过并 warn）。
    pub fn read_events(&self, workflow_id: &str) -> Result<Vec<TraceEvent>, TraceError> {
        let path = self.journal_path(workflow_id);
        if !path.exists() {
            return Ok(Vec::new());
        }
        let file = fs::File::open(&path)
            .map_err(|error| TraceError::Io(format!("{}: {error}", path.display())))?;
        let mut events = Vec::new();
        for (index, line) in BufReader::new(file).lines().enumerate() {
            let line =
                line.map_err(|error| TraceError::Io(format!("{}: {error}", path.display())))?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<TraceEvent>(&line) {
                Ok(event) => events.push(event),
                Err(error) => {
                    log::warn!(
                        target: crate::LOG_TARGET,
                        "workflow_trace_line_corrupt workflow_id={workflow_id} line={index} error={error}"
                    );
                }
            }
        }
        Ok(events)
    }

    /// 全部 workflow 的轨迹快照（诊断 / 重建用）。
    pub fn all_attempts(&self) -> Result<Vec<NodeAttemptTrace>, TraceError> {
        let dir = self.trace_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut traces = Vec::new();
        for entry in fs::read_dir(&dir)
            .map_err(|error| TraceError::Io(format!("{}: {error}", dir.display())))?
        {
            let entry =
                entry.map_err(|error| TraceError::Io(format!("{}: {error}", dir.display())))?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(workflow_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            traces.extend(crate::domain::trace::replay(self.read_events(workflow_id)?));
        }
        Ok(traces)
    }
}

impl WorkflowTracePort for FileWorkflowTraceStore {
    fn record(&self, event: TraceEvent) -> Result<(), TraceError> {
        let dir = self.trace_dir();
        fs::create_dir_all(&dir)
            .map_err(|error| TraceError::Io(format!("{}: {error}", dir.display())))?;
        let path = self.journal_path(event.workflow_id());
        let mut line = serde_json::to_vec(&event)
            .map_err(|error| TraceError::Corrupt(format!("{}: {error}", path.display())))?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| TraceError::Io(format!("{}: {error}", path.display())))?;
        file.write_all(&line)
            .map_err(|error| TraceError::Io(format!("{}: {error}", path.display())))?;
        Ok(())
    }

    fn attempts(
        &self,
        workflow_id: &str,
        node_id: &NodeId,
    ) -> Result<Vec<NodeAttemptTrace>, TraceError> {
        let mut traces: Vec<NodeAttemptTrace> = crate::domain::trace::replay(
            self.read_events(workflow_id)?
                .into_iter()
                .filter(|event| event.node_id() == node_id),
        );
        traces.sort_by_key(|trace| trace.attempt);
        Ok(traces)
    }

    fn latest(
        &self,
        workflow_id: &str,
        node_id: &NodeId,
    ) -> Result<Option<NodeAttemptTrace>, TraceError> {
        Ok(self.attempts(workflow_id, node_id)?.pop())
    }

    fn search(
        &self,
        query: crate::ports::TraceSearchQuery,
    ) -> Result<Vec<crate::ports::TraceSearchHit>, TraceError> {
        let keyword = query.keyword.trim().to_lowercase();
        if keyword.is_empty() {
            return Ok(Vec::new());
        }
        let grams = keyword_grams(&keyword);
        let mut hits: Vec<crate::ports::TraceSearchHit> = Vec::new();
        for trace in self.all_attempts()? {
            let haystack = format!(
                "{}\n{}",
                trace.conclusion.clone().unwrap_or_default(),
                trace.artifact_paths.join("\n")
            )
            .to_lowercase();
            let score = coverage(&grams, &haystack);
            if score <= 0.0 {
                continue;
            }
            hits.push(crate::ports::TraceSearchHit {
                workflow_id: trace.workflow_id,
                node_id: trace.node_id,
                attempt: trace.attempt,
                conclusion: trace.conclusion,
                spans: trace.spans.len(),
                score,
            });
        }
        hits.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(query.limit);
        Ok(hits)
    }

    fn nodes_for_step(&self, step_id: &str) -> Result<Vec<StepOwner>, TraceError> {
        let dir = self.trace_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut owners = Vec::new();
        for entry in fs::read_dir(&dir)
            .map_err(|error| TraceError::Io(format!("{}: {error}", dir.display())))?
        {
            let entry =
                entry.map_err(|error| TraceError::Io(format!("{}: {error}", dir.display())))?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(workflow_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            for event in self.read_events(workflow_id)? {
                if let TraceEvent::SpanAdded {
                    workflow_id,
                    node_id,
                    attempt,
                    span,
                } = &event
                {
                    if span.step_id == step_id {
                        owners.push(StepOwner {
                            workflow_id: workflow_id.clone(),
                            node_id: node_id.clone(),
                            attempt: *attempt,
                        });
                    }
                }
            }
        }
        Ok(owners)
    }
}

/// 便捷构造：把已提交 Step 转成事件（供 runtime 写入挂点使用）。
pub fn span_added(
    workflow_id: &str,
    node_id: &NodeId,
    attempt: u32,
    session_id: &str,
    run_id: &str,
    step_id: &str,
) -> TraceEvent {
    TraceEvent::SpanAdded {
        workflow_id: workflow_id.to_owned(),
        node_id: node_id.clone(),
        attempt,
        span: StepSpan {
            session_id: session_id.to_owned(),
            run_id: run_id.to_owned(),
            step_id: step_id.to_owned(),
            message_count: None,
        },
    }
}

#[cfg(test)]
#[path = "trace_store_tests.rs"]
mod tests;

/// 关键词切分：ASCII 词 + CJK **字符 bigram**。
///
/// 纯中文句子在词法切分下只是单个 token，跨语言检索会全量漏检（见
/// reflect 相似度的同款教训），因此 CJK 段一律用字符 bigram。
fn keyword_grams(keyword: &str) -> Vec<String> {
    let mut grams = Vec::new();
    let mut ascii = String::new();
    let mut cjk: Vec<char> = Vec::new();
    let flush_ascii = |ascii: &mut String, grams: &mut Vec<String>| {
        if !ascii.is_empty() {
            grams.push(ascii.clone());
            ascii.clear();
        }
    };
    let flush_cjk = |cjk: &mut Vec<char>, grams: &mut Vec<String>| {
        if cjk.len() == 1 {
            grams.push(cjk[0].to_string());
        } else {
            for pair in cjk.windows(2) {
                grams.push(pair.iter().collect());
            }
        }
        cjk.clear();
    };
    for ch in keyword.chars() {
        if ch.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk, &mut grams);
            ascii.push(ch);
        } else if ch.is_ascii() || ch.is_whitespace() {
            // 标点 / 空白都是分隔符：两侧词与 CJK 段各自收口。
            flush_ascii(&mut ascii, &mut grams);
            flush_cjk(&mut cjk, &mut grams);
        } else {
            flush_ascii(&mut ascii, &mut grams);
            cjk.push(ch);
        }
    }
    flush_ascii(&mut ascii, &mut grams);
    flush_cjk(&mut cjk, &mut grams);
    grams.sort();
    grams.dedup();
    grams
}

/// 命中率：关键词 gram 覆盖比例（0.0–1.0）。
fn coverage(grams: &[String], haystack: &str) -> f32 {
    if grams.is_empty() || haystack.is_empty() {
        return 0.0;
    }
    let hit = grams
        .iter()
        .filter(|gram| haystack.contains(gram.as_str()))
        .count();
    hit as f32 / grams.len() as f32
}
