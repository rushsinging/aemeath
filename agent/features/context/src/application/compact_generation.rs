//! 普通压缩生成编排：窗口切分、本地降级、分块 map-reduce 与预算收敛。
//!
//! 模型协议由适配器实现 [`CompactModel`]；本模块只编排冻结输入与重试/降级策略，
//! 不直接构造 provider 请求。

use super::constants::{
    CHUNK_FALLBACK_RESERVE_TOKENS, FALLBACK_TEXT_BLOCK_MAX_BYTES, FALLBACK_TOOL_RESULT_MAX_BYTES,
    MAX_REDUCE_REFRESH_ROUNDS,
};
use crate::application::compact_retry::CompactRetry;
use crate::domain::compact::llm_error::CompactLlmError;
use crate::domain::compact::{
    sanitize_tool_pairs, CompactBudgetSources, CompactFactBatch, CompactProgressFn,
    CompactStageData, CompactWorkData, ContinuationCheckpoint, SourceVerificationStats,
};
use crate::domain::token_budget::FALLBACK_PREVIOUS_SUMMARY_CAP;
use crate::domain::{CompactLlmBinding, CompactSummaryQuality};
use futures_util::StreamExt;
use share::message::{ContentBlock, Message, Role};
use share::string_idx::slice_head;
use std::future::Future;
use tokio_util::sync::CancellationToken;

/// 每次调用只处理一个协议阶段。所有段共享本轮的取消信号、传输冷却和计数。
pub(crate) trait CompactModel {
    fn extract(
        binding: &CompactLlmBinding,
        messages: &[Message],
        previous_summary: Option<&str>,
        budgets: CompactBudgetSources,
        retry: &CompactRetry<'_>,
    ) -> impl Future<Output = Result<(CompactFactBatch, SourceVerificationStats), CompactLlmError>> + Send;
    fn refresh(
        binding: &CompactLlmBinding,
        checkpoint: &ContinuationCheckpoint,
        budget: usize,
        retry: &CompactRetry<'_>,
    ) -> impl Future<Output = Result<ContinuationCheckpoint, CompactLlmError>> + Send;
    fn failure_detail(error: &CompactLlmError) -> String;
    fn failure_class(error: &CompactLlmError) -> String;
}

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
/// （上移至 domain 层，adapter 层不再重复定义）。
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
    /// map/reduce/refresh 阶段的观测指标；外层再补模型与总耗时。
    metrics: crate::domain::compact::CompactMetricsData,
}

impl MapReduceCompactOutput {
    fn quality(&self) -> CompactSummaryQuality {
        match &self.degradation_failure {
            Some(failure) if self.degraded_chunks == self.metrics.chunk_count => {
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
    /// 早期对话的结构化摘要（拼入 system_blocks）
    pub summary: String,
    /// recent tail（从 split_point 到末尾的原始消息）
    pub recent_messages: Vec<Message>,
    /// 摘要来源与降级质量。
    pub quality: CompactSummaryQuality,
    /// 本次压缩的观测指标。
    pub metrics: crate::domain::compact::CompactMetricsData,
}

impl CompactResult {
    /// 与生产请求使用相同的历史视图，评测调用不直接注入存储文本。
    pub fn historical_context(&self) -> String {
        crate::domain::compact::historical_context(&self.summary)
    }
}

/// compact tail 保留的窗口预算输入。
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

/// 带 token 预算封顶的 compact 窗口（软阶段对齐 Step 边界）。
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

/// 持久游标只能指向完整 Step。优先向后对齐以满足预算，最后一个 Step 超出
/// 软上限时保留整个 Step。无合法切分时保留原快照，避免重复归并或丢失消息。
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
            .find(|&pos| pos >= window.split_point)
            .or_else(|| usable.next_back())?;
        window.split_point = boundary;
        window.keep_recent = messages.len() - boundary;
    }
    Some(window)
}

/// 从早期消息构建本地文本摘要（回退方案，无 LLM 调用）。
pub fn build_summary_text(messages: &[Message], previous_summary: Option<&str>) -> String {
    local_summary(messages, previous_summary, true)
}

pub(crate) fn local_summary(
    messages: &[Message],
    previous_summary: Option<&str>,
    attach_trail: bool,
) -> String {
    let mut user_requests = Vec::new();
    let required_revalidation = vec![
        "- Revalidate Git, GitHub, CI, worktree, test, and task current state before mutation."
            .to_string(),
    ];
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
        if !text.trim().is_empty()
            && (msg.role == Role::Assistant || crate::domain::compact::is_main_user(msg))
        {
            let truncated = if text.len() > FALLBACK_TEXT_BLOCK_MAX_BYTES {
                format!("{}...", slice_head(text, FALLBACK_TEXT_BLOCK_MAX_BYTES))
            } else {
                text.to_owned()
            };
            last_text = Some((msg.role.clone(), truncated.clone()));
            match msg.role {
                Role::User => user_requests.push(truncated),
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

    // UserTurnTrail 单独记录先序原话与最新输入。较早的请求仅保留为历史，不能授予权限。
    user_requests.pop();
    // 同一批可能含数百条输入。按原顺序放在助手报告前，超限时先移除报告，
    // 避免整批占满受保护区导致降级摘要连首条用户请求也无法保留。
    let earlier_requests = user_requests.into_iter().map(|request| {
        let prior = request.replace(['\r', '\n'], " ");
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
        });
    let (next_action, continuation_status) = fallback_continuation(last_text.as_ref());
    let mut trail =
        crate::domain::compact::UserTurnTrail::from_checkpoint(previous_checkpoint.as_ref());
    trail.observe(messages);
    let current_objective = trail
        .latest_input()
        .map(|text| format!("- {text}"))
        .unwrap_or_else(|| "- Unknown current objective.".to_owned());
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
            required_revalidation,
            committed_decisions: Vec::new(),
            archived_milestones: vec![
                "- No stable milestone references established by fallback.".to_string(),
            ],
            status: continuation_status.0,
            status_reason: Some(continuation_status.1),
        },
    )
    .expect("fallback checkpoint typed fields must be valid");
    let checkpoint = match previous_checkpoint {
        Some(previous) => previous.merge_fallback_update(current_checkpoint),
        None => current_checkpoint,
    };
    let checkpoint = if attach_trail {
        trail.attach(checkpoint)
    } else {
        checkpoint
    };
    // 受保护内容仍超额时交给最终提交预算检查拒绝写回，禁止用占位符覆盖。
    // 局部 map 分块降级（attach_trail=false）预留预算给其余分块与用户原话轨迹，避免单块噪声挤出已提取事实。
    let fallback_budget = if attach_trail {
        FALLBACK_PREVIOUS_SUMMARY_CAP / 4
    } else {
        (FALLBACK_PREVIOUS_SUMMARY_CAP / 4).saturating_sub(CHUNK_FALLBACK_RESERVE_TOKENS)
    };
    checkpoint
        .clone()
        .degrade_to_budget(fallback_budget)
        .unwrap_or(checkpoint)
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
/// 模型不可用时可生成本地摘要。取消、没有安全切分点或保护分区超额时返回具体原因。
pub(crate) async fn compact_messages_with_llm<Model: CompactModel>(
    messages: &[Message],
    previous_summary: Option<&str>,
    context_size: usize,
    binding: Option<&crate::domain::CompactLlmBinding>,
    progress: Option<&dyn CompactProgressFn>,
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    cancel: &CancellationToken,
    tail: CompactTail<'_>,
) -> Result<CompactResult, crate::domain::CompactSkipReason> {
    let window = frozen_compact_cut(messages, tail)
        .ok_or(crate::domain::CompactSkipReason::ResumeProtection)?;
    compact_frozen_window::<Model>(
        messages,
        previous_summary,
        context_size,
        binding,
        progress,
        task_snapshot,
        cancel,
        &window,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn compact_frozen_window<Model: CompactModel>(
    messages: &[Message],
    previous_summary: Option<&str>,
    context_size: usize,
    binding: Option<&crate::domain::CompactLlmBinding>,
    progress: Option<&dyn CompactProgressFn>,
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    cancel: &CancellationToken,
    window: &CompactWindow,
) -> Result<CompactResult, crate::domain::CompactSkipReason> {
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
    if cancel.is_cancelled() {
        return Err(crate::domain::CompactSkipReason::Cancelled);
    }

    emit_progress(progress, CompactStageData::Preparing);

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
    let retry = CompactRetry::new(cancel);
    let (summary, quality, stage_metrics) = match binding {
        Some(binding) => {
            let result: Result<
                (
                    String,
                    CompactSummaryQuality,
                    crate::domain::compact::CompactMetricsData,
                ),
                CompactLlmError,
            > = compact_messages_map_reduce::<Model>(
                binding,
                early_messages,
                previous_summary,
                progress,
                budgets,
                task_snapshot,
                &retry,
            )
            .await
            .map(|output| {
                let quality = output.quality();
                (output.summary, quality, output.metrics)
            });
            match result {
                Ok(result) => result,
                Err(error) if matches!(&error, CompactLlmError::Provider(prov) if prov.is_cancelled()) =>
                {
                    log::debug!(
                        target: crate::LOG_TARGET,
                        "[compact] stage=generation outcome=skipped reason=cancelled",
                    );
                    return Err(crate::domain::CompactSkipReason::Cancelled);
                }
                Err(CompactLlmError::ProtectedBudgetExceeded) => {
                    return Err(crate::domain::CompactSkipReason::BudgetConvergenceFailed);
                }
                Err(error) => {
                    log::warn!(
                        target: crate::LOG_TARGET,
                        "[compact] LLM 摘要失败，回退本地路径：{}", Model::failure_detail(&error),
                    );
                    (
                        build_summary_text(early_messages, previous_summary),
                        CompactSummaryQuality::LocalFallback(error.kind_label().to_string()),
                        crate::domain::compact::CompactMetricsData {
                            degradation_reasons: [(Model::failure_class(&error), 1)].into(),
                            ..Default::default()
                        },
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
        log::debug!(
            target: crate::LOG_TARGET,
            "[compact] stage=finalizing outcome=skipped reason=cancelled",
        );
        return Err(crate::domain::CompactSkipReason::Cancelled);
    }

    // recent tail：split_point 到末尾的原始消息
    let mut recent = messages[window.split_point..].to_vec();
    sanitize_tool_pairs(&mut recent);
    // 截断 recent tail 中超阈值的 ToolResult，避免大输出导致 compact 后仍超 context 阈值。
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

/// 单 chunk 的本地降级：按文本摘要折叠该 chunk 的消息为 fact 批次。
///
/// 降级只影响当前 chunk；调用方 MUST NOT 因单个 chunk 降级而放弃其他 chunk
/// 的 LLM 提取成果，否则一次局部失败会把整轮 compact 退化为全量文本降级。
pub(crate) fn local_chunk_fallback_fact_batch(
    messages: &[Message],
) -> Result<crate::domain::compact::CompactFactBatch, CompactLlmError> {
    let fallback = local_summary(messages, None, false);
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

pub(crate) fn checkpoint_to_fact_batch(
    checkpoint: crate::domain::compact::ContinuationCheckpoint,
) -> crate::domain::compact::CompactFactBatch {
    use crate::domain::compact::{
        CompactFact, CompactFactKind, CompactFactSource, ConstraintMetadata,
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

    // 只有已验证的结构化约束可以跨轮继承权威性；旧文本保留在待核实区。
    for line in wire
        .immutable_constraints
        .iter()
        .chain(wire.resume_cursor.prohibited_actions.iter())
    {
        if let Some((text, metadata)) = crate::domain::compact::restore_constraint(line) {
            push_fact(CompactFactKind::Constraint, text, Some(metadata));
        } else {
            push_fact(
                CompactFactKind::Revalidation,
                format!("Unverified legacy constraint: {line}"),
                None,
            );
        }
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

/// 最近输入用于兜底无 LLM 目标时的归并。
pub(crate) fn latest_main_user_request(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find_map(crate::domain::compact::main_user_text)
}

#[cfg(test)]
pub(crate) fn reduce_facts_with_objective_fallback(
    facts: crate::domain::compact::CompactFactBatch,
    messages: &[Message],
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
) -> Result<crate::domain::compact::ContinuationCheckpoint, crate::domain::compact::CheckpointError>
{
    reduce_facts_with_objective_fallback_with_metrics(facts, messages, task_snapshot)
        .map(|(checkpoint, _, _)| checkpoint)
}

type ReduceOutcome = Result<
    (
        crate::domain::compact::ContinuationCheckpoint,
        Option<bool>,
        usize,
    ),
    crate::domain::compact::CheckpointError,
>;

#[cfg(test)]
pub(crate) fn reduce_facts_with_objective_fallback_with_metrics(
    facts: crate::domain::compact::CompactFactBatch,
    messages: &[Message],
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
) -> ReduceOutcome {
    reduce_with_user_trail(facts, messages, task_snapshot, Default::default())
}

pub(crate) fn reduce_with_user_trail(
    facts: crate::domain::compact::CompactFactBatch,
    messages: &[Message],
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    mut trail: crate::domain::compact::UserTurnTrail,
) -> ReduceOutcome {
    trail.observe(messages);
    let has_main_user = latest_main_user_request(messages).is_some();
    let (checkpoint, stats) =
        crate::domain::compact::reduce_compact_facts_with_intent_fallback_with_stats(
            facts,
            task_snapshot,
            trail.latest_input(),
            None,
        )?;
    let objective_restored = has_main_user.then_some(stats.objective_used_fallback);
    if let Some(restored) = objective_restored {
        log::info!(
            target: crate::LOG_TARGET,
            "[compact] stage=objective restored_from_user={restored}"
        );
    }
    Ok((
        trail.attach(checkpoint),
        objective_restored,
        stats.constraint_conflicts,
    ))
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
pub(crate) fn percentile_ms(sorted: &[u64], quantile: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = ((sorted.len() as f64 - 1.0) * quantile).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

/// map-reduce 式压缩：分块独立摘要 → 合并为最终摘要。
///
/// 1. 按压缩模型窗口分块，在配置的并发上限内独立提取事实。同次压缩共享限流冷却。
/// 2. 按历史顺序在本地合并各块事实与上一份快照。
/// 3. 超过注入预算时再请求模型精简，最多 `MAX_REDUCE_REFRESH_ROUNDS` 轮。
async fn compact_messages_map_reduce<Model: CompactModel>(
    binding: &crate::domain::CompactLlmBinding,
    early_messages: &[Message],
    previous_summary: Option<&str>,
    progress: Option<&dyn CompactProgressFn>,
    budgets: crate::domain::compact::CompactBudgetSources,
    task_snapshot: Option<&task::CompactTaskSnapshotData>,
    retry: &CompactRetry<'_>,
) -> Result<MapReduceCompactOutput, CompactLlmError> {
    use crate::domain::token_budget::estimate_messages_tokens;

    let chunk_target = budgets.chunk_target_tokens();
    let chunks = split_messages_into_chunks(early_messages, chunk_target);
    let total_chunks = chunks.len();
    if total_chunks == 1 {
        emit_progress(progress, CompactStageData::Generating);
    }
    // 并发 = min(配置上限, 块数)；块数少时不必超过块数。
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
        .map(|(chunk_index, chunk)| async move {
            let chunk_started = std::time::Instant::now();
            // 多 chunk 并行时只向首块注入 previous_checkpoint，避免每块重复计费；
            // 单块场景 chunk_index == 0 同样收到完整 previous_checkpoint。
            let chunk_previous = (chunk_index == 0).then_some(previous_summary).flatten();
            match Model::extract(binding, chunk, chunk_previous, budgets, retry).await {
                Ok((facts, verification)) => Ok((
                    chunk_index,
                    facts,
                    verification,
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
    let mut indexed_fact_batches = Vec::with_capacity(total_chunks);
    let mut failed_chunks: Vec<(usize, CompactLlmError)> = Vec::new();
    let mut chunk_durations_ms: Vec<u64> = Vec::with_capacity(total_chunks);
    let mut verification_stats = crate::domain::compact::SourceVerificationStats::default();
    let mut completed_chunks = 0usize;
    while let Some(fact_batch) = in_flight.next().await {
        match fact_batch {
            Ok((chunk_index, facts, verification, elapsed_ms)) => {
                log::debug!(
                    target: crate::LOG_TARGET,
                    "[compact] stage=map chunk={}/{} outcome=success input_messages={} input_tokens={} facts={}",
                    chunk_index + 1,
                    total_chunks,
                    chunks[chunk_index].len(),
                    estimate_messages_tokens(&chunks[chunk_index]),
                    facts.facts().len(),
                );
                chunk_durations_ms.push(elapsed_ms);
                verification_stats.source_rejected += verification.source_rejected;
                verification_stats.matched_user_constraints +=
                    verification.matched_user_constraints;
                indexed_fact_batches.push((chunk_index, facts, None));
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
        if total_chunks > 1 {
            emit_progress_completed(
                progress,
                CompactStageData::Mapping,
                completed_chunks,
                total_chunks,
            );
        }
        log::debug!(
            target: crate::LOG_TARGET,
            "[compact] chunk {completed_chunks}/{total_chunks} 摘要完成",
        );
    }
    let mut degradation_reasons = std::collections::BTreeMap::<String, usize>::new();
    for (chunk_index, error) in failed_chunks {
        *degradation_reasons
            .entry(Model::failure_class(&error))
            .or_default() += 1;
        log::warn!(
            target: crate::LOG_TARGET,
            "[compact] stage=map chunk={}/{} outcome=local_chunk_fallback failure={:?} detail={:?} input_messages={} input_tokens={}",
            chunk_index + 1,
            total_chunks,
            error.kind_label(),
            Model::failure_detail(&error),
            chunks[chunk_index].len(),
            estimate_messages_tokens(&chunks[chunk_index]),
        );
        let facts = local_chunk_fallback_fact_batch(&chunks[chunk_index])?;
        indexed_fact_batches.push((chunk_index, facts, Some(error.kind_label().to_string())));
    }
    indexed_fact_batches.sort_by_key(|(chunk_index, _, _)| *chunk_index);
    let previous = previous_summary
        .map(crate::domain::compact::CanonicalCompactSummary::decode)
        .transpose()
        .map_err(|parse_error| {
            CompactLlmError::InvalidSummary(format!(
                "previous compact checkpoint 无法解析：{parse_error}"
            ))
        })?
        .map(crate::domain::compact::CanonicalCompactSummary::into_checkpoint);
    let trail = crate::domain::compact::UserTurnTrail::from_checkpoint(previous.as_ref());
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
    let mut metrics = crate::domain::compact::CompactMetricsData {
        degradation_reasons,
        chunk_count: total_chunks,
        concurrency,
        waves,
        chunk_ms_sum,
        chunk_ms_p50,
        chunk_ms_p95,
        chunk_ms_max,
        map_ms,
        degraded_chunks,
        source_rejected: verification_stats.source_rejected,
        matched_user_constraints: verification_stats.matched_user_constraints,
        ..Default::default()
    };
    let reduce_started = std::time::Instant::now();
    if total_chunks > 1 {
        emit_progress(progress, CompactStageData::Reducing);
    }
    // 旧快照占第 0 位。保留同一消息各条事实的共同来源，跨块按消息数偏移。
    let mut combined_facts = Vec::new();
    let mut combined_resolved_risks = Vec::new();
    if let Some(previous) = previous {
        combined_facts.extend(
            checkpoint_to_fact_batch(previous)
                .into_facts()
                .into_iter()
                .map(|fact| fact.with_sequence(0)),
        );
    }
    let mut offset = 0u64;
    let mut chunk_objective_indices: Vec<(usize, usize)> = Vec::new();
    for (index, batch, _) in indexed_fact_batches {
        let count = chunks[index].len() as u64;
        let (mut facts, resolved_risks) = batch.into_parts();
        combined_resolved_risks.extend(resolved_risks);
        facts.sort_by_key(crate::domain::compact::CompactFact::sequence);
        for fact in facts {
            let sequence = offset + fact.sequence().clamp(1, count);
            let is_main_objective = fact.kind()
                == crate::domain::compact::CompactFactKind::Objective
                && fact.source() == crate::domain::compact::CompactFactSource::MainUser;
            let pushed_index = combined_facts.len();
            combined_facts.push(fact.with_sequence(sequence));
            if is_main_objective {
                chunk_objective_indices.push((index, pushed_index));
            }
        }
        offset += count;
    }
    // 多 chunk 并行时后块看不到前块消息：保留最晚块 Objective 作为当前目标，
    // 将较早块不同的 Objective 转为 WorkingSet 上下文，防止早期主目标被静默覆盖丢失。
    if total_chunks > 1 && chunk_objective_indices.len() > 1 {
        let latest_chunk = chunk_objective_indices
            .iter()
            .map(|(chunk_index, _)| *chunk_index)
            .max()
            .unwrap_or(0);
        let latest_texts: std::collections::HashSet<String> = chunk_objective_indices
            .iter()
            .filter(|(chunk_index, _)| *chunk_index == latest_chunk)
            .map(|(_, fact_index)| combined_facts[*fact_index].text().trim().to_owned())
            .collect();
        for &(chunk_index, fact_index) in &chunk_objective_indices {
            if chunk_index == latest_chunk {
                continue;
            }
            let prior_fact = &combined_facts[fact_index];
            let prior_text = prior_fact.text().trim();
            if !latest_texts.contains(prior_text) {
                if let Ok(preserved) = crate::domain::compact::CompactFact::new(
                    prior_fact.sequence(),
                    prior_fact.source(),
                    crate::domain::compact::CompactFactKind::WorkingSet,
                    format!("Earlier chunk objective: {prior_text}"),
                    None,
                ) {
                    combined_facts[fact_index] = preserved;
                }
            }
        }
    }
    let (combined_facts, consolidation) = crate::domain::compact::consolidate_facts(combined_facts);
    log_fact_consolidation(&consolidation);
    let combined_fact_count = combined_facts.len();
    let (mut final_checkpoint, objective_restored, constraint_conflicts) = reduce_with_user_trail(
        crate::domain::compact::CompactFactBatch::new_with_resolved_risks(
            combined_facts,
            combined_resolved_risks,
        ),
        early_messages,
        task_snapshot,
        trail,
    )
    .map_err(|error| {
        CompactLlmError::InvalidSummary(format!("reduce compact facts 无法归并：{error}"))
    })?;
    final_checkpoint = crate::domain::compact::apply_summary_invariants(final_checkpoint);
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

    // 收敛迭代：合并结果超预算时再压一次，直到有界或达到轮数上限。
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
        let refreshed_checkpoint = match Model::refresh(binding, &final_checkpoint, budget, retry)
            .await
        {
            Ok(checkpoint) => checkpoint,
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
                    "[compact] refresh 结果无效，保留当前 typed checkpoint：{}", Model::failure_detail(&error),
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
        final_checkpoint = final_checkpoint.degrade_to_budget(budget).map_err(|error| {
            log::warn!(target: crate::LOG_TARGET,
                "[compact] stage=budget_convergence outcome=failed reason=protected_budget_exceeded action=keep_previous detail={error}");
            CompactLlmError::ProtectedBudgetExceeded
        })?;
        final_summary = final_checkpoint.render();
        locally_degraded_to_budget = true;
        *metrics
            .degradation_reasons
            .entry("budget_convergence".to_owned())
            .or_default() += 1;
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
            active_user_constraints: Some(final_checkpoint.active_user_constraint_count()),
            constraint_conflicts,
            objective_restored,
            ..metrics
        },
    })
}
