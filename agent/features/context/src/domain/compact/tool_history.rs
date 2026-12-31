//! 已提交工具调用的有限历史。报错位不代表任务完成、授权或重试许可。
use super::constants::{TOOL_RECEIPT_LIMIT, TOOL_RECEIPT_NAME_BYTES, TOOL_RECEIPT_PREFIX};
use crate::domain::session::{CanonicalSession, CommittedRunStep, RunStepCursor};
use crate::domain::tool_receipt::{effective_call_id, ToolCallState};
use crate::domain::ToolOutcomeKindData;
use serde::{Deserialize, Serialize};
use share::message::{ContentBlock, Role};
use std::collections::VecDeque;

// 同一会话内 finalized 修订号标识 Step，后两项是 outcome 内的消息和块序号。
// 不复制外部调用 ID、参数、结果正文或日志路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
struct Position(u64, usize, usize);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    tool: String,
    call: Position,
    result: Option<Position>,
    is_error: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    synthetic: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct ToolHistory(VecDeque<Record>);

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= TOOL_RECEIPT_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:/".contains(&b))
}

fn body(line: &str) -> &str {
    let line = line.trim();
    line.strip_prefix("- ").unwrap_or(line).trim_start()
}

fn payload(line: &str) -> Option<&str> {
    body(line).strip_prefix(TOOL_RECEIPT_PREFIX)
}

pub(super) fn is_display_line(visible: &str, in_objective: bool) -> bool {
    let visible = super::constraint_history::strip_invisible_format_controls(visible);
    let Some((label, fields)) = visible.split_once([':', '：']) else {
        return false;
    };
    let label = label.split_whitespace().collect::<String>();
    if !label.eq_ignore_ascii_case("toolreceipt") && label != "工具回执" {
        return false;
    }
    // 单一目标可以引用回执字段。仅当整行都由工具名和状态字段组成时才清除，
    // 无需猜测用户提问的语言、标点或后续分句。其他分区拒绝夹带文字的展示行。
    if in_objective {
        return super::constants::TOOL_RECEIPT_LINE.is_match(fields);
    }
    let compact = fields
        .split_whitespace()
        .collect::<String>()
        .to_ascii_lowercase();
    [
        "call=",
        "is_error=",
        "[error]",
        "报错",
        "状态未知",
        "(ok)",
        "(error)",
        "(unknown)",
    ]
    .iter()
    .any(|marker| compact.contains(marker))
}

pub(super) fn is_record(line: &str) -> bool {
    payload(line).is_some()
}

impl Record {
    fn valid(&self) -> bool {
        valid_name(&self.tool)
            && self.call.0 > 0
            && (!self.synthetic || self.result.is_none())
            && self.result.is_some() == self.is_error.is_some()
            && self
                .result
                .is_none_or(|result| result.0 == self.call.0 && result > self.call)
    }
}

pub(super) fn historical_line(line: &str) -> String {
    let Some(record) = payload(line)
        .and_then(|text| serde_json::from_str::<Record>(text).ok())
        .filter(Record::valid)
    else {
        return "- Invalid tool receipt. Status unknown.".to_owned();
    };
    let Position(revision, message, block) = record.call;
    let (flag, status) = match record.is_error {
        Some(true) => ("true", "[ERROR] 报错 (error)"),
        Some(false) => ("false", "未报错 (ok)"),
        None => ("unknown", "状态未知 (unknown)"),
    };
    format!(
        "- {}{} {status} call={revision}.{message}.{block} is_error={flag}",
        super::constants::TOOL_RECEIPT_DISPLAY_PREFIX,
        record.tool
    )
}

impl ToolHistory {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn contains_step(&self, finalized_revision: u64) -> bool {
        self.0
            .iter()
            .any(|record| record.call.0 == finalized_revision)
    }

    pub(super) fn lines(&self) -> impl Iterator<Item = String> + '_ {
        self.0.iter().map(|record| {
            let data = serde_json::to_string(record).expect("serializable tool receipt");
            format!("- {TOOL_RECEIPT_PREFIX}{data}")
        })
    }

    // 窗口按步骤首次登记顺序排列，交错执行时修订号只标识步骤，不能据此重排。
    // 同一步必须连续，步内调用按消息和块的原始位置递增，每个位置只用一次。
    fn valid_positions(&self, revision: u64) -> bool {
        let mut previous: Option<Position> = None;
        let mut steps = std::collections::HashSet::new();
        let mut positions = std::collections::HashSet::new();
        self.0.iter().all(|record| {
            let call = record.call;
            let ordered = match previous.replace(call) {
                Some(last) if last.0 == call.0 => last < call,
                _ => steps.insert(call.0),
            };
            ordered
                && record.valid()
                && call.0 <= revision
                && positions.insert(call)
                && record.result.is_none_or(|result| positions.insert(result))
        })
    }

    // 旧档无独立字段，摘要里即使存在同名行也不予采信。冲突时整组失效，不能把旧调用当成最新调用。
    pub(crate) fn verify(self, summary: &mut String, revision: u64) -> Self {
        if self.is_empty() && !summary.contains(TOOL_RECEIPT_PREFIX) {
            return self;
        }
        let mut cursor = false;
        let lines = summary.lines().filter(|line| {
            if line.starts_with("## ") {
                cursor = *line == "## Resume Cursor";
            }
            cursor && is_record(line)
        });
        if self.0.len() <= TOOL_RECEIPT_LIMIT
            && self.valid_positions(revision)
            && lines.eq(self.lines())
        {
            return self;
        }
        *summary = summary
            .split_inclusive('\n')
            .filter(|line| {
                if line.starts_with("## ") {
                    cursor = line.trim_end() == "## Resume Cursor";
                }
                !cursor || !is_record(line)
            })
            .collect();
        Self::default()
    }

    /// 冷恢复只接受能从原步骤重新生成的回执。摘要与结构字段可能一起被改写。
    pub(crate) fn verify_sources(
        &mut self,
        summary: &mut String,
        sources: &crate::domain::session::SessionHistory,
    ) {
        if self.is_empty() {
            return;
        }
        let mut observed = Self::default();
        // 更早的步骤可能只为核验任务而读入。首条回执之后则必须完整重放，
        // 含未被检查点引用的步骤，且与冻结使用同一套配对和最近四条规则。
        let steps = sources.iter().flat_map(|run| &run.steps);
        for step in steps.skip_while(|step| {
            !step
                .outcome
                .as_ref()
                .is_some_and(|outcome| self.contains_step(outcome.committed_revision))
        }) {
            observed.observe(step);
        }
        if *self != observed {
            *self = Self::default().verify(summary, 0);
        }
    }

    /// 只遍历即将被摘要替代的可见步骤。游标不能越过尚可原位写入结果的工具步骤。
    pub(crate) fn freeze(session: &CanonicalSession, tail: &RunStepCursor) -> Option<Self> {
        let mut history = session
            .compact
            .as_ref()
            .map(|m| m.tool_history.clone())
            .unwrap_or_default();
        let start = session.compact.as_ref().and_then(|m| m.start_at.as_ref());
        let mut visible = session.compact.is_none();
        for run in session.run_slices.iter() {
            for step in &run.steps {
                let matches = |cursor: &RunStepCursor| {
                    cursor.run_id == run.run_id && cursor.step_id == step.step_id
                };
                visible |= start.is_some_and(matches);
                if !visible {
                    continue;
                }
                if matches(tail) {
                    return Some(history);
                }
                // 正常接纳的输入在首个工具登记前也可能原位收口。旧聊天段转换出的
                // 合成输入修订号为零，不对应仍可写入的运行步骤。
                if step.outcome.is_none()
                    && (!step.tool_receipts.is_empty()
                        || step
                            .accepted_input
                            .as_ref()
                            .is_some_and(|input| input.committed_revision > 0))
                {
                    return None;
                }
                history.observe(step);
            }
        }
        None
    }

    fn observe(&mut self, step: &CommittedRunStep) {
        let Some(outcome) = &step.outcome else {
            return;
        };
        if outcome.committed_revision == 0 {
            return;
        }
        let blocks = outcome
            .messages
            .iter()
            .enumerate()
            .flat_map(|(index, message)| {
                message
                    .content
                    .iter()
                    .enumerate()
                    .map(move |(block, content)| {
                        (
                            Position(outcome.committed_revision, index, block),
                            &message.role,
                            content,
                        )
                    })
            });
        // 先按来源选出本步的候选，再核对回执。合成调用只用空位提示未知，
        // 不挤掉真实调用，且筛选不改变账本中的原始调用序号。
        let mut recent = VecDeque::new();
        let mut ordinal = 0;
        for (call, role, content) in blocks.clone() {
            if let (Role::Assistant, ContentBlock::ToolUse { id, name, .. }) = (role, content) {
                let synthetic = !super::has_conversation_source(&outcome.messages[call.1]);
                recent.push_back((call, id, name, ordinal, synthetic));
                ordinal += 1;
                if recent.len() > TOOL_RECEIPT_LIMIT {
                    let discard = recent.iter().position(|entry| entry.4).unwrap_or(0);
                    recent.remove(discard);
                }
            }
        }
        for (call, id, name, ordinal, synthetic) in recent {
            let mut record = Record {
                tool: if valid_name(name) {
                    name.to_string()
                } else {
                    "unknown".into()
                },
                call,
                result: None,
                is_error: None,
                synthetic,
            };
            let mut matching = blocks
                .clone()
                .filter(|(_, _, b)| b.tool_use_id() == Some(id) || b.tool_result_id() == Some(id));
            if let (
                Some((first, _, _)),
                Some((
                    result,
                    Role::User,
                    ContentBlock::ToolResult {
                        is_error,
                        text,
                        content,
                        ..
                    },
                )),
                None,
            ) = (matching.next(), matching.next(), matching.next())
            {
                let placeholder = text
                    .as_deref()
                    .or_else(|| content.as_str())
                    .is_some_and(|text| text.starts_with("Running in the background ("));
                if first == call
                    && !synthetic
                    && super::has_conversation_source(&outcome.messages[result.1])
                    && !id.trim().is_empty()
                    && valid_name(name)
                    && !placeholder
                    && agrees_with_ledger(
                        &step.tool_receipts,
                        &outcome.receipts,
                        ordinal,
                        id,
                        name,
                        *is_error,
                    )
                {
                    record.result = Some(result);
                    record.is_error = Some(*is_error);
                }
            }
            self.0.push_back(record);
            if self.0.len() > TOOL_RECEIPT_LIMIT {
                let discard = self.0.iter().position(|entry| entry.synthetic).unwrap_or(0);
                self.0.remove(discard);
            }
        }
    }
}

// 步骤收口时没有终态的后台任务，即使之后已结束，也不能用迟到结果解释当时的占位符。
pub(super) fn agrees_with_ledger(
    runtime_receipts: &[crate::domain::ToolCallReceiptData],
    frozen_receipts: &[crate::domain::RunStepReceiptData],
    ordinal: usize,
    id: &str,
    name: &str,
    flag: bool,
) -> bool {
    // 两个坐标必须唯一指向同一次调用。检查整个步骤，包含已移出展示窗口的调用。
    let mut runtime = runtime_receipts
        .iter()
        .filter(|r| effective_call_id(&r.identity) == id || r.identity.call_index == ordinal);
    let mut frozen = frozen_receipts
        .iter()
        .filter(|r| r.call_id == id || r.index == ordinal);
    let receipt = runtime.next();
    let Some(terminal) = frozen.next() else {
        return runtime_receipts.is_empty() && frozen_receipts.is_empty();
    };
    if terminal.index != ordinal
        || terminal.call_id != id
        || runtime.next().is_some()
        || frozen.next().is_some()
        || receipt.is_some_and(|r| effective_call_id(&r.identity) != id)
    {
        return false;
    }
    if let Some(receipt) = receipt {
        let ToolCallState::Terminal(state) = &receipt.state else {
            return false;
        };
        if receipt.identity.tool_name != name
            || receipt.identity.call_index != terminal.index
            || state.outcome != terminal.outcome
        {
            return false;
        }
    } else if !runtime_receipts.is_empty() {
        return false;
    }
    match terminal.outcome {
        ToolOutcomeKindData::Success => !flag,
        ToolOutcomeKindData::Suspended | ToolOutcomeKindData::CancellationUnconfirmed => false,
        _ => flag,
    }
}
