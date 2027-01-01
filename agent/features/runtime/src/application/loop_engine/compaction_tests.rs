//! 自动压缩用户回执测试。
//!
//! 目标：
//! - 自动压缩的真实失败、熔断、取消、质量降级/回退经既有可见通道
//!   （`RuntimeStreamEvent::SystemMessage`）送达，并且可区分、脱敏；
//! - 正常成功与预期保护/版本冲突不刷屏；
//! - 自动与手动共用同源格式化，手动既有文案保持兼容。

use std::collections::HashMap;
use std::sync::Arc;

use context::compact::{CompactResult, CompactSkipReason, CompactSummaryQuality};
use sdk::{RunId, RunStepId};
use share::config::domain::snapshot::ConfigSnapshot;
use share::config::Config;
use share::message::Message;
use tokio_util::sync::CancellationToken;

use crate::application::loop_engine::chat::RuntimeStreamEvent;
use crate::application::run::execution_state::RunExecutionState;
use crate::application::run::run_factory_support::doubles::RecordingEventSink;
use crate::application::run::run_factory_support::SessionRunFixture;
use crate::ports::{
    CompactOutcome, CompactionDecisionData, ContextPortError, ContextRequestData,
    ContextWindowData, DecisionReason, InteractionRequestId, Language, SessionId, SessionRevision,
    SystemBlock, TokenBudget, Urgency,
};

use super::{
    automatic_compact_receipt, compact_committed_notice, compact_skipped_notice,
    CompactionCoordinator, NoopCompactionObserver,
};

fn frozen_request() -> ContextRequestData {
    ContextRequestData {
        session_id: SessionId::new("session"),
        request_id: InteractionRequestId::new("request"),
        run_id: RunId::new("run"),
        step_id: RunStepId::new("step"),
        pending_messages: vec![Message::user("seed")],
        workspace_root: std::path::PathBuf::from("/tmp/workspace"),
        workspace_is_git: false,
        model_id: "fake/model".to_string(),
        effective_reasoning: share::reasoning::ReasoningLevel::Off,
        language: Language::En,
        agent_roles: HashMap::new(),
        config_snapshot: ConfigSnapshot::new(Config::default()),
        context_size: 128_000,
        max_output_tokens: 8_192,
        last_api_total_tokens: None,
        heuristic_calibration: None,
        tool_schemas: vec![],
        tool_schema_tokens: 0,
        sub_agent: None,
    }
}

fn window_with(messages: Vec<Message>) -> ContextWindowData {
    ContextWindowData {
        backing_revision: SessionRevision::new(7),
        system_blocks: vec![SystemBlock {
            kind: "system_prompt".to_string(),
            content: "system".to_string(),
            cacheable: true,
            cache_break: true,
        }],
        messages: messages.into(),
        tool_schemas: vec![],
        token_estimation: TokenBudget::default(),
        compaction_decision: CompactionDecisionData {
            needed: true,
            urgency: Urgency::Must,
            decision_token_count: 0,
            threshold: 0,
            context_size: 200_000,
            effective_window: 180_000,
            reason: DecisionReason::HeuristicFallback,
        },
    }
}

fn committed(quality: CompactSummaryQuality) -> CompactOutcome {
    CompactOutcome::Committed(CompactResult {
        summary: "summary".to_string(),
        recent_messages: vec![],
        source_revision: SessionRevision::new(7),
        quality,
        metrics: Box::default(),
        source_positions: vec![],
        discarded_messages: vec![],
    })
}

const SENSITIVE_PROVIDER_ERROR: &str = "provider raw failure sk-secret-token 401 unauthorized";

#[test]
fn manual_notices_keep_existing_wording() {
    assert_eq!(
        compact_committed_notice(&CompactSummaryQuality::Llm),
        "✓ 上下文压缩完成"
    );
    assert_eq!(
        compact_committed_notice(&CompactSummaryQuality::LocalOnly),
        "✓ 上下文压缩完成（本地摘要）"
    );
    assert_eq!(
        compact_committed_notice(&CompactSummaryQuality::LocalFallback(
            SENSITIVE_PROVIDER_ERROR.to_string()
        )),
        "上下文压缩已回退到本地摘要"
    );
    assert_eq!(
        compact_committed_notice(&CompactSummaryQuality::PartialMapFallback {
            degraded_chunks: 3,
            failure: SENSITIVE_PROVIDER_ERROR.to_string(),
        }),
        "上下文压缩完成，3 个分块回退到本地摘要"
    );
    assert_eq!(
        compact_committed_notice(&CompactSummaryQuality::LlmWithLocalBudgetDegradation),
        "上下文压缩完成，摘要已按预算在本地精简"
    );
    assert_eq!(
        compact_skipped_notice(CompactSkipReason::ResumeProtection),
        "Not enough messages to compact."
    );
    assert_eq!(
        compact_skipped_notice(CompactSkipReason::SummaryDecodeFailed),
        "上下文压缩未提交（summary_decode_failed），保留原会话。"
    );
}

#[test]
fn automatic_receipt_is_silent_for_normal_and_expected_neutral_outcomes() {
    assert!(automatic_compact_receipt(&committed(CompactSummaryQuality::Llm)).is_none());
    for reason in [
        CompactSkipReason::ResumeProtection,
        CompactSkipReason::HookBlocked,
        CompactSkipReason::RevisionConflict,
    ] {
        assert!(
            automatic_compact_receipt(&CompactOutcome::Skipped(reason)).is_none(),
            "{reason:?} 不应产生自动回执"
        );
    }
}

#[test]
fn automatic_receipt_classifies_failure_breaker_and_cancellation_with_stable_labels() {
    for reason in [
        CompactSkipReason::SummaryDecodeFailed,
        CompactSkipReason::BudgetConvergenceFailed,
        CompactSkipReason::SemanticValidationFailed,
    ] {
        let notice = automatic_compact_receipt(&CompactOutcome::Skipped(reason))
            .unwrap_or_else(|| panic!("{reason:?} 必须产生自动回执"));
        assert!(
            notice.contains(reason.label()),
            "自动回执必须包含稳定分类标签：{notice}"
        );
        assert_eq!(notice, compact_skipped_notice(reason));
    }

    let breaker = automatic_compact_receipt(&CompactOutcome::Skipped(
        CompactSkipReason::CircuitBreakerOpen,
    ))
    .expect("真实熔断必须产生自动回执");
    assert!(breaker.contains("circuit_breaker_open"));
    assert_eq!(
        breaker,
        compact_skipped_notice(CompactSkipReason::CircuitBreakerOpen)
    );

    let cancelled =
        automatic_compact_receipt(&CompactOutcome::Skipped(CompactSkipReason::Cancelled))
            .expect("取消必须产生自动回执");
    assert!(cancelled.contains("cancelled"));
    assert_eq!(
        cancelled,
        compact_skipped_notice(CompactSkipReason::Cancelled)
    );
}

#[test]
fn automatic_receipt_reports_degraded_commit_without_leaking_raw_provider_error() {
    for quality in [
        CompactSummaryQuality::LocalOnly,
        CompactSummaryQuality::LlmWithLocalBudgetDegradation,
        CompactSummaryQuality::LocalFallback(SENSITIVE_PROVIDER_ERROR.to_string()),
        CompactSummaryQuality::PartialMapFallback {
            degraded_chunks: 2,
            failure: SENSITIVE_PROVIDER_ERROR.to_string(),
        },
    ] {
        let notice = automatic_compact_receipt(&committed(quality.clone()))
            .unwrap_or_else(|| panic!("{quality:?} 降级必须产生自动回执"));
        assert!(!notice.contains(SENSITIVE_PROVIDER_ERROR));
        assert!(!notice.contains("sk-secret-token"));
        assert_eq!(notice, compact_committed_notice(&quality));
    }
    let partial =
        automatic_compact_receipt(&committed(CompactSummaryQuality::PartialMapFallback {
            degraded_chunks: 2,
            failure: SENSITIVE_PROVIDER_ERROR.to_string(),
        }))
        .expect("部分回退必须产生自动回执");
    assert!(partial.contains("2 个分块回退到本地摘要"));
}

fn harness(
    outcome: Result<CompactOutcome, ContextPortError>,
) -> (
    Arc<RecordingEventSink>,
    crate::application::run::context::RuntimeContext,
) {
    let stub = Arc::new(testkit::context::StubContextService::unavailable("stub"));
    stub.set_compact_outcome(outcome);
    let events = Arc::new(RecordingEventSink::default());
    let runtime_context = SessionRunFixture::builder()
        .with_context_port(crate::ports::ContextPorts::from_service(stub))
        .with_provider_binding(crate::application::reflection::fakes::static_reflection_binding())
        .with_config(ConfigSnapshot::new(Config::default()))
        .with_session_id("session".to_string())
        .with_event_sink((*events).clone())
        .build()
        .create(crate::domain::agent_run::RunSpec::main())
        .expect("pre-compact parent run creation must succeed")
        .context()
        .clone();
    (events, runtime_context)
}

async fn run_automatic_compact(runtime_context: &crate::application::run::context::RuntimeContext) {
    let coordinator = CompactionCoordinator::from_context(runtime_context);
    let mut execution = RunExecutionState::new();
    execution.initialize_for_launch(vec![Message::user("only")], 1);
    execution.replace_context_state(
        frozen_request(),
        Some(window_with(vec![Message::user("only")])),
    );
    let progress = Arc::new(|_: sdk::CompactStageView, _: sdk::CompactWorkView| {});
    coordinator
        .compact(
            &mut execution,
            &mut NoopCompactionObserver,
            progress,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("automatic compact must continue the current Run");
}

fn system_messages(events: &RecordingEventSink) -> Vec<String> {
    events
        .events()
        .into_iter()
        .map(|event| match event {
            RuntimeStreamEvent::SystemMessage(text) => text,
            other => panic!("unexpected RuntimeStreamEvent: {other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn automatic_compact_delivers_sanitized_failure_receipt_via_runtime_stream_event() {
    let (events, runtime_context) = harness(Ok(CompactOutcome::Skipped(
        CompactSkipReason::SummaryDecodeFailed,
    )));
    run_automatic_compact(&runtime_context).await;
    let messages = system_messages(&events);
    assert_eq!(messages.len(), 1, "真实失败应发出唯一一条可见回执");
    assert!(messages[0].contains("summary_decode_failed"));
    assert_eq!(
        messages[0],
        compact_skipped_notice(CompactSkipReason::SummaryDecodeFailed)
    );
}

#[tokio::test]
async fn automatic_compact_delivers_breaker_and_cancel_receipts_without_manual_events() {
    for reason in [
        CompactSkipReason::CircuitBreakerOpen,
        CompactSkipReason::Cancelled,
    ] {
        let (events, runtime_context) = harness(Ok(CompactOutcome::Skipped(reason)));
        run_automatic_compact(&runtime_context).await;
        let messages = system_messages(&events);
        assert_eq!(messages.len(), 1, "{reason:?} 应产生自动回执");
        assert!(messages[0].contains(reason.label()));
        assert_eq!(messages[0], compact_skipped_notice(reason));
    }
}

#[tokio::test]
async fn automatic_compact_delivers_degraded_commit_receipt_without_raw_provider_error() {
    let (events, runtime_context) =
        harness(Ok(committed(CompactSummaryQuality::PartialMapFallback {
            degraded_chunks: 2,
            failure: SENSITIVE_PROVIDER_ERROR.to_string(),
        })));
    run_automatic_compact(&runtime_context).await;
    let messages = system_messages(&events);
    assert_eq!(messages.len(), 1, "降级提交应产生可见回执");
    assert!(messages[0].contains("2 个分块回退到本地摘要"));
    assert!(!messages[0].contains(SENSITIVE_PROVIDER_ERROR));
    assert!(!messages[0].contains("sk-secret-token"));
}

#[tokio::test]
async fn automatic_compact_is_silent_for_llm_success_and_expected_neutral_skips() {
    let cases: Vec<CompactOutcome> = vec![
        committed(CompactSummaryQuality::Llm),
        CompactOutcome::Skipped(CompactSkipReason::ResumeProtection),
        CompactOutcome::Skipped(CompactSkipReason::HookBlocked),
        CompactOutcome::Skipped(CompactSkipReason::RevisionConflict),
    ];
    for outcome in cases {
        let (events, runtime_context) = harness(Ok(outcome));
        run_automatic_compact(&runtime_context).await;
        assert!(
            system_messages(&events).is_empty(),
            "正常成功与预期保护/版本冲突不得刷屏"
        );
    }
}

#[derive(Default)]
struct LocalUsageSink {
    records: std::sync::Mutex<Vec<audit::UsageRecordData>>,
}

impl LocalUsageSink {
    fn records(&self) -> Vec<audit::UsageRecordData> {
        self.records.lock().unwrap().clone()
    }
}

impl crate::ports::UsageSink for LocalUsageSink {
    fn try_record(&self, record: audit::UsageRecordData) -> audit::UsageEmitOutcomeData {
        self.records.lock().unwrap().push(record);
        audit::UsageEmitOutcomeData::Accepted
    }
}

struct RecordingHookPort {
    invocations: std::sync::Mutex<Vec<hook::HookInvocationData>>,
    block: bool,
}

impl RecordingHookPort {
    fn blocking() -> Self {
        Self {
            invocations: std::sync::Mutex::new(Vec::new()),
            block: true,
        }
    }

    fn invocations(&self) -> Vec<hook::HookInvocationData> {
        self.invocations.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl hook::HookDispatcher for RecordingHookPort {
    async fn dispatch(
        &self,
        invocation: hook::HookInvocationData,
        _cancellation: &dyn hook::HookCancellationSignal,
    ) -> hook::HookOutcomeData {
        self.invocations.lock().unwrap().push(invocation);
        if self.block {
            hook::HookOutcomeData {
                executions: Vec::new(),
                directive: hook::HookDirectiveData::Block {
                    reason: hook::HookReasonData::JsonBlock {
                        reason: "blocked by PreCompact test hook".to_owned(),
                    },
                },
                messages: Vec::new(),
                block_detail: None,
            }
        } else {
            hook::HookOutcomeData::proceed()
        }
    }
}

#[tokio::test]
async fn needs_compaction_reuses_window_decision_without_second_context_call() {
    let stub = Arc::new(testkit::context::StubContextService::new());
    let events = Arc::new(RecordingEventSink::default());
    let runtime_context = SessionRunFixture::builder()
        .with_context_port(crate::ports::ContextPorts::from_service(stub.clone()))
        .with_provider_binding(crate::application::reflection::fakes::static_reflection_binding())
        .with_config(ConfigSnapshot::new(Config::default()))
        .with_session_id("session".to_string())
        .with_event_sink((*events).clone())
        .build()
        .create(crate::domain::agent_run::RunSpec::main())
        .expect("run creation must succeed")
        .context()
        .clone();

    let coordinator = CompactionCoordinator::from_context(&runtime_context);
    let mut execution = RunExecutionState::new();
    execution.initialize_for_launch(vec![Message::user("seed")], 1);
    execution.replace_context_state(frozen_request(), None);

    let needed = coordinator
        .needs_compaction(&mut execution)
        .await
        .expect("needs_compaction must succeed");

    // StubContextService::build_window 返回 compaction_decision.needed = false，
    // 而 needs_compaction 返回 true；复用 window 决策后不得再额外调用 needs_compaction。
    assert!(!needed);
    assert_eq!(stub.calls(), vec!["build_window"]);
    assert!(execution.context_window().is_some());
}

#[tokio::test]
async fn automatic_compact_short_circuits_when_pre_compact_hook_blocks() {
    let stub = Arc::new(testkit::context::StubContextService::new());
    let hooks = Arc::new(RecordingHookPort::blocking());
    let events = Arc::new(RecordingEventSink::default());
    let runtime_context = SessionRunFixture::builder()
        .with_context_port(crate::ports::ContextPorts::from_service(stub.clone()))
        .with_hooks(hooks.clone())
        .with_provider_binding(crate::application::reflection::fakes::static_reflection_binding())
        .with_config(ConfigSnapshot::new(Config::default()))
        .with_session_id("session".to_string())
        .with_event_sink((*events).clone())
        .build()
        .create(crate::domain::agent_run::RunSpec::main())
        .expect("run creation must succeed")
        .context()
        .clone();

    let coordinator = CompactionCoordinator::from_context(&runtime_context);
    let mut execution = RunExecutionState::new();
    execution.initialize_for_launch(vec![Message::user("a"), Message::user("b")], 1);
    execution.replace_context_state(
        frozen_request(),
        Some(window_with(vec![Message::user("a"), Message::user("b")])),
    );
    let progress = Arc::new(|_: sdk::CompactStageView, _: sdk::CompactWorkView| {});

    coordinator
        .compact(
            &mut execution,
            &mut NoopCompactionObserver,
            progress,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("PreCompact hook block must be non-fatal");

    assert!(
        stub.compact_requests().is_empty(),
        "PreCompact Hook 阻断后不得调用 ContextCompactPort::compact"
    );
    assert!(
        execution.context_window().is_some(),
        "HookBlocked 时不得清空当前已构建的 ContextWindow"
    );
    assert!(system_messages(&events).is_empty());
    let invocations = hooks.invocations();
    assert_eq!(invocations.len(), 1);
    assert!(matches!(
        invocations[0],
        hook::HookInvocationData::PreCompact {
            run_steps,
            messages_count: 2,
        } if run_steps == execution.step_ordinal()
    ));
}

#[tokio::test]
async fn automatic_compact_records_llm_usage_and_skips_local_only_usage() {
    let usage_sink = Arc::new(LocalUsageSink::default());
    let stub = Arc::new(testkit::context::StubContextService::new());
    let mut llm_metrics = context::compact::CompactMetricsData {
        model: Some("compact-provider/compact-model".to_owned()),
        ..Default::default()
    };
    llm_metrics.provider.usage_calls = 2;
    llm_metrics.provider.usage_input_tokens = Some(1_500);
    llm_metrics.provider.usage_output_tokens = Some(320);
    llm_metrics.provider.usage_reasoning_tokens = Some(90);
    llm_metrics.provider.usage_cache_read_tokens = Some(400);
    stub.set_compact_outcome(Ok(CompactOutcome::Committed(CompactResult {
        summary: "summary".to_owned(),
        recent_messages: vec![],
        source_revision: SessionRevision::new(7),
        quality: CompactSummaryQuality::Llm,
        metrics: Box::new(llm_metrics),
        source_positions: vec![],
        discarded_messages: vec![],
    })));

    let runtime_context = SessionRunFixture::builder()
        .with_context_port(crate::ports::ContextPorts::from_service(stub.clone()))
        .with_usage_sink(usage_sink.clone())
        .with_provider_binding(crate::application::reflection::fakes::static_reflection_binding())
        .with_config(ConfigSnapshot::new(Config::default()))
        .with_session_id("session-usage".to_string())
        .build()
        .create(crate::domain::agent_run::RunSpec::main())
        .expect("run creation must succeed")
        .context()
        .clone();

    run_automatic_compact(&runtime_context).await;

    let records = usage_sink.records();
    assert_eq!(records.len(), 1, "LLM 压缩提交必须向 UsageSink 记 1 条用量");
    assert_eq!(records[0].provider, "compact-provider");
    assert_eq!(records[0].model, "compact-model");
    assert_eq!(records[0].input_tokens, 1_500);
    assert_eq!(records[0].output_tokens, 320);
    assert_eq!(records[0].reasoning_tokens, Some(90));
    assert_eq!(records[0].cache_read_tokens, Some(400));

    // 本地压缩（usage_calls == 0）不得产生冗余用量记录。
    stub.set_compact_outcome(Ok(committed(CompactSummaryQuality::LocalOnly)));
    run_automatic_compact(&runtime_context).await;
    assert_eq!(usage_sink.records().len(), 1);
}
