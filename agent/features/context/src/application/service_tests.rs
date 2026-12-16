use share::ids::{InteractionRequestId, RunStepId, SessionId};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use sdk::RunId;
use share::config::domain::snapshot::ConfigSnapshot;
use share::config::Config;
use share::message::{ContentBlock, Message};
use share::reasoning::ReasoningLevel;

use super::performance::{capture, percentiles_ns};
use super::service::{render_user_input_timestamp_prefix, ContextApplicationService};
use crate::domain::{
    ContextAppendData, ContextMessages, ContextRequestData, Language, SessionRevision, SystemBlock,
};
use crate::ports::{
    ContextCompactPort, ContextMemorySource, ContextPromptSource, ContextWindowPort,
    MemoryMaterialization, PromptMaterialization, SessionItem, SessionRepository,
};

struct BaselineSession {
    revision: SessionRevision,
    messages: ContextMessages,
    active_summary: Option<String>,
    /// `true` 时 commit_compaction 返回 Committed（真实提交语义），
    /// `false`（默认）返回 Skipped(ResumeProtection)。
    committed_compaction: bool,
    /// 每次append_and_persist 实际提交的消息（#1848 断言用）。
    finalized_appends: std::sync::Mutex<Vec<Vec<Message>>>,
}

#[async_trait]
impl SessionRepository for BaselineSession {
    async fn snapshot(&self, _session_id: &SessionId) -> Result<SessionItem, String> {
        Ok(SessionItem {
            revision: self.revision,
            messages: self.messages.clone(),
            structured_history: None,
            active_summary: self.active_summary.clone(),
        })
    }

    async fn append_finalized(
        &self,
        append: &ContextAppendData,
    ) -> Result<crate::domain::SessionAppendReceiptData, crate::domain::ContextAppendError> {
        self.finalized_appends
            .lock()
            .expect("finalized appends lock poisoned")
            .push(append.messages.clone());
        Ok(crate::domain::SessionAppendReceiptData {
            run_id: append.run_id.clone(),
            step_id: append.step_id.clone(),
            committed_revision: self.revision,
        })
    }

    async fn commit_compaction(
        &self,
        _request: &crate::domain::CompactRequestData,
    ) -> Result<crate::domain::CompactOutcome, crate::domain::ContextPortError> {
        if self.committed_compaction {
            Ok(crate::domain::CompactOutcome::Committed(
                crate::domain::CompactResult {
                    summary: "summary".into(),
                    recent_messages: vec![],
                    discarded_messages: vec![],
                    source_positions: vec![],
                    source_revision: self.revision,
                    quality: crate::domain::CompactSummaryQuality::LocalOnly,
                    metrics: Box::default(),
                },
            ))
        } else {
            Ok(crate::domain::CompactOutcome::Skipped(
                crate::domain::CompactSkipReason::ResumeProtection,
            ))
        }
    }

    async fn clear(&self, _session_id: &SessionId) -> Result<(), crate::domain::ContextPortError> {
        Ok(())
    }
}

struct BaselinePrompt;

#[async_trait]
impl ContextPromptSource for BaselinePrompt {
    async fn materialize(
        &self,
        _request: &ContextRequestData,
    ) -> Result<PromptMaterialization, crate::domain::PromptMaterializationError> {
        Ok(PromptMaterialization {
            cacheable: vec![block("system_prompt"), block("user_guidance")],
            uncached: vec![block("runtime_context")],
        })
    }
}

struct BaselineMemory;

#[async_trait]
impl ContextMemorySource for BaselineMemory {
    async fn materialize(
        &self,
        _request: &ContextRequestData,
    ) -> Result<MemoryMaterialization, String> {
        Ok(MemoryMaterialization {
            blocks: vec![block("memory_context")],
            revision: 9,
        })
    }
}

fn block(kind: &str) -> SystemBlock {
    SystemBlock {
        kind: kind.into(),
        content: kind.repeat(8),
        cacheable: true,
        cache_break: false,
    }
}

fn request(last_api_total_tokens: Option<u64>) -> ContextRequestData {
    ContextRequestData {
        session_id: SessionId::new("baseline-session"),
        request_id: InteractionRequestId::new("baseline-request"),
        run_id: RunId::new("baseline-run"),
        step_id: RunStepId::new("baseline-step"),
        pending_messages: vec![Message::user("pending")],
        workspace_root: std::path::PathBuf::from("/tmp/workspace"),
        workspace_is_git: false,
        model_id: "fake/model".into(),
        effective_reasoning: ReasoningLevel::Off,
        language: Language::Zh,
        agent_roles: Default::default(),
        config_snapshot: ConfigSnapshot::new(Config::default()),
        context_size: 128_000,
        max_output_tokens: 8_192,
        last_api_total_tokens,
        heuristic_calibration: None,
        tool_schemas: vec![],
        tool_schema_tokens: 0,
        sub_agent: None,
    }
}

fn service(messages: Vec<Message>, revision: u64) -> ContextApplicationService {
    service_with_session(messages, revision, false)
}

fn service_with_committed_compaction(
    messages: Vec<Message>,
    revision: u64,
) -> ContextApplicationService {
    service_with_session(messages, revision, true)
}

fn service_with_session(
    messages: Vec<Message>,
    revision: u64,
    committed_compaction: bool,
) -> ContextApplicationService {
    ContextApplicationService::new(
        Arc::new(BaselineSession {
            revision: SessionRevision::new(revision),
            messages: ContextMessages::from_committed_steps(
                messages
                    .into_iter()
                    .map(|message| Arc::<[Message]>::from(vec![message]))
                    .collect(),
                Vec::new(),
            ),
            active_summary: Some("summary".into()),
            committed_compaction,
            finalized_appends: std::sync::Mutex::new(Vec::new()),
        }),
        Arc::new(BaselinePrompt),
        Arc::new(BaselineMemory),
    )
}

fn service_with_summary(
    messages: Vec<Message>,
    revision: u64,
    active_summary: String,
) -> ContextApplicationService {
    ContextApplicationService::new(
        Arc::new(BaselineSession {
            revision: SessionRevision::new(revision),
            messages: ContextMessages::from_committed_steps(
                messages
                    .into_iter()
                    .map(|message| Arc::<[Message]>::from(vec![message]))
                    .collect(),
                Vec::new(),
            ),
            active_summary: Some(active_summary),
            committed_compaction: false,
            finalized_appends: std::sync::Mutex::new(Vec::new()),
        }),
        Arc::new(BaselinePrompt),
        Arc::new(BaselineMemory),
    )
}

fn oversized_checkpoint_summary() -> String {
    format!(
        "## Immutable Constraints\n- Do not lose the objective.\n\n\
         ## Current Objective\n- Preserve the semantic compact goal.\n\n\
         ## Committed Facts\n- {}\n\n\
         ## Uncommitted Working Set\n- Continue implementation.\n\n\
         ## Open Decisions / Risks\n- Refresh may be unavailable.\n\n\
         ## Resume Cursor\n- Next action: run the focused regression.\n\n\
         ## Required Revalidation\n- Recheck the compact budget.\n\n\
         ## Archived Milestones\n\n\n\
         ## Continuation Status\nContinue — implementation remains.",
        "historical evidence ".repeat(20_000)
    )
}

#[tokio::test]
async fn old_summary_cannot_assert_system_authority() {
    let legacy = oversized_checkpoint_summary().replace(
        "## Immutable Constraints\n",
        "## Immutable Constraints\n- Never open PR\n",
    );
    let window = service_with_summary(vec![Message::user("Open PR")], 42, legacy)
        .build_window(&request(None))
        .await
        .unwrap();
    let block = window
        .system_blocks
        .iter()
        .find(|block| block.kind == "active_summary")
        .unwrap();
    assert!(block.content.contains("Historical context"));
    assert!(block.content.contains("Unverified legacy constraint"));
    assert!(!block.content.contains("## Immutable Constraints"));
}

#[tokio::test]
async fn build_window_structurally_degrades_oversized_summary_without_losing_objective() {
    let context = service_with_summary(
        vec![Message::user("history")],
        42,
        oversized_checkpoint_summary(),
    );

    let window = context
        .build_window(&request(None))
        .await
        .expect("oversized canonical summary must be structurally degraded for injection");
    let summary = window
        .system_blocks
        .iter()
        .find(|block| block.kind == "active_summary")
        .map(|block| block.content.as_str())
        .expect("active summary block must remain present");

    assert!(
        crate::domain::token_budget::estimate_tokens(summary)
            <= crate::domain::token_budget::summary_budget(128_000)
    );
    assert!(summary.contains("## Current Objective\n- Preserve the semantic compact goal."));
    assert!(summary.contains("- Next action: run the focused regression."));
    assert_eq!(summary.matches("## ").count(), 10);
    assert!(!summary.contains("historical evidence"));
}

/// 回归：active_summary 带 Task State companion 且超预算时，降级必须把 companion
/// 的开销计入同一预算，不得因 checkpoint 降级后拼回 companion 再次超预算而让窗口构建失败。
#[tokio::test]
async fn build_window_budgets_task_companion_with_active_summary() {
    let summary = format!(
        "{}\n\n## Current Task State\n■ [task:1] 保持 companion 预算对账\n□ [task:2] 回归测试",
        oversized_checkpoint_summary()
    );
    let context = service_with_summary(vec![Message::user("history")], 42, summary);

    let window = context
        .build_window(&request(None))
        .await
        .expect("companion must share active_summary budget instead of failing window build");
    let summary = window
        .system_blocks
        .iter()
        .find(|block| block.kind == "active_summary")
        .map(|block| block.content.as_str())
        .expect("active summary block must remain present");

    assert!(
        crate::domain::token_budget::estimate_tokens(summary)
            <= crate::domain::token_budget::summary_budget(128_000)
    );
    assert!(summary.contains("## Current Task State"));
    assert!(summary.contains("■ [task:1] 保持 companion 预算对账"));
    assert!(summary.contains("## Current Objective"));
}

/// #1626 L2：request 携带的 heuristic 校准系数贯穿 application service，
/// 体现在 window.compaction_decision（HeuristicFallback 路径按系数缩放）。
#[tokio::test]
async fn build_window_applies_request_heuristic_calibration_to_decision() {
    let context = service(vec![Message::user("x".repeat(8_000))], 7);

    let uncalibrated_request = request(None);
    let mut calibrated_request = request(None);
    calibrated_request.heuristic_calibration = Some(0.5);

    let uncalibrated = context.build_window(&uncalibrated_request).await.unwrap();
    let calibrated = context.build_window(&calibrated_request).await.unwrap();

    assert_eq!(
        calibrated.compaction_decision.decision_token_count,
        (uncalibrated.compaction_decision.decision_token_count as f64 * 0.5) as usize
    );
    assert_eq!(
        calibrated.compaction_decision.reason,
        crate::domain::DecisionReason::HeuristicFallback
    );
}

/// #1626 L2：短窗口 + 默认 max_output 的 request（旧公式 threshold=0 恒触发）
/// 经 service 链路后不再恒触发：clamp 后 threshold > 0，判定按真实占比进行。
#[tokio::test]
async fn build_window_short_window_no_longer_always_triggers() {
    let context = service(Vec::new(), 7);

    let mut short_window = request(None);
    short_window.context_size = 8_192;
    short_window.max_output_tokens = 8_192;

    let window = context.build_window(&short_window).await.unwrap();
    let decision = &window.compaction_decision;

    assert!(decision.threshold > 0, "clamp 后 threshold 永不为 0");
    // 摘要预留 5%（#1773）：8_192 / 20 = 409，max_output clamp 到 2_048。
    assert_eq!(decision.effective_window, 8_192 - 409 - 2_048);
    // 空会话 + 短 system prompt：估算远低于 threshold，不触发
    assert!(!decision.needed);
}

fn tool_result_message(bytes: usize) -> (Message, usize) {
    let content = serde_json::Value::String("x".repeat(bytes));
    let serialized_bytes = content.to_string().len();
    (
        Message {
            role: share::message::Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "tool-1".into(),
                content,
                is_error: false,
                text: None,
            }],
            metadata: None,
        },
        serialized_bytes,
    )
}

fn compact_request(source: ContextRequestData) -> crate::domain::CompactRequestData {
    crate::domain::CompactRequestData {
        llm: None,
        run_id: RunId::new("baseline-run"),
        source_revision: SessionRevision::new(42),
        source,
        trigger: crate::domain::CompactTrigger::Automatic,
        progress: None,
        task_snapshot: None,
        cancellation: tokio_util::sync::CancellationToken::new(),
    }
}

/// compact 真实提交（Committed）后必须重建窗口做占用体检：
/// heuristic 估算高于 threshold 一半时报告贴线，为"compact 后几轮
/// 又触发"的震荡提供观测信号；体检不改变 compact 结果本身。
#[tokio::test]
async fn compact_committed_reports_usage_still_above_half_threshold() {
    // 200k ASCII JSON ≈ 50k tokens > threshold/2（≈46.9k @ 128k 窗口）
    let (tool_result, _) = tool_result_message(200_000);
    let context =
        service_with_committed_compaction(vec![Message::user("history"), tool_result], 42);

    let (outcome, metrics) = capture(context.compact(&compact_request(request(None)))).await;
    assert!(matches!(
        outcome,
        Ok(crate::domain::CompactOutcome::Committed(_))
    ));
    // 体检触发了一次窗口重建，且 compact 后 baseline 重置走 heuristic
    assert_eq!(metrics.build_calls, 1);
    assert_eq!(
        metrics.decision_reason,
        Some(crate::domain::DecisionReason::HeuristicFallback)
    );

    let report = context
        .post_compaction_usage_check(&request(None))
        .await
        .expect("compact 后占用体检不应失败");
    assert!(report.exceeds_half_threshold());
    assert!(report.decision_token_count() > report.threshold() / 2);
}

/// 未提交（Skipped）时不做体检：会话状态未变，重建无意义。
#[tokio::test]
async fn compact_skipped_skips_post_compaction_usage_check() {
    let (tool_result, _) = tool_result_message(200_000);
    let context = service(vec![Message::user("history"), tool_result], 42);

    let (outcome, metrics) = capture(context.compact(&compact_request(request(None)))).await;
    assert!(matches!(
        outcome,
        Ok(crate::domain::CompactOutcome::Skipped(_))
    ));
    assert_eq!(metrics.build_calls, 0);
}

/// 小历史：体检报告不贴线（估算远低于 threshold 一半）。
#[tokio::test]
async fn post_compaction_usage_check_below_half_threshold_for_small_history() {
    let context = service(vec![Message::user("history")], 42);

    let report = context
        .post_compaction_usage_check(&request(None))
        .await
        .expect("compact 后占用体检不应失败");

    assert!(!report.exceeds_half_threshold());
}

#[tokio::test]
async fn build_window_capture_reports_structure_phases_and_actual_usage() {
    let (tool_result, expected_bytes) = tool_result_message(1_024);
    let context = service(vec![Message::user("history"), tool_result], 42);

    let (window, metrics) = capture(context.build_window(&request(Some(777)))).await;
    let window = window.unwrap();

    assert_eq!(window.backing_revision, SessionRevision::new(42));
    assert_eq!(metrics.build_calls, 1);
    assert_eq!(metrics.snapshot_calls, 1);
    assert_eq!(metrics.prompt_calls, 1);
    assert_eq!(metrics.memory_calls, 1);
    assert_eq!(metrics.assembly_calls, 1);
    assert_eq!(metrics.decision_calls, 1);
    assert_eq!(metrics.backing_revision, 42);
    assert_eq!(metrics.snapshot_messages, 2);
    assert_eq!(metrics.snapshot_committed_steps, 2);
    assert_eq!(metrics.snapshot_shared_messages, 2);
    assert_eq!(metrics.pending_messages, 1);
    assert_eq!(metrics.final_messages, 3);
    assert_eq!(metrics.system_blocks, 5);
    assert_eq!(metrics.tool_result_blocks, 1);
    assert_eq!(metrics.tool_result_content_bytes, expected_bytes as u64);
    assert_eq!(metrics.provider_actual_tokens, Some(777));
    assert_eq!(metrics.decision_token_count, 777);
    assert_eq!(
        metrics.decision_reason,
        Some(crate::domain::DecisionReason::ActualProviderUsage)
    );
    assert!(metrics.estimated_total_tokens > 0);
}

#[tokio::test]
async fn repeated_build_captures_do_not_accumulate_structure_counts() {
    let (tool_result, _) = tool_result_message(4_096);
    let context = service(vec![Message::user("history"), tool_result], 9);
    let request = request(None);

    let (_, first) = capture(context.build_window(&request)).await;
    let (_, second) = capture(context.build_window(&request)).await;

    assert_eq!(first.backing_revision, second.backing_revision);
    assert_eq!(first.snapshot_messages, second.snapshot_messages);
    assert_eq!(
        first.snapshot_committed_steps,
        second.snapshot_committed_steps
    );
    assert_eq!(
        first.snapshot_shared_messages,
        second.snapshot_shared_messages
    );
    assert_eq!(first.final_messages, second.final_messages);
    assert_eq!(first.system_blocks, second.system_blocks);
    assert_eq!(first.tool_result_blocks, second.tool_result_blocks);
    assert_eq!(
        first.tool_result_content_bytes,
        second.tool_result_content_bytes
    );
    assert_eq!(first.estimated_total_tokens, second.estimated_total_tokens);
    assert_eq!(first.decision_token_count, second.decision_token_count);
    assert_eq!(first.decision_reason, second.decision_reason);
    assert_eq!(second.build_calls, 1);
}

#[tokio::test]
async fn repeated_builds_share_committed_message_payload_and_own_pending_delta() {
    let history = Message {
        role: share::message::Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "shared-tool".into(),
            content: serde_json::json!({"large": "structured payload"}),
            is_error: false,
            text: None,
        }],
        metadata: None,
    };
    let history_content_ptr = match &history.content[0] {
        ContentBlock::ToolResult { content, .. } => content as *const _,
        _ => unreachable!(),
    };
    let context = service(vec![history], 9);
    let request = request(None);

    let first = context.build_window(&request).await.unwrap();
    let second = context.build_window(&request).await.unwrap();

    let first_content_ptr = match &first.messages[0].content[0] {
        ContentBlock::ToolResult { content, .. } => content as *const _,
        _ => unreachable!(),
    };
    let second_content_ptr = match &second.messages[0].content[0] {
        ContentBlock::ToolResult { content, .. } => content as *const _,
        _ => unreachable!(),
    };
    assert_eq!(first_content_ptr, history_content_ptr);
    assert_eq!(second_content_ptr, history_content_ptr);
    assert_ne!(
        first.messages.last().unwrap() as *const _,
        second.messages.last().unwrap() as *const _,
        "pending delta belongs to each build rather than the committed backing"
    );
}

fn workload_messages(message_count: usize, tool_result_every: Option<usize>) -> Vec<Message> {
    (0..message_count)
        .map(|index| {
            if tool_result_every.is_some_and(|interval| index % interval == 0) {
                tool_result_message(64 * 1_024).0
            } else {
                Message::user(format!(
                    "message {index}: Context 基线 **Markdown** 与 Unicode ✓"
                ))
            }
        })
        .collect()
}

#[tokio::test]
#[ignore = "性能基线；手动运行：cargo test -p context --release context_build_release_workload -- --ignored --nocapture"]
#[allow(clippy::print_stdout)]
async fn context_build_release_workload() {
    const SAMPLES: usize = 20;
    let scenarios = [
        ("messages-100", 100, None),
        ("messages-500", 500, None),
        ("messages-1000", 1_000, None),
        ("tool-results-64k", 100, Some(10)),
    ];

    println!("\n=== #1418 Context build 性能基线（samples={SAMPLES}）===");
    for (name, message_count, tool_result_every) in scenarios {
        let context = service(
            workload_messages(message_count, tool_result_every),
            message_count as u64,
        );
        let request = request(None);
        let mut wall_samples = Vec::with_capacity(SAMPLES);
        let mut build_samples = Vec::with_capacity(SAMPLES);
        let mut decision_samples = Vec::with_capacity(SAMPLES);
        let mut representative = None;

        for _ in 0..SAMPLES {
            let started = Instant::now();
            let (window, metrics) = capture(context.build_window(&request)).await;
            window.unwrap();
            wall_samples.push(u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX));
            build_samples.push(metrics.build_ns);
            decision_samples.push(metrics.decision_ns);
            representative = Some(metrics);
        }

        let metrics = representative.expect("workload 至少有一个样本");
        let (wall_p50, wall_p95) = percentiles_ns(&wall_samples).unwrap();
        let (build_p50, build_p95) = percentiles_ns(&build_samples).unwrap();
        let (decision_p50, decision_p95) = percentiles_ns(&decision_samples).unwrap();
        assert_eq!(metrics.final_messages, message_count + 1);
        assert_eq!(metrics.snapshot_messages, message_count);
        assert_eq!(metrics.snapshot_committed_steps, message_count);
        assert_eq!(metrics.snapshot_shared_messages, message_count);
        assert_eq!(metrics.build_calls, 1);
        assert!(metrics.estimated_total_tokens > 0);
        println!(
            "scenario={name} messages={} shared_steps={} shared_messages={} tool_results={} tool_result_bytes={} estimated_tokens={} | wall_p50/p95={:.3}/{:.3}ms build_p50/p95={:.3}/{:.3}ms decision_p50/p95={:.3}/{:.3}ms",
            metrics.final_messages,
            metrics.snapshot_committed_steps,
            metrics.snapshot_shared_messages,
            metrics.tool_result_blocks,
            metrics.tool_result_content_bytes,
            metrics.estimated_total_tokens,
            wall_p50 as f64 / 1_000_000.0,
            wall_p95 as f64 / 1_000_000.0,
            build_p50 as f64 / 1_000_000.0,
            build_p95 as f64 / 1_000_000.0,
            decision_p50 as f64 / 1_000_000.0,
            decision_p95 as f64 / 1_000_000.0,
        );
    }
}

// ── 用户输入时间前缀渲染（LLM 视图，canonical 不变）────────────

fn fixed_user_input_time() -> chrono::DateTime<chrono::FixedOffset> {
    use chrono::TimeZone;
    chrono::FixedOffset::east_opt(8 * 3600)
        .expect("UTC+8 offset 必须存在")
        .with_ymd_and_hms(2026, 6, 15, 14, 30, 5)
        .single()
        .expect("固定测试时刻必须唯一")
}

#[test]
fn render_user_input_timestamp_prefixes_user_text_with_offset() {
    let message =
        share::message::Message::user("hello").with_user_input_timestamp(fixed_user_input_time());

    let rendered =
        render_user_input_timestamp_prefix(&message).expect("带输入时刻的 user 消息必须加时间前缀");

    assert_eq!(rendered.text_content(), "[2026-06-15 14:30 +0800]: hello");
    assert_eq!(
        rendered
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.created_at),
        Some(fixed_user_input_time()),
        "metadata 必须原样保留"
    );
}

#[test]
fn render_user_input_timestamp_skips_messages_without_created_at() {
    let message = share::message::Message::user("plain");

    assert!(render_user_input_timestamp_prefix(&message).is_none());
}

#[test]
fn render_user_input_timestamp_skips_assistant_role() {
    let message = share::message::Message {
        role: share::message::Role::Assistant,
        content: vec![share::message::ContentBlock::Text {
            text: "answer".to_string(),
        }],
        metadata: None,
    }
    .with_user_input_timestamp(fixed_user_input_time());

    assert!(render_user_input_timestamp_prefix(&message).is_none());
}

#[test]
fn render_user_input_timestamp_skips_tool_result_only_user_message() {
    let message = share::message::Message::tool_results(vec![(
        "tool-1".to_string(),
        "result".to_string(),
        false,
    )])
    .with_user_input_timestamp(fixed_user_input_time());

    assert!(render_user_input_timestamp_prefix(&message).is_none());
}

#[test]
fn render_user_input_timestamp_prefixes_only_first_text_block() {
    let message = share::message::Message::user_with_images(
        "hello",
        vec![(
            "[Image #1]".to_string(),
            "AAAA".to_string(),
            "image/png".to_string(),
        )],
    )
    .with_user_input_timestamp(fixed_user_input_time());

    let rendered =
        render_user_input_timestamp_prefix(&message).expect("含图片的 user 文本消息仍须加前缀");

    let first_text = rendered
        .content
        .iter()
        .find_map(|block| match block {
            share::message::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .expect("渲染后必须保留 Text block");
    assert_eq!(first_text, "[2026-06-15 14:30 +0800]: hello");
    let image_blocks = rendered
        .content
        .iter()
        .filter(|block| matches!(block, share::message::ContentBlock::Image { .. }))
        .count();
    assert_eq!(image_blocks, 1, "图片块不得被改动");
}

// ---------------------------------------------------------------------------
// Reminder 统一管线（07-reminder-pipeline.md）：build_window 集成
// ---------------------------------------------------------------------------

/// #2146 数据化：构造事实（载荷用 GuidanceSourcesChanged，渲染含路径文本）。
fn guidance_fact(
    kind: crate::domain::reminder::ReminderKind,
    refresh: crate::domain::reminder::RefreshTrigger,
    placement: crate::domain::reminder::ReminderPlacement,
    body: &str,
) -> crate::domain::reminder::ReminderFactData {
    crate::domain::reminder::ReminderFactData {
        kind,
        policy: crate::domain::reminder::ReminderPolicy {
            refresh,
            placement,
            inject: crate::domain::reminder::InjectBehavior {
                dedup: crate::domain::reminder::ReminderDedup::SkipIfUnchanged,
                priority: crate::domain::reminder::ReminderPriority::task_state(),
            },
            compact: crate::domain::reminder::CompactBehavior::Reinstate,
        },
        enqueue: crate::domain::reminder::ReminderEnqueue::Snapshot,
        lifetime: crate::domain::reminder::ReminderFactLifetime::Snapshot,
        rollback_keys: Vec::new(),
        data: serde_json::to_string(
            &crate::domain::InvocationReminderData::GuidanceSourcesChanged {
                paths: vec![body.to_string()],
            },
        )
        .expect("载荷序列化"),
    }
}

#[tokio::test]
async fn build_window_injects_reminder_pipeline_tail_and_system_tail() {
    let tail_kind = crate::domain::reminder::ReminderKind::task_progress();
    let system_kind = crate::domain::reminder::ReminderKind::new("model_guidance_mismatch");
    let service = service(vec![], 1);
    let run_id = request(None).run_id;
    crate::ports::ReminderControlPort::create_reminder_pipeline(
        &service,
        run_id.clone(),
        vec![tail_kind.clone(), system_kind.clone()],
    );
    crate::ports::ReminderControlPort::push_reminder_fact(
        &service,
        &run_id,
        guidance_fact(
            tail_kind,
            crate::domain::reminder::RefreshTrigger::OnRunStart,
            crate::domain::reminder::ReminderPlacement::TailUserMessage,
            "total=2 completed=1",
        ),
    );
    crate::ports::ReminderControlPort::push_reminder_fact(
        &service,
        &run_id,
        guidance_fact(
            system_kind,
            crate::domain::reminder::RefreshTrigger::OnRunStart,
            crate::domain::reminder::ReminderPlacement::SystemTail,
            "session=a run=b",
        ),
    );
    crate::ports::ReminderControlPort::reminder_run_started(&service, &run_id);

    let window = service
        .build_window(&request(None))
        .await
        .expect("构建 window");

    let tail_user = window
        .messages
        .iter()
        .rev()
        .filter(|message| matches!(message.role, share::message::Role::User))
        .flat_map(|message| message.content.iter())
        .filter_map(|content_block| match content_block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .find(|text| text.contains("kind=\"task-progress\""))
        .expect("尾部 user message 含 reminder 块");
    assert!(tail_user.contains("total=2 completed=1"));

    let reminder_block = window
        .system_blocks
        .iter()
        .find(|block| block.kind == "reminder")
        .expect("SystemTail reminder 进 system blocks");
    assert!(reminder_block.cacheable);
    assert!(!reminder_block.cache_break);
    assert!(reminder_block
        .content
        .contains("kind=\"model-guidance-mismatch\""));

    crate::ports::ReminderControlPort::drop_reminder_pipeline(&service, &run_id);
    let window_after_drop = service
        .build_window(&request(None))
        .await
        .expect("销毁后构建 window");
    assert!(
        !window_after_drop
            .system_blocks
            .iter()
            .any(|block| block.kind == "reminder"),
        "句柄销毁后不再注入"
    );
}

/// 提取 window 全部 user 消息文本（断言注入用）。
fn window_text(window: &crate::domain::ContextWindowData) -> String {
    window
        .messages
        .iter()
        .filter(|message| matches!(message.role, share::message::Role::User))
        .flat_map(|message| message.content.iter())
        .filter_map(|content_block| match content_block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `OnUserMessage` 触发的测试 source。

#[tokio::test]
async fn reminder_user_message_received_enqueues_snapshot_into_window() {
    let service = service(vec![], 1);
    let run_id = request(None).run_id;
    let recall_kind = crate::domain::reminder::ReminderKind::memory_recall();
    crate::ports::ReminderControlPort::create_reminder_pipeline(
        &service,
        run_id.clone(),
        vec![recall_kind.clone()],
    );
    crate::ports::ReminderControlPort::push_reminder_fact(
        &service,
        &run_id,
        guidance_fact(
            recall_kind,
            crate::domain::reminder::RefreshTrigger::OnUserMessage,
            crate::domain::reminder::ReminderPlacement::TailUserMessage,
            "召回的记忆内容",
        ),
    );

    let before = service
        .build_window(&request(None))
        .await
        .expect("构建 window");
    assert!(
        !window_text(&before).contains("召回的记忆内容"),
        "未触发用户消息事件前不得注入"
    );

    crate::ports::ReminderControlPort::reminder_user_message_received(&service, &run_id);

    let after = service
        .build_window(&request(None))
        .await
        .expect("构建 window");
    assert!(
        window_text(&after).contains("召回的记忆内容"),
        "用户消息事件触发后应注入"
    );
}

#[tokio::test]
async fn append_and_persist_prepends_pending_reminder_before_step_messages() {
    // #1848：注入轮的 reminder 在 step 收口随 append_and_persist 提交——
    // 插入提交消息头部（canonical 顺序 u(已落) → R → a/tool），
    // 使下一请求 [.., u, R, a, ..] 前缀逐 token 稳定（cache 命中）。
    let tail_kind = crate::domain::reminder::ReminderKind::task_progress();
    let baseline = Arc::new(BaselineSession {
        revision: SessionRevision::new(1),
        messages: ContextMessages::from_committed_steps(Vec::new(), Vec::new()),
        active_summary: None,
        committed_compaction: false,
        finalized_appends: std::sync::Mutex::new(Vec::new()),
    });
    let service = ContextApplicationService::new(
        baseline.clone(),
        Arc::new(BaselinePrompt),
        Arc::new(BaselineMemory),
    );
    let context_request = request(None);
    let run_id = context_request.run_id.clone();
    crate::ports::ReminderControlPort::create_reminder_pipeline(
        &service,
        run_id.clone(),
        vec![tail_kind.clone()],
    );
    crate::ports::ReminderControlPort::push_reminder_fact(
        &service,
        &run_id,
        guidance_fact(
            tail_kind,
            crate::domain::reminder::RefreshTrigger::OnRunStart,
            crate::domain::reminder::ReminderPlacement::TailUserMessage,
            "total=2 completed=1",
        ),
    );
    crate::ports::ReminderControlPort::reminder_run_started(&service, &run_id);
    let window = service
        .build_window(&context_request)
        .await
        .expect("构建 window");
    assert!(
        window
            .messages
            .iter()
            .any(|message| message.text_content().contains("kind=\"task-progress\"")),
        "注入轮视图含 reminder"
    );

    let mut recorded = crate::domain::ContextAppendData {
        session_id: context_request.session_id.clone(),
        expected_revision: window.backing_revision,
        run_id: run_id.clone(),
        step_id: context_request.step_id.clone(),
        source_request_id: context_request.request_id.clone(),
        finalize_cause: crate::domain::FinalizeCause::Completed,
        duration_ms: None,
        messages: vec![Message::placeholder(share::message::Role::Assistant)],
        receipts: vec![],
        api_input_tokens: Some(120),
    };
    crate::ports::ContextAppendPort::append_and_persist(&service, &recorded)
        .await
        .expect("提交");

    // 第二次提交（无新注入）。
    recorded.messages = vec![Message::placeholder(share::message::Role::Assistant)];
    crate::ports::ContextAppendPort::append_and_persist(&service, &recorded)
        .await
        .expect("第二次提交");

    crate::ports::ReminderControlPort::drop_reminder_pipeline(&service, &run_id);

    let appends = baseline
        .finalized_appends
        .lock()
        .expect("finalized appends lock poisoned")
        .clone();
    assert_eq!(appends.len(), 2, "两次 append 均到达 session");
    assert_eq!(
        appends[0].len(),
        2,
        "第一次提交 = [reminder, step 消息]（Context 内部 flush 插入头部）"
    );
    assert!(
        appends[0][0].is_reminder_message(),
        "reminder 为第一条（canonical 顺序 u → R → a）"
    );
    match &appends[0][0].content[0] {
        share::message::ContentBlock::Reminder { kind, .. } => {
            assert_eq!(kind, "task-progress");
        }
        other => panic!("期望 Reminder block，得到 {other:?}"),
    }
    assert!(!appends[0][1].is_reminder_message(), "原 step 消息保持在后");
    assert_eq!(appends[1].len(), 1, "第二次提交（无新注入）不重复插入");
}
