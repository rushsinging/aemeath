//! 消息压缩 — 本地文本摘要和 LLM 摘要
//!
//! 提供 `compact_messages` 作为本地压缩入口，以及 LLM 压缩相关的
//! 请求构建 / 响应解析 / 摘要文本生成。

use super::constants::{
    COMPACT_PROMPT, COMPACT_PROVIDER_RETRY_LIMIT, COMPACT_REFRESH_PROMPT,
    FALLBACK_PREVIOUS_SUMMARY_CAP, FALLBACK_TEXT_BLOCK_MAX_BYTES, FALLBACK_TOOL_RESULT_MAX_BYTES,
    MAIN_USER_OBJECTIVE_MAX_CHARS, MAX_REDUCE_REFRESH_ROUNDS, MAX_TYPED_OUTPUT_REPAIR_ATTEMPTS,
    REFRESH_BUDGET_RATIO,
};
use crate::domain::compact::llm_error::CompactLlmError;
use crate::domain::compact::{
    sanitize_tool_pairs, CompactProgressFn, CompactStageData, CompactWorkData,
};
use crate::domain::CompactSummaryQuality;
use futures_util::StreamExt;
use share::message::{ContentBlock, Message, MessageSource, Role};
use share::string_idx::slice_head;
use tokio_util::sync::CancellationToken;

/// 将 recent_messages 中所有 ToolResult 文本替换为占位符。
/// recent tail 的工具结果内容已被 summary 涵盖，保留原始大块文本会浪费 context。
/// 保留 tool_use_id 和消息结构（保证 LLM 能继续工具调用链路）。
fn placeholder_tool_results(messages: &mut [Message]) {
    for msg in messages.iter_mut() {
        for block in msg.content.iter_mut() {
            if let ContentBlock::ToolResult {
                text: Some(text),
                tool_use_id,
                ..
            } = block
            {
                if !text.is_empty() {
                    *text = "[tool result omitted during compaction]".to_string();
                    log::debug!(
                        target: crate::LOG_TARGET,
                        "compact placeholder ToolResult {tool_use_id}",
                    );
                }
            }
        }
    }
}

/// Compact 进度回调 trait 的域定义见 `crate::domain::compact::CompactProgressFn`
/// （#1500 上移，adapter 层不再重复定义）。
/// 发出进度回调的辅助函数（`progress` 为 `None` 时 no-op）。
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

struct MapReduceCompactOutput {
    summary: String,
    degraded_chunks: usize,
    degradation_failure: Option<String>,
    locally_degraded_to_budget: bool,
    /// map/reduce/refresh 阶段的观测指标（#2132）；外层再补模型与总耗时。
    metrics: crate::domain::compact::CompactMetricsData,
}

impl MapReduceCompactOutput {
    fn quality(&self) -> CompactSummaryQuality {
        match &self.degradation_failure {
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
    /// 早期对话的结构化摘要（拼入 system_blocks）
    pub summary: String,
    /// 在过滤后的输入中切分，清理孤立工具消息后不得用尾部长度反推边界。
    pub(crate) split_point: usize,
    /// recent tail（从 split_point 到末尾的原始消息）
    pub recent_messages: Vec<Message>,
    /// 摘要来源与降级质量。
    pub quality: CompactSummaryQuality,
    /// 本次压缩的观测指标（#2132）。
    pub metrics: crate::domain::compact::CompactMetricsData,
}

/// 构建再压提示词（#1490）：硬预算 + 激进压缩指令。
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
        resume_context: wire.resume_cursor.context,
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
    cancel: &CancellationToken,
) -> Result<crate::domain::compact::ContinuationCheckpoint, CompactLlmError> {
    let prompt = build_refresh_prompt(checkpoint, budget);
    let refreshed = generate_and_validate_typed(
        binding,
        "refresh",
        vec![Message::user(prompt)],
        cancel,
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

/// 使用本地文本提取压缩消息（LLM 不可用时的回退方案）。
///
/// 调用方已经根据归一化的 Provider usage 或无 usage 时的完整估算完成决策；
/// 本函数只执行压缩。返回 `None` 仅表示消息太少，无法形成有效压缩窗口。
/// summary 不再注入 messages，走 system 通道。
pub fn compact_messages(messages: &[Message], tail: CompactTail<'_>) -> Option<CompactResult> {
    let total = messages.len();
    let window = compact_window_with_budget(messages, tail.step_boundaries, tail.token_cap)?;
    if total <= 4 {
        return None;
    }

    // summary 必须覆盖所有将从 active messages 移除的内容。
    // `head_protect` 只参与窗口边界计算；头部消息不进入 recent tail，
    // 因此也必须进入 summary，避免首条用户请求永久丢失。
    let early_messages = &messages[..window.split_point]; // allow unsafe_text_op: Vec slice
    let summary = build_summary_text(early_messages, None);

    // recent tail：split_point 到末尾的原始消息
    let mut recent = messages[window.split_point..].to_vec();
    sanitize_tool_pairs(&mut recent);
    // 截断 recent tail 中超阈值的 ToolResult，避免大输出导致 compact 后仍超 context 阈值。
    placeholder_tool_results(&mut recent);

    Some(CompactResult {
        summary,
        split_point: window.split_point,
        recent_messages: recent,
        quality: CompactSummaryQuality::LocalOnly,
        metrics: Default::default(),
    })
}

/// #1688：compact tail 保留的窗口预算输入。
///
/// `step_boundaries` 来自 canonical `visible_steps` 扁平化的各 Step 起始
/// 索引（升序）；`token_cap` 为 token 预算封顶（调用方按注入窗口比例
/// 推导，见 `token_budget::compact_tail_token_cap`）。
#[derive(Debug, Clone, Copy)]
pub struct CompactTail<'a> {
    pub step_boundaries: &'a [usize],
    pub token_cap: usize,
}

impl<'a> CompactTail<'a> {
    /// 生产构造：Step 边界 + 注入窗口推导的 token 封顶。
    pub fn from_context(step_boundaries: &'a [usize], context_size: usize) -> Self {
        Self {
            step_boundaries,
            token_cap: crate::domain::token_budget::compact_tail_token_cap(context_size),
        }
    }

    /// 测试/无边界退化：等价旧条数语义（无边界对齐、无预算收缩）。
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
    // recent tail 保留尾部 10%（至少 4 条保证工具调用连续性）。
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

/// #1688：带 token 预算封顶的 compact 窗口（软阶段对齐 Step 边界）。
///
/// 语义（用户约束的确定性落地）：
/// 1. **条数候选不变**：起点仍取尾部 10%（≥4 条），预算路径 NEVER 保留
///    多于条数候选——封顶只收紧不放大。
/// 2. **软阶段优先对齐**：起点先对齐到 `≥ 条数候选起点` 的最近 Step 边界
///    （边界来自 canonical `visible_steps` 扁平化索引，非 role/位置推断），
///    保留完整 Step 集合；预算内宁少勿切。
/// 3. **token 封顶收缩**：tail 估算 token 超过 `token_cap × 1.1`（软上限，
///    为边界/配对完整性留余量）时向内收缩——先跳下一个 Step 边界，无边界
///    可跳则逐条收缩到 ≤ 软上限的最大起点。
/// 4. **配对保护**：收缩后起点若落在 ToolResult 上（其 ToolUse 已被切走），
///    起点后移过该孤儿消息——整对进 summary，NEVER 让 Provider 收到无
///    ToolUse 的 tool_result。
/// 5. **下限妥协**：收缩不越过 `total - 4`（至少 4 条保证工具调用连续性）；
///    软上限允许为该下限轻微超出。
///
/// `step_boundaries` 为空时退化为「条数候选 + token 封顶逐条收缩」。
pub fn compact_window_with_budget(
    messages: &[share::message::Message],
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

    // 起点：条数候选；存在 ≥ 该起点的 Step 边界时对齐（保留只减不增）。
    let mut split_point = base.split_point;
    if let Some(&boundary) = step_boundaries
        .iter()
        .filter(|&&boundary| boundary >= split_point && boundary < total)
        .min()
    {
        split_point = boundary;
    }

    // token 封顶收缩：先跳边界，再逐条，保底 total - 4。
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

    // 配对保护：起点是孤儿 ToolResult（配对 ToolUse 已在 early 侧）时后移。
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

pub fn messages_selected_for_precompact_memory(messages: &[Message]) -> Vec<Message> {
    compact_window(messages.len())
        .map(|window| messages[..window.split_point].to_vec()) // allow unsafe_text_op: Vec slice
        .unwrap_or_default()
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
    for msg in early_messages {
        let role = match msg.role {
            Role::User => "User",
            Role::Assistant => "Assistant",
        };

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
                    let truncated = if content_str.len() > 1000 {
                        format!("{}...", slice_head(&content_str, 1000))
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
                 The previous checkpoint is authoritative for durable constraints and history. \
                 Merge it with newer history, but keep dynamic state under Required Revalidation \
                 and replace its Resume Cursor when newer user input supersedes it.\n\n"
            )
        })
        .unwrap_or_default();
    let prompt = format!(
        "{COMPACT_PROMPT}\n{previous_summary}<conversation_history>\n{conversation_text}</conversation_history>\n\nExtract the typed fact batch now.",
    );

    vec![Message::user(prompt)]
}

/// 从早期消息构建本地文本摘要（回退方案，无 LLM 调用）。
pub fn build_summary_text(messages: &[Message], previous_summary: Option<&str>) -> String {
    let mut user_requests = Vec::new();
    let mut assistant_reports = Vec::new();
    let mut tool_result_facts = Vec::new();
    let mut working_set = Vec::new();
    let mut last_text: Option<(Role, String)> = None;

    for msg in messages {
        let raw_text = msg.text_content();
        // 本地降级摘要与 LLM 摘要吸收同一批语义：LLM 视图为真实用户输入渲染
        // 的时间前缀属渲染层噪声，进入摘要前按 role 剥离（幂等）。
        let text = if msg.role == Role::User {
            crate::domain::user_input_timestamp::strip_user_input_timestamp_prefix(&raw_text)
        } else {
            raw_text.as_str()
        };
        if !text.is_empty() {
            let truncated = if text.len() > FALLBACK_TEXT_BLOCK_MAX_BYTES {
                format!("{}...", slice_head(text, FALLBACK_TEXT_BLOCK_MAX_BYTES))
            } else {
                text.to_owned()
            };
            last_text = Some((msg.role.clone(), truncated.clone()));
            match msg.role {
                Role::User => user_requests.push(format!("- {truncated}")),
                Role::Assistant => {
                    let label = if indicates_completion(&truncated) {
                        "Assistant-reported completion (unverified)"
                    } else {
                        "Unverified assistant report"
                    };
                    assistant_reports.push(format!("- {label}: {truncated}"));
                    if indicates_working_set(&truncated) {
                        working_set.push(format!("- {truncated}"));
                    }
                }
            }
        }

        for block in &msg.content {
            if let ContentBlock::ToolResult {
                content,
                text,
                is_error,
                ..
            } = block
            {
                let result_text = text.clone().unwrap_or_else(|| match content {
                    serde_json::Value::String(value) => value.clone(),
                    other => other.to_string(),
                });
                if !result_text.trim().is_empty() {
                    let result_text = if result_text.len() > FALLBACK_TOOL_RESULT_MAX_BYTES {
                        format!(
                            "{}...",
                            slice_head(&result_text, FALLBACK_TOOL_RESULT_MAX_BYTES)
                        )
                    } else {
                        result_text
                    };
                    if *is_error {
                        assistant_reports.push(format!("- Tool result error: {result_text}"));
                    } else {
                        tool_result_facts.push(format!("- {result_text}"));
                    }
                }
            }
        }
    }

    // 按消息保留用户要求。不能按最后一行拆分多行目标，也不能把历史授权当作新指令。
    let current_objective = user_requests.pop().unwrap_or_else(|| {
        "- Unknown: no user text was available in the fallback input.".to_string()
    });
    // 同一批可能含数百条输入。按原顺序放在助手报告前，超限时先移除报告，
    // 避免整批占满受保护区导致降级摘要连首条用户请求也无法保留。
    let earlier_requests = user_requests.into_iter().map(|request| {
        let prior = request.trim_start_matches("- ").replace(['\r', '\n'], " ");
        format!("- Prior request (check applicable limits, grants no authority): {prior}")
    });
    let reported_context = assistant_reports;
    let work_completed = if reported_context.is_empty() {
        "- No completed work could be established from the fallback input.".to_string()
    } else {
        reported_context.join("\n")
    };
    let previous_checkpoint = previous_summary
        .filter(|summary| !summary.trim().is_empty())
        .map(|summary| {
            crate::domain::compact::CanonicalCompactSummary::decode(summary)
                .map(crate::domain::compact::CanonicalCompactSummary::into_checkpoint)
                .unwrap_or_else(|_| {
                    let (checkpoint_text, _) =
                        crate::domain::compact::split_checkpoint_and_task_state(summary);
                    crate::domain::compact::ContinuationCheckpoint::from_legacy_summary(
                        checkpoint_text,
                    )
                })
                .normalize_to_budget(FALLBACK_PREVIOUS_SUMMARY_CAP / 4)
                .unwrap_or_else(|_| {
                    crate::domain::compact::ContinuationCheckpoint::from_legacy_summary(
                        "## User Requests\n- Revalidate the previous compact checkpoint.\n\n## Next Action\n- Revalidate prior constraints and current objective.\n\n## Continuation Status\nWaiting for User — protected checkpoint content exceeded its budget.",
                    )
                })
                .render()
        });
    let (next_action, continuation_status) = fallback_continuation(last_text.as_ref());
    let current_checkpoint = crate::domain::compact::ContinuationCheckpoint::from_sections(
        crate::domain::compact::CheckpointSections {
            immutable_constraints: Vec::new(),
            current_objective: vec![current_objective],
            committed_facts: if tool_result_facts.is_empty() {
                vec!["- No completed work could be established from the fallback input."
                    .to_string()]
            } else {
                tool_result_facts
            },
            uncommitted_working_set: working_set,
            open_decisions_and_risks: std::iter::once(
                "- Local text-compaction path used; all reports and instruction scopes below are unverified."
                    .to_string(),
            )
            .chain(earlier_requests)
            .chain(work_completed.lines().map(str::to_string))
            .collect(),
            resume_cursor_lines: vec![
                "- Prohibited: do not claim completion, commit, push, merge, or close without evidence and authority."
                    .to_string(),
            ],
            next_action,
            required_revalidation: vec![
                "- Revalidate Git, GitHub, CI, worktree, test, and task current state before mutation."
                    .to_string(),
            ],
            committed_decisions: Vec::new(),
            archived_milestones: vec![
                "- No stable milestone references established by fallback.".to_string(),
            ],
            status: continuation_status.0,
            status_reason: Some(continuation_status.1),
        },
    )
    .expect("fallback checkpoint typed fields must be valid");
    let checkpoint = previous_checkpoint.map_or(current_checkpoint.clone(), |previous| {
        crate::domain::compact::ContinuationCheckpoint::parse(&previous)
            .expect("normalized previous checkpoint must parse")
            .merge_fallback_update(current_checkpoint)
    });
    checkpoint
        .normalize_to_budget(FALLBACK_PREVIOUS_SUMMARY_CAP / 4)
        .unwrap_or_else(|_| {
            crate::domain::compact::ContinuationCheckpoint::from_legacy_summary(
                "## User Requests\n- Revalidate the compact fallback.\n\n## Next Action\n- Revalidate the compact fallback.\n\n## Continuation Status\nWaiting for User — fallback checkpoint exceeded its budget.",
            )
        })
        .render()
}

fn indicates_working_set(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "已修改",
        "修改了",
        "正在",
        "尚未",
        "未提交",
        "待提交",
        "in progress",
        "modified",
        "uncommitted",
        "not yet",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn indicates_waiting_for_user(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "等待你",
        "等你确认",
        "需要你确认",
        "等待用户",
        "waiting for user",
        "waiting for your",
        "awaiting approval",
        "need your approval",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn indicates_completion(text: &str) -> bool {
    let lower = text.to_lowercase();
    if [
        "not completed",
        "not finished",
        "not merged",
        "未完成",
        "尚未完成",
        "没有完成",
        "未合入",
        "没有合入",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return false;
    }
    [
        "已完成",
        "已经完成",
        "完成并通过",
        "已合入",
        "completed",
        "finished",
        "merged",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn fallback_continuation(
    last_text: Option<&(Role, String)>,
) -> (String, (crate::domain::compact::ContinuationStatus, String)) {
    match last_text {
        Some((Role::User, text)) => (
            format!("Follow the latest user request exactly: {text}"),
            (
                crate::domain::compact::ContinuationStatus::Continue,
                "the latest compacted message is an unresolved user request.".to_string(),
            ),
        ),
        Some((Role::Assistant, text)) if indicates_waiting_for_user(text) => (
            format!("Wait for the user input or approval reported here: {text}"),
            (
                crate::domain::compact::ContinuationStatus::WaitingForUser,
                "the assistant explicitly reported that user input or approval is required."
                    .to_string(),
            ),
        ),
        Some((Role::Assistant, text)) if indicates_completion(text) => (
            format!("Wait for the user to confirm completion or request follow-up; reported state: {text}"),
            (
                crate::domain::compact::ContinuationStatus::WaitingForUser,
                "the assistant reported completion, but deterministic fallback cannot verify delivery or whether follow-up remains."
                    .to_string(),
            ),
        ),
        Some((Role::Assistant, text)) => (
            format!("Wait for a new user instruction; last assistant report: {text}"),
            (
                crate::domain::compact::ContinuationStatus::WaitingForUser,
                "no unambiguous pending user action can be established from the fallback input."
                    .to_string(),
            ),
        ),
        None => (
            "Wait for a new user instruction because no actionable text was available.".to_string(),
            (
                crate::domain::compact::ContinuationStatus::WaitingForUser,
                "deterministic fallback found no actionable user or assistant text.".to_string(),
            ),
        ),
    }
}

/// 使用 LLM 进行语义化压缩（对早期消息生成结构化摘要）。
///
/// 如果 LLM 调用失败，回退到本地 `build_summary_text`。
/// 返回 `Some(CompactResult)` 表示发生了压缩；`None` 表示无需压缩。
/// summary 走 system 通道，不注入 messages。
pub async fn compact_messages_with_llm(
    messages: &[Message],
    previous_summary: Option<&str>,
    context_size: usize,
    binding: Option<&crate::domain::CompactLlmBinding>,
    progress: Option<&dyn CompactProgressFn>,
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    cancel: &CancellationToken,
    tail: CompactTail<'_>,
) -> Option<CompactResult> {
    // summary 预算归注入窗口；Map 分块归 compact 调用模型窗口（若不同）。
    let budgets = match binding {
        Some(binding) => crate::domain::compact::CompactBudgetSources::resolve(
            context_size,
            binding.compact_context_window,
        ),
        None => crate::domain::compact::CompactBudgetSources::same(context_size),
    };
    // should_compact 判定已在调用方（状态机 needs_compaction）完成。
    // 进入此函数即直接执行 compact 管线，不再二次检查。
    let total = messages.len();
    if total <= 4 {
        return None;
    }

    emit_progress(progress, CompactStageData::Preparing);

    let window = compact_window_with_budget(messages, tail.step_boundaries, tail.token_cap)?;

    // 与 recent tail 互补：所有不再保留的消息都必须参与 summary。
    let early_messages = &messages[..window.split_point]; // allow unsafe_text_op: Vec slice

    // 尝试 LLM 摘要，失败则回退到本地
    let started = std::time::Instant::now();
    let early_tokens = crate::domain::token_budget::estimate_messages_tokens(early_messages);
    let previous_len = previous_summary.map(str::len).unwrap_or(0);
    // 压缩耗时与模型强相关：把本次实际调用目标写进开始/完成日志，便于按模型对账。
    let model_label = binding
        .map(|binding| format!("{}/{}", binding.model.provider, binding.model.model))
        .unwrap_or_else(|| "local".to_string());
    let compact_window = binding
        .and_then(|binding| binding.compact_context_window)
        .map_or_else(|| "-".to_string(), |window| window.to_string());
    let max_output_tokens = binding.map_or_else(
        || "-".to_string(),
        |binding| binding.max_output_tokens.to_string(),
    );
    log::info!(
        target: crate::LOG_TARGET,
        "[compact] 开始：messages={total} early={} early_tokens={early_tokens} previous_summary={previous_len} chars mode={} model={model_label} compact_window={compact_window} max_output={max_output_tokens}",
        early_messages.len(),
        if binding.is_some() { "llm" } else { "local" },
    );
    let (summary, quality, stage_metrics) = match binding {
        Some(binding) => {
            let result: Result<
                (
                    String,
                    CompactSummaryQuality,
                    crate::domain::compact::CompactMetricsData,
                ),
                CompactLlmError,
            > = if early_tokens > budgets.chunk_target_tokens() {
                compact_messages_map_reduce(
                    binding,
                    early_messages,
                    previous_summary,
                    progress,
                    budgets,
                    task_snapshot,
                    cancel,
                )
                .await
                .map(|output| {
                    let quality = output.quality();
                    (output.summary, quality, output.metrics)
                })
            } else {
                emit_progress(progress, CompactStageData::Generating);
                llm_compact(
                    binding,
                    early_messages,
                    previous_summary,
                    budgets,
                    task_snapshot,
                    cancel,
                )
                .await
                .map(|summary| {
                    (
                        summary,
                        CompactSummaryQuality::Llm,
                        crate::domain::compact::CompactMetricsData::default(),
                    )
                })
            };
            match result {
                Ok(result) => result,
                Err(error) if matches!(&error, CompactLlmError::Provider(prov) if prov.is_cancelled()) =>
                {
                    log::debug!(
                        target: crate::LOG_TARGET,
                        "[compact] LLM 摘要取消，不提交本地 fallback：{error}",
                    );
                    return None;
                }
                Err(error) => {
                    log::warn!(
                        target: crate::LOG_TARGET,
                        "[compact] LLM 摘要失败，回退本地路径：{error}",
                    );
                    (
                        build_summary_text(early_messages, previous_summary),
                        CompactSummaryQuality::LocalFallback(error.kind_label().to_string()),
                        crate::domain::compact::CompactMetricsData::default(),
                    )
                }
            }
        }
        None => (
            build_summary_text(early_messages, previous_summary),
            CompactSummaryQuality::LocalOnly,
            crate::domain::compact::CompactMetricsData::default(),
        ),
    };

    let mut metrics = stage_metrics;
    metrics.model =
        binding.map(|binding| format!("{}/{}", binding.model.provider, binding.model.model));
    metrics.max_output_tokens = binding.map(|binding| binding.max_output_tokens);
    metrics.total_messages = total;
    metrics.early_messages = early_messages.len();
    metrics.early_tokens = early_tokens;
    metrics.total_ms = started.elapsed().as_millis() as u64;

    emit_progress(progress, CompactStageData::Finalizing);

    // recent tail：split_point 到末尾的原始消息
    let mut recent = messages[window.split_point..].to_vec();
    sanitize_tool_pairs(&mut recent);
    // 截断 recent tail 中超阈值的 ToolResult，避免大输出导致 compact 后仍超 context 阈值。
    placeholder_tool_results(&mut recent);

    log::info!(
        target: crate::LOG_TARGET,
        "[compact] 完成：summary={} chars recent_messages={} quality={quality:?} model={model_label} elapsed_ms={}",
        summary.len(),
        recent.len(),
        started.elapsed().as_millis(),
    );

    Some(CompactResult {
        summary,
        split_point: window.split_point,
        recent_messages: recent,
        quality,
        metrics,
    })
}

/// 底层 LLM 调用：通过 `CompactGenerator` 发送 request 消息列表并收集非空文本。
async fn llm_generate(
    binding: &crate::domain::CompactLlmBinding,
    request: Vec<Message>,
    cancel: &CancellationToken,
) -> Result<provider::LlmTextOutputData, CompactLlmError> {
    // retryable 错误（限流/上游抖动）指数退避重试；非 retryable 直接上抛，
    // 由块级降级负责兜底（#2133）。
    let mut attempt = 0u32;
    let output = loop {
        attempt += 1;
        let started = std::time::Instant::now();
        let request_messages = request.len();
        let request_tokens = crate::domain::token_budget::estimate_messages_tokens(&request);
        let mut wire_request = compact_invoke_request(
            &binding.model.model,
            request.clone(),
            binding.max_output_tokens,
            binding.reasoning,
        );
        // 取消真相源单通道（#2146）：端口无独立取消参数。
        wire_request.cancellation = cancel.clone();
        let result = binding
            .invoker
            .invoke_text(&binding.model, &wire_request)
            .await;
        // 单次 LLM 调用耗时按模型记录（#2132）：区分「块数多」与「模型慢」。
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
        match result {
            Ok(output) => break output,
            Err(error) if error.retryable && attempt <= COMPACT_PROVIDER_RETRY_LIMIT => {
                let delay = error
                    .retry_after
                    .unwrap_or_else(|| std::time::Duration::from_millis(500 * u64::from(attempt)));
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[compact] llm 调用可重试失败 attempt={attempt}/{} delay_ms={} error={error}",
                    COMPACT_PROVIDER_RETRY_LIMIT,
                    delay.as_millis(),
                );
                tokio::time::sleep(delay).await;
            }
            Err(error) => return Err(CompactLlmError::Provider(error)),
        }
    };
    // token 用量（#2133）：成本可见——开思考的代价经 usage 统计，而不是关思考。
    if let Some(usage) = output.token_usage.as_ref() {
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
        return Err(CompactLlmError::InvalidSummary(format!(
                "LLM 返回了空的 compact 结构化响应：completion_reason={} text_deltas={} non_text_deltas={} completed={}",
                output.completion_reason.as_deref().unwrap_or("unknown"),
                output.text_delta_count,
                output.non_text_delta_count,
                output.stream_completed,
            ),
        ));
    }
    Ok(output)
}

fn build_empty_output_retry_request(mut request: Vec<Message>) -> Vec<Message> {
    request.push(Message::user(
        "The previous attempt returned no text. Re-read the same original history above and return exactly one valid typed compact JSON object. Do not return Markdown, prose, reasoning, or an empty response.",
    ));
    request
}

async fn llm_generate_with_empty_retry(
    binding: &crate::domain::CompactLlmBinding,
    stage: &str,
    request: Vec<Message>,
    cancel: &CancellationToken,
) -> Result<provider::LlmTextOutputData, CompactLlmError> {
    match llm_generate(binding, request.clone(), cancel).await {
        Ok(output) => Ok(output),
        Err(CompactLlmError::InvalidSummary(_)) => {
            if cancel.is_cancelled() {
                return Err(CompactLlmError::Provider(
                    provider::ProviderError::cancelled(),
                ));
            }
            log::debug!(
                target: crate::LOG_TARGET,
                "[compact] stage={stage} attempt=1 failure=invalid_summary action=retry_original_request input_messages={}",
                request.len(),
            );
            let retry_result =
                llm_generate(binding, build_empty_output_retry_request(request), cancel).await;
            if let Err(retry_error) = &retry_result {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[compact] stage={stage} attempt=2 failure={:?} action=retry_exhausted",
                    retry_error.kind_label(),
                );
            }
            retry_result
        }
        Err(error) => Err(error),
    }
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
        CompactLlmError::InvalidSummary(format!("{stage} compact JSON 无效：{error}"))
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
    cancel: &CancellationToken,
    validate: Validate,
) -> Result<Decoded, CompactLlmError>
where
    Validate: Fn(&str) -> Result<Decoded, CompactLlmError>,
{
    let mut response = llm_generate_with_empty_retry(binding, stage, request, cancel)
        .await?
        .text;
    let mut validation_error = match validate(&response) {
        Ok(decoded) => return Ok(decoded),
        Err(error) => error,
    };

    for repair_attempt in 1..=MAX_TYPED_OUTPUT_REPAIR_ATTEMPTS {
        if cancel.is_cancelled() {
            return Err(CompactLlmError::Provider(
                provider::ProviderError::cancelled(),
            ));
        }
        log::warn!(
            target: crate::LOG_TARGET,
            "[compact] {stage} typed 输出无效，发起格式修复 attempt={repair_attempt}: {}",
            validation_error,
        );
        let repair_request = build_typed_output_repair_request(stage, &response, &validation_error);
        let repair_started = std::time::Instant::now();
        response = llm_generate(binding, repair_request, cancel).await?.text;
        let repair_elapsed_ms = repair_started.elapsed().as_millis();
        match validate(&response) {
            Ok(decoded) => {
                log::info!(
                    target: crate::LOG_TARGET,
                    "[compact] {stage} typed 修复成功：attempts={repair_attempt} repair_ms={repair_elapsed_ms} model={}/{}",
                    binding.model.provider,
                    binding.model.model,
                );
                return Ok(decoded);
            }
            Err(error) => {
                log::info!(
                    target: crate::LOG_TARGET,
                    "[compact] {stage} typed 修复未通过：attempts={repair_attempt} repair_ms={repair_elapsed_ms} model={}/{}",
                    binding.model.provider,
                    binding.model.model,
                );
                validation_error = error
            }
        }
    }

    Err(validation_error)
}

async fn generate_and_decode_typed<Decoded: serde::de::DeserializeOwned>(
    binding: &crate::domain::CompactLlmBinding,
    stage: &str,
    request: Vec<Message>,
    cancel: &CancellationToken,
) -> Result<Decoded, CompactLlmError> {
    generate_and_validate_typed(binding, stage, request, cancel, |response| {
        decode_typed_json(stage, response)
    })
    .await
}

async fn llm_extract_facts(
    binding: &crate::domain::CompactLlmBinding,
    early_messages: &[Message],
    previous_summary: Option<&str>,
    budgets: crate::domain::compact::CompactBudgetSources,
    cancel: &CancellationToken,
) -> Result<crate::domain::compact::CompactFactBatch, CompactLlmError> {
    let request = build_compact_request(
        early_messages,
        previous_summary,
        budgets.previous_summary_budget(),
    );
    generate_and_decode_typed(binding, "map", request, cancel).await
}

async fn llm_extract_facts_or_local_fallback(
    binding: &crate::domain::CompactLlmBinding,
    chunk_index: usize,
    total_chunks: usize,
    messages: &[Message],
    previous_summary: Option<&str>,
    budgets: crate::domain::compact::CompactBudgetSources,
    cancel: &CancellationToken,
) -> Result<(crate::domain::compact::CompactFactBatch, Option<String>), CompactLlmError> {
    match llm_extract_facts(binding, messages, previous_summary, budgets, cancel).await {
        Ok(facts) => {
            log::debug!(
                target: crate::LOG_TARGET,
                "[compact] stage=map chunk={}/{} attempt=1 outcome=success input_messages={} input_tokens={} facts={}",
                chunk_index + 1,
                total_chunks,
                messages.len(),
                crate::domain::token_budget::estimate_messages_tokens(messages),
                facts.facts().len(),
            );
            Ok((facts, None))
        }
        Err(error @ CompactLlmError::InvalidSummary(_)) => {
            log::warn!(
                target: crate::LOG_TARGET,
                "[compact] stage=map chunk={}/{} outcome=local_chunk_fallback failure={:?} detail={:?} input_messages={} input_tokens={}",
                chunk_index + 1,
                total_chunks,
                error.kind_label(),
                compact_failure_detail(&error),
                messages.len(),
                crate::domain::token_budget::estimate_messages_tokens(messages),
            );
            Ok((
                local_chunk_fallback_fact_batch(messages)?,
                Some(error.kind_label().to_string()),
            ))
        }
        Err(error) => Err(error),
    }
}

/// 降级原因详情（诊断用）：完整错误文本，按字符截断到 400 字符。
///
/// 只记 `kind_label` 会把 `ProviderError` 的内部原因（HTTP 状态、请求校验
/// 失败文案、取消等）整条丢掉，事后无法定位降级根因。此处截断后随日志输出；
/// 质量载荷里的 `failure` 标签保持简短不变（用户可见语义不扩散）。
fn compact_failure_detail(error: &CompactLlmError) -> String {
    const DETAIL_MAX_CHARS: usize = 400;
    let text = error.to_string();
    if text.chars().count() <= DETAIL_MAX_CHARS {
        return text;
    }
    let truncated: String = text.chars().take(DETAIL_MAX_CHARS).collect();
    format!("{truncated}…")
}

/// 单 chunk 的本地降级：按文本摘要折叠该 chunk 的消息为 fact 批次。
///
/// 降级只影响当前 chunk；调用方 MUST NOT 因单个 chunk 降级而放弃其他 chunk
/// 的 LLM 提取成果，否则一次局部失败会把整轮 compact 退化为全量文本降级。
fn local_chunk_fallback_fact_batch(
    messages: &[Message],
) -> Result<crate::domain::compact::CompactFactBatch, CompactLlmError> {
    let fallback = build_summary_text(messages, None);
    crate::domain::compact::ContinuationCheckpoint::parse(&fallback)
        .map(checkpoint_to_fact_batch)
        .map_err(|parse_error| {
            CompactLlmError::InvalidSummary(format!("local chunk fallback 无法解析：{parse_error}"))
        })
}

/// 将上一份 checkpoint 确定性回填为 fact 批次（compact 级联通道）。
///
/// 回填事实标记为 [`CompactFactSource::Checkpoint`]：其原始权威性已在更早
/// 一轮归并时确认，reduce 侧必须按对应 kind 的权威来源等价保留，否则每轮
/// compact 都会把已确立事实降级——约束落进 scope unverified、已提交事实被标
/// unverified、objective 与 resume cursor 被静默丢弃。
fn log_fact_consolidation(stats: &crate::domain::compact::ConsolidationStats) {
    log::info!(
        target: crate::LOG_TARGET,
        "[compact] fact consolidation input={} output={} ephemeral={} collapsed={} conflicts={}",
        stats.input,
        stats.output,
        stats.dropped_ephemeral,
        stats.collapsed_by_identity,
        stats.conflicts,
    );
}

fn checkpoint_to_fact_batch(
    checkpoint: crate::domain::compact::ContinuationCheckpoint,
) -> crate::domain::compact::CompactFactBatch {
    use crate::domain::compact::{
        CompactFact, CompactFactKind, CompactFactSource, ConstraintAction, ConstraintLifecycle,
        ConstraintMetadata, ConstraintScope,
    };

    let wire = checkpoint.to_wire();
    let mut sequence = 0u64;
    let mut facts = Vec::new();
    let mut push_fact = |kind, text: String, constraint: Option<ConstraintMetadata>| {
        sequence += 1;
        if let Ok(fact) = CompactFact::new(
            sequence,
            CompactFactSource::Checkpoint,
            kind,
            text,
            constraint,
        ) {
            facts.push(fact);
        }
    };

    // checkpoint 只保留约束文本，原始 metadata 已不可考；回填时按「会话级
    // 持久限制」重建 scope/lifecycle（它们决定该条能否回到 Immutable
    // Constraints 区），action 取 restrict，不改变其授权方向。
    let session_persistent_restriction = ConstraintMetadata::new(
        ConstraintScope::Session,
        ConstraintLifecycle::Persistent,
        ConstraintAction::Restrict,
    );
    for text in wire
        .immutable_constraints
        .iter()
        .chain(wire.resume_cursor.prohibited_actions.iter())
    {
        push_fact(
            CompactFactKind::Constraint,
            text.clone(),
            Some(session_persistent_restriction.clone()),
        );
    }

    push_fact(CompactFactKind::Objective, wire.current_objective, None);
    for text in wire.committed_facts {
        push_fact(CompactFactKind::CommittedFact, text, None);
    }
    // 已决策项跨 compact 级联：标 Checkpoint 来源，reduce 侧等价保留。
    for text in wire.committed_decisions {
        push_fact(CompactFactKind::Decision, text, None);
    }
    for text in wire.uncommitted_working_set {
        push_fact(CompactFactKind::WorkingSet, text, None);
    }
    for text in wire.open_decisions_and_risks {
        push_fact(CompactFactKind::Risk, text, None);
    }
    push_fact(
        CompactFactKind::ResumeCandidate,
        wire.resume_cursor.next_action,
        None,
    );
    for text in wire.required_revalidation {
        push_fact(CompactFactKind::Revalidation, text, None);
    }
    for text in wire.archived_milestones {
        push_fact(CompactFactKind::Milestone, text, None);
    }
    crate::domain::compact::CompactFactBatch::new(facts)
}

/// 提取最后一条**真实主用户**请求文本，用于 compact 目标兜底。
///
/// 只接受 `Role::User` 且来源为真实用户（排除 system-generated、hook、
/// skill request 等非主用户文本）的非空内容；返回值按单行上限截断。
pub(crate) fn latest_main_user_request(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .rev()
        .filter(|message| message.role == Role::User)
        .filter(|message| {
            message
                .metadata
                .as_ref()
                .map(|metadata| metadata.source)
                .unwrap_or(MessageSource::User)
                == MessageSource::User
        })
        .map(Message::text_content)
        .map(|text| text.trim().to_string())
        .find(|text| !text.is_empty())
        .map(|text| slice_head(&text, MAIN_USER_OBJECTIVE_MAX_CHARS).to_string())
}

/// 归并 typed facts：facts 缺少 main-user objective 时用主用户消息兜底。
///
/// LLM 的 map 阶段可能把目标降级为其它 `kind`，或格式修复后丢失目标语义
/// （见 #1623）。兜底保证 checkpoint 的 `Current Objective` 始终可续接；
/// 兜底触发时记录 warn，便于统计 LLM 分类失败率（不记录正文）。
fn reduce_facts_with_objective_fallback(
    facts: crate::domain::compact::CompactFactBatch,
    messages: &[Message],
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
) -> Result<crate::domain::compact::ContinuationCheckpoint, crate::domain::compact::CheckpointError>
{
    let facts_have_main_user_objective = facts.facts().iter().any(|fact| {
        fact.kind() == crate::domain::compact::CompactFactKind::Objective
            && fact.source() == crate::domain::compact::CompactFactSource::MainUser
    });
    let objective_fallback = latest_main_user_request(messages);
    if !facts_have_main_user_objective {
        match objective_fallback.as_deref() {
            Some(objective) => log::warn!(
                target: crate::LOG_TARGET,
                "[compact] facts 缺少 main-user objective，使用最后一条主用户请求兜底：{} chars",
                objective.chars().count(),
            ),
            None => log::warn!(
                target: crate::LOG_TARGET,
                "[compact] facts 缺少 main-user objective，且消息中没有可用的主用户请求"
            ),
        }
    }
    crate::domain::compact::reduce_compact_facts_with_objective_fallback(
        facts,
        task_snapshot,
        objective_fallback.as_deref(),
    )
}

/// 调用 LLM 对 early_messages 提取 typed facts，再由本地 reducer 生成 checkpoint。
async fn llm_compact(
    binding: &crate::domain::CompactLlmBinding,
    early_messages: &[Message],
    previous_summary: Option<&str>,
    budgets: crate::domain::compact::CompactBudgetSources,
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    cancel: &CancellationToken,
) -> Result<String, CompactLlmError> {
    let facts =
        llm_extract_facts(binding, early_messages, previous_summary, budgets, cancel).await?;
    let checkpoint = reduce_facts_with_objective_fallback(facts, early_messages, task_snapshot)
        .map_err(|error| {
            CompactLlmError::InvalidSummary(format!("map compact facts 无法归并：{error}"))
        })?;
    checkpoint
        .normalize_to_budget(budgets.summary_budget())
        .map(|checkpoint| checkpoint.render())
        .map_err(|error| {
            CompactLlmError::InvalidSummary(format!("map compact checkpoint 无法收敛：{error}"))
        })
}

/// 将消息列表按 token 预算分块（不拆分单条消息）。
fn split_messages_into_chunks(messages: &[Message], target_tokens: usize) -> Vec<Vec<Message>> {
    use crate::domain::token_budget::estimate_message_tokens;

    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_tokens = 0usize;

    for msg in messages {
        let msg_tokens = estimate_message_tokens(msg);
        if current_tokens + msg_tokens > target_tokens && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            current_tokens = 0;
        }
        current.push(msg.clone());
        current_tokens += msg_tokens;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// 取升序样本的分位值（四舍五入到最近下标）；空样本返回 0。
fn percentile_ms(sorted: &[u64], quantile: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = ((sorted.len() as f64 - 1.0) * quantile).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

/// map-reduce 式压缩：分块独立摘要 → 合并为最终摘要。
///
/// 当 early_messages 很大时，单次 LLM compact 会因输入过长而摘要质量下降。
/// 改为分块（map）再合并（reduce）：
/// 1. map: 按 token 预算分 N 块，每块独立调用 `llm_compact`，**并发 3-5**（视块数而定）。
/// 2. reduce: 把 N 个子摘要合并，再次调用 LLM 生成连贯的最终摘要。
/// 3. 收敛：最终摘要超过预算时再压一次（最多 `MAX_REDUCE_REFRESH_ROUNDS` 轮），
///    避免超大摘要直接注入 system（#1486）。
async fn compact_messages_map_reduce(
    binding: &crate::domain::CompactLlmBinding,
    early_messages: &[Message],
    previous_summary: Option<&str>,
    progress: Option<&dyn CompactProgressFn>,
    budgets: crate::domain::compact::CompactBudgetSources,
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    cancel: &CancellationToken,
) -> Result<MapReduceCompactOutput, CompactLlmError> {
    use crate::domain::token_budget::estimate_messages_tokens;

    let chunk_target = budgets.chunk_target_tokens();
    let chunks = split_messages_into_chunks(early_messages, chunk_target);
    let total_chunks = chunks.len();
    // map: 每个 chunk 独立摘要，按块数决定并发上限（3-5）。
    // 块数越多并发越高，但不超过 5；避免同时打爆 provider。
    // 并发 = min(配置上限, 块数)；块数少时不必超过块数（#2133）。
    let concurrency = binding
        .max_concurrency
        .clamp(1, 10)
        .min(total_chunks.max(1));
    let waves = total_chunks.div_ceil(concurrency);
    log::info!(
        target: crate::LOG_TARGET,
        "[compact] map-reduce：{total_chunks} chunks，{} messages，{} tokens，单块目标 {chunk_target}，并发上限 {concurrency}，波次 {waves} model={}/{}",
        early_messages.len(),
        estimate_messages_tokens(early_messages),
        binding.model.provider,
        binding.model.model,
    );
    let map_started = std::time::Instant::now();

    let futures = chunks
        .iter()
        .enumerate()
        .map(|(chunk_index, chunk)| {
            let previous_for_chunk = (chunk_index == 0).then_some(previous_summary).flatten();
            async move {
                let chunk_started = std::time::Instant::now();
                match llm_extract_facts_or_local_fallback(
                    binding,
                    chunk_index,
                    total_chunks,
                    chunk,
                    previous_for_chunk,
                    budgets,
                    cancel,
                )
                .await
                {
                    Ok((facts, degradation)) => Ok((
                        chunk_index,
                        facts,
                        degradation,
                        chunk_started.elapsed().as_millis() as u64,
                    )),
                    Err(error) => Err((
                        chunk_index,
                        error,
                        chunk_started.elapsed().as_millis() as u64,
                    )),
                }
            }
        })
        .collect::<Vec<_>>();
    let mut in_flight = futures_util::stream::iter(futures).buffer_unordered(concurrency);
    let mut indexed_fact_batches = Vec::with_capacity(total_chunks);
    let mut failed_chunks: Vec<(usize, CompactLlmError)> = Vec::new();
    let mut chunk_durations_ms: Vec<u64> = Vec::with_capacity(total_chunks);
    let mut completed_chunks = 0usize;
    while let Some(fact_batch) = in_flight.next().await {
        match fact_batch {
            Ok((chunk_index, facts, degradation, elapsed_ms)) => {
                chunk_durations_ms.push(elapsed_ms);
                indexed_fact_batches.push((chunk_index, facts, degradation));
            }
            // 取消不可降级，必须整体上抛；其余 chunk 级错误本地降级，
            // 不牵连已完成的 LLM 提取成果。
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
        emit_progress_completed(
            progress,
            CompactStageData::Mapping,
            completed_chunks,
            total_chunks,
        );
        log::debug!(
            target: crate::LOG_TARGET,
            "[compact] chunk {completed_chunks}/{total_chunks} 摘要完成",
        );
    }
    for (chunk_index, error) in failed_chunks {
        log::warn!(
            target: crate::LOG_TARGET,
            "[compact] stage=map chunk={}/{} outcome=local_chunk_fallback failure={:?} detail={:?} input_messages={} input_tokens={}",
            chunk_index + 1,
            total_chunks,
            error.kind_label(),
            compact_failure_detail(&error),
            chunks[chunk_index].len(),
            estimate_messages_tokens(&chunks[chunk_index]),
        );
        let facts = local_chunk_fallback_fact_batch(&chunks[chunk_index])?;
        indexed_fact_batches.push((chunk_index, facts, Some(error.kind_label().to_string())));
    }
    indexed_fact_batches.sort_by_key(|(chunk_index, _, _)| *chunk_index);
    if let Some(previous_summary) = previous_summary {
        let checkpoint = crate::domain::compact::CanonicalCompactSummary::decode(previous_summary)
            .map(crate::domain::compact::CanonicalCompactSummary::into_checkpoint)
            .map_err(|parse_error| {
                CompactLlmError::InvalidSummary(format!(
                    "previous compact checkpoint 无法解析：{parse_error}"
                ))
            })?;
        indexed_fact_batches.insert(0, (0, checkpoint_to_fact_batch(checkpoint), None));
    }
    let degraded_chunks = indexed_fact_batches
        .iter()
        .filter(|(_, _, degradation)| degradation.is_some())
        .count();
    let degradation_failure = indexed_fact_batches
        .iter()
        .find_map(|(_, _, degradation)| degradation.clone());
    let mut sorted_chunk_ms = chunk_durations_ms;
    sorted_chunk_ms.sort_unstable();
    let chunk_ms_p50 = percentile_ms(&sorted_chunk_ms, 0.50);
    let chunk_ms_p95 = percentile_ms(&sorted_chunk_ms, 0.95);
    let chunk_ms_max = sorted_chunk_ms.last().copied().unwrap_or(0);
    let chunk_ms_sum: u64 = sorted_chunk_ms.iter().sum();
    let map_ms = map_started.elapsed().as_millis() as u64;
    log::info!(
        target: crate::LOG_TARGET,
        "[compact] map 完成：total_chunks={total_chunks} successful_chunks={} degraded_chunks={degraded_chunks} waves={waves} chunk_ms_p50={chunk_ms_p50} chunk_ms_p95={chunk_ms_p95} chunk_ms_max={chunk_ms_max} elapsed_ms={map_ms} model={}/{}",
        total_chunks.saturating_sub(degraded_chunks),
        binding.model.provider,
        binding.model.model,
    );
    let metrics = crate::domain::compact::CompactMetricsData {
        chunk_count: total_chunks,
        concurrency,
        waves,
        chunk_ms_sum,
        chunk_ms_p50,
        chunk_ms_p95,
        chunk_ms_max,
        map_ms,
        degraded_chunks,
        ..Default::default()
    };
    let fact_batches = indexed_fact_batches
        .into_iter()
        .map(|(_, facts, _)| facts)
        .collect::<Vec<_>>();

    let reduce_started = std::time::Instant::now();
    // 只有 1 块时无需远端 reduce，本地 reducer 直接生成 checkpoint。
    if fact_batches.len() <= 1 {
        let facts = fact_batches
            .into_iter()
            .next()
            .unwrap_or_else(|| crate::domain::compact::CompactFactBatch::new(Vec::new()));
        let (facts, consolidation) = crate::domain::compact::consolidate_facts(facts.into_facts());
        log_fact_consolidation(&consolidation);
        let facts_for_invariants = facts.clone();
        let facts = crate::domain::compact::CompactFactBatch::new(facts);
        log::debug!(
            target: crate::LOG_TARGET,
            "[compact] reduce 跳过（单块）：elapsed_ms={}",
            reduce_started.elapsed().as_millis(),
        );
        return reduce_facts_with_objective_fallback(facts, early_messages, task_snapshot)
            .and_then(|checkpoint| checkpoint.normalize_to_budget(budgets.summary_budget()))
            .map(|checkpoint| {
                let checkpoint = crate::domain::compact::apply_summary_invariants(
                    checkpoint,
                    &facts_for_invariants,
                );
                MapReduceCompactOutput {
                    summary: checkpoint.render(),
                    degraded_chunks,
                    degradation_failure,
                    locally_degraded_to_budget: false,
                    metrics: crate::domain::compact::CompactMetricsData {
                        reduce_ms: reduce_started.elapsed().as_millis() as u64,
                        ..metrics
                    },
                }
            })
            .map_err(|error| {
                CompactLlmError::InvalidSummary(format!("map compact facts 无法归并：{error}"))
            });
    }

    // reduce: Context 按 chunk index 与 fact sequence 确定性归并，LLM 不再构造权威 checkpoint。
    emit_progress(progress, CompactStageData::Reducing);
    // 每个 chunk 的 sequence 由该 chunk 的 LLM 独立给出（compact 请求不携带
    // 全局序号），跨 chunk 不可比。若直接拼接，不同 chunk 的相同序号会在
    // reduce 排序中交错，让较早 chunk 的事实覆盖较新 chunk 的事实；这里按
    // chunk 顺序统一重编号：chunk 内保留 LLM 的时间序，chunk 之间按历史
    // 顺序累计，使 reduce 的「后者覆盖前者」语义落在真正更新的历史上。
    let mut combined_facts = Vec::new();
    let mut next_sequence = 0u64;
    for fact_batch in fact_batches {
        let mut facts = fact_batch.into_facts();
        facts.sort_by_key(crate::domain::compact::CompactFact::sequence);
        for fact in facts {
            next_sequence += 1;
            combined_facts.push(fact.with_sequence(next_sequence));
        }
    }
    let (combined_facts, consolidation) = crate::domain::compact::consolidate_facts(combined_facts);
    log_fact_consolidation(&consolidation);
    let facts_for_invariants = combined_facts.clone();
    let combined_fact_count = combined_facts.len();
    let mut final_checkpoint = reduce_facts_with_objective_fallback(
        crate::domain::compact::CompactFactBatch::new(combined_facts),
        early_messages,
        task_snapshot,
    )
    .map_err(|error| {
        CompactLlmError::InvalidSummary(format!("reduce compact facts 无法归并：{error}"))
    })?;
    final_checkpoint =
        crate::domain::compact::apply_summary_invariants(final_checkpoint, &facts_for_invariants);
    let mut final_summary = final_checkpoint.render();
    log::info!(
        target: crate::LOG_TARGET,
        "[compact] reduce 合并完成：{} chars（预算 {} tokens）facts={combined_fact_count} elapsed_ms={} model={}/{}",
        final_summary.len(),
        budgets.summary_budget(),
        reduce_started.elapsed().as_millis(),
        binding.model.provider,
        binding.model.model,
    );

    // 收敛迭代：合并结果超预算时再压一次，直到有界或达到轮数上限（#1486/#1490）。
    // 再压使用专用提示词（硬预算 + 激进压缩），提示预算按 summary_budget×0.8
    // 留余量；收敛判定统一用 estimate_tokens，连续两轮未缩小才停（容忍 LLM
    // 输出噪音一轮），且未缩小轮次不采用更差的输出。
    let budget = budgets.summary_budget();
    let mut rounds_without_shrink = 0usize;
    let mut refresh_ms_total = 0u64;
    let mut refresh_rounds_done = 0usize;
    for round in 1..=MAX_REDUCE_REFRESH_ROUNDS {
        if crate::domain::token_budget::estimate_tokens(&final_summary) <= budget {
            break;
        }
        emit_progress_completed(
            progress,
            CompactStageData::Refreshing,
            round - 1,
            MAX_REDUCE_REFRESH_ROUNDS,
        );
        let tokens_before = crate::domain::token_budget::estimate_tokens(&final_summary);
        let round_started = std::time::Instant::now();
        let refreshed_checkpoint = match llm_refresh(binding, &final_checkpoint, budget, cancel)
            .await
        {
            Ok(checkpoint) => checkpoint,
            Err(error) if matches!(&error, CompactLlmError::Provider(prov) if prov.is_cancelled()) =>
            {
                return Err(error);
            }
            Err(error) => {
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[compact] refresh 结果无效，保留当前 typed checkpoint：{error}",
                );
                break;
            }
        };
        refresh_ms_total += round_started.elapsed().as_millis() as u64;
        refresh_rounds_done += 1;
        emit_progress_completed(
            progress,
            CompactStageData::Refreshing,
            round,
            MAX_REDUCE_REFRESH_ROUNDS,
        );
        let refreshed_summary = refreshed_checkpoint.render();
        let tokens_after = crate::domain::token_budget::estimate_tokens(&refreshed_summary);
        log::info!(
            target: crate::LOG_TARGET,
            "[compact] 汇总超预算，再压 round {round}：{tokens_before} -> {tokens_after} tokens（预算 {budget}）elapsed_ms={} model={}/{}",
            round_started.elapsed().as_millis(),
            binding.model.provider,
            binding.model.model,
        );
        if tokens_after >= tokens_before {
            rounds_without_shrink += 1;
            if rounds_without_shrink >= 2 {
                // 连续两轮未缩小：停止迭代，保持当前（更优）summary，避免采用更差输出。
                log::warn!(
                    target: crate::LOG_TARGET,
                    "[compact] 再压连续两轮未缩小（{tokens_after} tokens），停止迭代，保留 {tokens_before} tokens 的当前 summary",
                );
                break;
            }
            // 第一轮噪音：不采用 refreshed，基于原 summary 再试一轮。
            log::debug!(
                target: crate::LOG_TARGET,
                "[compact] 再压本轮未缩小（{tokens_after} >= {tokens_before}），下一轮重试",
            );
            continue;
        }
        rounds_without_shrink = 0;
        final_checkpoint = refreshed_checkpoint;
        final_summary = refreshed_summary;
    }
    let mut locally_degraded_to_budget = false;
    if crate::domain::token_budget::estimate_tokens(&final_summary) > budget {
        let tokens_before = crate::domain::token_budget::estimate_tokens(&final_summary);
        final_checkpoint = final_checkpoint
            .degrade_to_budget(budget)
            .map_err(|error| {
                CompactLlmError::InvalidSummary(format!(
                    "compact checkpoint 无法安全降级到预算：{error}"
                ))
            })?;
        final_summary = final_checkpoint.render();
        locally_degraded_to_budget = true;
        log::warn!(
            target: crate::LOG_TARGET,
            "[compact] refresh 未将摘要收敛到预算，执行本地结构化降级：{tokens_before} -> {} tokens（预算 {budget}）",
            crate::domain::token_budget::estimate_tokens(&final_summary),
        );
    }
    Ok(MapReduceCompactOutput {
        summary: final_summary,
        degraded_chunks,
        degradation_failure,
        locally_degraded_to_budget,
        metrics: crate::domain::compact::CompactMetricsData {
            reduce_ms: reduce_started.elapsed().as_millis() as u64,
            refresh_rounds: refresh_rounds_done,
            refresh_ms: refresh_ms_total,
            ..metrics
        },
    })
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
    // #2146 端口收敛后 request.model 参与 InvocationScope 校验（非空），
    // 必须携带 binding 的模型 id，否则所有 compact LLM 调用必失败并静默降级。
    // reasoning 来自 binding（config context.compact_reasoning，默认 High）。
    provider::ProviderRequestData::new(model.to_string(), messages, max_output_tokens, reasoning)
}
