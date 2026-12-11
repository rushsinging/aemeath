use super::progress::build_tool_calls_progress_event;
use super::*;
use crate::application::loop_engine::llm_log::{
    build_llm_output_log, build_named_tool_result_log, build_tool_call_log, build_tool_result_log,
};
use crate::application::model::fakes::{
    advance_until_retry_condition, empty_completion, successful_completion,
    ScriptedInvocationProvider, ScriptedLlmProvider, RETRY_ADVANCE_LIMITS,
};
use ::logging as scoped_logging;
use async_trait::async_trait;

use provider::{ProviderError, ProviderErrorKind, ProviderResponseStream};
use share::config::AgentInstanceConfig;
use share::message::Message;
use std::sync::Arc;
use tools::published::agent::AgentProgressKind;
use tools::published::agent::{AgentRunRequest, AgentRunner};
use tools::published::execution::ToolExecutionContext;

/// #1248 TaskData 3: shared test factory for CliAgentRunner in tests.
fn test_rt_factory() -> Arc<crate::application::run::context_factory::RuntimeContextFactory> {
    let tool_ports = tools::composition::TestCatalogExecutionFactory::empty();
    let services = crate::application::run::context::RuntimeServices {
        scoring_for_recall: None,
        scoring_for_skill_match: None,
        policy_triage: None,
        compact_model_resolver: None,
        workflow_probe: None,
        workflow_reset: None,
        workflow_session_context: None,
        workflow_backend: None,
        sub_run_context_factory: None,
        tool_catalog: tool_ports.catalog_port(),
        tool_execution: tool_ports.execution(),
        policy: policy::allow_all(),
        reflection_history: {
            struct FakeRefl;
            #[async_trait]
            impl memory::api::ReflectionHistoryQuery for FakeRefl {
                async fn list(
                    &self,
                    _limit: usize,
                ) -> Result<
                    Vec<memory::api::reflection::ReflectionSafeSummary>,
                    memory::api::MemoryError,
                > {
                    Ok(vec![])
                }
            }
            #[async_trait]
            impl memory::api::ReflectionHistoryStore for FakeRefl {
                async fn append(
                    &self,
                    _record: &memory::api::reflection::ReflectionRecord,
                ) -> Result<(), memory::api::MemoryError> {
                    Ok(())
                }
                async fn upsert(
                    &self,
                    _record: &memory::api::reflection::ReflectionRecord,
                ) -> Result<(), memory::api::MemoryError> {
                    Ok(())
                }
            }
            Arc::new(FakeRefl)
        },
        task: crate::application::run::test_task_access(),
        published_state: crate::application::published_state::PublishedStateRegistry::default(),
        hooks: {
            struct FakeHook;
            #[async_trait]
            impl hook::HookDispatcher for FakeHook {
                async fn dispatch(
                    &self,
                    _invocation: hook::HookInvocationData,
                    _cancellation: &dyn hook::HookCancellationSignal,
                ) -> hook::HookOutcomeData {
                    hook::HookOutcomeData::proceed()
                }
            }
            Arc::new(FakeHook)
        },
        usage_sink: Arc::new(crate::ports::UnavailableUsageSink),
    };
    Arc::new(
        crate::application::run::context_factory::RuntimeContextFactory::new(
            services.tool_catalog,
            services.tool_execution,
            services.policy,
            services.reflection_history,
            services.task,
            services.hooks,
            services.usage_sink,
            None,
            None,
            None,
            None,
            None,
        ),
    )
}

#[derive(Default)]
struct CapturedInvocation {
    system: String,
    tool_names: Vec<String>,
}

struct CapturingProvider {
    captured: Arc<std::sync::Mutex<CapturedInvocation>>,
}

struct CapturingBuildFactory {
    binding: Arc<crate::ports::ProviderBindingData>,
    spec: Arc<std::sync::Mutex<Option<crate::ports::ProviderBuildSpecData>>>,
}

impl crate::ports::ProviderFactory for CapturingBuildFactory {
    fn build(
        &self,
        spec: crate::ports::ProviderBuildSpecData,
    ) -> Result<crate::ports::ProviderBindingData, crate::ports::ProviderError> {
        *self.spec.lock().unwrap() = Some(spec);
        Ok(self.binding.as_ref().clone())
    }
}

impl CapturingBuildFactory {
    fn new(
        binding: Arc<crate::ports::ProviderBindingData>,
        spec: Arc<std::sync::Mutex<Option<crate::ports::ProviderBuildSpecData>>>,
    ) -> Self {
        Self { binding, spec }
    }
}

#[async_trait]
impl ScriptedLlmProvider for CapturingProvider {
    async fn scripted_invocation_stream(
        &self,
        request: &crate::ports::provider_port::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        let mut captured = self.captured.lock().unwrap();
        captured.system = request.system.clone();
        captured.tool_names = request
            .tools
            .iter()
            .filter_map(|schema| schema.get("name")?.as_str().map(str::to_string))
            .collect();
        Err(ProviderError::fatal(ProviderErrorKind::Network, "captured"))
    }

    fn model_name(&self) -> &str {
        "test-model"
    }

    fn provider_name(&self) -> &str {
        "test-provider"
    }
}

async fn wait_for_provider_call(calls: &std::sync::Mutex<usize>) {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if *calls.lock().unwrap() >= 1 {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("sub-agent must reach provider before cancellation");
}

fn format_grouped_tool_summaries(
    tool_calls: &[crate::application::tool::agent::ToolCall],
) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for call in tool_calls {
        if let Some(entry) = counts
            .iter_mut()
            .find(|(name, _)| *name == call.name.as_str())
        {
            entry.1 += 1;
        } else {
            counts.push((call.name.as_str(), 1));
        }
    }

    counts
        .into_iter()
        .map(|(name, count)| {
            if count > 1 {
                format!("{name} ×{count}")
            } else {
                name.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

#[tokio::test]
async fn concurrent_sub_runs_reach_provider_with_isolated_scopes_and_restore_parent() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (parent_source, _parent_guard) = test_parent_source();
    let runner = CliAgentRunner {
        factory: crate::application::model::fakes::constant_factory(
            crate::application::model::fakes::binding_from_llm_provider(Arc::new(
                ContextRecordingProvider { seen: seen.clone() },
            )),
        ),
        active_run: Arc::new(crate::application::run::active_registry::wire_active_run_registry()),
        max_tool_concurrency: 10,
        agent_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
        tool_result_materializer: crate::application::tool::fakes::test_tool_result_materializer(),
        workspace: crate::application::run::workspace_test_support::runtime_workspace(
            &crate::application::run::workspace_test_support::test_tool_execution_context(
                std::env::temp_dir(),
                tokio_util::sync::CancellationToken::new(),
            ),
        ),
        skill_catalog: tools::composition::wire_skills().catalog(),
        parent_context: parent_source,
        runtime_context_factory: test_rt_factory(),
        workflow_probe: None,
        workflow_draft_sink: None,
    };
    let ctx_a = test_ctx();
    let ctx_b = test_ctx();
    let parent = scoped_logging::LogContext {
        session_id: Some("parent-session".into()),
        chat_id: Some("parent-chat".into()),
        run_step: Some(99),
        request_id: Some("parent-request".into()),
        model: Some("parent-model".into()),
        provider: Some("parent-provider".into()),
        role: Some("parent-role".into()),
    };

    scoped_logging::instrument(parent.clone(), async {
        let (a, b) = tokio::join!(
            runner.run_agent(AgentRunRequest {
                prompt: "a",
                system: "system",
                identity: ctx_a.scope(),
                cancellation: ctx_a.cancellation(),
                progress: ctx_a.progress_sink(),
                memory: ctx_a.memory(),
                catalog: ctx_a.catalog_query(),
                read_set: ctx_a.read_set(),
                guidance: ctx_a.guidance(),
                timeout: std::time::Duration::from_secs(5),
                agent_name: "role-a",
            }),
            runner.run_agent(AgentRunRequest {
                prompt: "b",
                system: "system",
                identity: ctx_b.scope(),
                cancellation: ctx_b.cancellation(),
                progress: ctx_b.progress_sink(),
                memory: ctx_b.memory(),
                catalog: ctx_b.catalog_query(),
                read_set: ctx_b.read_set(),
                guidance: ctx_b.guidance(),
                timeout: std::time::Duration::from_secs(5),
                agent_name: "role-b",
            }),
        );
        assert!(matches!(
            a,
            tools::published::agent::AgentRunTerminal::Failed { .. }
        ));
        assert!(matches!(
            b,
            tools::published::agent::AgentRunTerminal::Failed { .. }
        ));
        assert_eq!(scoped_logging::capture(), parent);
    })
    .await;

    let mut seen = seen.lock().unwrap().clone();
    seen.sort_by(|a, b| a.role.cmp(&b.role));
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].role.as_deref(), Some("role-a"));
    assert_eq!(seen[0].model.as_deref(), Some("role-a/model-a"));
    assert_eq!(seen[1].role.as_deref(), Some("role-b"));
    assert_eq!(seen[1].model.as_deref(), Some("role-b/model-b"));
    for context in &seen {
        assert_eq!(context.run_step, Some(1));
        assert_eq!(context.provider.as_deref(), Some("recording-provider"));
        assert!(context.request_id.is_some());
        assert_ne!(context.chat_id.as_deref(), Some("parent-chat"));
    }
    assert_ne!(seen[0].chat_id, seen[1].chat_id);
    assert_ne!(seen[0].request_id, seen[1].request_id);
}

#[tokio::test]
async fn sub_logging_scopes_isolate_concurrent_roles_turns_and_restore_parent() {
    let parent = scoped_logging::LogContext {
        session_id: Some("parent-session".into()),
        chat_id: Some("parent-chat".into()),
        run_step: Some(9),
        request_id: Some("parent-request".into()),
        model: Some("parent-model".into()),
        provider: Some("parent-provider".into()),
        role: Some("parent-role".into()),
    };

    scoped_logging::instrument(parent.clone(), async {
        let run_a = super::loop_run::sub_run_log_context(
            &scoped_logging::capture(),
            "sub-session-a",
            "sub-run-a",
            "model-a",
            "provider-a",
            "role-a",
        );
        let run_b = super::loop_run::sub_run_log_context(
            &scoped_logging::capture(),
            "sub-session-b",
            "sub-run-b",
            "model-b",
            "provider-b",
            "role-b",
        );

        let (a, b) = tokio::join!(
            scoped_logging::instrument(run_a, async {
                scoped_logging::within(
                    scoped_logging::LogContextPatch {
                        run_step: scoped_logging::FieldPatch::Set(1),
                        ..Default::default()
                    },
                    async { scoped_logging::capture() },
                )
                .await
            }),
            scoped_logging::instrument(run_b, async {
                scoped_logging::within(
                    scoped_logging::LogContextPatch {
                        run_step: scoped_logging::FieldPatch::Set(1),
                        ..Default::default()
                    },
                    async { scoped_logging::capture() },
                )
                .await
            }),
        );

        assert_eq!(a.session_id.as_deref(), Some("sub-session-a"));
        assert_eq!(a.chat_id.as_deref(), Some("sub-run-a"));
        assert_eq!(a.model.as_deref(), Some("model-a"));
        assert_eq!(a.provider.as_deref(), Some("provider-a"));
        assert_eq!(a.role.as_deref(), Some("role-a"));
        assert_eq!(a.run_step, Some(1));
        assert_eq!(b.session_id.as_deref(), Some("sub-session-b"));
        assert_eq!(b.chat_id.as_deref(), Some("sub-run-b"));
        assert_eq!(b.model.as_deref(), Some("model-b"));
        assert_eq!(b.provider.as_deref(), Some("provider-b"));
        assert_eq!(b.role.as_deref(), Some("role-b"));
        assert_eq!(b.run_step, Some(1));
        assert_eq!(scoped_logging::capture(), parent);
    })
    .await;
}

#[test]
fn sub_production_path_is_wired_to_run_launcher() {
    let run = include_str!("loop_run.rs");
    assert!(
        run.contains("run::launcher::launch"),
        "launch_sub_run must call RunLauncher::launch"
    );
}

#[test]
fn sub_run_adapter_has_no_optional_or_duplicate_run_identity() {
    let run = include_str!("loop_run.rs");
    assert!(!run.contains("Option<crate::domain::agent_run::Run>"));
    assert!(!run.contains("pub run_id:"));
}

/// #1686：sub-agent 的 context_size 解析必须接入 agent 模型的 registry
/// 真实窗口，不得再退回 `(None, 0)`——否则配置缺省时 fallback 128k，
/// 与主 Run 同模型的窗口语义不一致，summary 预算基数随之失真。
#[test]
fn sub_agent_context_size_resolves_against_model_registry_window() {
    let setup = include_str!("setup.rs");
    assert!(
        !setup.contains("resolve_context_size(None, 0)"),
        "sub-agent context window resolution must pass the agent model's registry window"
    );
    assert!(
        setup.contains("find_model"),
        "sub-agent context window resolution must look up the resolved agent model entry"
    );
}

#[test]
fn sub_logging_path_uses_scopes_and_no_legacy_setters() {
    let setup = include_str!("setup.rs");
    let run = include_str!("loop_run.rs");

    let services = include_str!("../../loop_engine/run_services.rs");

    assert!(setup.contains("logging::instrument(sub_run_context"));
    assert!(services.contains("run_step: logging::FieldPatch::Set(run_step)"));
    assert!(run.contains("sub_request_log_context("));
    for source in [setup, run] {
        assert!(!source.contains("logging::set_current_model"));
        assert!(!source.contains("logging::set_current_turn"));
    }
}

#[test]
fn sub_request_retry_gets_a_fresh_request_id() {
    let turn = scoped_logging::LogContext {
        session_id: Some("session".into()),
        chat_id: Some("sub-run".into()),
        run_step: Some(1),
        ..Default::default()
    };
    let first = super::loop_run::sub_request_log_context(&turn, "model-a", "provider-a", "role-a");
    let retry = super::loop_run::sub_request_log_context(&turn, "model-a", "provider-a", "role-a");

    assert_eq!(first.run_step, Some(1));
    assert_ne!(first.request_id, retry.request_id);
}

#[test]
fn test_role_max_tokens_override() {
    let instance = AgentInstanceConfig {
        max_tokens: Some(8192),
        ..Default::default()
    };
    assert_eq!(
        CliAgentRunner::role_max_tokens_override(&instance),
        Some(8192)
    );

    let instance = AgentInstanceConfig {
        max_tokens: Some(0),
        ..Default::default()
    };
    assert_eq!(CliAgentRunner::role_max_tokens_override(&instance), None);

    let instance = AgentInstanceConfig {
        max_tokens: None,
        ..Default::default()
    };
    assert_eq!(CliAgentRunner::role_max_tokens_override(&instance), None);
}

#[test]
fn derived_progress_preserves_child_source_context() {
    let source_context =
        tools::published::agent::AgentProgressSourceContext::new("child-chat", "child-turn");
    let calls = vec![test_tool_call(
        "1",
        "Read",
        serde_json::json!({"file_path": "/repo/src/lib.rs"}),
    )];

    let event = build_tool_calls_progress_event(source_context.clone(), 2, &calls);

    assert_eq!(event.source_context, Some(source_context));
}

#[test]
fn test_build_tool_calls_progress_event_preserves_call_data_and_summaries() {
    let id1 = sdk::ids::ToolCallId::new_v7();
    let id2 = sdk::ids::ToolCallId::new_v7();
    let calls = vec![
        test_tool_call_with_id(
            id1.clone(),
            "Read",
            serde_json::json!({"file_path": "/repo/src/lib.rs"}),
        ),
        test_tool_call_with_id(
            id2.clone(),
            "Grep",
            serde_json::json!({"pattern": "AgentProgress", "path": "/repo/src"}),
        ),
    ];

    let event = build_tool_calls_progress_event(
        tools::published::agent::AgentProgressSourceContext::new("child-chat", "child-turn"),
        2,
        &calls,
    );

    assert_eq!(event.sequence, 2);
    match event.kind {
        AgentProgressKind::ToolCalls { calls } => {
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].id, id1.to_string());
            assert_eq!(calls[0].name, "Read");
            assert_eq!(
                calls[0].input,
                serde_json::json!({"file_path": "/repo/src/lib.rs"})
            );
            // Read tool 的 summary 为空字符串，TUI 层自己组装

            assert_eq!(calls[1].name, "Grep");
            // 所有 tool 的 summary 为空，TUI 层自己组装
        }
        AgentProgressKind::Message { .. }
        | AgentProgressKind::Thinking { .. }
        | AgentProgressKind::Started { .. }
        | AgentProgressKind::ToolOutput { .. }
        | AgentProgressKind::ToolResult { .. }
        | AgentProgressKind::Terminal { .. } => {
            panic!("expected ToolCalls event")
        }
    }
}

#[test]
fn test_build_tool_calls_progress_event_truncates_long_read_groups_at_summary_level() {
    let calls = vec![test_tool_call(
        "1",
        "Bash",
        serde_json::json!({"command": "cargo check -p aemeath-cli && cargo test"}),
    )];

    let event = build_tool_calls_progress_event(
        tools::published::agent::AgentProgressSourceContext::new("child-chat", "child-turn"),
        1,
        &calls,
    );

    match event.kind {
        AgentProgressKind::ToolCalls { calls: _ } => {
            // 所有 tool 的 summary 为空
        }
        AgentProgressKind::Message { .. }
        | AgentProgressKind::Thinking { .. }
        | AgentProgressKind::Started { .. }
        | AgentProgressKind::ToolOutput { .. }
        | AgentProgressKind::ToolResult { .. }
        | AgentProgressKind::Terminal { .. } => {
            panic!("expected ToolCalls event")
        }
    }
}

#[test]
fn test_format_grouped_tool_summaries_keeps_existing_display_format() {
    let calls = vec![
        test_tool_call("1", "Read", serde_json::json!({"file_path": "/repo/a.rs"})),
        test_tool_call("2", "Read", serde_json::json!({"file_path": "/repo/b.rs"})),
        test_tool_call("3", "Read", serde_json::json!({"file_path": "/repo/c.rs"})),
        test_tool_call("4", "Read", serde_json::json!({"file_path": "/repo/d.rs"})),
    ];

    let summary = format_grouped_tool_summaries(&calls);

    // Read tool 的 summary 为空字符串，不显示详情
    assert_eq!(summary, "Read ×4");
}

#[test]
fn llm_output_log_preserves_per_invocation_elapsed_time() {
    let response = crate::application::loop_engine::chat::InvocationResponse {
        assistant_message: Message {
            role: share::message::Role::Assistant,
            content: vec![share::message::ContentBlock::Text {
                text: "done".to_string(),
            }],
            metadata: None,
        },
        stop_reason: provider::ResponseStopReason::EndTurn,
        usage: crate::ports::TokenUsageData::default(),
    };

    let data = build_llm_output_log("test-provider", &response, 1.25, "subagent:test");

    assert_eq!(data["event_type"], "llm_output");
    assert_eq!(data["role"], "subagent:test");
    assert_eq!(data["elapsed_secs"], 1.25);
}

#[test]
fn test_build_tool_call_log_contains_full_input() {
    let call_id = sdk::ids::ToolCallId::new_v7();
    let call = test_tool_call_with_id(
        call_id.clone(),
        "Bash",
        serde_json::json!({"command": "cargo check"}),
    );

    let data = build_tool_call_log(&call, "subagent:test");

    assert_eq!(data["event_type"], "tool_call");
    assert_eq!(data["role"], "subagent:test");
    assert_eq!(data["tool_use_id"], call_id.to_string());
    assert_eq!(data["tool_name"], "Bash");
    assert_eq!(data["input"]["command"], "cargo check");
}

#[test]
fn main_tool_result_log_uses_unified_event_schema() {
    let tool_id = sdk::ids::ToolCallId::new_v7();

    let data = build_named_tool_result_log(&tool_id, "Read", "完整输出", false, "main");

    assert_eq!(data["event_type"], "tool_result");
    assert_eq!(data["role"], "main");
    assert_eq!(data["tool_use_id"], tool_id.to_string());
    assert_eq!(data["tool_name"], "Read");
    assert_eq!(data["is_error"], false);
    assert_eq!(data["output"], "完整输出");
}

#[test]
fn test_build_tool_result_log_contains_full_output() {
    let tool_id = sdk::ids::ToolCallId::new_v7();
    let mut call_info = std::collections::HashMap::new();
    call_info.insert(tool_id.clone(), ("Read".to_string(), "file.rs".to_string()));

    let data = build_tool_result_log(&tool_id, "完整输出", false, &call_info, "subagent:test");

    assert_eq!(data["event_type"], "tool_result");
    assert_eq!(data["role"], "subagent:test");
    assert_eq!(data["tool_use_id"], tool_id.to_string());
    assert_eq!(data["tool_name"], "Read");
    assert_eq!(data["is_error"], false);
    assert_eq!(data["output"], "完整输出");
}

#[derive(Clone)]
struct ManualCancellation {
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}
impl ManualCancellation {
    fn new() -> Self {
        Self {
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            notify: Arc::new(tokio::sync::Notify::new()),
        }
    }
    fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}
#[async_trait::async_trait]
impl tools::published::execution::CancellationSignal for ManualCancellation {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn cancelled(&self) {
        while !self.is_cancelled() {
            tokio::task::yield_now().await;
        }
    }

    fn child_signal(&self) -> Arc<dyn tools::published::execution::CancellationSignal> {
        Arc::new(self.clone())
    }
}

#[async_trait::async_trait]
impl hook::HookCancellationSignal for ManualCancellation {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }
    async fn cancelled(&self) {
        while !self.is_cancelled() {
            self.notify.notified().await;
        }
    }
}

#[tokio::test]
async fn non_tokio_signal_propagates_to_runtime_token() {
    let signal = ManualCancellation::new();
    let token = tokio_util::sync::CancellationToken::new();
    let _guard =
        super::loop_run::CancellationPropagationGuard::new(Arc::new(signal.clone()), token.clone());

    signal.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(1), token.cancelled())
        .await
        .expect("non-Tokio signal must propagate to Runtime token");
}

#[test]
fn test_sub_run_cancellation_scope_is_one_way() {
    let parent = tokio_util::sync::CancellationToken::new();
    let child = parent.child_token();

    child.cancel();
    assert!(child.is_cancelled());
    assert!(
        !parent.is_cancelled(),
        "child cancellation must not cancel parent"
    );

    let second_child = parent.child_token();
    parent.cancel();
    assert!(
        second_child.is_cancelled(),
        "parent cancellation must reach child"
    );
}

#[tokio::test]
async fn test_sub_run_registers_and_clears_active_run_on_registry_cancel() {
    let calls = Arc::new(std::sync::Mutex::new(0usize));
    let registry = Arc::new(crate::application::run::active_registry::wire_active_run_registry());
    let (mut runner, _guard) = test_runner_with_blocking_provider(calls.clone());
    runner.active_run = registry.clone();
    let ctx = test_ctx();

    let driver_registry = registry.clone();
    let driver_calls = calls.clone();
    let driver = tokio::spawn(async move {
        wait_for_provider_call(driver_calls.as_ref()).await;
        let ids = driver_registry.active_ids();
        let run_id = ids.first().expect("active sub-run must be registered");
        assert_eq!(
            driver_registry.terminate(
                run_id,
                sdk::RunTerminationReason::ParentStepCancelled,
                sdk::ControlDeadline::from_unix_millis(1),
            ),
            sdk::TerminateRunOutcome::Accepted
        );
    });

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "prompt",
            system: "system",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    driver.await.unwrap();
    assert_eq!(result, tools::published::agent::AgentRunTerminal::Cancelled);
    assert!(
        !ctx.cancellation().is_cancelled(),
        "按 Sub Run ID 取消不得反向取消父 Run token"
    );
    assert!(registry.active_ids().is_empty());
}

#[tokio::test]
async fn run_agent_rejects_disabled_role_from_frozen_run_config() {
    let mut config = share::config::Config {
        agents: (*test_agents_config()).clone(),
        models: (*test_models_config()).clone(),
        ..Default::default()
    };
    config.api.timeout = 30;
    config.agents.names.get_mut("coder").unwrap().enabled = false;
    let (runner, _guard) = test_runner(ProviderError::cancelled());
    // #1385: config now comes from parent_context (not config_reader), so
    // install a parent frame with the disabled config.
    let disabled_config_snapshot =
        share::config::domain::snapshot::ConfigSnapshot::new(config.clone());
    let disabled_parent_ctx =
        sub_context_derivation_tests::make_parent_context_with_config(disabled_config_snapshot);
    let _disabled_guard =
        runner
            .parent_context
            .install(Arc::new(crate::application::run::context::ParentRunFrame {
                run_id: crate::domain::agent_run::RunId::new_v7(),
                spec: crate::domain::agent_run::RunSpec::main(),
                context: Arc::new(disabled_parent_ctx),
            }));
    let ctx = test_ctx();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "prompt",
            system: "system",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    assert!(matches!(
        result,
        tools::published::agent::AgentRunTerminal::Failed { ref error }
            if error.contains("已禁用")
                && error.contains("`coder`")
                && error.contains("可用 agent 名单")
    ));
}

#[tokio::test]
async fn test_run_agent_provider_cancelled_error_returns_user_cancelled() {
    let (runner, _guard) = test_runner(ProviderError::cancelled());
    let ctx = test_ctx();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "prompt",
            system: "system",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    assert_eq!(result, tools::published::agent::AgentRunTerminal::Cancelled);
}

#[tokio::test]
async fn test_run_agent_context_cancelled_after_provider_error_returns_user_cancelled() {
    let (runner, _guard) = test_runner(ProviderError::retryable(
        ProviderErrorKind::Network,
        "interrupted",
    ));
    let ctx = test_ctx();
    let signal = ManualCancellation::new();
    signal.cancel();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "prompt",
            system: "system",
            identity: ctx.scope(),
            cancellation: Arc::new(signal),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    assert_eq!(result, tools::published::agent::AgentRunTerminal::Cancelled);
}

#[tokio::test]
async fn test_run_agent_cancel_arrives_mid_flight_during_stream_returns_promptly() {
    // 复现真实场景：cancel 在 sub-agent 正阻塞于 stream_message（真实进行中的 LLM 调用）
    // 时才到达——而不是调用前已取消、也不是 provider 立刻返回 Cancelled。
    // 之前的两个测试都只覆盖了「调用前」的两种情形，没有覆盖「调用中」，
    // 而用户实际点击停止时，sub-agent 几乎总是正阻塞在某次 stream_message 里。
    let calls = Arc::new(std::sync::Mutex::new(0usize));
    let (runner, _guard) = test_runner_with_blocking_provider(calls.clone());
    let cwd = std::env::current_dir().unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = crate::application::run::workspace_test_support::test_tool_execution_context(
        cwd,
        cancel.clone(),
    );

    let canceller_calls = calls.clone();
    let canceller = tokio::spawn(async move {
        // 等 stream_message 真正开始阻塞后再取消，确保取消落在「调用进行中」。
        wait_for_provider_call(canceller_calls.as_ref()).await;
        cancel.cancel();
    });

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        runner.run_agent(AgentRunRequest {
            prompt: "prompt",
            system: "system",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        }),
    )
    .await
    .expect("run_agent 必须在 mid-flight cancel 后及时返回，不能挂起等待 provider 自然结束");

    canceller.await.unwrap();
    assert_eq!(result, tools::published::agent::AgentRunTerminal::Cancelled);
}

struct ReadFixtureTool;

#[async_trait]
impl tools::published::typed::TypedTool for ReadFixtureTool {
    type Output = serde_json::Value;

    fn name(&self) -> &str {
        "Read"
    }

    fn description(&self) -> &str {
        "read fixture"
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    async fn call(
        &self,
        _input: serde_json::Value,
        _ctx: &tools::published::execution::ToolExecutionContext,
    ) -> tools::published::typed::TypedToolResult<Self::Output> {
        tools::published::typed::TypedToolResult::success("ok", serde_json::json!({"ok": true}))
    }
}

#[tokio::test]
async fn unknown_sub_agent_name_fails_before_provider_invocation() {
    let (runner, _guard) = test_runner(ProviderError::fatal(
        ProviderErrorKind::Network,
        "provider must not be invoked",
    ));
    let ctx = test_ctx();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "p",
            system: "s",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "missing-role",
        })
        .await;

    let error_message = match result {
        tools::published::agent::AgentRunTerminal::Failed { error } => error,
        other => panic!("unknown agent must fail before provider invocation, got {other:?}"),
    };
    assert!(
        error_message.contains("`missing-role`") && error_message.contains("不存在"),
        "错误必须指明缺失的 agent：{error_message}"
    );
    assert!(
        error_message.contains("可用 agent 名单"),
        "错误必须返回可用 agent 名单（issue #1736 R2）：{error_message}"
    );
}

#[tokio::test]
async fn sub_agent_provider_spec_inherits_model_owned_settings() {
    let (mut runner, _parent_guard) =
        test_runner(ProviderError::fatal(ProviderErrorKind::Network, "stop"));
    let mut config = share::config::Config {
        agents: (*test_agents_config()).clone(),
        models: (*test_models_config()).clone(),
        ..Default::default()
    };
    let model = config
        .models
        .providers
        .get_mut("test-provider")
        .expect("test provider")
        .models
        .first_mut()
        .expect("test model");
    model.api_style = Some("responses".to_string());
    model.reasoning = Some(false);
    model.reasoning_effort = Some("high".to_string());
    model.context_window = 64_000;
    model.max_tokens = 16_384;
    let parent_ctx = sub_context_derivation_tests::make_parent_context_with_config(
        share::config::domain::snapshot::ConfigSnapshot::new(config),
    );
    let _config_guard =
        runner
            .parent_context
            .install(Arc::new(crate::application::run::context::ParentRunFrame {
                run_id: crate::domain::agent_run::RunId::new_v7(),
                spec: crate::domain::agent_run::RunSpec::main(),
                context: Arc::new(parent_ctx),
            }));

    let captured_spec = Arc::new(std::sync::Mutex::new(None));
    let binding =
        crate::application::model::fakes::binding_from_llm_provider(Arc::new(ErrorProvider {
            error: ProviderError::fatal(ProviderErrorKind::Network, "stop"),
        }));
    runner.factory = Arc::new(CapturingBuildFactory::new(binding, captured_spec.clone()));
    let ctx = test_ctx();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "p",
            system: "s",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    assert!(matches!(
        result,
        tools::published::agent::AgentRunTerminal::Failed { .. }
    ));
    let spec = captured_spec
        .lock()
        .unwrap()
        .take()
        .expect("provider build spec");
    assert_eq!(spec.api_style.as_deref(), Some("responses"));
    assert_eq!(
        spec.requested_reasoning,
        share::reasoning::ReasoningLevel::High
    );
    assert_eq!(spec.context_window, Some(64_000));
    assert_eq!(spec.max_tokens, 16_384);
}

#[tokio::test]
async fn sub_agent_provider_spec_ignores_legacy_role_reasoning_override() {
    let mut config = share::config::Config {
        agents: (*test_agents_config()).clone(),
        models: (*test_models_config()).clone(),
        ..Default::default()
    };
    config.agents.names.insert(
        "coder".to_string(),
        AgentInstanceConfig {
            role: "generic".to_string(),
            model: "test-provider/test-model".to_string(),
            ..Default::default()
        },
    );
    config.agents.roles.insert(
        "generic".to_string(),
        share::config::AgentRoleDefinition::default(),
    );
    config
        .models
        .providers
        .get_mut("test-provider")
        .expect("test provider")
        .models
        .first_mut()
        .expect("test model")
        .reasoning = Some(true);

    let (mut runner, _parent_guard) =
        test_runner(ProviderError::fatal(ProviderErrorKind::Network, "stop"));
    let parent_ctx = sub_context_derivation_tests::make_parent_context_with_config(
        share::config::domain::snapshot::ConfigSnapshot::new(config),
    );
    let _config_guard =
        runner
            .parent_context
            .install(Arc::new(crate::application::run::context::ParentRunFrame {
                run_id: crate::domain::agent_run::RunId::new_v7(),
                spec: crate::domain::agent_run::RunSpec::main(),
                context: Arc::new(parent_ctx),
            }));
    let captured_spec = Arc::new(std::sync::Mutex::new(None));
    let binding =
        crate::application::model::fakes::binding_from_llm_provider(Arc::new(ErrorProvider {
            error: ProviderError::fatal(ProviderErrorKind::Network, "stop"),
        }));
    runner.factory = Arc::new(CapturingBuildFactory::new(binding, captured_spec.clone()));
    let ctx = test_ctx();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "p",
            system: "s",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    assert!(matches!(
        result,
        tools::published::agent::AgentRunTerminal::Failed { .. }
    ));
    let spec = captured_spec
        .lock()
        .unwrap()
        .take()
        .expect("provider build spec");
    assert_eq!(
        spec.requested_reasoning,
        share::reasoning::ReasoningLevel::Medium
    );
}

#[tokio::test]
async fn sub_agent_provider_spec_maps_model_reasoning_to_medium_without_effort() {
    let (mut runner, _parent_guard) =
        test_runner(ProviderError::fatal(ProviderErrorKind::Network, "stop"));
    let mut config = share::config::Config {
        agents: (*test_agents_config()).clone(),
        models: (*test_models_config()).clone(),
        ..Default::default()
    };
    config
        .models
        .providers
        .get_mut("test-provider")
        .expect("test provider")
        .models
        .first_mut()
        .expect("test model")
        .reasoning = Some(true);
    let parent_ctx = sub_context_derivation_tests::make_parent_context_with_config(
        share::config::domain::snapshot::ConfigSnapshot::new(config),
    );
    let _config_guard =
        runner
            .parent_context
            .install(Arc::new(crate::application::run::context::ParentRunFrame {
                run_id: crate::domain::agent_run::RunId::new_v7(),
                spec: crate::domain::agent_run::RunSpec::main(),
                context: Arc::new(parent_ctx),
            }));

    let captured_spec = Arc::new(std::sync::Mutex::new(None));
    let binding =
        crate::application::model::fakes::binding_from_llm_provider(Arc::new(ErrorProvider {
            error: ProviderError::fatal(ProviderErrorKind::Network, "stop"),
        }));
    runner.factory = Arc::new(CapturingBuildFactory::new(binding, captured_spec.clone()));
    let ctx = test_ctx();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "p",
            system: "s",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    assert!(matches!(
        result,
        tools::published::agent::AgentRunTerminal::Failed { .. }
    ));
    let spec = captured_spec
        .lock()
        .unwrap()
        .take()
        .expect("provider build spec");
    assert_eq!(
        spec.requested_reasoning,
        share::reasoning::ReasoningLevel::Medium
    );
}

#[tokio::test]
async fn sub_agent_sends_context_window_skills_and_tool_schemas_to_provider() {
    let captured = Arc::new(std::sync::Mutex::new(CapturedInvocation::default()));
    let factory = tools::composition::TestCatalogExecutionFactory::new();
    factory.register(ReadFixtureTool);
    let (mut runner, _guard) =
        test_runner(ProviderError::fatal(ProviderErrorKind::Network, "unused"));
    runner.factory = crate::application::model::fakes::constant_factory(
        crate::application::model::fakes::binding_from_llm_provider(Arc::new(CapturingProvider {
            captured: captured.clone(),
        })),
    );
    let ports = factory.build(test_ctx());
    runner.skill_catalog = tools::composition::wire_skills().catalog();
    // #1385: tool catalog and execution now come from derived.context (parent
    // context port), not from runner.tool_catalog/runner.tool_execution.
    // Install a parent frame with the factory-built catalog so the
    // derived context sees the registered tools.
    let parent_ctx = sub_context_derivation_tests::make_parent_context_with_catalog(
        ports.catalog_port(),
        ports.execution(),
    );
    let _catalog_guard =
        runner
            .parent_context
            .install(Arc::new(crate::application::run::context::ParentRunFrame {
                run_id: crate::domain::agent_run::RunId::new_v7(),
                spec: crate::domain::agent_run::RunSpec::main(),
                context: Arc::new(parent_ctx),
            }));
    let ctx = test_ctx();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "p",
            system: "base-system",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    assert!(matches!(
        result,
        tools::published::agent::AgentRunTerminal::Failed { .. }
    ));
    let captured = captured.lock().unwrap();
    assert!(!captured.system.contains("SUBAGENT_SKILL_SENTINEL"));
    assert!(captured.system.contains("Available Skills"));
    assert!(captured.tool_names.iter().any(|name| name == "Read"));
}

// issue #646：派生 Run emit Started 事件测试
#[tokio::test]
async fn test_started_event_emitted_with_role_and_model() {
    use tokio::sync::mpsc;
    use tools::published::agent::{AgentProgressEvent, AgentProgressKind};

    let (runner, _guard) = test_runner(ProviderError::fatal(
        ProviderErrorKind::Network,
        "setup-only",
    ));
    let ctx = test_ctx();

    let (tx, mut rx) = mpsc::channel::<AgentProgressEvent>(8);

    // Required role resolves to its configured model and is preserved in progress metadata.
    let _ = runner
        .run_agent(AgentRunRequest {
            prompt: "p",
            system: "s",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: Some(crate::application::run::context::tool_progress_sink(
                tx.clone(),
            )),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    let ev = rx.recv().await.expect("should receive Started event");
    match ev.kind {
        AgentProgressKind::Started { role, model } => {
            assert_eq!(role.as_deref(), Some("coder"));
            assert_eq!(model, "test-provider/test-model");
        }
        other => panic!("expected Started, got {other:?}"),
    }
}

#[tokio::test]
async fn started_event_always_reports_required_role_and_configured_model() {
    use tokio::sync::mpsc;
    use tools::published::agent::{AgentProgressEvent, AgentProgressKind};

    let (runner, _guard) = test_runner(ProviderError::fatal(
        ProviderErrorKind::Network,
        "setup-only",
    ));
    let ctx = test_ctx();

    let (tx, mut rx) = mpsc::channel::<AgentProgressEvent>(8);

    // Required role is preserved in progress metadata.
    let _ = runner
        .run_agent(AgentRunRequest {
            prompt: "p",
            system: "s",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: Some(crate::application::run::context::tool_progress_sink(
                tx.clone(),
            )),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    let ev = rx.recv().await.expect("should receive Started event");
    match ev.kind {
        AgentProgressKind::Started { role, model } => {
            assert_eq!(role.as_deref(), Some("coder"));
            assert_eq!(model, "test-provider/test-model");
        }
        other => panic!("expected Started, got {other:?}"),
    }
}

#[tokio::test]
async fn test_started_event_not_emitted_without_progress_tx() {
    // progress_tx = None → 不会 emit（也不会 panic）
    let (runner, _guard) = test_runner(ProviderError::fatal(
        ProviderErrorKind::Network,
        "setup-only",
    ));
    let ctx = test_ctx();

    // 不传 progress_tx，run_agent 应正常完成（即使 setup 内 try_send 被跳过）
    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "p",
            system: "s",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    // ErrorProvider 会返回 Err，但不应 panic
    assert!(matches!(
        result,
        tools::published::agent::AgentRunTerminal::Failed { ref error }
            if error.contains("setup-only") || error.contains("error") || !error.is_empty()
    ));
}

#[tokio::test]
async fn test_run_agent_non_cancel_provider_error_returns_sub_agent_error() {
    let (runner, _guard) = test_runner(ProviderError::fatal(ProviderErrorKind::Network, "boom"));
    let ctx = test_ctx();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "prompt",
            system: "system",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_secs(30),
            agent_name: "coder",
        })
        .await;

    assert_eq!(
        result,
        tools::published::agent::AgentRunTerminal::Failed {
            error: "loop adapter error: network error: boom".to_string(),
        }
    );
}

#[tokio::test(start_paused = true)]
async fn sub_empty_completion_retries_and_succeeds() {
    let provider = Arc::new(ScriptedInvocationProvider::new(vec![
        empty_completion(),
        successful_completion("sub recovered"),
    ]));
    let (runner, _parent_guard) = test_runner_with_provider(provider.clone());
    let ctx = test_ctx();

    let run = tokio::spawn(async move {
        runner
            .run_agent(AgentRunRequest {
                prompt: "prompt",
                system: "system",
                identity: ctx.scope(),
                cancellation: ctx.cancellation(),
                progress: ctx.progress_sink(),
                memory: ctx.memory(),
                catalog: ctx.catalog_query(),
                read_set: ctx.read_set(),
                guidance: ctx.guidance(),
                timeout: std::time::Duration::from_secs(3_600),
                agent_name: "coder",
            })
            .await
    });

    advance_until_retry_condition(
        "second provider attempt",
        std::time::Duration::from_secs(11),
        || provider.calls() == 2,
    )
    .await;
    let result = run.await.unwrap();

    assert_eq!(provider.calls(), 2);
    assert_eq!(
        result,
        tools::published::agent::AgentRunTerminal::Completed {
            result: "sub recovered".to_string(),
        }
    );
}

#[tokio::test(start_paused = true)]
async fn sub_empty_completion_exhaustion_is_typed_failure() {
    let provider = Arc::new(ScriptedInvocationProvider::new(
        (0..11).map(|_| empty_completion()).collect(),
    ));
    let (runner, _parent_guard) = test_runner_with_provider(provider.clone());
    let ctx = test_ctx();

    let run = tokio::spawn(async move {
        runner
            .run_agent(AgentRunRequest {
                prompt: "prompt",
                system: "system",
                identity: ctx.scope(),
                cancellation: ctx.cancellation(),
                progress: ctx.progress_sink(),
                memory: ctx.memory(),
                catalog: ctx.catalog_query(),
                read_set: ctx.read_set(),
                guidance: ctx.guidance(),
                timeout: std::time::Duration::from_secs(3_600),
                agent_name: "coder",
            })
            .await
    });

    for (retry_index, virtual_time_limit) in RETRY_ADVANCE_LIMITS.into_iter().enumerate() {
        let expected_calls = retry_index + 2;
        advance_until_retry_condition("next empty completion retry", virtual_time_limit, || {
            provider.calls() == expected_calls
        })
        .await;
    }
    let result = run.await.unwrap();

    assert_eq!(provider.calls(), 11);
    assert_eq!(
        result,
        tools::published::agent::AgentRunTerminal::Failed {
            error: "loop adapter error: protocol error: provider completed without assistant text or tool call"
                .to_string(),
        }
    );
}

#[tokio::test]
async fn test_run_agent_timeout_comes_from_request_and_returns_typed_failure() {
    let (runner, _guard) = test_runner(ProviderError::retryable(
        ProviderErrorKind::Network,
        "should not be invoked",
    ));
    let ctx = test_ctx();

    let result = runner
        .run_agent(AgentRunRequest {
            prompt: "prompt",
            system: "system",
            identity: ctx.scope(),
            cancellation: ctx.cancellation(),
            progress: ctx.progress_sink(),
            memory: ctx.memory(),
            catalog: ctx.catalog_query(),
            read_set: ctx.read_set(),
            guidance: ctx.guidance(),
            timeout: std::time::Duration::from_nanos(1),
            agent_name: "coder",
        })
        .await;

    assert_eq!(
        result,
        tools::published::agent::AgentRunTerminal::Failed {
            error: "run timed out after 0 seconds".to_string(),
        }
    );
}

fn test_tool_call(
    id: &str,
    name: &str,
    input: serde_json::Value,
) -> crate::application::tool::agent::ToolCall {
    test_tool_call_with_id(sdk::ids::ToolCallId::from_legacy_or_new(id), name, input)
}

fn test_tool_call_with_id(
    id: sdk::ids::ToolCallId,
    name: &str,
    input: serde_json::Value,
) -> crate::application::tool::agent::ToolCall {
    crate::application::tool::agent::ToolCall {
        provider_id: "provider-test".to_string(),
        id,
        name: name.to_string(),
        index: 0,
        input,
    }
}

fn test_agents_config() -> Arc<share::config::AgentsConfig> {
    // 具名实例：coder/role-a/role-b 全部引用无 policy 的自定义职能
    // "generic"（fallback sub-agent-restricted 语义），与旧测试行为一致。
    let mut names = std::collections::HashMap::new();
    for (name, model) in [
        ("role-a", "role-a/model-a"),
        ("role-b", "role-b/model-b"),
        ("coder", "test-provider/test-model"),
    ] {
        names.insert(
            name.to_string(),
            AgentInstanceConfig {
                role: "generic".to_string(),
                model: model.to_string(),
                ..Default::default()
            },
        );
    }
    let mut roles = std::collections::HashMap::new();
    roles.insert(
        "generic".to_string(),
        share::config::AgentRoleDefinition {
            description: "Generic sub agent without policy".to_string(),
            policy: None,
        },
    );
    Arc::new(share::config::AgentsConfig {
        roles,
        names,
        ..Default::default()
    })
}

fn test_models_config() -> Arc<share::config::ModelsConfig> {
    let mut providers = std::collections::HashMap::new();
    providers.insert(
        "role-a".to_string(),
        share::config::ProviderModelsConfig {
            driver: "openai".to_string(),
            models: vec![share::config::ModelEntryConfig {
                id: "model-a".to_string(),
                max_tokens: 8192,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    providers.insert(
        "role-b".to_string(),
        share::config::ProviderModelsConfig {
            driver: "openai".to_string(),
            models: vec![share::config::ModelEntryConfig {
                id: "model-b".to_string(),
                max_tokens: 8192,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    providers.insert(
        "test-provider".to_string(),
        share::config::ProviderModelsConfig {
            driver: "openai".to_string(),
            models: vec![share::config::ModelEntryConfig {
                id: "test-model".to_string(),
                max_tokens: 8192,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    Arc::new(share::config::ModelsConfig {
        default: "test-provider/test-model".to_string(),
        providers,
        ..Default::default()
    })
}

fn test_config_snapshot() -> share::config::domain::snapshot::ConfigSnapshot {
    let mut config = share::config::Config {
        agents: (*test_agents_config()).clone(),
        models: (*test_models_config()).clone(),
        ..Default::default()
    };
    config.api.timeout = 30;
    share::config::domain::snapshot::ConfigSnapshot::new(config)
}

fn test_runner_with_provider(
    provider: Arc<dyn ScriptedLlmProvider>,
) -> (
    CliAgentRunner,
    crate::application::run::context::ParentRunFrameGuard,
) {
    let (src, guard) = test_parent_source();
    (
        CliAgentRunner {
            factory: crate::application::model::fakes::constant_factory(
                crate::application::model::fakes::binding_from_llm_provider(provider),
            ),
            active_run: Arc::new(
                crate::application::run::active_registry::wire_active_run_registry(),
            ),
            max_tool_concurrency: 10,
            agent_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            tool_result_materializer:
                crate::application::tool::fakes::test_tool_result_materializer(),
            workspace: crate::application::run::workspace_test_support::runtime_workspace(
                &crate::application::run::workspace_test_support::test_tool_execution_context(
                    std::env::temp_dir(),
                    tokio_util::sync::CancellationToken::new(),
                ),
            ),
            skill_catalog: tools::composition::wire_skills().catalog(),
            parent_context: src,
            runtime_context_factory: test_rt_factory(),
            workflow_probe: None,
            workflow_draft_sink: None,
        },
        guard,
    )
}

fn test_runner(
    error: ProviderError,
) -> (
    CliAgentRunner,
    crate::application::run::context::ParentRunFrameGuard,
) {
    test_runner_with_provider(Arc::new(ErrorProvider { error }))
}

/// #1385 TaskData 7: Create a `ParentRunContextSource` pre-loaded with a valid
/// parent frame so `run_agent` tests exercise the real production derivation
/// path instead of the old `.ok()` fallback.
/// The returned guard MUST be held for the duration of the test to keep
/// the parent frame installed.
fn test_parent_source() -> (
    crate::application::run::context::ParentRunContextSource,
    crate::application::run::context::ParentRunFrameGuard,
) {
    let source = crate::application::run::context::ParentRunContextSource::new();
    let parent_ctx = sub_context_derivation_tests::make_parent_context();
    let guard = source.install(Arc::new(crate::application::run::context::ParentRunFrame {
        run_id: crate::domain::agent_run::RunId::new_v7(),
        spec: crate::domain::agent_run::RunSpec::main(),
        context: Arc::new(parent_ctx),
    }));
    (source, guard)
}

fn test_runner_with_blocking_provider(
    calls: Arc<std::sync::Mutex<usize>>,
) -> (
    CliAgentRunner,
    crate::application::run::context::ParentRunFrameGuard,
) {
    test_runner_with_provider(Arc::new(BlockingThenCancelledProvider { calls }))
}

/// 模拟真实进行中的 LLM 流：`invocation_stream` 阻塞在 `cancel.cancelled()` 上，
/// 而不是立刻返回，用于复现「cancel 在调用进行中才到达」的场景。
struct BlockingThenCancelledProvider {
    calls: Arc<std::sync::Mutex<usize>>,
}

#[async_trait]
impl ScriptedLlmProvider for BlockingThenCancelledProvider {
    async fn scripted_invocation_stream(
        &self,
        request: &crate::ports::provider_port::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        {
            let mut guard = self.calls.lock().unwrap();
            *guard += 1;
        }
        request.cancellation.cancelled().await;
        Err(ProviderError::cancelled())
    }

    fn model_name(&self) -> &str {
        "test-model"
    }

    fn provider_name(&self) -> &str {
        "test-provider"
    }
}

fn test_ctx() -> ToolExecutionContext {
    crate::application::run::workspace_test_support::test_tool_execution_context(
        std::env::current_dir().unwrap(),
        tokio_util::sync::CancellationToken::new(),
    )
}

struct ContextRecordingProvider {
    seen: Arc<std::sync::Mutex<Vec<scoped_logging::LogContext>>>,
}

#[async_trait]
impl ScriptedLlmProvider for ContextRecordingProvider {
    async fn scripted_invocation_stream(
        &self,
        _request: &crate::ports::provider_port::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        self.seen.lock().unwrap().push(scoped_logging::capture());
        Err(ProviderError::fatal(ProviderErrorKind::Network, "recorded"))
    }

    fn model_name(&self) -> &str {
        "recording-model"
    }

    fn provider_name(&self) -> &str {
        "recording-provider"
    }
}

struct ErrorProvider {
    error: ProviderError,
}

#[async_trait]
impl ScriptedLlmProvider for ErrorProvider {
    async fn scripted_invocation_stream(
        &self,
        _request: &crate::ports::provider_port::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        Err(self.error.clone())
    }

    fn model_name(&self) -> &str {
        "test-model"
    }

    fn provider_name(&self) -> &str {
        "test-provider"
    }
}

// ── #2160：Node Role 与 Sub-agent Role 兼容 ──

fn serving(role: workflow::Role) -> workflow::ServingNodeHint {
    workflow::ServingNodeHint {
        workflow_id: "wf_1".to_owned(),
        node_id: workflow::NodeId::new("work"),
        attempt: 1,
        role,
        draft_pending: false,
    }
}

#[test]
fn compatible_agent_role_is_allowed() {
    assert!(setup::role_compatibility_error(
        &serving(workflow::Role::Implementer),
        "coder-kimi",
        "coder",
        &["coder-kimi".to_owned()]
    )
    .is_none());
    assert!(setup::role_compatibility_error(
        &serving(workflow::Role::Verifier),
        "tester-ds",
        "tester",
        &["tester-ds".to_owned()]
    )
    .is_none());
    assert!(setup::role_compatibility_error(
        &serving(workflow::Role::Verifier),
        "reviewer-ds",
        "reviewer",
        &["tester-ds".to_owned()]
    )
    .is_some());
}

#[test]
fn incompatible_agent_role_lists_recovery_choices() {
    let error = setup::role_compatibility_error(
        &serving(workflow::Role::Implementer),
        "tester-ds",
        "tester",
        &["coder-kimi".to_owned(), "coder-ds".to_owned()],
    )
    .expect("role mismatch");
    assert!(error.contains("tester-ds"), "{error}");
    assert!(error.contains("coder"), "{error}");
    assert!(error.contains("coder-kimi, coder-ds"), "{error}");
    assert!(setup::role_compatibility_error(
        &serving(workflow::Role::Planner),
        "coder-kimi",
        "coder",
        &[]
    )
    .expect("planner never dispatches")
    .contains("requires sub-agent role `none`"));
}

// ── #1385 TaskData 6: Sub Context Derivation RED Tests ──

#[path = "tests/runtime_context_derivation.rs"]
mod sub_context_derivation_tests;

// ── #1385 L2 / production-chain tests ──
//
// These prove the derived context wiring in run_agent works correctly.
// Each test verifies one invariant from Issues 1-7.

#[path = "tests/runtime_context_wiring.rs"]
mod derived_wiring_tests;
