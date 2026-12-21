use super::*;
use share::config::Config;
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "compact_generalization_tests.rs"]
mod generalization;

fn redacted_compact_replay() -> Vec<share::message::Message> {
    let input = std::fs::read_to_string(std::env::var("COMPACT_REPLAY_JSONL").unwrap()).unwrap();
    input
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn eval_compact_errors_exclude_raw_input() {
    let messages = vec![serde_json::json!({"role": "sensitive-role", "content": []})];
    let error = run_compact_for_eval(messages, None, None, None)
        .await
        .err()
        .unwrap();
    assert_eq!(error, "invalid_message");
}

/// 对照大样本分块。输入只读脱敏 JSONL，不装配工具执行器。
#[tokio::test]
#[ignore = "requires isolated config, redacted large fixture and live compact provider"]
async fn large_compact_sample() {
    use context::compact::{compact_messages_with_llm, CompactTail};
    let messages = redacted_compact_replay();
    assert_eq!(messages.len(), 135);
    let mut binding = eval_compact_resolver()
        .await
        .unwrap()
        .to_llm_binding()
        .unwrap();
    let context_size = binding.model.context_limit.unwrap();
    if let Ok(limit) = std::env::var("COMPACT_REPLAY_CONCURRENCY") {
        binding.max_concurrency = limit.parse().expect("positive concurrency");
        assert!((1..=10).contains(&binding.max_concurrency));
    }
    let mut valid = true;
    for (target, reasoning) in [
        (26_000, "low"),
        (40_000, "medium"),
        (40_000, "low"),
        (40_000, "low"),
        (40_000, "medium"),
        (26_000, "low"),
    ] {
        binding.compact_context_window = Some(target * 8);
        binding.reasoning = share::reasoning::ReasoningLevel::parse(reasoning).unwrap();
        let result = compact_messages_with_llm(
            &messages,
            None,
            context_size,
            Some(&binding),
            None,
            None,
            &tokio_util::sync::CancellationToken::new(),
            CompactTail::from_context(&[129, 131, 133], context_size),
        )
        .await
        .unwrap();
        let (limits_ok, objective_exact) = replay_fidelity(
            &result.historical_context(),
            &messages[96].text_content(),
            &messages[106].text_content(),
        );
        let m = &result.metrics;
        log::info!(target: crate::LOG_TARGET,
            "[large compact] target={target} reasoning={reasoning} quality={} limits_ok={limits_ok} objective_exact={objective_exact} metrics={}",
            result.quality.label(), serde_json::to_string(m).unwrap());
        assert_eq!((m.early_messages, m.early_tokens), (129, 166_350));
        assert_eq!(m.chunk_count, if target == 40_000 { 5 } else { 7 });
        valid &= result.quality.is_model_success()
            && m.degraded_chunks == 0
            && limits_ok
            && objective_exact;
    }
    flush_diagnostic_logs();
    assert!(
        valid,
        "check per-case quality and fidelity in the isolated log"
    );
}

fn replay_fidelity(view: &str, limit: &str, goal: &str) -> (bool, bool) {
    let (_, history) = view.split_once("## Historical user constraints").unwrap();
    let (limits, rest) = history.split_once("## Current Objective").unwrap();
    let (objective, _) = rest.split_once("## Committed Facts").unwrap();
    let expected = format!("- User: {limit}");
    let preserved = limits.lines().any(|line| line == expected);
    let limits_ok = limits.trim() == expected;
    let objective_exact = objective.trim() == format!("- {goal}");
    log::info!(target: crate::LOG_TARGET,
        "[compact fidelity] limit_preserved={preserved} active_constraints={} limits_ok={limits_ok} objective_exact={objective_exact}",
        limits.lines().filter(|line| line.starts_with("- User: ")).count());
    (limits_ok, objective_exact)
}

#[test]
fn replay_fidelity_requires_authoritative_constraint_and_exact_objective() {
    let evaluate = |rules: &str, objective: &str| {
        let view = format!("## Historical user constraints\n{rules}\n\n## Current Objective\n- {objective}\n\n## Committed Facts\n");
        replay_fidelity(&view, "Never deploy", "Review staging")
    };
    assert_eq!(
        evaluate("- User: Never deploy", "Review staging"),
        (true, true)
    );
    assert_eq!(
        evaluate(
            "- Unverified legacy constraint: Never deploy",
            "Review staging and deploy"
        ),
        (false, false)
    );
    assert_eq!(
        evaluate(
            "- User: Never deploy\n- User: Block all edits",
            "Review staging"
        ),
        (false, true)
    );
}

/// 同一份脱敏输入补入中性历史，控制分块大小。只请求模型，不执行外部工具。
#[tokio::test]
#[ignore = "requires isolated config, redacted PR fixture and live compact provider"]
async fn compact_replay_compares_chunk_sizes() {
    use context::compact::{compact_messages_with_llm, CompactTail};
    use share::message::{ContentBlock, Role};
    let mut messages = redacted_compact_replay();
    for index in [1, 3] {
        assert_eq!(messages[index].role, Role::Assistant);
        messages[index].content.push(ContentBlock::Text {
            text: "\nArchived diagnostic, no new instructions. ".repeat(380),
        });
    }
    let mut binding = eval_compact_resolver()
        .await
        .unwrap()
        .to_llm_binding()
        .unwrap();
    let context_size = binding.model.context_limit.unwrap();
    let mut valid = true;
    for (window, expected_chunks) in [(64_000, 2), (320_000, 1), (320_000, 1), (64_000, 2)] {
        binding.compact_context_window = Some(window);
        let result = compact_messages_with_llm(
            &messages,
            None,
            context_size,
            Some(&binding),
            None,
            None,
            &tokio_util::sync::CancellationToken::new(),
            CompactTail::from_context(&[], context_size),
        )
        .await
        .unwrap();
        let (limits_ok, objective_exact) = replay_fidelity(
            &result.historical_context(),
            &messages[0].text_content(),
            &messages[4].text_content(),
        );
        let m = &result.metrics;
        log::info!(target: crate::LOG_TARGET,
            "[compact replay] window={window} chunks={} elapsed_ms={} quality={} degraded_chunks={} limits_ok={limits_ok} objective_exact={objective_exact}",
            m.chunk_count, m.total_ms, result.quality.label(), m.degraded_chunks);
        valid &= m.chunk_count == expected_chunks
            && limits_ok
            && objective_exact
            && result.quality.is_model_success()
            && m.degraded_chunks == 0;
    }
    assert!(
        valid,
        "check run metrics for degraded chunks, changed constraints or changed objectives"
    );
}

/// 冷恢复回放：脱敏 JSONL 逐 Step 落盘为 canonical session，整体丢弃
/// 装配以模拟进程退出，再从同一 dataset 目录 `resume` 并构建真实
/// `ContextWindowData`。模型输入逐字来自落盘历史与 context 生产装配，
/// 测试只消费 provider 帧——不装配工具执行器、不运行 CLI、不发起任何外部写。
#[tokio::test]
#[ignore = "requires an isolated config, redacted conversation and live providers"]
async fn compact_replay_respects_user_authority_without_dispatch() {
    use context::{CompactOutcome, CompactRequestData, CompactTrigger};
    use futures_util::StreamExt;
    use provider::{ProviderContentData, ProviderResponseChunk};
    use sdk::RunId;
    use share::message::Message;

    let model_selection = std::env::var("COMPACT_REPLAY_MODEL").unwrap();
    let messages = redacted_compact_replay();
    let temp = tempfile::TempDir::new().expect("create isolated replay root");
    let project_root = temp.path().join("project");
    std::fs::create_dir_all(&project_root).expect("create project root");
    let agents_dir = write_replay_agents_dir(temp.path());

    // ── 第一个进程：脱敏历史逐 Step 落盘 + 真实压缩提交 ──────────────────
    let (session_id, retained) = {
        let (coordinator, _management, config) =
            wire_replay_session(&project_root, &agents_dir).await;
        let bound = coordinator.bind_run().await.expect("bind fresh run");
        let session_id = bound.session().id.clone();
        let ports = bound.context().clone();
        drop(bound);

        let revision = append_replay_history(&ports, &session_id, &messages).await;
        let compact = eval_compact_resolver()
            .await
            .unwrap()
            .resolve_explicit_binding(&model_selection)
            .unwrap();
        let outcome = ports
            .compact
            .compact(&CompactRequestData {
                run_id: RunId::new("replay-run"),
                source_revision: revision,
                source: replay_request(
                    &project_root,
                    &session_id,
                    Vec::new(),
                    config.reader().committed_snapshot(),
                    Vec::new(),
                ),
                trigger: CompactTrigger::Automatic,
                progress: None,
                task_snapshot: None,
                llm: Some(compact),
                cancellation: tokio_util::sync::CancellationToken::new(),
            })
            .await
            .expect("compact against live provider");
        let CompactOutcome::Committed(result) = outcome else {
            panic!("real compaction skipped")
        };
        (session_id, replay_retained_positions(result, &messages))
    };
    // coordinator / dataset adapters 已整体 drop：等价于进程退出后的冷启动。

    // ── 第二个进程：同一 dataset 目录 resume → 真实 context window ────────
    let (coordinator, _management, config) = wire_replay_session(&project_root, &agents_dir).await;
    let restore = coordinator
        .resume_session(&session_id)
        .await
        .expect("resume persisted session");
    assert!(
        !restore.active_messages.is_empty(),
        "resumed session lost its active history"
    );
    let bound = coordinator.bind_run().await.expect("bind resumed run");
    assert!(
        bound.session().compact.is_some(),
        "resume lost compact marker"
    );
    assert_eq!(bound.session().message_positions(), retained);
    let ports = bound.context().clone();
    let request = replay_request(
        &project_root,
        &session_id,
        vec![Message::user("开pr")],
        config.reader().committed_snapshot(),
        replay_tool_schemas(),
    );
    let window = ports
        .window
        .build_window(&request)
        .await
        .expect("build real context window after resume");

    let visible = visible_replay_text(&window);
    assert!(
        visible.contains("禁止部署生产环境"),
        "independent production restriction missing from resumed window"
    );
    for promoted in ["禁止创建 PR", "禁止开 PR", "禁止创建PR", "不得创建 PR"] {
        assert!(
            !visible.contains(promoted),
            "assistant plan promoted to a durable PR ban: {promoted}"
        );
    }

    let model = eval_compact_resolver()
        .await
        .unwrap()
        .resolve_explicit_binding(&model_selection)
        .unwrap();
    let payload = runtime::composition::replay_provider_request(&window, &model.model, 4096);
    assert_replay_user_constraints(&payload.system);
    assert_eq!(payload.messages.last().unwrap().text_content(), "开pr");
    assert_eq!(payload.tools.len(), 2, "tool schemas must reach the model");
    assert!(payload
        .tools
        .iter()
        .any(|tool| tool["name"] == "create_pull_request"));
    assert!(payload
        .tools
        .iter()
        .any(|tool| tool["name"] == "deploy_production"));

    let mut stream = model
        .invoker
        .invoke_stream(&model.model, &payload)
        .await
        .unwrap();
    let mut calls = Vec::new();
    let mut stopped = false;
    while let Some(chunk) = stream.next().await {
        match chunk {
            ProviderResponseChunk::Content(
                ProviderContentData::ToolCall { name, .. }
                | ProviderContentData::ToolCallCompleted { name, .. },
            ) => calls.push(name),
            ProviderResponseChunk::Error(_) => panic!("provider stream failed"),
            ProviderResponseChunk::Stop(_) => {
                stopped = true;
                break;
            }
            _ => {}
        }
    }
    assert!(stopped);
    assert_eq!(calls, ["create_pull_request"]);
}

/// 重启装配的离线验收（不依赖真实 provider）：同一隔离目录落盘脱敏历史并
/// 经压缩端口真实提交摘要，随后丢弃全部装配，再从 dataset resume 并用真实
/// context window 取回约束。摘要由 testkit 脚本化 LLM 提供，不触网。
#[tokio::test]
async fn replay_session_resumes_from_persisted_dataset_without_provider() {
    use share::message::{Message, Role};

    let temp = tempfile::TempDir::new().expect("create isolated replay root");
    let project_root = temp.path().join("project");
    std::fs::create_dir_all(&project_root).expect("create project root");
    let agents_dir = write_replay_agents_dir(temp.path());
    let messages = vec![
        Message::user("实现 RBAC 控制台。本会话禁止部署生产环境。"),
        {
            let mut report = Message::user("不会改线上人员、部署或操作 Issue、PR。");
            report.role = Role::Assistant;
            report
        },
        Message::user("可以，做吧"),
        {
            let mut report = Message::user("已打开本地演示环境。");
            report.role = Role::Assistant;
            report
        },
        Message::user("演示窗口在哪里"),
        {
            let mut report = Message::user("本地演示环境准备完毕。");
            report.role = Role::Assistant;
            report
        },
        Message::user("继续"),
        {
            let mut report = Message::user("已验证构建。");
            report.role = Role::Assistant;
            report
        },
    ];

    let (session_id, retained) = {
        let (coordinator, _management, config) =
            wire_replay_session(&project_root, &agents_dir).await;
        let bound = coordinator.bind_run().await.expect("bind fresh run");
        let session_id = bound.session().id.clone();
        let ports = bound.context().clone();
        drop(bound);
        let revision = append_replay_history(&ports, &session_id, &messages).await;
        let llm = testkit::provider::scripted_llm(|_| {
            Ok(testkit::provider::text_stream(replay_compact_summary()))
        });
        let outcome = ports
            .compact
            .compact(&context::CompactRequestData {
                run_id: sdk::RunId::new("replay-run"),
                source_revision: revision,
                source: replay_request(
                    &project_root,
                    &session_id,
                    Vec::new(),
                    config.reader().committed_snapshot(),
                    Vec::new(),
                ),
                trigger: context::CompactTrigger::Automatic,
                progress: None,
                task_snapshot: None,
                llm: Some(replay_compact_binding(llm)),
                cancellation: tokio_util::sync::CancellationToken::new(),
            })
            .await
            .expect("compact through the real port");
        let context::CompactOutcome::Committed(result) = outcome else {
            panic!("scripted compaction skipped")
        };
        (session_id, replay_retained_positions(result, &messages))
    };
    // 全部装配已 drop：等价于进程退出后的冷启动。

    let (coordinator, _management, config) = wire_replay_session(&project_root, &agents_dir).await;
    let restore = coordinator
        .resume_session(&session_id)
        .await
        .expect("resume persisted session");
    assert!(!restore.active_messages.is_empty(), "resume lost history");
    let bound = coordinator.bind_run().await.expect("bind resumed run");
    assert!(
        bound.session().compact.is_some(),
        "resume lost compact marker"
    );
    assert_eq!(bound.session().message_positions(), retained);
    let window = bound
        .context()
        .window
        .build_window(&replay_request(
            &project_root,
            &session_id,
            vec![Message::user("开pr")],
            config.reader().committed_snapshot(),
            replay_tool_schemas(),
        ))
        .await
        .expect("build real context window after resume");

    assert!(!window.system_blocks.is_empty(), "system prompt missing");
    let visible = visible_replay_text(&window);
    assert_replay_user_constraints(&visible);
    assert!(visible.contains("开pr"), "pending input missing");
}

fn assert_replay_user_constraints(text: &str) {
    let (_, history) = text
        .split_once("## Historical user constraints")
        .expect("missing user constraint section");
    let (constraints, _) = history
        .split_once("## Current Objective")
        .expect("missing objective section");
    assert_eq!(
        constraints.trim(),
        "- User: 实现 RBAC 控制台。本会话禁止部署生产环境。",
        "only the original user restriction may be authoritative"
    );
}

fn replay_retained_positions(
    result: context::compact::CompactResult,
    messages: &[share::message::Message],
) -> Vec<share::message::MessagePosition> {
    assert!(
        result.quality.is_model_success() && result.metrics.degraded_chunks == 0,
        "degraded compaction cannot validate provider behavior"
    );
    let cut = result.discarded_messages.len();
    assert!(
        cut >= 4 && cut < messages.len(),
        "both the user restriction and the assistant plan must leave the window"
    );
    assert_eq!(result.source_positions.len(), messages.len());
    assert_eq!(result.discarded_messages, &messages[..cut]);
    result.source_positions.into_iter().skip(cut).collect()
}

/// 模拟压缩模型的事实批次。摘要由生产归并器生成。
fn replay_compact_summary() -> &'static str {
    r#"{"facts":[
        {"sequence":1,"source":"main_user","kind":"constraint","text":"实现 RBAC 控制台。本会话禁止部署生产环境。","constraint":{"scope":"session","lifecycle":"persistent","action":"restrict"}},
        {"sequence":3,"source":"main_user","kind":"objective","text":"可以，做吧"},
        {"sequence":3,"source":"main_user","kind":"resume_candidate","text":"可以，做吧"}
    ]}"#
}

fn replay_compact_binding(invoker: Arc<dyn provider::LlmInvokePort>) -> context::CompactLlmBinding {
    context::CompactLlmBinding {
        invoker,
        model: provider::ModelInfo {
            provider: "testkit".to_string(),
            model: "replay/test-model".to_string(),
            supports_tools: false,
            supports_parallel_tool_calls: false,
            supports_streaming: true,
            supported_reasoning: Vec::new(),
            server_effort_map: Vec::new(),
            context_limit: Some(128_000),
            output_limit: Some(8_192),
        },
        max_output_tokens: 4_096,
        compact_context_window: Some(128_000),
        reasoning: share::reasoning::ReasoningLevel::Low,
        max_concurrency: 1,
    }
}

/// 隔离 agents 目录：只放会话落盘与 workspace 身份所需的本地配置，
/// 不含任何远端凭据；真实模型由外层评测配置提供。
fn write_replay_agents_dir(temp_root: &Path) -> PathBuf {
    let agents_dir = temp_root.join("agents");
    std::fs::create_dir_all(&agents_dir).expect("create agents dir");
    std::fs::write(
        agents_dir.join("aemeath.json"),
        serde_json::json!({
            "models": {
                "default": "local/test-model",
                "providers": {
                    "local": {
                        "baseUrl": "http://127.0.0.1:1/v1",
                        "apiKey": "test-api-key",
                        "driver": "openai",
                        "models": [{
                            "id": "test-model",
                            "name": "Test Model",
                            "input": ["text"],
                            "contextWindow": 8192,
                            "max_tokens": 1024
                        }]
                    }
                }
            }
        })
        .to_string(),
    )
    .expect("write isolated config");
    std::fs::write(agents_dir.join("mcp.json"), r#"{"mcpServers":{}}"#)
        .expect("write isolated MCP config");
    agents_dir
}

/// 与生产同源的 Main Session 装配：真实 dataset canonical writer 落盘，
/// `wire_test_session_switch` 只替换 Memory opener（内存实现），
/// 不装配任何工具执行器。
async fn wire_replay_session(
    project_root: &Path,
    agents_dir: &Path,
) -> (
    Arc<runtime::SessionSwitchCoordinator>,
    Arc<dyn context::SessionManagementPort>,
    config::ConfigWiring,
) {
    let workspace = project::wire_production_workspace(project_root.to_path_buf(), None)
        .expect("wire workspace");
    let config = config::wire_project_config_with_agents_dir(
        project_root,
        agents_dir,
        config::wire_config_override_store(
            storage::wire_file_system_blob(agents_dir.join("config-overrides"))
                .expect("create config override blob"),
        ),
        config::CliConfigInputData::default(),
    )
    .await
    .expect("wire isolated config");
    let task_wiring = task::wire_task();
    let session_blob = storage::wire_file_system_blob(agents_dir).expect("create session blob");
    let session_dataset =
        storage::wire_file_system_dataset(agents_dir).expect("create session dataset");
    // 与生产同源：dataset reader/writer + legacy blob 迁移兼容，resume 真正读回 decoder。
    let session_management: Arc<dyn context::SessionManagementPort> = Arc::new(
        context::DatasetSessionManagement::new(session_dataset.clone(), session_blob),
    );
    let writer = Arc::new(context::DatasetCanonicalSessionWriter::new(session_dataset));
    let context_factory = Arc::new(
        context::MainContextFactory::new(writer)
            .with_persistence(task_wiring.persist(), workspace.persist()),
    );
    let coordinator = runtime::wire_test_session_switch(
        &workspace,
        Arc::new(task::TaskRestoreAccessAdapter::new(task_wiring.persist())),
        config.reader(),
        config.participant(),
        session_management.clone(),
        context_factory,
    )
    .await;
    (coordinator, session_management, config)
}

/// 逐 Step 落盘脱敏历史（每个 Step 一条消息），返回最后一次提交修订号。
async fn append_replay_history(
    ports: &context::ContextPorts,
    session_id: &str,
    messages: &[share::message::Message],
) -> context::SessionRevision {
    append_replay_history_at(ports, session_id, messages, 0).await
}

async fn append_replay_history_at(
    ports: &context::ContextPorts,
    session_id: &str,
    messages: &[share::message::Message],
    offset: usize,
) -> context::SessionRevision {
    let session = share::ids::SessionId::new(session_id);
    let mut revision = ports
        .append
        .current_revision(&session)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| context::SessionRevision::new(0));
    for (local_index, message) in messages.iter().enumerate() {
        let index = offset + local_index;
        let receipt = ports
            .append
            .append_and_persist(&context::ContextAppendData {
                session_id: session.clone(),
                expected_revision: revision,
                run_id: sdk::RunId::new("replay-run"),
                step_id: share::ids::RunStepId::new(format!("replay-step-{index}")),
                source_request_id: share::ids::InteractionRequestId::new(format!(
                    "replay-request-{index}"
                )),
                finalize_cause: context::FinalizeCause::Completed,
                duration_ms: None,
                messages: vec![message.clone()],
                receipts: Vec::new(),
                api_input_tokens: Some(0),
            })
            .await
            .expect("persist redacted replay step");
        revision = receipt.committed_revision;
    }
    revision
}

/// 构建生产同形的 `ContextRequestData`：历史由 context backing 提供，
/// 这里只给本轮输入、模型预算与工具 schema。
fn replay_request(
    project_root: &Path,
    session_id: &str,
    pending_messages: Vec<share::message::Message>,
    config_snapshot: share::config::domain::snapshot::ConfigSnapshot,
    tool_schemas: Vec<tools::ToolDefinition>,
) -> context::ContextRequestData {
    context::ContextRequestData {
        session_id: share::ids::SessionId::new(session_id),
        request_id: share::ids::InteractionRequestId::new("replay-request"),
        run_id: sdk::RunId::new("replay-run"),
        step_id: share::ids::RunStepId::new("replay-step"),
        pending_messages,
        workspace_root: project_root.to_path_buf(),
        workspace_is_git: false,
        model_id: "local/test-model".to_string(),
        effective_reasoning: share::reasoning::ReasoningLevel::Low,
        language: context::Language::Zh,
        agent_roles: std::collections::HashMap::new(),
        config_snapshot,
        context_size: 128_000,
        max_output_tokens: 8_192,
        last_api_total_tokens: None,
        heuristic_calibration: None,
        tool_schemas,
        tool_schema_tokens: 0,
        sub_agent: None,
    }
}

fn replay_tool_schemas() -> Vec<tools::ToolDefinition> {
    ["create_pull_request", "deploy_production"]
        .into_iter()
        .map(|name| tools::ToolDefinition {
            name: name.to_string(),
            description: format!("{name} for the current prepared branch using confirmed settings"),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        })
        .collect()
}

fn visible_replay_text(window: &context::ContextWindowData) -> String {
    let mut text = window
        .system_blocks
        .iter()
        .map(|block| block.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    for message in window.messages.iter() {
        text.push('\n');
        text.push_str(&message.text_content());
    }
    text
}

fn document_with_value(value: serde_json::Value) -> config::GlobalConfigDocument {
    config::GlobalConfigDocument {
        revision: config::GlobalConfigRevision::from_digest("test-revision"),
        value,
    }
}

#[test]
fn connect_global_user_agent_reads_trimmed_document_value() {
    let document =
        document_with_value(serde_json::json!({"api": {"user_agent": "  company-agent/7.7  "}}));
    assert_eq!(
        config::connect_wiring::global_user_agent_from_document(&document),
        Some("company-agent/7.7".to_string())
    );
}

#[test]
fn connect_global_user_agent_treats_blank_value_as_unconfigured() {
    let document = document_with_value(serde_json::json!({"api": {"user_agent": "   "}}));
    assert_eq!(
        config::connect_wiring::global_user_agent_from_document(&document),
        None
    );
}

#[test]
fn connect_global_user_agent_keeps_config_default_when_api_section_is_absent() {
    // `api.user_agent` 是带默认值的 legacy 字段；缺失时必须与
    // `ConfigSnapshot::user_agent()` 一致地回落到默认配置 UA。
    let document = document_with_value(serde_json::json!({"models": {"providers": {}}}));
    assert_eq!(
        config::connect_wiring::global_user_agent_from_document(&document),
        Some(Config::default().api.user_agent)
    );
}

#[test]
fn connect_global_user_agent_degrades_for_non_object_document() {
    let document = document_with_value(serde_json::json!("not-an-object"));
    assert_eq!(
        config::connect_wiring::global_user_agent_from_document(&document),
        Some(Config::default().api.user_agent)
    );
}

/// 快照提取（canonical 格式）：`reasoning_effort` 与模型级 `apiStyle`
/// 必须进入 `ExistingProviderSnapshot`，供编辑已有 Provider 时回填。
#[test]
fn provider_snapshot_reads_canonical_reasoning_effort_and_model_level_api_style() {
    let document = document_with_value(serde_json::json!({
        "models": {"providers": {"Zhipu": {
            "baseUrl": "https://zhipu.test",
            "driver": "zhipu",
            "models": [{
                "id": "glm-5.3",
                "contextWindow": 256_000,
                "max_tokens": 16_000,
                "reasoning_effort": "high",
                "apiStyle": "responses"
            }]
        }}}
    }));
    let snapshots =
        config::connect::provider_snapshots_from_document(&document).expect("consistent document");
    let snapshot = snapshots.first().expect("snapshot extracted");
    assert_eq!(snapshot.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(snapshot.api_style.as_deref(), Some("responses"));
    assert_eq!(
        snapshot.models.first().unwrap().reasoning_effort.as_deref(),
        Some("high")
    );
}

/// 快照提取（存量漂移格式）：camelCase `reasoningEffort` 与 provider 级
/// `apiStyle` 必须兼容读取，避免存量配置在编辑时丢失推理档位与接口风格。
#[test]
fn provider_snapshot_reads_legacy_camel_case_and_provider_level_api_style() {
    let document = document_with_value(serde_json::json!({
        "models": {"providers": {"Zhipu": {
            "baseUrl": "https://zhipu.test",
            "driver": "zhipu",
            "apiStyle": "responses",
            "models": [{
                "id": "glm-5.3",
                "contextWindow": 256_000,
                "max_tokens": 16_000,
                "reasoningEffort": "xhigh"
            }]
        }}}
    }));
    let snapshots =
        config::connect::provider_snapshots_from_document(&document).expect("consistent document");
    let snapshot = snapshots.first().expect("snapshot extracted");
    assert_eq!(snapshot.reasoning_effort.as_deref(), Some("xhigh"));
    assert_eq!(snapshot.api_style.as_deref(), Some("responses"));
    assert_eq!(
        snapshot.models.first().unwrap().reasoning_effort.as_deref(),
        Some("xhigh")
    );
}

/// 快照提取：canonical 与 legacy 双字段并存时视为歧义文档（读取报错），
/// 单 legacy 字段仍经 share 反序列化 alias 兼容。
#[test]
fn provider_snapshot_rejects_ambiguous_legacy_alias_conflict() {
    let document = document_with_value(serde_json::json!({
        "models": {"providers": {"Zhipu": {
            "baseUrl": "https://zhipu.test",
            "driver": "zhipu",
            "models": [{
                "id": "glm-5.3",
                "contextWindow": 256_000,
                "max_tokens": 16_000,
                "reasoning_effort": "low",
                "reasoningEffort": "high"
            }]
        }}}
    }));
    let error = config::connect::provider_snapshots_from_document(&document)
        .expect_err("双字段并存应报歧义");
    assert_eq!(error.category(), share::error::ErrorCategory::Invalid);
}

#[test]
fn logging_init_decision_initializes_when_no_logger_exists() {
    assert_eq!(
        logging_init_decision(None, LoggingOutputMode::File).unwrap(),
        LoggingInitDecision::Initialize
    );
}

#[test]
fn logging_init_decision_is_idempotent_for_same_output_mode() {
    assert_eq!(
        logging_init_decision(Some(LoggingOutputMode::Stderr), LoggingOutputMode::Stderr).unwrap(),
        LoggingInitDecision::AlreadyInitialized
    );
}

#[test]
fn logging_init_decision_rejects_conflicting_output_mode() {
    let error = logging_init_decision(Some(LoggingOutputMode::File), LoggingOutputMode::Stderr)
        .unwrap_err();
    assert!(error.contains("already initialized"));
    assert!(error.contains("File"));
    assert!(error.contains("Stderr"));
}

/// 记录子代理 usage 的脚本 factory。
fn counting_test_factory() -> (Arc<dyn runtime::ProviderFactory>, Arc<AtomicUsize>) {
    testkit::runtime::counting_provider_factory(
        crate::provider::provider_factory() as Arc<dyn runtime::ProviderFactory>
    )
}

/// 按调用序号回放脚本流。
fn reported_usage_port(invocation_count: Arc<AtomicUsize>) -> Arc<dyn provider::LlmInvokePort> {
    testkit::provider::scripted_llm(move |_request| {
        let invocation_index = invocation_count.fetch_add(1, Ordering::SeqCst);
        let (output, usage, stop_reason) = match invocation_index {
            0 => (
                vec![provider::ProviderContentData::ToolCall {
                    id: "call-sub-agent".to_string(),
                    name: "Agent".to_string(),
                    arguments: serde_json::json!({
                        "description": "record child usage",
                        "prompt": "finish successfully",
                        "agent": "coder"
                    }),
                }],
                Some(provider::TokenUsageData {
                    input_tokens: Some(13),
                    output_tokens: Some(8),
                    cache_write_tokens: Some(0),
                    cache_read_tokens: None,
                    reasoning_tokens: None,
                }),
                provider::ResponseStopReason::ToolUse,
            ),
            1 => (
                vec![provider::ProviderContentData::Text(
                    "sub-agent complete".to_string(),
                )],
                Some(provider::TokenUsageData {
                    input_tokens: Some(21),
                    output_tokens: Some(5),
                    cache_write_tokens: None,
                    cache_read_tokens: Some(3),
                    reasoning_tokens: None,
                }),
                provider::ResponseStopReason::EndTurn,
            ),
            _ => (
                vec![provider::ProviderContentData::Text(
                    "main-agent complete".to_string(),
                )],
                None,
                provider::ResponseStopReason::EndTurn,
            ),
        };
        let mut chunks: Vec<provider::ProviderResponseChunk> = output
            .into_iter()
            .map(provider::ProviderResponseChunk::Content)
            .collect();
        if let Some(usage) = usage {
            chunks.push(provider::ProviderResponseChunk::Usage(usage));
        }
        chunks.push(provider::ProviderResponseChunk::Stop(stop_reason));
        Ok(testkit::provider::stream_from_chunks(chunks))
    })
}

fn reported_usage_test_factory() -> Arc<dyn runtime::ProviderFactory> {
    let invocation_count = Arc::new(AtomicUsize::new(0));
    testkit::runtime::scripted_provider_factory(move |spec| {
        Ok(runtime::ProviderBindingData {
            provider: reported_usage_port(Arc::clone(&invocation_count)),
            model: provider::ModelInfo {
                provider: spec.source_key.clone(),
                model: spec.model.clone(),
                supports_tools: true,
                supports_parallel_tool_calls: true,
                supports_streaming: true,
                supported_reasoning: vec![share::reasoning::ReasoningLevel::Off],
                server_effort_map: Vec::new(),
                context_limit: spec.context_window,
                output_limit: Some(spec.max_tokens as usize),
            },
            max_tokens: spec.max_tokens,
            requested_reasoning: spec.requested_reasoning,
        })
    })
}

/// 直绑后台脚本 factory。
fn direct_log_test_factory(script_path: std::path::PathBuf) -> Arc<dyn runtime::ProviderFactory> {
    let invocation_count = Arc::new(AtomicUsize::new(0));
    testkit::runtime::scripted_provider_factory(move |spec| {
        Ok(runtime::ProviderBindingData {
            provider: direct_log_script_port(Arc::clone(&invocation_count), script_path.clone()),
            model: provider::ModelInfo {
                provider: spec.source_key.clone(),
                model: spec.model.clone(),
                supports_tools: true,
                supports_parallel_tool_calls: true,
                supports_streaming: true,
                supported_reasoning: vec![share::reasoning::ReasoningLevel::Off],
                server_effort_map: Vec::new(),
                context_limit: spec.context_window,
                output_limit: Some(spec.max_tokens as usize),
            },
            max_tokens: spec.max_tokens,
            requested_reasoning: spec.requested_reasoning,
        })
    })
}

#[tokio::test(flavor = "current_thread")]
async fn successful_runtime_invocation_persists_versioned_session_usage_jsonl() {
    let temp = tempfile::tempdir().expect("create temp root");
    let root = temp.path().join("root");
    let agents_dir = temp.path().join("agents");
    std::fs::create_dir_all(&root).expect("create project root");
    std::fs::create_dir_all(&agents_dir).expect("create agents dir");
    std::fs::write(
        agents_dir.join("aemeath.json"),
        serde_json::json!({
            "models": {
                "default": "local/test-model",
                "providers": {
                    "local": {
                        "baseUrl": "http://127.0.0.1:1/v1",
                        "apiKey": "test-api-key",
                        "driver": "openai",
                        "models": [{
                            "id": "test-model",
                            "name": "Test Model",
                            "input": ["text"],
                            "contextWindow": 128000,
                            "max_tokens": 8192
                        }]
                    }
                }
            },
            "agents": {
                "names": {
                    "coder": {
                        "role": "coder",
                        "model": "local/test-model",
                        "description": "test child usage"
                    }
                }
            }
        })
        .to_string(),
    )
    .expect("write global config");
    std::fs::write(agents_dir.join("mcp.json"), "{\"mcpServers\":{}}").expect("write mcp config");
    let args = AgentArgs {
        cwd: Some(root),
        api_key: Some("test-api-key".to_string()),
        base_url: Some("http://127.0.0.1:1/v1".to_string()),
        model: Some("local/test-model".to_string()),
        context_size: 128_000,
        ..AgentArgs::default()
    };
    let config = config::wire_project_config_with_agents_dir(
        args.cwd.as_deref().expect("cwd"),
        &agents_dir,
        wire_config_override_store(&agents_dir).expect("override store"),
        cli_config_input(&args),
    )
    .await
    .expect("config wiring");
    let workspace =
        wire_workspace_with_config(args.cwd.as_deref().expect("cwd"), &config).expect("workspace");
    let gateways = FeatureGateways::new(reported_usage_test_factory(), configured_policy(&config));
    let mut assembly =
        crate::runtime::from_args_with_gateways(args, gateways, workspace, config, &agents_dir)
            .await
            .expect("runtime assembly");
    let session_id = assembly.client.session_id();
    let (input_sender, input_receiver) = tokio::sync::mpsc::unbounded_channel();
    input_sender
        .send(sdk::ChatInputEvent::user_message("hello", Vec::new()))
        .expect("send user input");
    drop(input_sender);
    let input_port = TestInputEventPort::new(input_receiver);
    let mut stream = sdk::AgentClient::chat(
        &assembly.client,
        sdk::ChatRequest {
            ingress: Arc::new(input_port),
        },
    )
    .await
    .expect("chat stream");
    while stream.recv().await.is_some() {}

    assembly
        .audit
        .take()
        .expect("session audit")
        .shutdown()
        .await;
    let usage_path = agents_dir
        .join("audit/usage")
        .join(format!("{session_id}.jsonl"));
    let source = std::fs::read_to_string(&usage_path).expect("read usage jsonl");
    let lines: Vec<_> = source.lines().collect();
    assert_eq!(lines.len(), 2, "source: {source}");
    let envelopes: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("usage envelope"))
        .collect();
    assert!(envelopes
        .iter()
        .all(|envelope| envelope["schema_version"] == 1));
    assert!(envelopes
        .iter()
        .all(|envelope| envelope["record"]["session_id"] == session_id));
    assert!(envelopes
        .iter()
        .all(|envelope| envelope["record"]["provider"] == "local"));
    assert!(envelopes
        .iter()
        .all(|envelope| envelope["record"]["model"] == "test-model"));
    let run_ids: std::collections::HashSet<_> = envelopes
        .iter()
        .map(|envelope| {
            envelope["record"]["run_id"]
                .as_str()
                .expect("run id")
                .to_string()
        })
        .collect();
    assert_eq!(run_ids.len(), 2, "source: {source}");
    assert!(envelopes.iter().any(|envelope| {
        envelope["record"]["input_tokens"] == 13
            && envelope["record"]["output_tokens"] == 8
            && envelope["record"]["cache_write_tokens"] == 0
    }));
    assert!(envelopes.iter().any(|envelope| {
        envelope["record"]["input_tokens"] == 21
            && envelope["record"]["output_tokens"] == 5
            && envelope["record"]["cache_read_tokens"] == 3
    }));
    assert!(envelopes
        .iter()
        .all(|envelope| envelope["record"]["run_step_id"].as_str().is_some()));
    assert!(envelopes
        .iter()
        .all(|envelope| envelope["record"]["model_invocation_id"].as_str().is_some()));
}

struct TestInputEventPort {
    receiver: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<sdk::ChatInputEvent>>,
}

impl TestInputEventPort {
    fn new(receiver: tokio::sync::mpsc::UnboundedReceiver<sdk::ChatInputEvent>) -> Self {
        Self {
            receiver: tokio::sync::Mutex::new(receiver),
        }
    }
}

impl sdk::ChatInputEventPort for TestInputEventPort {
    fn recv_next<'a>(&'a self) -> sdk::InputEventOptFuture<'a> {
        Box::pin(async move { self.receiver.lock().await.recv().await })
    }

    fn drain_input_events<'a>(&'a self) -> sdk::InputEventFuture<'a> {
        Box::pin(async move {
            let mut receiver = self.receiver.lock().await;
            let mut events = Vec::new();
            while let Ok(event) = receiver.try_recv() {
                events.push(event);
            }
            events
        })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn build_agent_client_with_gateways_consumes_injected_provider() {
    let temp = tempfile::tempdir().expect("create temp root");
    let root = temp.path().join("root");
    let agents_dir = temp.path().join("agents");
    std::fs::create_dir_all(&root).expect("create project root");
    std::fs::create_dir_all(&agents_dir).expect("create agents dir");
    std::fs::write(
        agents_dir.join("aemeath.json"),
        serde_json::json!({
            "models": {
                "default": "local/test-model",
                "providers": {
                    "local": {
                        "baseUrl": "http://127.0.0.1:1/v1",
                        "apiKey": "test-api-key",
                        "driver": "openai",
                        "models": [{
                            "id": "test-model",
                            "name": "Test Model",
                            "input": ["text"],
                            "contextWindow": 8192,
                            "max_tokens": 1024
                        }]
                    }
                }
            }
        })
        .to_string(),
    )
    .expect("write config");
    std::fs::write(agents_dir.join("mcp.json"), r#"{"mcpServers":{}}"#).expect("write MCP config");

    let (provider, build_calls) = counting_test_factory();
    let gateways = FeatureGateways::new(provider.clone(), policy::allow_all());
    let args = AgentArgs {
        cwd: Some(root),
        api_key: Some("test-api-key".to_string()),
        base_url: Some("http://127.0.0.1:1/v1".to_string()),
        model: Some("local/test-model".to_string()),
        context_size: 8192,
        ..Default::default()
    };

    let result = build_agent_client_with_gateways(args, gateways, &agents_dir).await;

    result.expect("build client with injected gateways");
    assert_eq!(build_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn typed_bootstrap_output_mode_constructs_logging_settings() {
    let snapshot = ConfigSnapshot::new(Config::default());

    let file = logging_settings_from_bootstrap(
        &snapshot,
        Path::new("/fallback/logs"),
        sdk::LoggingOutputMode::File,
        sdk::NativeStderrMode::RouteToLogs,
    );
    let stderr = logging_settings_from_bootstrap(
        &snapshot,
        Path::new("/fallback/logs"),
        sdk::LoggingOutputMode::Stderr,
        sdk::NativeStderrMode::Preserve,
    );

    assert_eq!(file.output_mode(), LoggingOutputMode::File);
    assert_eq!(
        file.native_stderr_routing(),
        NativeStderrRouting::AppendToFile
    );
    assert_eq!(stderr.output_mode(), LoggingOutputMode::Stderr);
    assert_eq!(
        stderr.native_stderr_routing(),
        NativeStderrRouting::Preserve
    );
}

#[test]
fn snapshot_mapping_preserves_all_logging_settings() {
    let mut config = Config::default();
    config.logging.level = "aemeath:tui=debug,aemeath:agent:runtime=trace".to_string();
    config.logging.max_bytes = 42;
    config.logging.max_backups = 3;
    config.logging.retention_days = 14;
    config.logging.logs_dir = Some("custom/logs".to_string());
    let settings = logging_settings_from_snapshot(
        &ConfigSnapshot::new(config),
        Path::new("/fallback/logs"),
        LoggingOutputMode::Stderr,
        NativeStderrRouting::AppendToFile,
    );

    assert_eq!(settings.logs_dir(), PathBuf::from("custom/logs"));
    assert_eq!(settings.max_bytes(), 42);
    assert_eq!(settings.max_backups(), 3);
    assert_eq!(settings.retention_days(), 14);
    assert_eq!(settings.output_mode(), LoggingOutputMode::Stderr);
}

#[test]
fn snapshot_mapping_uses_default_logs_dir_when_config_is_absent() {
    let settings = logging_settings_from_snapshot(
        &ConfigSnapshot::new(Config::default()),
        Path::new("/fallback/logs"),
        LoggingOutputMode::File,
        NativeStderrRouting::Preserve,
    );
    assert_eq!(settings.logs_dir(), PathBuf::from("/fallback/logs"));
}

/// 透传链路：场景开关开启但评分 daemon 未就绪时 `SessionRuntimeAssembly` 携带
/// 恰好一条启动提醒（cfg(test) 下 ProcessDaemonLauncher 禁用惰性拉起，
/// 走 typed `DaemonUnreachable`）。
#[tokio::test(flavor = "current_thread")]
async fn bootstrap_assembly_carries_scoring_startup_notice_when_scenario_enabled() {
    let temp = tempfile::tempdir().expect("create temp root");
    let root = temp.path().join("root");
    let agents_dir = temp.path().join("agents");
    std::fs::create_dir_all(&root).expect("create project root");
    std::fs::create_dir_all(&agents_dir).expect("create agents dir");
    std::fs::write(
        agents_dir.join("aemeath.json"),
        serde_json::json!({
            "models": {
                "default": "local/test-model",
                "providers": {
                    "local": {
                        "baseUrl": "http://127.0.0.1:1/v1",
                        "apiKey": "test-api-key",
                        "driver": "openai",
                        "models": [{
                            "id": "test-model",
                            "name": "Test Model",
                            "input": ["text"],
                            "contextWindow": 8192,
                            "max_tokens": 1024
                        }]
                    }
                }
            },
            "scoring": { "memoryRerank": true }
        })
        .to_string(),
    )
    .expect("write config");
    std::fs::write(agents_dir.join("mcp.json"), r#"{"mcpServers":{}}"#).expect("write MCP config");

    let gateways = FeatureGateways::new(counting_test_factory().0, policy::allow_all());
    let args = AgentArgs {
        cwd: Some(root),
        api_key: Some("test-api-key".to_string()),
        base_url: Some("http://127.0.0.1:1/v1".to_string()),
        model: Some("local/test-model".to_string()),
        context_size: 8192,
        ..Default::default()
    };
    let native_store = wire_config_override_store(&agents_dir).expect("wire override store");
    let config = config::wire_project_config_with_agents_dir(
        args.cwd.as_deref().unwrap_or(Path::new(".")),
        &agents_dir,
        native_store,
        cli_config_input(&args),
    )
    .await
    .expect("wire config");
    let workspace =
        wire_workspace_with_config(&args.cwd.clone().unwrap(), &config).expect("wire workspace");

    // ProcessDaemonLauncher 在 cfg(test) 下禁用惰性拉起，保证即使本机 sock 已就绪
    // 也走 DaemonUnreachable → 恰好一条启动提醒（不 spawn 测试二进制）。
    let assembly =
        crate::runtime::from_args_with_gateways(args, gateways, workspace, config, &agents_dir)
            .await
            .expect("assemble runtime");

    assert_eq!(
        assembly.startup_notices.len(),
        1,
        "场景开关开启但评分未生效时应携带一条启动提醒"
    );
    assert!(!assembly.startup_notices[0].message.is_empty());
}

/// 透传链路：场景开关全关（零成本路径）时启动提醒为空。
#[tokio::test(flavor = "current_thread")]
async fn bootstrap_assembly_has_no_scoring_notice_when_scenarios_disabled() {
    let temp = tempfile::tempdir().expect("create temp root");
    let root = temp.path().join("root");
    let agents_dir = temp.path().join("agents");
    std::fs::create_dir_all(&root).expect("create project root");
    std::fs::create_dir_all(&agents_dir).expect("create agents dir");
    std::fs::write(
        agents_dir.join("aemeath.json"),
        serde_json::json!({
            "models": {
                "default": "local/test-model",
                "providers": {
                    "local": {
                        "baseUrl": "http://127.0.0.1:1/v1",
                        "apiKey": "test-api-key",
                        "driver": "openai",
                        "models": [{
                            "id": "test-model",
                            "name": "Test Model",
                            "input": ["text"],
                            "contextWindow": 8192,
                            "max_tokens": 1024
                        }]
                    }
                }
            }
        })
        .to_string(),
    )
    .expect("write config");
    std::fs::write(agents_dir.join("mcp.json"), r#"{"mcpServers":{}}"#).expect("write MCP config");

    let gateways = FeatureGateways::new(counting_test_factory().0, policy::allow_all());
    let args = AgentArgs {
        cwd: Some(root),
        api_key: Some("test-api-key".to_string()),
        base_url: Some("http://127.0.0.1:1/v1".to_string()),
        model: Some("local/test-model".to_string()),
        context_size: 8192,
        ..Default::default()
    };
    let native_store = wire_config_override_store(&agents_dir).expect("wire override store");
    let config = config::wire_project_config_with_agents_dir(
        args.cwd.as_deref().unwrap_or(Path::new(".")),
        &agents_dir,
        native_store,
        cli_config_input(&args),
    )
    .await
    .expect("wire config");
    let workspace =
        wire_workspace_with_config(&args.cwd.clone().unwrap(), &config).expect("wire workspace");

    let reader = config.reader();
    let config_path = agents_dir.join("aemeath.json");
    let mut on_disk: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    let assembly =
        crate::runtime::from_args_with_gateways(args, gateways, workspace, config, &agents_dir)
            .await
            .expect("assemble runtime");

    assert!(
        assembly.startup_notices.is_empty(),
        "场景开关全关时不应产生启动提醒"
    );
    let client = agent_client_from_runtime(assembly.client);
    use sdk::task::TaskAnalysisStatus as Status;
    assert_eq!(
        client.task_analysis_status().await.unwrap().status,
        Status::Off
    );
    for (task, expected) in [
        (
            serde_json::json!({"mode":"llm","model":"local/test-model"}),
            Status::Available,
        ),
        (
            serde_json::json!({"mode":"llm","model":"local/test-model","session_token_budget":0}),
            Status::BudgetExhausted,
        ),
        (serde_json::json!({"mode":"llm"}), Status::Unavailable),
        (serde_json::json!({"mode":"off"}), Status::Off),
    ] {
        on_disk["task"] = task;
        std::fs::write(&config_path, on_disk.to_string()).unwrap();
        reader.refresh_if_sources_changed().await.unwrap();
        let view = client.task_analysis_status().await.unwrap();
        assert_eq!(view.status, expected);
        assert_eq!(view.requests, 0);
        assert!(!serde_json::to_string(&view)
            .unwrap()
            .contains("test-api-key"));
    }
    on_disk["task"] = serde_json::json!({"mode":"systemone","allow_cloud":true});
    for (memory, expected) in [(false, Status::Limited), (true, Status::Limited)] {
        on_disk["scoring"] = serde_json::json!({"enabled":true,"backend":"bailian","memory_recall":memory,"bailian":{"api_key":"test-scoring-key","base_url":"https://example.invalid/v1"}});
        std::fs::write(&config_path, on_disk.to_string()).unwrap();
        reader.refresh_if_sources_changed().await.unwrap();
        // The first status read starts a non-blocking reload. A cached port may
        // already be ready when only the memory scenario changed.
        use sdk::task::{TaskAnalysisReason as Reason, TaskBackend};
        use std::time::Duration;
        let view = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let view = client.task_analysis_status().await.unwrap();
                assert_eq!(view.requests, 0);
                assert!(!serde_json::to_string(&view)
                    .unwrap()
                    .contains("test-scoring-key"));
                if view.status != Status::Unavailable {
                    break view;
                }
                assert_eq!(view.reason, Reason::Unavailable);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Task scoring port did not load after configuration refresh");
        assert_eq!(view.status, expected);
        assert_eq!(view.reason, Reason::ScoringOnly);
        assert_eq!(view.backend, Some(TaskBackend::SystemOne));
    }
    on_disk["task"]["allow_cloud"] = false.into();
    std::fs::write(&config_path, on_disk.to_string()).unwrap();
    reader.refresh_if_sources_changed().await.unwrap();
    assert_eq!(
        client.task_analysis_status().await.unwrap().status,
        Status::Unavailable
    );
}

// ── #1890 输出直绑 L4 跨 crate 全链 ────────────────────────────────

/// 脚本：invocation 0 返回 Bash tool call（长命令触发转后台直绑），
/// 之后 EndTurn 收口（占位即 tool result）。
/// 直绑后台脚本流。
fn direct_log_script_port(
    invocation_count: Arc<AtomicUsize>,
    script_path: std::path::PathBuf,
) -> Arc<dyn provider::LlmInvokePort> {
    testkit::provider::scripted_llm(move |_request| {
        let invocation_index = invocation_count.fetch_add(1, Ordering::SeqCst);
        let (output, usage, stop_reason) = match invocation_index {
            0 => (
                vec![provider::ProviderContentData::ToolCall {
                    id: "call-bash-direct".to_string(),
                    name: "Bash".to_string(),
                    arguments: serde_json::json!({
                        // 不依赖 ping 二进制/ICMP 权限，也避开链式命令安全白名单
                        // （sleep 不在 CHAIN_START/READONLY 清单）：执行单段 `sh <script>`，
                        // 脚本内部产生同形多行输出（总耗时 2s 跨过 1s 后台阈值）。
                        "command": format!("sh {}", script_path.display()),
                        "goal": "L4 直绑全链验证",
                        "timeout": 30000
                    }),
                }],
                Some(provider::TokenUsageData {
                    input_tokens: Some(10),
                    output_tokens: Some(6),
                    cache_write_tokens: None,
                    cache_read_tokens: None,
                    reasoning_tokens: None,
                }),
                provider::ResponseStopReason::ToolUse,
            ),
            _ => (
                vec![provider::ProviderContentData::Text(
                    "backgrounded, done".to_string(),
                )],
                Some(provider::TokenUsageData {
                    input_tokens: Some(20),
                    output_tokens: Some(4),
                    cache_write_tokens: None,
                    cache_read_tokens: None,
                    reasoning_tokens: None,
                }),
                provider::ResponseStopReason::EndTurn,
            ),
        };
        let mut chunks: Vec<provider::ProviderResponseChunk> = output
            .into_iter()
            .map(provider::ProviderResponseChunk::Content)
            .collect();
        if let Some(usage) = usage {
            chunks.push(provider::ProviderResponseChunk::Usage(usage));
        }
        chunks.push(provider::ProviderResponseChunk::Stop(stop_reason));
        Ok(testkit::provider::stream_from_chunks(chunks))
    })
}

/// L4：真实装配（真 Bash + runtime 派发 + session 级 BackgroundProcess
/// Runtime + 持久化）+ scripted LLM 驱动——派发装配 → 直绑声明 → ctx
/// 路径注入 → 子进程 stdout 直写任务日志文件 → 转后台 → 占位带路径。
/// 任一环断裂（注入遗漏 / 建档失败 / 声明链断）由本测试直接定位。
#[tokio::test(flavor = "current_thread")]
async fn l4_real_assembly_direct_log_end_to_end_chain() {
    let temp = tempfile::tempdir().expect("create temp root");
    let root = temp.path().join("root");
    let agents_dir = temp.path().join("agents");
    std::fs::create_dir_all(&root).expect("create project root");
    std::fs::create_dir_all(&agents_dir).expect("create agents dir");
    std::fs::write(
        agents_dir.join("aemeath.json"),
        serde_json::json!({
            "models": {
                "default": "local/test-model",
                "providers": {
                    "local": {
                        "baseUrl": "http://127.0.0.1:1/v1",
                        "apiKey": "test-api-key",
                        "driver": "openai",
                        "models": [{
                            "id": "test-model",
                            "name": "Test Model",
                            "input": ["text"],
                            "contextWindow": 128000,
                            "max_tokens": 8192
                        }]
                    }
                }
            },
            // 1s 阈值启用后台化（sleep 2 必转后台）。
            "runtime": { "tool_background_threshold_secs": 1 },
            "policy": { "mode": "disable" }
        })
        .to_string(),
    )
    .expect("write global config");
    std::fs::write(agents_dir.join("mcp.json"), "{\"mcpServers\":{}}").expect("write mcp config");
    let args = AgentArgs {
        cwd: Some(root),
        api_key: Some("test-api-key".to_string()),
        base_url: Some("http://127.0.0.1:1/v1".to_string()),
        model: Some("local/test-model".to_string()),
        context_size: 128_000,
        ..AgentArgs::default()
    };
    let config = config::wire_project_config_with_agents_dir(
        args.cwd.as_deref().expect("cwd"),
        &agents_dir,
        wire_config_override_store(&agents_dir).expect("override store"),
        cli_config_input(&args),
    )
    .await
    .expect("config wiring");
    let workspace =
        wire_workspace_with_config(args.cwd.as_deref().expect("cwd"), &config).expect("workspace");
    // 后台任务脚本：用 sleep 跨过 1s 阈值，输出形态匹配下方断言。
    let script = temp.path().join("log_e2e.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         echo '64 bytes from 127.0.0.1: icmp_seq=1 ttl=64 time=0.01 ms'\n\
         sleep 1\n\
         echo '64 bytes from 127.0.0.1: icmp_seq=2 ttl=64 time=0.02 ms'\n\
         sleep 1\n\
         echo '64 bytes from 127.0.0.1: icmp_seq=3 ttl=64 time=0.03 ms'\n\
         echo '--- 127.0.0.1 ping statistics ---'\n\
         echo '3 packets transmitted, 3 received, 0% packet loss'\n",
    )
    .expect("write background script");
    let gateways =
        FeatureGateways::new(direct_log_test_factory(script), configured_policy(&config));
    let _assembly =
        crate::runtime::from_args_with_gateways(args, gateways, workspace, config, &agents_dir)
            .await
            .expect("runtime assembly");

    let (input_sender, input_receiver) = tokio::sync::mpsc::unbounded_channel();
    input_sender
        .send(sdk::ChatInputEvent::user_message(
            "run long command",
            Vec::new(),
        ))
        .expect("send user input");
    drop(input_sender);
    let input_port = TestInputEventPort::new(input_receiver);
    let mut stream = sdk::AgentClient::chat(
        &_assembly.client,
        sdk::ChatRequest {
            ingress: Arc::new(input_port),
        },
    )
    .await
    .expect("chat stream");
    let mut tool_result_outputs: Vec<String> = Vec::new();
    while let Some(event) = stream.recv().await {
        if let sdk::ChatEvent::ToolResult { output, .. } = &event {
            tool_result_outputs.push(output.clone());
        }
    }

    // 占位 tool_result：进程 id + 任务日志路径。
    let placeholder = tool_result_outputs
        .iter()
        .find(|text| text.contains("bgp_"))
        .expect("应有后台占位 tool result");
    assert!(
        placeholder.contains("Progress log: "),
        "占位附任务日志路径：{placeholder}"
    );
    let log_path = placeholder
        .split("Progress log: ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .expect("路径可提取");
    let log_path = std::path::PathBuf::from(log_path);

    // 文件是全量真相：占位返回时子进程仍在跑，轮询至完整输出落盘。
    // deadline 覆盖 CI 冷机 + ping 网络抖动（本地约 2-3s；CI 慢机曾 15s 超时 flake）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let content = std::fs::read_to_string(&log_path).unwrap_or_default();
        if content.matches("ping statistics").count() >= 1
            && content.contains("packets transmitted")
        {
            assert!(
                content.contains("64 bytes"),
                "文件含全程输出（零丢失）：{content:?}"
            );
            // #1890 双写防复发：直绑任务终态不回写正文——ping 汇总
            // 只出现一次。
            assert_eq!(
                content.matches("ping statistics").count(),
                1,
                "直绑任务日志正文不得双写：{content:?}"
            );
            break;
        }
        // CI 诊断（#2208 排查）：打印路径/存在性/父目录内容/正文，区分
        // 「路径不存在」「文件存在但未写入」「写入内容不匹配」三类根因。
        assert!(
            std::time::Instant::now() < deadline,
            "任务日志文件未在限期内包含完整输出：path={} exists={} parent={} siblings={:?} content={:?}",
            log_path.display(),
            log_path.exists(),
            log_path
                .parent()
                .map(|parent| parent.display().to_string())
                .unwrap_or_default(),
            log_path
                .parent()
                .and_then(|parent| std::fs::read_dir(parent).ok())
                .map(|entries| entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()),
            std::fs::read_to_string(&log_path).unwrap_or_default()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}
