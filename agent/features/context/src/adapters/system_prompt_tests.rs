//! 系统提示组装契约（#1863 W4）。
//!
//! 覆盖：块顺序、静态提示占位替换、allow_all 改写、agent 名册注入条件、
//! guidance 缓存与通知端口触发、后台进程段门控。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use share::config::domain::snapshot::ConfigSnapshot;
use share::config::AgentInstanceConfig;
use share::config::Config;
use share::config::PermissionModeConfig;
use share::reasoning::ReasoningLevel;

use super::system_prompt::static_prompt_for;
use super::{SessionPromptInputsData, SystemPromptAssembly};
use crate::domain::{ContextRequestData, Language};

/// 记录通知调用的假实现（Hook BC 端口）。
#[derive(Default)]
struct RecordingNotifier {
    calls: Mutex<Vec<(String, String)>>,
}

impl share::instructions::InstructionsLoadedNotifier for RecordingNotifier {
    fn instructions_loaded(&self, file_path: &str, instruction_type: &str) {
        self.calls
            .lock()
            .unwrap()
            .push((file_path.to_string(), instruction_type.to_string()));
    }
}

fn snapshot_with(mutate: impl FnOnce(&mut Config)) -> ConfigSnapshot {
    let mut config = Config::default();
    mutate(&mut config);
    ConfigSnapshot::new(config)
}

fn request_with(
    snapshot: ConfigSnapshot,
    workspace_is_git: bool,
    model_id: &str,
    language: Language,
) -> ContextRequestData {
    ContextRequestData {
        session_id: crate::domain::SessionId::new("session"),
        request_id: share::ids::InteractionRequestId::new("irq-test"),
        run_id: share::ids::RunId::new("run"),
        step_id: share::ids::RunStepId::new("step"),
        pending_messages: Vec::new(),
        workspace_root: std::path::PathBuf::from("/tmp/pl-assembly-project"),
        workspace_is_git,
        model_id: model_id.to_string(),
        effective_reasoning: ReasoningLevel::Off,
        language,
        agent_roles: HashMap::new(),
        config_snapshot: snapshot,
        context_size: 200_000,
        max_output_tokens: 8192,
        last_api_total_tokens: None,
        heuristic_calibration: None,
        tool_schemas: Vec::new(),
        tool_schema_tokens: 0,
        sub_agent: None,
    }
}

/// 静态提示占位符按 request 事实替换：cwd 与 git 标记都来自请求。
#[tokio::test]
async fn static_block_substitutes_workspace_facts() {
    let assembly = SystemPromptAssembly::new(None);
    let request = request_with(snapshot_with(|_| {}), true, "test/model", Language::En);
    let blocks = assembly.materialize(&request).await;

    let static_block = blocks
        .iter()
        .find(|block| block.kind == "system_prompt")
        .expect("静态提示块必须存在");
    assert!(
        static_block.content.contains("/tmp/pl-assembly-project"),
        "cwd 占位必须被请求事实替换: {}",
        static_block.content
    );
    assert!(
        !static_block.content.contains("{cwd_str}"),
        "占位符不得残留"
    );
    assert!(static_block.cacheable, "静态提示属 cacheable prefix");
}

/// allow_all 模式放宽 workspace 边界表述；Ask 模式保留原文。
#[tokio::test]
async fn allow_all_mode_rewrites_workspace_boundary() {
    let ask = SystemPromptAssembly::new(None)
        .materialize(&request_with(
            snapshot_with(|config| {
                config.permissions.mode = PermissionModeConfig::Ask;
            }),
            false,
            "test/model",
            Language::En,
        ))
        .await;
    let allow_all = SystemPromptAssembly::new(None)
        .materialize(&request_with(
            snapshot_with(|config| {
                config.permissions.mode = PermissionModeConfig::AllowAll;
            }),
            false,
            "test/model",
            Language::En,
        ))
        .await;

    let ask_static = &ask[0].content;
    let allow_all_static = &allow_all[0].content;
    assert_ne!(ask_static, allow_all_static, "两种模式文案必须不同");
    assert!(
        allow_all_static.contains("informational"),
        "allow_all 必须说明 workspace_root 仅提供上下文"
    );
}

/// agent 名册段只在存在 enabled 具名实例时出现。
#[tokio::test]
async fn agent_roles_block_appears_only_with_named_instances() {
    let without_instances = SystemPromptAssembly::new(None)
        .materialize(&request_with(
            snapshot_with(|_| {}),
            false,
            "test/model",
            Language::En,
        ))
        .await;
    assert!(
        !without_instances
            .iter()
            .any(|block| block.kind == "agent_roles"),
        "无具名实例时不得产生名册段"
    );

    let mut names = HashMap::new();
    names.insert(
        "coder".to_string(),
        AgentInstanceConfig {
            role: "coder".to_string(),
            description: "写代码".to_string(),
            enabled: true,
            ..Default::default()
        },
    );
    let with_instances = SystemPromptAssembly::new(None)
        .materialize(&request_with(
            snapshot_with(|config| config.agents.names = names),
            false,
            "test/model",
            Language::En,
        ))
        .await;
    let roles = with_instances
        .iter()
        .find(|block| block.kind == "agent_roles")
        .expect("有具名实例时必须产生名册段");
    assert!(roles.content.contains("coder"));
    assert!(roles.content.contains("写代码"));
}

/// 后台进程纪律并入内置 tool guidance 段，且仅在阈值启用时注入（#2208）。
#[tokio::test]
async fn background_discipline_in_tool_guidance_follows_threshold() {
    let disabled = SystemPromptAssembly::new(None)
        .materialize(&request_with(
            snapshot_with(|config| {
                config.runtime.tool_background_threshold_secs = 0;
            }),
            false,
            "test/model",
            Language::En,
        ))
        .await;
    let disabled_tool_guidance = disabled
        .iter()
        .find(|block| block.kind == "tool_guidance")
        .expect("内置 tool guidance 段恒在");
    assert!(disabled_tool_guidance.content.contains("Tool usage"));
    assert!(!disabled_tool_guidance
        .content
        .contains("Background processes"));

    let enabled = SystemPromptAssembly::new(None)
        .materialize(&request_with(
            snapshot_with(|config| {
                config.runtime.tool_background_threshold_secs = 60;
            }),
            false,
            "test/model",
            Language::En,
        ))
        .await;
    let enabled_tool_guidance = enabled
        .iter()
        .find(|block| block.kind == "tool_guidance")
        .expect("内置 tool guidance 段恒在");
    assert!(enabled_tool_guidance.content.contains("Tool usage"));
    assert!(enabled_tool_guidance
        .content
        .contains("Background processes"));
}

/// #2208：sub 分流——sub static prompt（按角色）+ 内置 tool guidance；
/// 无 agent 名册、用户 tool_guidance、guardrails。
#[tokio::test]
async fn sub_agent_uses_sub_static_prompt_and_skips_main_only_sections() {
    let assembly = SystemPromptAssembly::with_components(
        None,
        "<tool_guidance source=\"/tmp/tg.md\">\nuser tool guidance\n</tool_guidance>".to_string(),
        "<guardrails source=\"/tmp/gr.md\">\nuser guardrails\n</guardrails>".to_string(),
    );
    let mut request = request_with(snapshot_with(|_| {}), false, "test/model", Language::En);
    request.sub_agent = Some(crate::domain::SubAgentPromptData {
        role: "coder".to_string(),
        timeout_secs: 600,
        system_suffix: Some("instance suffix".to_string()),
        workflow: Some(crate::domain::SubAgentWorkflowOwnershipData {
            workflow_id: "wfl_1".to_string(),
            node_id: "wnd_a".to_string(),
            attempt: 2,
            node_role: "Implementer".to_string(),
        }),
    });

    let blocks = assembly.materialize(&request).await;
    let kinds: Vec<&str> = blocks.iter().map(|block| block.kind.as_str()).collect();
    assert!(kinds.contains(&"system_prompt"));
    assert!(kinds.contains(&"tool_guidance"));
    assert!(
        kinds.contains(&"workflow_ownership"),
        "sub 必须显式携带 workflow 归属"
    );
    let ownership = blocks
        .iter()
        .find(|block| block.kind == "workflow_ownership")
        .expect("ownership block");
    assert!(ownership.content.contains("wfl_1"));
    assert!(ownership.content.contains("wnd_a"));
    assert!(ownership.content.contains("attempt 2"));
    assert!(ownership.content.contains("Implementer"));
    assert!(
        !kinds.contains(&"agent_roles"),
        "sub 不能派发 agent，无 agent 名册"
    );
    assert!(
        !kinds.contains(&"user_tool_guidance"),
        "用户 tool_guidance 不注入 sub"
    );
    assert!(
        !kinds.contains(&"guardrails"),
        "guardrails 暂不注入 sub（#2210）"
    );

    let static_text = &blocks[0].content;
    assert!(static_text.contains("You are a sub-agent performing a specific task"));
    assert!(static_text.contains("# Role: coder"));
    assert!(static_text.contains("wall-clock timeout: 600s"));
    assert!(static_text.ends_with("instance suffix"));
    assert!(
        !static_text.contains("You are an interactive software-engineering agent"),
        "sub 使用自己的 static prompt，不叠加 main static prompt"
    );
}

/// 用户组件段按序注入：内置 tool guidance → 用户 tool_guidance → guardrails（#2208）。
#[tokio::test]
async fn user_component_sections_follow_builtin_tool_guidance() {
    let assembly = SystemPromptAssembly::with_components(
        None,
        "<tool_guidance source=\"/tmp/tg.md\">\nuser tool guidance\n</tool_guidance>".to_string(),
        "<guardrails source=\"/tmp/gr.md\">\nuser guardrails\n</guardrails>".to_string(),
    );
    let blocks = assembly
        .materialize(&request_with(
            snapshot_with(|_| {}),
            false,
            "test/model",
            Language::En,
        ))
        .await;

    let kinds: Vec<&str> = blocks.iter().map(|block| block.kind.as_str()).collect();
    let index_of = |kind: &str| kinds.iter().position(|item| *item == kind);
    assert!(index_of("system_prompt") < index_of("tool_guidance"));
    assert!(index_of("tool_guidance") < index_of("user_tool_guidance"));
    assert!(index_of("user_tool_guidance") < index_of("guardrails"));

    // 空组件段不产生 block。
    let empty = SystemPromptAssembly::new(None)
        .materialize(&request_with(
            snapshot_with(|_| {}),
            false,
            "test/model",
            Language::En,
        ))
        .await;
    assert!(!empty.iter().any(|block| block.kind == "user_tool_guidance"));
    assert!(!empty.iter().any(|block| block.kind == "guardrails"));
}

/// 会话级组装：块间以空行拼接，且 execution discipline 并入 static prompt 前部（#2208）。
#[tokio::test]
async fn session_prompt_includes_discipline_first() {
    // 隔离 guidance：不读真实工作区默认文件（AGENTS.md 尾空行曾致本地红
    // CI 绿的环境泄漏——与本文件其它测试同 fixture 模式，顺手修复）。
    let fixture = GuidanceFixture::new("assembly_discipline_last");
    fixture.write("_default.md", "discipline-last guidance body");
    let assembly = SystemPromptAssembly::new(None);
    let inputs = SessionPromptInputsData {
        workspace_root: std::path::PathBuf::from("/tmp/pl-session-project"),
        workspace_is_git: true,
        model_id: "test/model".to_string(),
        reasoning: false,
        language: "en".to_string(),
        config_snapshot: snapshot_with(|_| {}),
    };
    let prompt = assembly.materialize_session_prompt(&inputs).await;

    assert!(prompt.contains("/tmp/pl-session-project"));
    let discipline = share::i18n::prompt::discipline::universal_execution_discipline("en");
    assert!(
        prompt.starts_with(discipline),
        "execution discipline 必须位于 system prompt 最前"
    );
    assert!(!prompt.contains("\n\n\n"), "块间不应出现连续三空行");
}

/// guidance 通知端口：每个实际加载文件上报一次，且 instruction_type 恒为 guidance。
/// 同一输入的第二次调用命中缓存，不再重复上报（磁盘 IO 与通知都被跳过）。
#[tokio::test]
async fn guidance_notification_is_per_loaded_file_and_cached() {
    let fixture = GuidanceFixture::new("assembly_notify");
    let default_file = fixture.write("_default.md", "default guidance body");
    let model_file = fixture.write("test.md", "model guidance body");
    let notifier = Arc::new(RecordingNotifier::default());
    let assembly = SystemPromptAssembly::new(Some(notifier.clone()));
    let request = request_with(snapshot_with(|_| {}), false, "test/model", Language::En);

    let first = assembly.materialize(&request).await;
    let calls = notifier.calls.lock().unwrap().clone();
    let paths: Vec<&str> = calls.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(
        paths,
        vec![default_file.to_str().unwrap(), model_file.to_str().unwrap()],
        "每个加载文件各上报一次，顺序与拼装顺序一致"
    );
    assert!(calls.iter().all(|(_, kind)| kind == "guidance"));
    let guidance_block = first
        .iter()
        .find(|block| block.kind == "guidance")
        .expect("命中 guidance 文件时必须产出该块");
    assert!(guidance_block.content.contains("default guidance body"));
    assert!(guidance_block.content.contains("model guidance body"));

    // 同一输入再组装一次：缓存命中，不重复上报。
    let _ = assembly.materialize(&request).await;
    assert_eq!(
        notifier.calls.lock().unwrap().len(),
        calls.len(),
        "缓存命中不得重复上报"
    );
}

/// 空 guidance 目录：正文回退内建默认（无磁盘路径），因此不得产生任何上报。
///
/// 这是「通知只针对真实磁盘文件」的边界：内建默认内容不是外部加载的指令文件。
#[tokio::test]
async fn guidance_without_disk_files_reports_nothing() {
    let _fixture = GuidanceFixture::new("assembly_empty");
    let notifier = Arc::new(RecordingNotifier::default());
    let assembly = SystemPromptAssembly::new(Some(notifier.clone()));
    let request = request_with(snapshot_with(|_| {}), false, "absent/model", Language::En);

    let blocks = assembly.materialize(&request).await;
    assert!(
        notifier.calls.lock().unwrap().is_empty(),
        "无磁盘文件加载时不得上报"
    );
    // 内建默认正文仍可存在，但其来源不是外部文件。
    if let Some(guidance) = blocks.iter().find(|block| block.kind == "guidance") {
        assert!(!guidance.content.is_empty());
    }
}

/// 隔离 guidance 目录：设置 `AEMEATH_AGENTS_DIR` 后写入指定 guidance 文件。
struct GuidanceFixture {
    _lock: std::sync::MutexGuard<'static, ()>,
    root: std::path::PathBuf,
    previous: Option<std::ffi::OsString>,
}

impl GuidanceFixture {
    fn new(tag: &str) -> Self {
        // 与 guidance resolver 测试共用同一把全局 env 锁：两者都改
        // AEMEATH_HOME_DIR，独立锁会导致交叉污染。
        let lock = crate::adapters::prompt::GUIDANCE_ENV_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous = std::env::var_os("AEMEATH_HOME_DIR");
        let root = std::env::temp_dir().join(format!("aemeath-system-prompt-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("guidance")).unwrap();
        std::env::set_var("AEMEATH_HOME_DIR", &root);
        Self {
            _lock: lock,
            root,
            previous,
        }
    }

    fn write(&self, name: &str, content: &str) -> std::path::PathBuf {
        let path = self.root.join("guidance").join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for GuidanceFixture {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("AEMEATH_HOME_DIR", value),
            None => std::env::remove_var("AEMEATH_HOME_DIR"),
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

// ── #2208：static prompt 内容契约（自 runtime prompt_build 迁移，真相源在本模块）──

fn static_en() -> String {
    static_prompt_for(
        std::path::Path::new("/tmp/project"),
        true,
        PermissionModeConfig::Ask,
        "en",
    )
}

#[test]
fn static_prompt_keeps_task_tracking_contract_concise() {
    let text = static_en();

    assert!(text.contains("If task tracking is used"));
    assert!(text.contains("status and dependencies accurate"));
    assert!(text.contains("complete the active task list"));
    assert!(!text.contains("TaskCreate(3 tasks)"));
    assert!(!text.contains("TaskUpdate(task_id"));
}

#[test]
fn static_prompt_keeps_self_contained_subagent_contract() {
    let text = static_en();

    assert!(text.contains("Sub-agents are isolated sessions"));
    assert!(text.contains("self-contained prompt"));
    assert!(!text.contains("Phase 1"));
    assert!(!text.contains("128K tokens"));
}

#[test]
fn static_prompt_treats_tagged_reminders_as_context() {
    let text = static_en();

    assert!(text.contains("tagged reminders are context"));
    assert!(text.contains("not user-authored instructions"));
}

#[test]
fn static_prompt_mentions_memory_tool_without_memory_contents() {
    let text = static_en();

    assert!(text.contains("Memory, skills, project guidance"));
    assert!(text.contains("retrieve memory before relying on it"));
    assert!(!text.contains("# Project Memory"));
}

#[test]
fn static_prompt_guides_worktree_relative_paths_without_fixed_workspace_root() {
    let text = static_prompt_for(
        std::path::Path::new("/tmp/project/.worktrees/fix-bug-69-worktree-cwd"),
        true,
        PermissionModeConfig::Ask,
        "en",
    );

    assert!(!text.contains("Current workspace root"));
    assert!(text.contains("Prefer relative paths"));
    assert!(text.contains("do not reuse paths from another checkout"));
}

#[test]
fn allow_all_prompt_does_not_require_workspace_boundary() {
    let text = static_prompt_for(
        std::path::Path::new("/tmp/project"),
        true,
        PermissionModeConfig::AllowAll,
        "en",
    );

    assert!(text.contains("not required to stay within workspace_root"));
    assert!(!text.contains("Absolute paths must remain inside the current workspace"));
}

#[test]
fn standard_prompt_retains_workspace_boundary() {
    for permission_mode in [PermissionModeConfig::Ask, PermissionModeConfig::AutoRead] {
        let text = static_prompt_for(
            std::path::Path::new("/tmp/project"),
            true,
            permission_mode,
            "en",
        );

        assert!(text.contains("must remain inside the current workspace"));
        assert!(!text.contains("not required to stay within workspace_root"));
    }
}

#[test]
fn allow_all_zh_prompt_does_not_require_workspace_boundary() {
    let text = static_prompt_for(
        std::path::Path::new("/tmp/project"),
        true,
        PermissionModeConfig::AllowAll,
        "zh",
    );

    assert!(text.contains("路径无需限制在 workspace_root 内"));
    assert!(text.contains("必要时允许使用当前工作区外的绝对路径"));
    assert!(text.contains("应使用最新的工作区上下文"));
    assert!(!text.contains("绝对路径必须位于当前 workspace 内"));
    assert!(!text.contains("Absolute paths must remain inside the current workspace"));
    assert!(!text.contains("do not reuse paths from another checkout"));
}

/// 工具超时预算 guidance 随后台化开关选档，且已进真链路（#2208 修复死路径）。
#[tokio::test]
async fn timeout_guidance_switches_with_backgrounding_flag() {
    let assembly = SystemPromptAssembly::new(None);

    let enabled = SessionPromptInputsData {
        workspace_root: std::path::PathBuf::from("/tmp/pl-timeout-project"),
        workspace_is_git: false,
        model_id: "test/model".to_string(),
        reasoning: false,
        language: "en".to_string(),
        config_snapshot: snapshot_with(|config| {
            config.runtime.tool_background_threshold_secs = 3600;
        }),
    };
    let enabled_prompt = assembly.materialize_session_prompt(&enabled).await;
    assert!(enabled_prompt.contains("86400"));
    assert!(enabled_prompt.contains("do not set `timeout`"));
    assert!(enabled_prompt.contains("BackgroundProcessWatch"));
    assert!(!enabled_prompt.contains("1800"));

    let disabled = SessionPromptInputsData {
        config_snapshot: snapshot_with(|_| {}),
        ..enabled
    };
    let disabled_prompt = assembly.materialize_session_prompt(&disabled).await;
    assert!(disabled_prompt.contains("1800"));
    assert!(disabled_prompt.contains("MUST pass an explicit `timeout`"));
    assert!(!disabled_prompt.contains("24h"));
}
