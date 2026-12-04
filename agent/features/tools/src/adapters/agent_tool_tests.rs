use super::*;
use crate::domain::{AgentRunRequest, AgentRunTerminal, AgentRunner};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct StubRunner {
    captured_timeout: Mutex<std::time::Duration>,
    captured_system: Mutex<String>,
    captured_parent_run_id: Mutex<Option<String>>,
    captured_agent: Mutex<Option<String>>,
    run_count: Mutex<usize>,
}

#[async_trait::async_trait]
impl AgentRunner for StubRunner {
    async fn run_agent(&self, request: AgentRunRequest<'_>) -> AgentRunTerminal {
        *self.captured_timeout.lock().unwrap() = request.timeout;
        *self.captured_system.lock().unwrap() = request.system.to_string();
        *self.captured_parent_run_id.lock().unwrap() = Some(request.identity.run_id().to_string());
        *self.captured_agent.lock().unwrap() = Some(request.agent_name.to_string());
        *self.run_count.lock().unwrap() += 1;
        AgentRunTerminal::Completed {
            result: request.prompt.to_string(),
        }
    }
}

fn test_ctx_with_runner(runner: Arc<dyn AgentRunner>) -> ToolExecutionContext {
    crate::domain::fakes::TestToolExecutionContextBuilder::new(std::path::PathBuf::from("."))
        .agent(runner)
        .build()
}

fn test_ctx() -> ToolExecutionContext {
    test_ctx_with_runner(Arc::new(StubRunner::default()))
}

#[tokio::test]
async fn test_agent_tool_uses_finite_default_timeout() {
    let tool = AgentTool;
    let runner = Arc::new(StubRunner::default());
    let ctx = test_ctx_with_runner(runner.clone());

    let result = tool
        .call(
            serde_json::json!({
                "prompt": "finished",
                "description": "run task",
                "agent": "coder",
            }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);
    assert_eq!(
        *runner.captured_timeout.lock().unwrap(),
        std::time::Duration::from_secs(3600)
    );
    // #2208：sub 的实际 system 由 context 装配；本字段只保留 hook 可见标识，
    // timeout 文案不再出现在 agent_tool 的 system 里。
    assert!(runner
        .captured_system
        .lock()
        .unwrap()
        .contains("You are a sub-agent performing a specific task"));
}

/// `timeout` 上限属工具参数契约：解析归 `get_timeout_secs`（框架在派发前调用）。
/// 工具内部只消费 `ctx.effective_timeout_secs()`，MUST 原样采用框架下发值。
#[tokio::test]
async fn test_agent_tool_caps_timeout_at_24_hours() {
    let tool = AgentTool;
    assert_eq!(
        tool.get_timeout_secs(Some(100_000), false),
        86_400,
        "显式 timeout MUST 被 clamp 到 24h 上限"
    );

    let runner = Arc::new(StubRunner::default());
    let ctx = test_ctx_with_runner(runner.clone()).with_effective_timeout_secs(86_400);

    let result = tool
        .call(
            serde_json::json!({
                "prompt": "finished",
                "description": "run task",
                "agent": "coder",
            }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);
    assert_eq!(
        *runner.captured_timeout.lock().unwrap(),
        std::time::Duration::from_secs(86_400)
    );
}

/// 零值 MUST 归一到 1 秒（框架解析层），工具原样采用框架下发值。
#[tokio::test]
async fn test_agent_tool_clamps_zero_timeout_to_one_second() {
    let tool = AgentTool;
    assert_eq!(
        tool.get_timeout_secs(Some(0), false),
        1,
        "0 MUST 被 clamp 到 1 秒"
    );

    let runner = Arc::new(StubRunner::default());
    let ctx = test_ctx_with_runner(runner.clone()).with_effective_timeout_secs(1);

    let result = tool
        .call(
            serde_json::json!({
                "prompt": "finished",
                "description": "run task",
                "agent": "coder",
            }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);
    assert_eq!(
        *runner.captured_timeout.lock().unwrap(),
        std::time::Duration::from_secs(1)
    );
    assert!(!runner
        .captured_system
        .lock()
        .unwrap()
        .contains("0 means unlimited"));
}

/// `timeout` 由 Catalog 统一注入发布 schema，工具自身 schema MUST NOT 声明它。
#[test]
fn test_agent_tool_schema_describes_timeout_without_max_turns() {
    let tool = AgentTool;

    let own_schema = tool.input_schema().to_string();
    let description = tool.description();

    assert!(
        !own_schema.contains("timeout"),
        "工具 schema MUST NOT 声明 timeout（由 catalog 注入）: {own_schema}"
    );
    assert!(!own_schema.contains("max_turns"));
    assert!(!description.contains("1000 rounds"));

    let published = crate::domain::timeout_policy::inject_timeout_into_input_schema(
        tool.input_schema(),
        tool.get_timeout_secs(None, false),
        tool.get_timeout_secs(Some(u64::MAX), false),
    );
    assert!(
        published.to_string().contains("timeout"),
        "catalog 注入后发布 schema MUST 含 timeout: {published}"
    );
}

#[tokio::test]
async fn test_agent_tool_passes_parent_run_id_to_sub_agent_request() {
    let tool = AgentTool;
    let runner = Arc::new(StubRunner::default());
    let ctx = test_ctx_with_runner(runner.clone());

    let result = tool
        .call(
            serde_json::json!({
                "prompt": "finished",
                "description": "run task",
                "agent": "coder",
            }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);
    assert_eq!(
        runner.captured_parent_run_id.lock().unwrap().as_ref(),
        Some(&ctx.scope().run_id().to_string())
    );
}

#[tokio::test]
async fn test_agent_tool_runs_without_task_id() {
    let tool = AgentTool;
    let runner = Arc::new(StubRunner::default());
    let ctx = test_ctx_with_runner(runner.clone());

    let result = tool
        .call(
            serde_json::json!({
                "prompt": "finished",
                "description": "run task",
                "agent": "coder",
            }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);
    assert_eq!(*runner.run_count.lock().unwrap(), 1);
    assert_eq!(
        runner.captured_agent.lock().unwrap().as_deref(),
        Some("coder")
    );
}

#[test]
fn agent_tool_schema_requires_agent_and_describes_configured_instance_constraint() {
    let schema = AgentTool.input_schema();

    assert!(schema["required"]
        .as_array()
        .is_some_and(|required| required.contains(&serde_json::json!("agent"))));
    assert!(schema["properties"]["agent"]["description"]
        .as_str()
        .is_some_and(|description| description.contains("agents.names")));
}

/// 描述单一真相：`description()` / `description_for(lang)` 与 i18n 入口必须是
/// 同一份文案，schema 的 required 字段与描述口径必须一致（issue #1736 R1）。
#[test]
fn agent_tool_description_is_single_i18n_source_consistent_with_schema_required() {
    let tool = AgentTool;
    let schema = tool.input_schema();

    // 单一真相：English description 即 i18n 入口，禁止第二份硬编码口径。
    assert_eq!(
        tool.description(),
        share::i18n::tools::core::agent("en"),
        "description() 必须复用 i18n::tools::core::agent(\"en\")，不得维护第二份口径"
    );

    // schema ↔ description 契约：required 必须含 agent、不含废弃 role。
    let required = schema["required"].as_array().expect("required array");
    assert!(
        required.contains(&serde_json::json!("agent")),
        "required 必须包含 `agent`：{required:?}"
    );
    assert!(
        !required.contains(&serde_json::json!("role")),
        "required 不得包含废弃字段 `role`：{required:?}"
    );

    // 注入 LLM 的两个语言版本都必须是 agent 口径。
    for lang in ["zh", "en"] {
        let description = tool.description_for(lang).to_string();
        assert!(
            !description.contains("config.agents.roles") && !description.contains("`role`"),
            "{lang} 描述不得出现废弃 role 口径：{description}"
        );
        assert!(
            description.contains("`agent`") && description.contains("config.agents.names"),
            "{lang} 描述必须声明 agent 字段口径：{description}"
        );
    }
}

#[tokio::test]
async fn agent_tool_rejects_missing_agent_before_dispatch() {
    let runner = Arc::new(StubRunner::default());
    let ctx = test_ctx_with_runner(runner.clone());

    let result = AgentTool
        .call(
            serde_json::json!({
                "prompt": "finished",
                "description": "run task"
            }),
            &ctx,
        )
        .await;

    assert!(result.is_error);
    assert_eq!(*runner.run_count.lock().unwrap(), 0);
}

/// Regression: a sub-agent workspace is an isolated derivative of the parent:
/// it inherits the current location but subsequent child mutations cannot affect the parent.
#[test]
fn sub_agent_workspace_isolated() {
    let main_dir = tempfile::tempdir().unwrap();
    let child_dir = main_dir.path().join("child");
    std::fs::create_dir_all(&child_dir).unwrap();
    let parent = project::wire_production_workspace(main_dir.path().to_path_buf(), None)
        .expect("workspace initialization");
    parent
        .control()
        .change_directory(
            child_dir.clone(),
            share::tools_vocab::AuthorizationContext::STANDARD,
        )
        .expect("change parent directory");

    let child = parent.derive_isolated();
    let canonical_main = main_dir.path().canonicalize().unwrap();
    let canonical_child = child_dir.canonicalize().unwrap();
    assert_eq!(child.read().current_path_base(), canonical_child);
    assert_eq!(child.read().current_workspace_root(), canonical_main);

    child
        .control()
        .change_directory(
            main_dir.path().to_path_buf(),
            share::tools_vocab::AuthorizationContext::STANDARD,
        )
        .expect("change child directory");
    assert_eq!(child.read().current_path_base(), canonical_main);
    assert_eq!(parent.read().current_path_base(), canonical_child);
    assert_eq!(
        child.control().exit(),
        Err(share::error::DomainError::invalid(
            "project",
            "非 Git 项目不支持 worktree 操作"
        ))
    );
}

// ── #479 回归：text 字段必须包含子代理实际产出 ──

/// 子代理有产出时，text 必须等于产出（父 LLM 能看到）。
#[tokio::test]
async fn test_agent_tool_text_contains_subagent_output() {
    let tool = AgentTool;
    let ctx = test_ctx(); // StubRunner 返回 prompt 作为 output

    let result = tool
        .call(
            serde_json::json!({
                "prompt": "这是子代理的实际产出内容",
                "description": "run task",
                "agent": "coder",
            }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);
    assert_eq!(result.text, "这是子代理的实际产出内容");
}

/// 子代理产出为空时，text 降级为合理的 summary。
#[tokio::test]
async fn test_agent_tool_text_fallback_when_output_empty() {
    // 用一个返回空串的 runner
    struct EmptyRunner;
    #[async_trait::async_trait]
    impl AgentRunner for EmptyRunner {
        async fn run_agent(&self, _request: AgentRunRequest<'_>) -> AgentRunTerminal {
            AgentRunTerminal::Completed {
                result: String::new(),
            }
        }
    }

    let tool = AgentTool;
    let ctx = test_ctx_with_runner(Arc::new(EmptyRunner));

    let result = tool
        .call(
            serde_json::json!({
                "prompt": "anything",
                "description": "run task",
                "agent": "coder",
            }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);
    assert_eq!(result.text, "子代理执行完成（无输出）");
}

/// #801 瘦参数回归：schema 由 AgentInput 结构体生成，结构体无
/// model/task_id 字段即编译期不可回填；此断言把该结构性事实显式化，
/// 防 build.rs 生成机制变化时静默回退。
#[test]
fn test_agent_tool_schema_excludes_model_and_task_id() {
    let tool = AgentTool;

    let schema = tool.input_schema().to_string();

    assert!(
        !schema.contains("task_id"),
        "agent tool schema MUST NOT re-expose task_id: {schema}"
    );
    assert!(
        !schema.contains("\"model\""),
        "agent tool schema MUST NOT re-expose model: {schema}"
    );
}
