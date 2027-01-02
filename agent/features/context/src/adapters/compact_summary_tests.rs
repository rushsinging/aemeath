use super::*;
use async_trait::async_trait;
use provider::{
    LlmInvokePort, LlmTextOutputData, ModelInfo, ProviderError, ProviderErrorKind,
    ProviderResponseStream, TokenUsageData,
};
use share::message::{ContentBlock, Message, MessageMetadata, MessageSource, Role};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn valid_markdown(objective: &str, constraints: &str, evidence: &str, risks: &str) -> String {
    format!(
        "## User Constraints & Decisions\n{constraints}\n\n\
         ## Current Objective\n- {objective}\n\n\
         ## Completed Work & Evidence\n{evidence}\n\n\
         ## Open Decisions / Risks\n{risks}\n\n\
         ## Continuation Status\n- Continue — active task remains."
    )
}

#[derive(Clone)]
struct ScriptedInvoker {
    responses: Arc<Mutex<std::collections::VecDeque<Result<LlmTextOutputData, ProviderError>>>>,
    prompts: Arc<Mutex<Vec<String>>>,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
    delay_ms: u64,
}

impl ScriptedInvoker {
    fn from_texts(texts: Vec<&str>) -> Self {
        let queue = texts
            .into_iter()
            .map(|text| {
                Ok(LlmTextOutputData {
                    text: text.to_owned(),
                    completion_reason: Some("stop".to_owned()),
                    token_usage: Some(TokenUsageData {
                        input_tokens: Some(120),
                        output_tokens: Some(60),
                        reasoning_tokens: Some(20),
                        cache_read_tokens: None,
                        cache_write_tokens: None,
                    }),
                    text_delta_count: 1,
                    non_text_delta_count: 0,
                    stream_completed: true,
                })
            })
            .collect();
        Self {
            responses: Arc::new(Mutex::new(queue)),
            prompts: Arc::new(Mutex::new(Vec::new())),
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: Arc::new(AtomicUsize::new(0)),
            delay_ms: 0,
        }
    }

    fn from_results(results: Vec<Result<LlmTextOutputData, ProviderError>>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(results.into())),
            prompts: Arc::new(Mutex::new(Vec::new())),
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: Arc::new(AtomicUsize::new(0)),
            delay_ms: 0,
        }
    }

    fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }

    fn captured_prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }

    fn max_concurrent(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LlmInvokePort for ScriptedInvoker {
    async fn invoke_stream(
        &self,
        _model: &ModelInfo,
        _request: &provider::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        Err(ProviderError::fatal(
            ProviderErrorKind::UpstreamUnavailable,
            "compact tests call invoke_text directly",
        ))
    }

    async fn invoke_text(
        &self,
        _model: &ModelInfo,
        request: &provider::ProviderRequestData,
    ) -> Result<LlmTextOutputData, ProviderError> {
        if request.cancellation.is_cancelled() {
            return Err(ProviderError::cancelled());
        }
        let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(active, Ordering::SeqCst);
        let prompt_text = request
            .messages
            .iter()
            .map(Message::text_content)
            .collect::<Vec<_>>()
            .join("\n---\n");
        self.prompts.lock().unwrap().push(prompt_text);
        if self.delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
        }
        let result = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(ProviderError::fatal(
                    ProviderErrorKind::UpstreamUnavailable,
                    "scripted response exhausted",
                ))
            });
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        result
    }
}

fn test_binding(
    invoker: Arc<dyn LlmInvokePort>,
    compact_context_window: Option<usize>,
    max_concurrency: usize,
) -> crate::domain::CompactLlmBinding {
    crate::domain::CompactLlmBinding {
        invoker,
        model: ModelInfo {
            provider: "test-provider".to_owned(),
            model: "test-model".to_owned(),
            supports_tools: false,
            supports_parallel_tool_calls: false,
            supports_streaming: true,
            supported_reasoning: Vec::new(),
            server_effort_map: Vec::new(),
            context_limit: compact_context_window,
            output_limit: Some(4096),
        },
        max_output_tokens: 4096,
        compact_context_window,
        max_concurrency,
        reasoning: share::reasoning::ReasoningLevel::Low,
    }
}

fn conversation_turn(user: &str, assistant: &str) -> [Message; 2] {
    [
        Message::user(user),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: assistant.to_owned(),
            }],
            metadata: None,
        },
    ]
}

#[test]
fn build_compact_request_formats_roles_strips_timestamps_and_previous_mechanical_blocks() {
    let previous = format!(
        "{}\n\n## Resume Cursor\n\
         - Prior user turn: 早期背景\n\
         - Latest user input: 旧输入\n\
         - tool-receipt-v1 {{\"tool\":\"Read\",\"call\":[1,0,0],\"result\":[1,1,0],\"is_error\":false}}\n\n\
         ## Current Task State\n■ [task:1] 旧任务",
        valid_markdown("旧目标", "- 禁止直推 main", "- 读取 a.rs", "- None.")
    );
    let messages = vec![
        Message::user("[2027-01-01 12:00 +0800]: 优化索引缓存查询延迟"),
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "system note".to_owned(),
            }],
            metadata: Some(MessageMetadata {
                source: MessageSource::SystemGenerated,
                ..Default::default()
            }),
        },
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    thinking: "internal secret thinking".to_owned(),
                    signature: None,
                },
                ContentBlock::ToolUse {
                    id: "call_1".to_owned(),
                    name: "Bash".to_owned(),
                    input: serde_json::json!({"command": "cargo test"}),
                },
            ],
            metadata: None,
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".to_owned(),
                content: serde_json::Value::String("boom".to_owned()),
                text: None,
                is_error: true,
            }],
            metadata: None,
        },
    ];

    let request = build_compact_request(&messages, Some(&previous), 2_000);
    assert_eq!(request.len(), 1);
    let text = request[0].text_content();
    assert_eq!(text.matches("<conversation_history>").count(), 1);
    assert_eq!(text.matches("<previous_summary>\n").count(), 1);
    assert!(text.contains("[User]: 优化索引缓存查询延迟"));
    assert!(!text.contains("[2027-01-01 12:00 +0800]:"));
    assert!(text.contains("[SystemGenerated]: system note"));
    assert!(text.contains("[Assistant calls Bash]"));
    assert!(text.contains("[tool error]: boom"));
    assert!(!text.contains("internal secret thinking"));
    // 上一轮的纯叙事保留，机械附块与 Task Companion 必须剥离。
    assert!(text.contains("禁止直推 main"));
    assert!(!text.contains("Prior user turn:"));
    assert!(!text.contains("tool-receipt-v1"));
    assert!(!text.contains("■ [task:1] 旧任务"));
    assert!(!text.contains("Return JSON only"));
    assert!(text.contains("Never claim an earlier request is done"));
    assert!(
        !text.contains("Write the complete five-section Markdown summary now."),
        "build_compact_request must not append redundant trailing wrapper prose"
    );
    assert!(
        !text.contains("Integrate `<previous_summary>` with the newer conversation history below"),
        "build_compact_request must not duplicate previous_summary merge instructions already in COMPACT_PROMPT"
    );
}

#[test]
fn compact_prompts_stay_concise_while_preserving_anti_bloat_and_safety_rules() {
    assert!(
        COMPACT_PROMPT.len() <= 1_450,
        "COMPACT_PROMPT grew too large: {} bytes",
        COMPACT_PROMPT.len()
    );
    assert!(
        COMPACT_REDUCE_PROMPT.len() <= 520,
        "COMPACT_REDUCE_PROMPT grew too large: {} bytes",
        COMPACT_REDUCE_PROMPT.len()
    );
    assert!(
        COMPACT_CONDENSE_PROMPT.len() <= 380,
        "COMPACT_CONDENSE_PROMPT grew too large: {} bytes",
        COMPACT_CONDENSE_PROMPT.len()
    );

    for heading in [
        "## User Constraints & Decisions",
        "## Current Objective",
        "## Completed Work & Evidence",
        "## Open Decisions / Risks",
        "## Continuation Status",
    ] {
        assert!(COMPACT_PROMPT.contains(heading));
        assert!(COMPACT_REDUCE_PROMPT.contains(heading));
    }
    assert!(COMPACT_PROMPT.contains("ONE dense bullet"));
    assert!(COMPACT_PROMPT.contains("Never detach an action from its target object"));
    assert!(COMPACT_PROMPT.contains("never invent missing-parameter checklists"));
    assert!(COMPACT_PROMPT.contains("no cross-section repetition"));
    assert!(COMPACT_PROMPT.contains("Strictly `- None.` if none."));
    assert!(COMPACT_PROMPT.contains("## Resume Cursor"));
    assert!(COMPACT_PROMPT.contains("## Current Task State"));
}

#[test]
fn compact_window_and_budget_respect_step_boundaries_and_tool_pairs() {
    assert!(compact_window(4).is_none());
    let window = compact_window(10).expect("10 messages must produce compact window");
    assert_eq!(window.head_protect, 2);
    assert_eq!(window.keep_recent, 4);
    assert_eq!(window.split_point, 6);

    let mut messages = (0..10)
        .map(|index| Message::user(format!("msg-{index}")))
        .collect::<Vec<_>>();
    // 放一条孤儿 ToolResult 在 split_point 上，验证配对保护后移。
    messages[6] = Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "orphan".to_owned(),
            content: serde_json::Value::String("res".to_owned()),
            text: None,
            is_error: false,
        }],
        metadata: None,
    };
    let bounded = compact_window_with_budget(&messages, &[0, 4, 6, 8], 10_000)
        .expect("bounded window must skip orphan tool result");
    assert!(bounded.split_point >= 7);
}

#[tokio::test]
async fn single_chunk_and_double_cut_full_rewrite_updates_objective_and_preserves_trail() {
    let cut1_md = valid_markdown(
        "优化索引缓存查询延迟到亚毫秒级；创建需求单关联 v0.9 并提交变更评审（均未执行）",
        "- None.",
        "- None.",
        "- None.",
    );
    let cut2_md = valid_markdown(
        "优化索引缓存查询延迟到亚毫秒级，创建需求单关联 v0.9 并提交变更评审；随后等待流水线通过、合入、打包发布并清理临时目录（前置建单与提审尚无执行证据，仍为待办）",
        "- None.",
        "- None.",
        "- BackgroundProcessWatch 报错",
    );
    let invoker = Arc::new(ScriptedInvoker::from_texts(vec![&cut1_md, &cut2_md]));
    let binding = test_binding(invoker.clone(), Some(32_000), 2);
    let cancel = CancellationToken::new();

    // 第一次压缩
    let mut messages = Vec::new();
    messages.extend(conversation_turn(
        "索引缓存查询延迟还是偏高，正常应该压到亚毫秒级",
        "了解，我来排查。",
    ));
    messages.extend(conversation_turn(
        "建需求单挂 v0.9 并提交变更评审",
        "好的。",
    ));
    messages.extend(conversation_turn("tail-1", "ack-1"));
    messages.extend(conversation_turn("tail-2", "ack-2"));

    let cut1 = compact_messages_with_llm(
        &messages,
        None,
        32_000,
        Some(&binding),
        None,
        None,
        &cancel,
        CompactTail::unbounded(),
    )
    .await
    .expect("first cut must commit");
    assert_eq!(cut1.quality, CompactSummaryQuality::Llm);
    assert_eq!(cut1.metrics.chunk_count, 1);
    assert_eq!(cut1.metrics.provider.provider_calls, 1);
    assert!(!cut1.summary.contains("- Next action:"));
    let cut1_view = cut1.historical_context();
    assert!(cut1_view.contains("索引缓存查询延迟还是偏高，正常应该压到亚毫秒级"));
    assert!(cut1_view.contains("建需求单挂 v0.9 并提交变更评审"));

    // 第二次压缩：传入 cut1.summary，验证 <previous_summary> 仅含纯叙事且目标完整更新。
    let mut cut2_messages = Vec::new();
    cut2_messages.extend(conversation_turn(
        "等流水线通过后合入，重新打包二进制并清掉临时目录",
        "收到。",
    ));
    cut2_messages.extend(conversation_turn("extra-1", "ack-e1"));
    cut2_messages.extend(conversation_turn("tail-3", "ack-3"));
    cut2_messages.extend(conversation_turn("tail-4", "ack-4"));

    let cut2 = compact_messages_with_llm(
        &cut2_messages,
        Some(&cut1.summary),
        32_000,
        Some(&binding),
        None,
        None,
        &cancel,
        CompactTail::unbounded(),
    )
    .await
    .expect("second cut must commit");
    assert_eq!(cut2.quality, CompactSummaryQuality::Llm);
    let prompts = invoker.captured_prompts();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("<previous_summary>"));
    assert!(!prompts[1].contains("Prior user turn:"));

    let cut2_view = cut2.historical_context();
    assert!(cut2_view.contains("前置建单与提审尚无执行证据"));
    assert!(cut2_view.contains("索引缓存查询延迟还是偏高，正常应该压到亚毫秒级"));
    assert!(cut2_view.contains("建需求单挂 v0.9 并提交变更评审"));
    assert!(cut2_view.contains("等流水线通过后合入，重新打包二进制并清掉临时目录"));
    assert!(!cut2_view.contains("- Next action:"));
}

#[tokio::test]
async fn multi_chunk_map_runs_concurrently_sends_previous_only_to_chunk_zero_and_reduces() {
    let chunk0_md = valid_markdown(
        "早期目标：拆分索引模块",
        "- 禁止改动公开接口",
        "- 已读 index.rs",
        "- None.",
    );
    let chunk1_md = valid_markdown(
        "当前目标：补齐分区迁移测试",
        "- None.",
        "- 新增 migration.rs",
        "- None.",
    );
    let merged_md = valid_markdown(
        "拆分索引模块并补齐分区迁移测试",
        "- 禁止改动公开接口",
        "- 已读 index.rs\n- 新增 migration.rs",
        "- None.",
    );
    let invoker = Arc::new(
        ScriptedInvoker::from_texts(vec![&chunk0_md, &chunk1_md, &merged_md]).with_delay_ms(40),
    );
    // compact_context_window 设为 4_000 使早期消息分成 2 块。
    let binding = test_binding(invoker.clone(), Some(4_000), 4);
    let cancel = CancellationToken::new();

    let mut messages = Vec::new();
    for index in 0..8 {
        messages.push(Message::user(format!(
            "user-chunk-{index}: {}",
            "long-context-segment ".repeat(450)
        )));
    }
    let previous = valid_markdown("旧主目标", "- 禁止改动公开接口", "- None.", "- None.");
    let stages = Arc::new(Mutex::new(Vec::<CompactStageData>::new()));
    let stages_clone = Arc::clone(&stages);
    let progress = move |stage: CompactStageData, _work: CompactWorkData| {
        stages_clone.lock().unwrap().push(stage);
    };

    let result = compact_messages_with_llm(
        &messages,
        Some(&previous),
        64_000,
        Some(&binding),
        Some(&progress),
        None,
        &cancel,
        CompactTail::unbounded(),
    )
    .await
    .expect("multi-chunk map-reduce must succeed");

    assert_eq!(result.quality, CompactSummaryQuality::Llm);
    assert!(result.metrics.chunk_count >= 2);
    assert!(
        invoker.max_concurrent() >= 2,
        "map chunks must execute concurrently, got {}",
        invoker.max_concurrent()
    );
    let prompts = invoker.captured_prompts();
    assert_eq!(prompts.len(), result.metrics.chunk_count + 1);
    let previous_count = prompts
        .iter()
        .filter(|prompt| prompt.contains("<previous_summary>\n"))
        .count();
    assert_eq!(
        previous_count, 1,
        "only chunk 0 should receive <previous_summary>"
    );
    assert!(prompts
        .last()
        .unwrap()
        .contains("<chunk_summary index=\"1\">"));
    assert!(result.summary.contains("拆分索引模块并补齐分区迁移测试"));
    assert!(result.summary.contains("禁止改动公开接口"));
    let recorded_stages = stages.lock().unwrap();
    assert!(recorded_stages.contains(&CompactStageData::Mapping));
    assert!(recorded_stages.contains(&CompactStageData::Reducing));
    assert!(recorded_stages.contains(&CompactStageData::Finalizing));
}

#[tokio::test]
async fn partial_chunk_failure_falls_back_locally_and_keeps_surviving_llm_chunks() {
    let chunk0_md = valid_markdown("保留块0目标", "- 禁止外网请求", "- 完成块0分析", "- None.");
    let reduced_md = valid_markdown(
        "保留块0目标并吸收块1本地摘录",
        "- 禁止外网请求",
        "- 完成块0分析",
        "- 块1走本地摘录",
    );
    let ok_output = |text: &str| {
        Ok(LlmTextOutputData {
            text: text.to_owned(),
            completion_reason: Some("stop".to_owned()),
            token_usage: None,
            text_delta_count: 1,
            non_text_delta_count: 0,
            stream_completed: true,
        })
    };
    let invoker = Arc::new(ScriptedInvoker::from_results(vec![
        ok_output(&chunk0_md),
        Err(ProviderError::fatal(
            ProviderErrorKind::UpstreamUnavailable,
            "chunk 1 boom",
        )),
        ok_output(&reduced_md),
    ]));
    // 串行并发=1 确保响应顺序确定性映射到 chunk0 / chunk1 / reduce。
    let binding = test_binding(invoker, Some(4_000), 1);
    let cancel = CancellationToken::new();

    let messages = (0..8)
        .map(|index| {
            Message::user(format!(
                "user-msg-{index}: {}",
                "chunk-padding-segment ".repeat(450)
            ))
        })
        .collect::<Vec<_>>();

    let result = compact_messages_with_llm(
        &messages,
        None,
        64_000,
        Some(&binding),
        None,
        None,
        &cancel,
        CompactTail::unbounded(),
    )
    .await
    .expect("partial fallback must still commit");

    assert_eq!(result.metrics.degraded_chunks, 1);
    assert!(matches!(
        result.quality,
        CompactSummaryQuality::PartialMapFallback {
            degraded_chunks: 1,
            ..
        }
    ));
    assert!(result.summary.contains("保留块0目标并吸收块1本地摘录"));
}

#[tokio::test]
async fn empty_response_retries_once_and_headingless_output_repairs_once() {
    let repaired = valid_markdown("完成格式修复后的目标", "- None.", "- None.", "- None.");
    let invoker = Arc::new(ScriptedInvoker::from_texts(vec![
        "   ",
        "{\"facts\":[]}",
        &repaired,
    ]));
    let binding = test_binding(invoker.clone(), Some(32_000), 1);
    let cancel = CancellationToken::new();
    let messages = (0..8)
        .map(|index| Message::user(format!("turn-{index}")))
        .collect::<Vec<_>>();

    let result = compact_messages_with_llm(
        &messages,
        None,
        32_000,
        Some(&binding),
        None,
        None,
        &cancel,
        CompactTail::unbounded(),
    )
    .await
    .expect("empty retry + format repair must succeed");

    assert_eq!(result.quality, CompactSummaryQuality::Llm);
    assert_eq!(invoker.captured_prompts().len(), 3);
    assert!(result.summary.contains("完成格式修复后的目标"));
}

#[tokio::test]
async fn oversized_llm_summary_condenses_and_falls_back_to_deterministic_trim() {
    let huge_evidence = (0..180)
        .map(|index| format!("- 详细日志 {index}: {}", "冗余内容 ".repeat(20)))
        .collect::<Vec<_>>()
        .join("\n");
    let huge_md = valid_markdown(
        "保底目标必须留存",
        "- 禁止删除主仓",
        &huge_evidence,
        "- None.",
    );
    // 模拟精简轮未能缩到预算，验证最终确定性裁剪接管并标记 LlmWithLocalBudgetDegradation。
    let still_huge_md = valid_markdown(
        "保底目标必须留存",
        "- 禁止删除主仓",
        &huge_evidence[..huge_evidence.len() / 2],
        "- None.",
    );
    let invoker = Arc::new(ScriptedInvoker::from_texts(vec![
        &huge_md,
        &still_huge_md,
        &still_huge_md,
    ]));
    let binding = test_binding(invoker, Some(32_000), 1);
    let cancel = CancellationToken::new();
    let messages = (0..8)
        .map(|index| Message::user(format!("request-{index}")))
        .collect::<Vec<_>>();

    let result = compact_messages_with_llm(
        &messages,
        None,
        16_000,
        Some(&binding),
        None,
        None,
        &cancel,
        CompactTail::unbounded(),
    )
    .await
    .expect("oversized summary must converge cleanly instead of failing");

    assert_eq!(
        result.quality,
        CompactSummaryQuality::LlmWithLocalBudgetDegradation
    );
    assert!(result.metrics.refresh_rounds >= 1);
    let budget = crate::domain::token_budget::summary_budget(16_000);
    assert!(
        crate::domain::token_budget::estimate_tokens(&result.summary) <= budget,
        "summary must fit within budget {budget}"
    );
    assert!(result.summary.contains("保底目标必须留存"));
}

#[tokio::test]
async fn cancelled_compact_returns_cancelled_without_local_fallback() {
    let invoker = Arc::new(ScriptedInvoker::from_texts(vec![]));
    let binding = test_binding(invoker, Some(32_000), 1);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let messages = (0..8)
        .map(|index| Message::user(format!("msg-{index}")))
        .collect::<Vec<_>>();

    let outcome = compact_messages_with_llm(
        &messages,
        None,
        32_000,
        Some(&binding),
        None,
        None,
        &cancel,
        CompactTail::unbounded(),
    )
    .await;
    assert_eq!(
        outcome.unwrap_err(),
        crate::domain::CompactSkipReason::Cancelled
    );
}

#[test]
fn percentile_ms_handles_empty_and_sorted_samples() {
    assert_eq!(percentile_ms(&[], 0.95), 0);
    assert_eq!(percentile_ms(&[10, 20, 30, 40, 50], 0.50), 30);
    assert_eq!(percentile_ms(&[10, 20, 30, 40, 50], 0.95), 50);
}

#[tokio::test]
async fn reduce_failure_with_zero_degraded_chunks_reports_local_fallback_and_single_headings() {
    let chunk0_md = valid_markdown(
        "早期块目标：梳理索引读取",
        "- 禁止修改公开接口",
        "- 已读取 index.rs",
        "- None.",
    );
    let chunk1_md = valid_markdown(
        "最新块目标：修复迁移边界并补测试",
        "- 禁止修改公开接口\n- 保持向后兼容",
        "- 已新增 migration.rs",
        "- staging 尚未验证",
    );
    let ok_output = |text: &str| {
        Ok(LlmTextOutputData {
            text: text.to_owned(),
            completion_reason: Some("stop".to_owned()),
            token_usage: Some(TokenUsageData {
                input_tokens: Some(100),
                output_tokens: Some(40),
                reasoning_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
            }),
            text_delta_count: 1,
            non_text_delta_count: 0,
            stream_completed: true,
        })
    };
    let invoker = Arc::new(ScriptedInvoker::from_results(vec![
        ok_output(&chunk0_md),
        ok_output(&chunk1_md),
        Err(ProviderError::fatal(
            ProviderErrorKind::UpstreamUnavailable,
            "reduce stage failed",
        )),
    ]));
    let binding = test_binding(invoker, Some(4_000), 1);
    let cancel = CancellationToken::new();
    let messages = (0..8)
        .map(|index| {
            Message::user(format!(
                "reduce-fallback-{index}: {}",
                "chunk-padding-segment ".repeat(450)
            ))
        })
        .collect::<Vec<_>>();

    let result = compact_messages_with_llm(
        &messages,
        None,
        64_000,
        Some(&binding),
        None,
        None,
        &cancel,
        CompactTail::unbounded(),
    )
    .await
    .expect("reduce failure must degrade cleanly without aborting");

    assert_eq!(result.metrics.degraded_chunks, 0);
    assert!(
        matches!(result.quality, CompactSummaryQuality::LocalFallback(_)),
        "reduce failure with 0 degraded map chunks must report LocalFallback, got {:?}",
        result.quality
    );
    assert_eq!(result.summary.matches("## Current Objective").count(), 1);
    assert!(!result.summary.contains("\n---\n"));
    assert!(result.summary.contains("最新块目标：修复迁移边界并补测试"));
    assert!(result.summary.contains("禁止修改公开接口"));
}

#[tokio::test]
async fn compact_messages_with_llm_appends_task_snapshot_companion() {
    let summary_md = valid_markdown("推进压缩清理", "- None.", "- 完成首轮梳理", "- None.");
    let invoker = Arc::new(ScriptedInvoker::from_texts(vec![&summary_md]));
    let binding = test_binding(invoker, Some(32_000), 1);
    let cancel = CancellationToken::new();
    let messages = (0..8)
        .map(|index| Message::user(format!("task-turn-{index}")))
        .collect::<Vec<_>>();
    let snapshot = task::CompactTaskSnapshotData::active(
        1,
        1,
        "实现压缩任务拼接",
        vec![task::CompactTaskItemData::in_progress(
            1,
            "实现压缩任务拼接",
        )],
    );

    let result = compact_messages_with_llm(
        &messages,
        None,
        32_000,
        Some(&binding),
        None,
        Some(&snapshot),
        &cancel,
        CompactTail::unbounded(),
    )
    .await
    .expect("direct compact_messages_with_llm with task snapshot must succeed");

    assert_eq!(result.summary.matches("## Current Task State").count(), 1);
    assert!(result.summary.contains("■ [task:1 seq:1] 实现压缩任务拼接"));
}
