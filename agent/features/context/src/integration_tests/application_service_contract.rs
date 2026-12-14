use crate::domain::session::CommittedStepMessages;
use crate::domain::SystemBlock;
use share::ids::InteractionRequestId;
use share::ids::{RunStepId, SessionId};
use std::sync::Arc;

use crate::tool_receipt::ToolCallReceiptData;
use crate::AcceptedInputRecord;
use crate::CommittedMemoryRetrieveAdapter;
use crate::ContextApplicationService;
use crate::{CommittedRunSlice, CommittedRunStep, FinalizedOutcomeRecord, SessionHistory};
use crate::{
    ContextAppendData, ContextMessages, ContextRequestData, FinalizeCause, Language,
    SessionRevision, ToolCallIdentityData, ToolOutcomeKindData, ToolTerminalReceiptData,
};
use crate::{
    ContextAppendPort, ContextMemorySource, ContextPromptSource, ContextWindowPort,
    MemoryMaterialization, PromptMaterialization, ReminderControlPort, SessionItem,
    SessionRepository,
};
use async_trait::async_trait;
use memory::api::{MemoryPort, NoOpMemory};
use sdk::RunId;
use share::config::domain::snapshot::ConfigSnapshot;
use share::config::Config;
use share::message::{ContentBlock, Message};
use share::reasoning::ReasoningLevel;
use tools::CleanupConfirmation;

const CHECKPOINT: &str = "## Immutable Constraints\n- review only\n\n## Current Objective\n- inspect resume\n\n## Committed Facts\n- persisted\n\n## Uncommitted Working Set\n- none\n\n## Open Decisions / Risks\n- dynamic state\n\n## Resume Cursor\n- Next action: revalidate once\n\n## Required Revalidation\n- revalidate git\n\n## Archived Milestones\n- baseline\n\n## Continuation Status\nContinue";

pub(super) struct FakeSession {
    messages: ContextMessages,
    structured_history: Option<SessionHistory>,
    active_summary_step_ids: Vec<String>,
}

fn bounded_tool_result_message() -> Message {
    let preview = "<persisted-output>bounded preview</persisted-output>";
    Message {
        role: share::message::Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "tool".to_string(),
            content: serde_json::json!({
                "text": preview,
                "truncated": true,
                "original_chars": 50_001,
                "original_bytes": 50_001,
                "omitted_chars": 47_501,
                "blob": {
                    "status": "persisted",
                    "locator": "tool-result://session/tool"
                }
            }),
            is_error: false,
            text: Some(preview.to_string()),
        }],
        metadata: None,
    }
}

pub(super) fn simple_fake_session() -> FakeSession {
    FakeSession {
        messages: vec![Message::user("history"), bounded_tool_result_message()].into(),
        structured_history: None,
        active_summary_step_ids: Vec::new(),
    }
}

fn structured_fake_session() -> FakeSession {
    let tool_step =
        |run_id: &str, step_id: &str, call_id: &str, tool_name: &str, path: &str, text: &str| {
            let input = serde_json::json!({"file_path": path});
            let normalized_run_id = RunId::new(run_id);
            let normalized_step_id = RunStepId::new(step_id);
            CommittedRunStep {
                step_id: normalized_step_id.as_str().to_string(),
                accepted_input: None,
                outcome: Some(FinalizedOutcomeRecord {
                    fingerprint: format!("fp-{step_id}"),
                    finalize_cause: FinalizeCause::Completed,
                    duration_ms: None,
                    messages: CommittedStepMessages::from(vec![Message {
                        role: share::message::Role::Assistant,
                        content: vec![
                            ContentBlock::ToolUse {
                                id: call_id.into(),
                                name: tool_name.into(),
                                input: input.clone(),
                            },
                            ContentBlock::ToolResult {
                                tool_use_id: call_id.into(),
                                content: serde_json::json!({"typed": text}),
                                is_error: false,
                                text: Some(text.into()),
                            },
                        ],
                        metadata: None,
                    }]),
                    receipts: vec![],
                    api_input_tokens: None,
                    trace_tools_available: None,
                    committed_revision: 2,
                }),
                tool_receipts: vec![ToolCallReceiptData {
                    identity: ToolCallIdentityData {
                        session_id: SessionId::new("session"),
                        run_id: normalized_run_id,
                        step_id: normalized_step_id,
                        runtime_call_id: call_id.into(),
                        provider_call_id: Some(call_id.into()),
                        tool_name: tool_name.into(),
                        call_index: 0,
                        agent: false,
                    },
                    input_preview: input.to_string(),
                    state: crate::tool_receipt::ToolCallState::Terminal(
                        ToolTerminalReceiptData::new(
                            ToolOutcomeKindData::Success,
                            "terminal",
                            CleanupConfirmation::NotApplicable,
                        ),
                    ),
                }],
            }
        };
    let structured_history = SessionHistory::from_slices(vec![
        CommittedRunSlice::new(
            RunId::new("old-read-run").as_ref(),
            vec![tool_step(
                "old-read-run",
                "old-read-step",
                "old-read-call",
                "Read",
                "/repo/src/lib.rs",
                "obsolete read body",
            )],
        ),
        CommittedRunSlice::new(
            RunId::new("old-search-run").as_ref(),
            vec![tool_step(
                "old-search-run",
                "old-search-step",
                "old-search-call",
                "WebSearch",
                "/search",
                "old search body",
            )],
        ),
        CommittedRunSlice::new(
            RunId::new("write-run").as_ref(),
            vec![tool_step(
                "write-run",
                "write-step",
                "write-call",
                "Write",
                "/repo/src/lib.rs",
                "written",
            )],
        ),
        CommittedRunSlice::new(
            RunId::new("recent-1").as_ref(),
            vec![tool_step(
                "recent-1",
                "recent-1-step",
                "recent-1-call",
                "Read",
                "/repo/recent-1.rs",
                "recent one",
            )],
        ),
        CommittedRunSlice::new(
            RunId::new("recent-2").as_ref(),
            vec![tool_step(
                "recent-2",
                "recent-2-step",
                "recent-2-call",
                "Read",
                "/repo/recent-2.rs",
                "recent two",
            )],
        ),
    ]);
    let messages = ContextMessages::from_committed_steps(
        structured_history
            .iter()
            .flat_map(|run| run.steps.iter())
            .flat_map(|step| step.outcome.iter().map(|outcome| outcome.messages.as_arc()))
            .collect(),
        Vec::new(),
    );
    FakeSession {
        messages,
        structured_history: Some(structured_history),
        active_summary_step_ids: Vec::new(),
    }
}

#[async_trait]
impl SessionRepository for FakeSession {
    async fn snapshot(&self, _session_id: &SessionId) -> Result<SessionItem, String> {
        Ok(SessionItem {
            revision: SessionRevision::new(2),
            messages: self.messages.clone(),
            structured_history: self.structured_history.clone(),
            active_summary: Some(CHECKPOINT.into()),
            active_summary_step_ids: self.active_summary_step_ids.clone(),
        })
    }

    async fn append_finalized(
        &self,
        append: &ContextAppendData,
    ) -> Result<crate::SessionAppendReceiptData, crate::ContextAppendError> {
        Ok(crate::SessionAppendReceiptData {
            run_id: append.run_id.clone(),
            step_id: append.step_id.clone(),
            committed_revision: SessionRevision::new(3),
        })
    }

    async fn commit_compaction(
        &self,
        _request: &crate::CompactRequestData,
    ) -> Result<crate::CompactOutcome, crate::ContextPortError> {
        Ok(crate::CompactOutcome::Skipped(
            crate::domain::CompactSkipReason::ResumeProtection,
        ))
    }

    async fn clear(&self, _session_id: &SessionId) -> Result<(), crate::ContextPortError> {
        Ok(())
    }
}

struct FakePrompt;
#[async_trait]
impl ContextPromptSource for FakePrompt {
    async fn materialize(
        &self,
        _request: &ContextRequestData,
    ) -> Result<PromptMaterialization, crate::PromptMaterializationError> {
        Ok(PromptMaterialization {
            cacheable: vec![block("system_prompt"), block("user_guidance")],
            uncached: Vec::new(),
        })
    }
}

struct FakeMemory;
#[async_trait]
impl ContextMemorySource for FakeMemory {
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
        content: kind.into(),
        cacheable: true,
        cache_break: false,
    }
}

pub(super) fn request() -> ContextRequestData {
    ContextRequestData {
        session_id: SessionId::new("session"),
        request_id: InteractionRequestId::new("request"),
        run_id: RunId::new("run"),
        step_id: RunStepId::new("step"),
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
        last_api_total_tokens: None,
        heuristic_calibration: None,
        tool_schemas: vec![],
        tool_schema_tokens: 0,
        sub_agent: None,
    }
}

fn service_with_session(session: FakeSession) -> ContextApplicationService {
    ContextApplicationService::new(
        Arc::new(session),
        Arc::new(FakePrompt),
        Arc::new(FakeMemory),
    )
}

fn service() -> ContextApplicationService {
    service_with_session(simple_fake_session())
}

fn request_with_context_reduction(
    snip_enabled: bool,
    microcompact_enabled: bool,
) -> ContextRequestData {
    let mut request = request();
    let mut config = Config::default();
    config.context.snip_enabled = snip_enabled;
    config.context.microcompact_enabled = microcompact_enabled;
    request.config_snapshot = ConfigSnapshot::new(config);
    request
}

fn result_text(window: &crate::ContextWindowData, call_id: &str) -> String {
    window
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .find_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id, text, ..
            } if tool_use_id == call_id => text.clone(),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn build_window_honors_independent_context_reduction_switches() {
    let cases = [
        (false, false, "obsolete read body", "old search body"),
        (
            true,
            false,
            "[Superseded tool result: Read /repo/src/lib.rs]",
            "old search body",
        ),
        (
            false,
            true,
            "[Microcompacted tool result: Read]",
            "[Microcompacted tool result: WebSearch]",
        ),
        (
            true,
            true,
            "[Superseded tool result: Read /repo/src/lib.rs]",
            "[Microcompacted tool result: WebSearch]",
        ),
    ];

    for (snip_enabled, microcompact_enabled, expected_read, expected_search) in cases {
        let mut request = request_with_context_reduction(snip_enabled, microcompact_enabled);
        request.run_id = RunId::new("active-run");
        let window = service_with_session(structured_fake_session())
            .build_window(&request)
            .await
            .unwrap();

        assert_eq!(result_text(&window, "old-read-call"), expected_read);
        assert_eq!(result_text(&window, "old-search-call"), expected_search);
    }
}

#[tokio::test]
async fn build_window_applies_l2_then_l3_before_prompt_memory_and_token_decision() {
    let mut request = request();
    request.run_id = RunId::new("active-run");
    let session = structured_fake_session();
    let canonical_bytes_before = serde_json::to_vec(
        session
            .structured_history
            .as_ref()
            .expect("structured fixture"),
    )
    .unwrap();
    let window = service_with_session(session)
        .build_window(&request)
        .await
        .unwrap();
    let repeated_session = structured_fake_session();
    let canonical_bytes_after = serde_json::to_vec(
        repeated_session
            .structured_history
            .as_ref()
            .expect("structured fixture"),
    )
    .unwrap();
    let repeated_window = service_with_session(repeated_session)
        .build_window(&request)
        .await
        .unwrap();

    assert_eq!(canonical_bytes_before, canonical_bytes_after);
    assert_eq!(
        serde_json::to_vec(&window.messages).unwrap(),
        serde_json::to_vec(&repeated_window.messages).unwrap()
    );
    let result_text = |call_id: &str| {
        window
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id, text, ..
                } if tool_use_id == call_id => text.clone(),
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(
        result_text("old-read-call"),
        "[Superseded tool result: Read /repo/src/lib.rs]"
    );
    assert_eq!(
        result_text("old-search-call"),
        "[Microcompacted tool result: WebSearch]"
    );
    assert_eq!(result_text("recent-1-call"), "recent one");
    assert_eq!(result_text("recent-2-call"), "recent two");
    assert!(!window
        .messages
        .iter()
        .any(|message| message.text_content().contains("obsolete read body")));
    assert!(!window
        .messages
        .iter()
        .any(|message| message.text_content().contains("old search body")));
    assert!(window.token_estimation.message_tokens > 0);
}

#[tokio::test]
async fn repeated_windows_preserve_bounded_tool_result_bytes_across_steps() {
    let service = service();
    let first = service.build_window(&request()).await.unwrap();
    let mut next_request = request();
    next_request.request_id = InteractionRequestId::new("request-next");
    next_request.step_id = RunStepId::new("step-next");
    next_request.pending_messages = vec![Message::user("next pending")];
    let second = service.build_window(&next_request).await.unwrap();

    let first_tool_result = serde_json::to_vec(&first.messages[1]).unwrap();
    let second_tool_result = serde_json::to_vec(&second.messages[1]).unwrap();
    assert_eq!(first_tool_result, second_tool_result);
    assert_eq!(
        serde_json::to_vec(&first.messages[1].to_llm_view()).unwrap(),
        serde_json::to_vec(&second.messages[1].to_llm_view()).unwrap()
    );
    assert!(!String::from_utf8(first_tool_result)
        .unwrap()
        .contains("FULL_PAYLOAD_SENTINEL"));
}

#[tokio::test]
async fn committed_memory_adapter_switches_from_noop_to_active_memory_for_context() {
    let memory: Arc<std::sync::RwLock<Arc<dyn MemoryPort>>> =
        Arc::new(std::sync::RwLock::new(Arc::new(NoOpMemory)));
    let source = CommittedMemoryRetrieveAdapter::new(Arc::clone(&memory));

    let before = source.materialize(&request()).await.unwrap();
    assert!(before.blocks.is_empty());

    let active = memory::api::InMemoryMemory::new(memory::api::MemoryPolicy::default()).unwrap();
    let entry = memory::api::MemoryEntry::new(
        memory::api::MemoryId::now_v7(),
        100,
        memory::api::MemoryLayer::Project,
        memory::api::MemoryCategory::Fact,
        "active memory fact",
        memory::api::MemorySource::User,
    )
    .unwrap();
    active.write(entry).await.unwrap();
    *memory.write().unwrap() = Arc::new(active);

    let after = source.materialize(&request()).await.unwrap();
    assert_eq!(after.blocks.len(), 1);
    assert_eq!(after.blocks[0].kind, "memory_context");
    assert!(after.blocks[0].cacheable);
    assert!(after.blocks[0].content.contains("active memory fact"));
}

#[tokio::test]
async fn build_window_keeps_committed_history_shared_and_pending_owned() {
    let window = service().build_window(&request()).await.unwrap();

    assert_eq!(window.messages.len(), 3);
    assert_eq!(window.messages[0].text_content(), "history");
    assert!(window.messages[1].has_tool_results());
    assert_eq!(window.messages[2].text_content(), "pending");
}

#[tokio::test]
async fn build_window_assembles_history_pending_and_fixed_extension_order() {
    let window = service().build_window(&request()).await.unwrap();
    assert_eq!(window.messages.len(), 3);
    let kinds: Vec<_> = window
        .system_blocks
        .iter()
        .map(|block| block.kind.as_str())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "system_prompt",
            "user_guidance",
            "memory_context",
            "active_summary",
        ]
    );
    assert!(window
        .system_blocks
        .iter()
        .all(|block| block.kind != "task_reminder"));
    let cache_breaks: Vec<_> = window
        .system_blocks
        .iter()
        .filter(|block| block.cache_break)
        .map(|block| block.kind.as_str())
        .collect();
    assert_eq!(cache_breaks, vec!["active_summary"]);
    let summaries = window
        .system_blocks
        .iter()
        .filter(|block| block.kind == "active_summary")
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].content, CHECKPOINT);
    assert!(summaries[0].cacheable);
    assert!(matches!(
        &window.messages[2].content[0],
        ContentBlock::Text { text } if text == "pending"
    ));
    assert!(window.token_estimation.message_tokens > 0);
}

#[tokio::test]
async fn build_window_prefixes_user_input_timestamp_without_time_system_blocks() {
    let mut request = request();
    request.pending_messages =
        vec![Message::user("pending").with_user_input_timestamp(fixed_user_input_time())];

    let window = service().build_window(&request).await.unwrap();

    let prefixed = window
        .messages
        .iter()
        .find(|message| message.text_content().contains("pending"))
        .expect("带输入时刻的 pending 消息必须进入 window");
    assert_eq!(
        prefixed.text_content(),
        "[2026-06-15 14:30 +0800]: pending",
        "LLM 视图必须带输入时刻前缀"
    );
    assert_eq!(
        window.messages[0].text_content(),
        "history",
        "无 created_at 的历史消息不得被装饰"
    );
    assert!(
        window.system_blocks.iter().all(|block| !matches!(
            block.kind.as_str(),
            "current_local_time" | "current_date" | "dynamic_system_context"
        )),
        "时间不得以 system block 形式注入，dynamic_system_context 仍须省略"
    );
}

fn fixed_user_input_time() -> chrono::DateTime<chrono::FixedOffset> {
    use chrono::TimeZone;
    chrono::FixedOffset::east_opt(8 * 3600)
        .expect("UTC+8 offset 必须存在")
        .with_ymd_and_hms(2026, 6, 15, 14, 30, 5)
        .single()
        .expect("固定测试时刻必须唯一")
}

/// Reminder source 测试替身：Run 启动冻结事实型（与 runtime 的
/// `RunStartFactReminderSource` 同 policy 映射）。
struct FactSourceFixture {
    kind: crate::ReminderKind,
    data: crate::domain::InvocationReminderData,
    placement: crate::ReminderPlacement,
    priority: crate::ReminderPriority,
}

impl FactSourceFixture {
    fn task_progress() -> Self {
        Self {
            kind: crate::ReminderKind::task_progress(),
            data: crate::domain::InvocationReminderData::TaskProgress(
                crate::TaskProgressReminderData {
                    total: 2,
                    completed: 0,
                    items: vec![
                        crate::TaskProgressReminderItemData {
                            sequence: 1,
                            subject: "task one".into(),
                            status: crate::TaskProgressStatus::InProgress,
                            blocked_by_sequences: vec![],
                        },
                        crate::TaskProgressReminderItemData {
                            sequence: 2,
                            subject: "task two".into(),
                            status: crate::TaskProgressStatus::Pending,
                            blocked_by_sequences: vec![1],
                        },
                    ],
                    hidden_count: 0,
                },
            ),
            placement: crate::ReminderPlacement::TailUserMessage,
            priority: crate::ReminderPriority::task_state(),
        }
    }

    fn guidance_changed() -> Self {
        Self {
            kind: crate::ReminderKind::new("guidance_sources_changed"),
            data: crate::domain::InvocationReminderData::GuidanceSourcesChanged { paths: vec![] },
            placement: crate::ReminderPlacement::SystemTail,
            priority: crate::ReminderPriority::environment(),
        }
    }

    fn model_mismatch(session_model: &str, run_model: &str) -> Self {
        Self {
            kind: crate::ReminderKind::new("model_guidance_mismatch"),
            data: crate::domain::InvocationReminderData::model_guidance_mismatch(
                session_model,
                run_model,
            ),
            placement: crate::ReminderPlacement::SystemTail,
            priority: crate::ReminderPriority::environment(),
        }
    }
}

impl FactSourceFixture {
    /// #2146 数据化：构建提醒事实（原 build/policy 逻辑）。
    fn fact(&self) -> crate::ReminderFactData {
        crate::ReminderFactData {
            kind: self.kind.clone(),
            policy: crate::ReminderPolicy {
                refresh: crate::RefreshTrigger::OnRunStart,
                placement: self.placement,
                inject: crate::InjectBehavior {
                    dedup: crate::ReminderDedup::SkipIfUnchanged,
                    priority: self.priority,
                },
                compact: crate::CompactBehavior::Reinstate,
            },
            enqueue: crate::ReminderEnqueue::Snapshot,
            lifetime: crate::ReminderFactLifetime::Snapshot,
            rollback_keys: Vec::new(),
            data: serde_json::to_string(&self.data).expect("快照序列化"),
        }
    }
}

#[tokio::test]
async fn build_window_renders_reminder_pipeline_injection_by_placement() {
    // Reminder 统一管线（07-reminder-pipeline.md）：注入走 Run-scoped 管线，
    // 事件/任务类进尾部单条 user message，Run 级恒定类进 SystemTail。
    let task_source = std::sync::Arc::new(FactSourceFixture::task_progress());
    let guidance_source = std::sync::Arc::new(FactSourceFixture::guidance_changed());
    let mismatch_source = std::sync::Arc::new(FactSourceFixture::model_mismatch(
        "session/model",
        "run/model",
    ));
    let context_service = service();
    let run_id = request().run_id;
    ReminderControlPort::create_reminder_pipeline(
        &context_service,
        run_id.clone(),
        vec![
            task_source.kind.clone(),
            guidance_source.kind.clone(),
            mismatch_source.kind.clone(),
        ],
    );
    for fact in [
        task_source.fact(),
        guidance_source.fact(),
        mismatch_source.fact(),
    ] {
        ReminderControlPort::push_reminder_fact(&context_service, &run_id, fact);
    }
    ReminderControlPort::reminder_run_started(&context_service, &run_id);

    let window = context_service.build_window(&request()).await.unwrap();

    let tail_reminders: Vec<_> = window
        .messages
        .iter()
        .map(Message::text_content)
        .filter(|text| text.contains("<system-reminder"))
        .collect();
    assert_eq!(tail_reminders.len(), 1, "多 reminder 合并为单条消息");
    assert!(
        tail_reminders[0].contains("当前任务进度"),
        "{}",
        tail_reminders[0]
    );

    let reminder_blocks: Vec<_> = window
        .system_blocks
        .iter()
        .filter(|block| block.kind == "reminder")
        .collect();
    assert_eq!(reminder_blocks.len(), 2, "SystemTail 双块");
    assert!(reminder_blocks
        .iter()
        .any(|block| block.content.contains("guidance 来源已变更")));
    assert!(reminder_blocks
        .iter()
        .any(|block| block.content.contains("Session 冻结模型 session/model")));
    assert!(window.token_estimation.message_tokens > 0);
    assert_eq!(
        window
            .system_blocks
            .iter()
            .filter(|block| block.cache_break)
            .count(),
        1,
        "reminder 块不占用唯一 cache_break"
    );

    let task_kind_positions: Vec<_> = tail_reminders[0]
        .match_indices("kind=\"task-progress\"")
        .collect();
    assert_eq!(task_kind_positions.len(), 1);
    assert!(task_kind_positions[0].0 < tail_reminders[0].len());

    ReminderControlPort::drop_reminder_pipeline(&context_service, &run_id);
}

#[tokio::test]
async fn build_window_without_reminder_pipeline_keeps_messages_unchanged() {
    let window = service().build_window(&request()).await.unwrap();

    assert_eq!(window.messages.len(), 3);
    assert!(window
        .messages
        .iter()
        .all(|message| !message.text_content().contains("<system-reminder>")));
}

#[tokio::test]
async fn append_delegates_finalized_step_to_session_backing() {
    let append = ContextAppendData {
        session_id: SessionId::new("session"),
        expected_revision: SessionRevision::new(2),
        run_id: RunId::new("run"),
        step_id: RunStepId::new("step"),
        source_request_id: InteractionRequestId::new("request"),
        finalize_cause: FinalizeCause::RunTerminated,
        duration_ms: None,
        messages: vec![Message::user("partial")],
        receipts: vec![],
        api_input_tokens: None,
        trace_tools_available: None,
    };
    let receipt = service().append_and_persist(&append).await.unwrap();
    assert_eq!(receipt.committed_revision, SessionRevision::new(3));
}

// ---------- #2146 方案 A：事实生命周期跨 Run 契约 ----------

#[tokio::test]
async fn snapshot_fact_survives_run_teardown_and_run_scoped_does_not() {
    let context_service = service();
    let snapshot_kind = crate::ReminderKind::task_progress();
    let scoped_kind = crate::ReminderKind::new("model_guidance_mismatch");

    // Run 1：推送 Snapshot + RunScoped 事实后收口（销毁管线）。
    let run1 = request().run_id;
    ReminderControlPort::create_reminder_pipeline(
        &context_service,
        run1.clone(),
        vec![snapshot_kind.clone(), scoped_kind.clone()],
    );
    ReminderControlPort::push_reminder_fact(
        &context_service,
        &run1,
        FactSourceFixture::task_progress().fact(),
    );
    let mut scoped = FactSourceFixture::model_mismatch("session/model", "run/model").fact();
    scoped.lifetime = crate::ReminderFactLifetime::RunScoped;
    ReminderControlPort::push_reminder_fact(&context_service, &run1, scoped);
    ReminderControlPort::drop_reminder_pipeline(&context_service, &run1);

    // Run 2：Snapshot 事实仍在 store 并注入；RunScoped 已随 Run 创建清空。
    let run2 = request().run_id;
    ReminderControlPort::create_reminder_pipeline(
        &context_service,
        run2.clone(),
        vec![snapshot_kind.clone(), scoped_kind.clone()],
    );
    ReminderControlPort::reminder_run_started(&context_service, &run2);
    let window = context_service.build_window(&request()).await.unwrap();
    let reminders: Vec<String> = window
        .messages
        .iter()
        .map(Message::text_content)
        .filter(|text| text.contains("<system-reminder"))
        .collect();
    assert!(
        reminders.iter().any(|text| text.contains("task-progress")),
        "Snapshot 事实跨 Run 存活并注入"
    );
    assert!(
        !reminders
            .iter()
            .any(|text| text.contains("model-guidance-mismatch")),
        "RunScoped 事实不得跨 Run 残留"
    );
}

#[tokio::test]
async fn removed_fact_is_not_reinjected() {
    let context_service = service();
    let kind = crate::ReminderKind::task_progress();
    let run = request().run_id;
    ReminderControlPort::create_reminder_pipeline(
        &context_service,
        run.clone(),
        vec![kind.clone()],
    );
    ReminderControlPort::push_reminder_fact(
        &context_service,
        &run,
        FactSourceFixture::task_progress().fact(),
    );
    ReminderControlPort::reminder_run_started(&context_service, &run);
    // 显式失效：生产者「无内容」（任务清空）时必须调，此后不得重注入旧进度。
    ReminderControlPort::remove_reminder_fact(&context_service, &kind);
    ReminderControlPort::reminder_step_advanced(&context_service, &run, 4);

    let window = context_service.build_window(&request()).await.unwrap();
    assert!(
        !window
            .messages
            .iter()
            .map(Message::text_content)
            .any(|text| text.contains("task-progress")),
        "remove 后不得注入陈旧事实"
    );
}

/// #2160 D5：装配 summary 来源后，summaries 区出现在窗口最前。
#[tokio::test]
async fn build_window_places_workflow_summaries_before_history() {
    use crate::domain::compact::node_summary::NodeSummaryData;

    let service =
        service().with_workflow_summaries(Arc::new(crate::WorkflowSummaryFn::new(|| {
            vec![NodeSummaryData {
                workflow_id: "wfl_1".to_owned(),
                node_id: "wnd_a".to_owned(),
                attempt: 1,
                conclusion: "shipped".to_owned(),
                evidence_ptrs: vec!["ses_1/run_1/stp_1#0".to_owned()],
                ..Default::default()
            }]
        })));
    let window = service.build_window(&request()).await.expect("window");
    let first = window.messages.first().expect("non-empty window");
    let body = first
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Reminder { kind, body, .. } if kind == crate::NODE_SUMMARY_KIND => {
                Some(body.clone())
            }
            _ => None,
        })
        .expect("first message must be a node summary");
    assert!(body.contains("node: wnd_a#1"), "body: {body}");
    assert!(body.contains("conclusion: shipped"), "body: {body}");
}

/// #2160 D5：未装配 summary 来源时窗口结构完全不变。
#[tokio::test]
async fn build_window_without_summary_source_is_unchanged() {
    let with_source = service().build_window(&request()).await.expect("window");
    assert!(
        !with_source
            .messages
            .first()
            .map(|message| message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Reminder { .. })))
            .unwrap_or(false),
        "default window must not start with a reminder"
    );
}

/// #2160 D5：summaries 区超阈值时本地合并最旧几条（不走 LLM），且尾部当前段不动。
#[tokio::test]
async fn build_window_merges_oldest_summaries_without_llm() {
    use crate::domain::compact::node_summary::NodeSummaryData;

    let make = |index: usize| NodeSummaryData {
        workflow_id: "wfl_1".to_owned(),
        node_id: format!("wnd_{index}"),
        attempt: 1,
        conclusion: format!("c{index}"),
        evidence_ptrs: Vec::new(),
        ..Default::default()
    };
    let service =
        service().with_workflow_summaries(Arc::new(crate::WorkflowSummaryFn::new(move || {
            (0..12).map(make).collect()
        })));
    let window = service.build_window(&request()).await.expect("window");

    let reminder_kinds: Vec<String> = window
        .messages
        .iter()
        .take(6)
        .filter_map(|message| {
            message.content.iter().find_map(|block| match block {
                ContentBlock::Reminder { kind, .. } => Some(kind.clone()),
                _ => None,
            })
        })
        .collect();
    // 1 条 digest + 4 条保留的 summary。
    assert_eq!(
        reminder_kinds.first().map(String::as_str),
        Some(crate::NODE_SUMMARY_DIGEST_KIND)
    );
    assert_eq!(
        reminder_kinds
            .iter()
            .filter(|kind| *kind == crate::NODE_SUMMARY_KIND)
            .count(),
        4,
        "kinds: {reminder_kinds:?}"
    );
}

/// #2160 D5：summary 列出已完成 step 时，窗口退休其过程，但保留用户输入与当前段。
#[tokio::test]
async fn build_window_retires_completed_steps_listed_in_summaries() {
    use crate::domain::compact::node_summary::NodeSummaryData;

    let accepted_at = |text: &str, fingerprint: &str| {
        AcceptedInputRecord::new(vec![Message::user(text)], fingerprint, 1)
    };
    let old_step = CommittedRunStep {
        step_id: "old-step".to_owned(),
        accepted_input: Some(accepted_at("old request", "fp-old")),
        outcome: Some(FinalizedOutcomeRecord {
            fingerprint: "fp-old".into(),
            finalize_cause: FinalizeCause::Completed,
            duration_ms: None,
            messages: CommittedStepMessages::from(vec![Message {
                role: share::message::Role::Assistant,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "old-call".into(),
                    content: serde_json::json!({"typed": "obsolete output"}),
                    is_error: false,
                    text: Some("obsolete output".into()),
                }],
                metadata: None,
            }]),
            receipts: Vec::new(),
            api_input_tokens: None,
            trace_tools_available: None,
            committed_revision: 2,
        }),
        tool_receipts: Vec::new(),
    };
    let current_step = CommittedRunStep::accepted_only(
        "current-step",
        accepted_at("current request", "fp-current"),
    );
    let history = SessionHistory::from_slices(vec![
        CommittedRunSlice::new(RunId::new("old-run").as_ref(), vec![old_step]),
        CommittedRunSlice::new(RunId::new("run").as_ref(), vec![current_step]),
    ]);
    let canonical_before = serde_json::to_vec(&history).unwrap();
    let canonical_snapshot = history.clone();
    let mut session = simple_fake_session();
    session.structured_history = Some(history);

    let service = service_with_session(session).with_workflow_summaries(Arc::new(
        crate::WorkflowSummaryFn::new(|| {
            vec![NodeSummaryData {
                workflow_id: "wfl_1".to_owned(),
                node_id: "wnd_done".to_owned(),
                attempt: 1,
                conclusion: "node finished".to_owned(),
                evidence_ptrs: Vec::new(),
                retired_step_ids: vec!["old-step".to_owned()],
                ..Default::default()
            }]
        }),
    ));
    let window = service.build_window(&request()).await.expect("window");

    let all_text: Vec<String> = window
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.clone()),
            ContentBlock::ToolResult { text, .. } => text.clone(),
            ContentBlock::Reminder { body, .. } => Some(body.clone()),
            _ => None,
        })
        .collect();
    assert!(
        all_text.iter().any(|text| text.contains("node finished")),
        "{all_text:?}"
    );
    assert!(
        all_text.iter().any(|text| text == "old request"),
        "accepted user input must survive retirement: {all_text:?}"
    );
    assert!(
        all_text.iter().any(|text| text == "current request"),
        "current user input must survive retirement: {all_text:?}"
    );
    assert!(
        all_text.iter().any(|text| text == "pending"),
        "pending current message must survive: {all_text:?}"
    );
    assert!(
        !all_text.iter().any(|text| text.contains("obsolete output")),
        "retired step outcome must leave the window: {all_text:?}"
    );
    // 退休只影响窗口视图，不改 canonical 结构化历史。
    assert_eq!(
        canonical_before,
        serde_json::to_vec(&canonical_snapshot).unwrap()
    );
}

/// #2160 D5：summary 前缀时间戳取节点完成时持久化值，窗口重建逐字节稳定。
#[tokio::test]
async fn workflow_summary_prefix_is_byte_stable_across_windows() {
    use crate::domain::compact::node_summary::NodeSummaryData;

    let service =
        service().with_workflow_summaries(Arc::new(crate::WorkflowSummaryFn::new(|| {
            vec![NodeSummaryData {
                workflow_id: "wfl_1".to_owned(),
                node_id: "wnd_a".to_owned(),
                attempt: 1,
                conclusion: "shipped".to_owned(),
                completion_seq: 7,
                completed_at: "2026-12-12T00:00:00Z".to_owned(),
                ..Default::default()
            }]
        })));
    let first = serde_json::to_vec(&service.build_window(&request()).await.unwrap().messages)
        .expect("serialize first window");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let second = serde_json::to_vec(&service.build_window(&request()).await.unwrap().messages)
        .expect("serialize second window");
    assert_eq!(first, second, "summary 前缀不得随窗口重建漂移");
}

/// #2160 D5：被新结论取代的 summary 不再注入（节点级精确匹配）。
#[tokio::test]
async fn superseded_workflow_summaries_are_not_injected() {
    use crate::domain::compact::node_summary::NodeSummaryData;

    let service =
        service().with_workflow_summaries(Arc::new(crate::WorkflowSummaryFn::new(|| {
            vec![
                NodeSummaryData {
                    workflow_id: "wfl_1".to_owned(),
                    node_id: "wnd_a".to_owned(),
                    attempt: 1,
                    conclusion: "obsolete".to_owned(),
                    completion_seq: 1,
                    completed_at: "t1".to_owned(),
                    ..Default::default()
                },
                NodeSummaryData {
                    workflow_id: "wfl_1".to_owned(),
                    node_id: "wnd_a".to_owned(),
                    attempt: 2,
                    conclusion: "rewritten".to_owned(),
                    completion_seq: 2,
                    completed_at: "t2".to_owned(),
                    supersedes: vec!["wnd_a#1".to_owned()],
                    ..Default::default()
                },
            ]
        })));
    let window = service.build_window(&request()).await.expect("window");
    let bodies: Vec<String> = window
        .messages
        .iter()
        .filter_map(|message| {
            message.content.iter().find_map(|block| match block {
                ContentBlock::Reminder { kind, body, .. } if kind == crate::NODE_SUMMARY_KIND => {
                    Some(body.clone())
                }
                _ => None,
            })
        })
        .collect();
    assert_eq!(bodies.len(), 1, "只保留未被取代的结论：{bodies:?}");
    assert!(bodies[0].contains("conclusion: rewritten"));
}

/// #2160 D5：active compact summary 覆盖的 step 已被节点 summary 退休时，
/// 丢弃 active summary，避免同一段历史被两套摘要重复注入。
#[tokio::test]
async fn active_summary_is_shadowed_by_covering_workflow_summaries() {
    use crate::domain::compact::node_summary::NodeSummaryData;

    let mut session = simple_fake_session();
    session.active_summary_step_ids = vec!["stp_covered".to_owned()];
    let service = service_with_session(session).with_workflow_summaries(Arc::new(
        crate::WorkflowSummaryFn::new(|| {
            vec![NodeSummaryData {
                workflow_id: "wfl_1".to_owned(),
                node_id: "wnd_done".to_owned(),
                attempt: 1,
                conclusion: "node finished".to_owned(),
                retired_step_ids: vec!["stp_covered".to_owned()],
                completion_seq: 3,
                completed_at: "t3".to_owned(),
                ..Default::default()
            }]
        }),
    ));
    let window = service.build_window(&request()).await.expect("window");
    assert!(
        !window
            .system_blocks
            .iter()
            .any(|block| block.kind == "active_summary"),
        "overlapping active summary must not be injected"
    );
    assert!(
        window.messages.iter().any(|message| message.content.iter().any(
            |block| matches!(block, ContentBlock::Reminder { kind, .. } if kind == crate::NODE_SUMMARY_KIND)
        )),
        "workflow node summary remains authoritative"
    );
}
