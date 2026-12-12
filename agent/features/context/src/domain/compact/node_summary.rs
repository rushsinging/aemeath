//! 节点 summary 消息与 summaries 区合并（#2160 D5 / §4.4）。
//!
//! 两级上下文的窗口结构：
//!
//! ```text
//! system prompt（冻结）
//! ├─ node summaries 区   ← 每节点完成时追加一条，只 append
//! ├─ 当前节点段          ← 该节点激活后的 main runsteps
//! └─ per-turn 变化内容   ← recall / Reminder（尾部）
//! ```
//!
//! 不变量：
//! - 每条 summary **MUST** 携带 `(workflow_id, node_id, attempt)`；不带指针的文本只是
//!   普通消息，`NEVER` 被当作索引；
//! - 合并最旧摘要只发生在**窗口视图**：本地结构化拼接，不走 LLM，不改 canonical；
//! - 合并会改写前缀 → 调用方 **MUST** 将其登记为前缀缓存重建点。

use share::message::{ContentBlock, Message, Role};

pub use super::constants::{NODE_SUMMARY_DIGEST_KIND, NODE_SUMMARY_KIND};

/// 单个节点的结论投影（窗口视图用）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NodeSummaryData {
    pub workflow_id: String,
    pub node_id: String,
    pub attempt: u32,
    /// 一行结论（main 提交的终稿或采纳的草稿）。
    pub conclusion: String,
    /// evidence 指针（`session/run/step#index` 形态），可为空。
    pub evidence_ptrs: Vec<String>,
    /// 已被本节点取代、可从窗口退休的已完成 step（main 过程）。
    pub retired_step_ids: Vec<String>,
    /// 完成顺序（跨节点单调，0 表示未提供）。
    pub completion_seq: u64,
    /// 节点完成时间；用于稳定的 provider reminder envelope，禁止窗口重建时取 now()。
    pub completed_at: String,
    /// 被本节点取代的旧节点指针（如 `wnd_a#1`）。
    pub supersedes: Vec<String>,
}

impl NodeSummaryData {
    /// 指针是否完整——不完整的 summary 不允许进入窗口。
    pub fn has_locator(&self) -> bool {
        !self.workflow_id.trim().is_empty() && !self.node_id.trim().is_empty() && self.attempt > 0
    }

    /// 渲染 body（结构化、可解析；单行结论压成一行）。
    fn body(&self) -> String {
        let conclusion = self.conclusion.replace('\n', " ").trim().to_owned();
        let mut body = format!(
            "workflow: {}\nnode: {}#{}\nconclusion: {}",
            self.workflow_id, self.node_id, self.attempt, conclusion
        );
        if !self.evidence_ptrs.is_empty() {
            body.push_str("\nevidence: ");
            body.push_str(&self.evidence_ptrs.join(", "));
        }
        if !self.retired_step_ids.is_empty() {
            body.push_str("\nretired_steps: ");
            body.push_str(&self.retired_step_ids.join(", "));
        }
        if self.completion_seq > 0 {
            body.push_str("\ncompletion_seq: ");
            body.push_str(&self.completion_seq.to_string());
        }
        if !self.completed_at.is_empty() {
            body.push_str("\nat: ");
            body.push_str(&self.completed_at);
        }
        if !self.supersedes.is_empty() {
            body.push_str("\nsupersedes: ");
            body.push_str(&self.supersedes.join(", "));
        }
        body
    }

    /// 构造窗口消息（一条独立的 Reminder 消息，序列化进 provider 出站 envelope）。
    /// 应用单条展示预算；canonical 与 evidence 回查能力不变。
    pub fn bounded(mut self) -> Self {
        self.conclusion = truncate_chars(
            &self.conclusion,
            super::constants::SUMMARY_CONCLUSION_CHAR_LIMIT,
        );
        self.evidence_ptrs
            .truncate(super::constants::SUMMARY_EVIDENCE_LIMIT);
        self.retired_step_ids
            .truncate(super::constants::SUMMARY_RETIRED_STEP_LIMIT);
        self
    }

    pub fn to_message(&self, seq: u64) -> Message {
        let at = if self.completed_at.trim().is_empty() {
            format!("completion-seq:{}", self.completion_seq)
        } else {
            self.completed_at.clone()
        };
        Message {
            role: Role::User,
            content: vec![ContentBlock::Reminder {
                kind: NODE_SUMMARY_KIND.to_owned(),
                version: 1,
                at,
                seq,
                body: self.body(),
            }],
            metadata: None,
        }
    }

    /// 从消息解析；不带完整指针时返回 `None`（不当作 summary）。
    pub fn from_message(message: &Message) -> Option<Self> {
        let body = message.content.iter().find_map(|block| match block {
            ContentBlock::Reminder { kind, body, .. } if kind == NODE_SUMMARY_KIND => {
                Some(body.as_str())
            }
            _ => None,
        })?;
        Self::parse_body(body)
    }

    fn parse_body(body: &str) -> Option<Self> {
        let mut workflow_id = None;
        let mut node = None;
        let mut conclusion = String::new();
        let mut evidence_ptrs = Vec::new();
        let mut retired_step_ids = Vec::new();
        let mut completion_seq = 0;
        let mut completed_at = String::new();
        let mut supersedes = Vec::new();
        for line in body.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "workflow" => workflow_id = Some(value.to_owned()),
                "node" => {
                    let (id, attempt) = value.split_once('#')?;
                    node = Some((id.trim().to_owned(), attempt.trim().parse::<u32>().ok()?));
                }
                "conclusion" => conclusion = value.to_owned(),
                "evidence" => {
                    evidence_ptrs = split_pointer_list(value);
                }
                "retired_steps" => retired_step_ids = split_pointer_list(value),
                "completion_seq" => completion_seq = value.parse::<u64>().unwrap_or(0),
                "supersedes" => supersedes = split_pointer_list(value),
                "at" => completed_at = value.trim().to_owned(),
                _ => {}
            }
        }
        let (node_id, attempt) = node?;
        let summary = Self {
            workflow_id: workflow_id?,
            node_id,
            attempt,
            conclusion,
            evidence_ptrs,
            retired_step_ids,
            completion_seq,
            completed_at,
            supersedes,
        };
        summary.has_locator().then_some(summary)
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut bounded: String = text.chars().take(limit.saturating_sub(1)).collect();
    bounded.push('…');
    bounded
}

/// 解析逗号分隔的指针列表（空项丢弃）。
fn split_pointer_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|ptr| !ptr.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 消息是否是节点 summary。
pub fn is_node_summary(message: &Message) -> bool {
    NodeSummaryData::from_message(message).is_some()
}

/// 窗口开头的连续 summary 段长度（= summaries 区）。
pub fn summary_region_len(messages: &[Message]) -> usize {
    messages.iter().take_while(|m| is_node_summary(m)).count()
}

/// 本地合并 summaries 区最旧的 `excess` 条，返回替换后的完整消息序列。
///
/// - 只处理**窗口开头连续的 summary 段**，不跨段、不动当前节点段与尾部；
/// - 低于阈值返回 `None`（无需重建前缀，缓存不受影响）；
/// - 合并产物是一条 digest（携带全部被合并的节点指针），不做 LLM 压缩、不硬截断句子
///   以外的内容。
pub fn merge_oldest_summaries(messages: &[Message], keep: usize) -> Option<Vec<Message>> {
    let region_len = summary_region_len(messages);
    if region_len <= keep {
        return None;
    }
    let merge_count = region_len - keep;
    let merged: Vec<NodeSummaryData> = messages[..merge_count]
        .iter()
        .filter_map(NodeSummaryData::from_message)
        .collect();
    if merged.len() != merge_count {
        // 解析失败时宁可不合并，也不产生半截摘要。
        return None;
    }

    let nodes: Vec<String> = merged
        .iter()
        .map(|item| format!("{}#{}", item.node_id, item.attempt))
        .collect();
    let workflow_id = merged
        .first()
        .map(|item| item.workflow_id.clone())
        .unwrap_or_default();
    let mut evidence: Vec<String> = Vec::new();
    let mut retired_steps: Vec<String> = Vec::new();
    let mut supersedes: Vec<String> = Vec::new();
    let mut completion_seq = 0;
    for item in &merged {
        for ptr in &item.evidence_ptrs {
            if !evidence.contains(ptr) {
                evidence.push(ptr.clone());
            }
        }
        for step_id in &item.retired_step_ids {
            if !retired_steps.contains(step_id) {
                retired_steps.push(step_id.clone());
            }
        }
        for pointer in &item.supersedes {
            if !supersedes.contains(pointer) {
                supersedes.push(pointer.clone());
            }
        }
        completion_seq = completion_seq.max(item.completion_seq);
    }
    let mut body = format!(
        "workflow: {workflow_id}\nmerged: {}\nnodes: {}",
        merged.len(),
        nodes.join(", ")
    );
    let conclusions: Vec<String> = merged
        .iter()
        .map(|item| item.conclusion.trim().replace('\n', " "))
        .filter(|text| !text.is_empty())
        .collect();
    if !conclusions.is_empty() {
        body.push_str("\nconclusions: ");
        body.push_str(&conclusions.join("；"));
    }
    if !evidence.is_empty() {
        body.push_str("\nevidence: ");
        body.push_str(&evidence.join(", "));
    }
    if !retired_steps.is_empty() {
        body.push_str("\nretired_steps: ");
        body.push_str(&retired_steps.join(", "));
    }
    if completion_seq > 0 {
        body.push_str("\ncompletion_seq: ");
        body.push_str(&completion_seq.to_string());
    }
    if !supersedes.is_empty() {
        body.push_str("\nsupersedes: ");
        body.push_str(&supersedes.join(", "));
    }

    let at = messages
        .first()
        .and_then(|message| {
            message.content.iter().find_map(|block| match block {
                ContentBlock::Reminder { at, .. } => Some(at.clone()),
                _ => None,
            })
        })
        .unwrap_or_default();
    let digest = Message {
        role: Role::User,
        content: vec![ContentBlock::Reminder {
            kind: NODE_SUMMARY_DIGEST_KIND.to_owned(),
            version: 1,
            at,
            seq: 0,
            body,
        }],
        metadata: None,
    };

    let mut out = Vec::with_capacity(messages.len() - merge_count + 1);
    out.push(digest);
    out.extend(messages[merge_count..].iter().cloned());
    Some(out)
}

#[cfg(test)]
#[path = "node_summary_tests.rs"]
mod tests;
