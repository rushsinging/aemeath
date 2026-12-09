use std::sync::Arc;

use hook::HookDispatcher;
use share::config::domain::snapshot::ConfigSnapshot;
use share::config::Config;

use super::*;

fn hook_port() -> Arc<dyn HookDispatcher> {
    hook::wire_hook_dispatcher(&ConfigSnapshot::new(Config::default())).unwrap()
}

/// 隔离 aemeath home 的 fixture（设置并恢复 `AEMEATH_HOME_DIR`）。
struct HomeFixture {
    root: std::path::PathBuf,
    previous: Option<String>,
}

impl HomeFixture {
    fn new(name: &str) -> Self {
        let previous = std::env::var("AEMEATH_HOME_DIR").ok();
        // 目录名必须并发唯一：AEMEATH_HOME_DIR 是进程级变量，composition
        // 测试并行执行时其它用例会读到本 fixture 的值并把运行状态写进来。
        let root = std::env::temp_dir().join(format!(
            "aemeath-prompt-components-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after unix epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("AEMEATH_HOME_DIR", &root);
        Self { root, previous }
    }

    fn write(&self, name: &str, content: &str) -> std::path::PathBuf {
        let path = self.root.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for HomeFixture {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("AEMEATH_HOME_DIR", value),
            None => std::env::remove_var("AEMEATH_HOME_DIR"),
        }
        // 不删除 self.root：并行用例可能已把状态路径定在该目录下（例如
        // 真实装配的后台任务日志路径），删除会让这些路径凭空消失，导致
        // CI 上稳定失败。目录名唯一，残留交给系统临时目录清理。
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Runtime::new().unwrap().block_on(future)
}

#[test]
fn guardrails_section_wraps_content_with_source_tag() {
    let section = render_section(
        "guardrails",
        GUARDRAILS_SECTION_MAX_TOKENS,
        "/home/u/.aemeath/guardrails.md",
        "NEVER 删除生产数据",
    );
    assert!(section.contains("<guardrails source=\"/home/u/.aemeath/guardrails.md\">"));
    assert!(section.contains("NEVER 删除生产数据"));
    assert!(section.contains("</guardrails>"));
}

#[test]
fn guardrails_section_truncates_at_budget_with_marker() {
    let oversized = "规则".repeat(GUARDRAILS_SECTION_MAX_TOKENS * 2);
    let section = render_section("guardrails", GUARDRAILS_SECTION_MAX_TOKENS, "p", &oversized);
    assert!(section.contains("（截断）"), "超预算必须带截断标记");
    let body = section
        .strip_prefix("<guardrails source=\"p\">\n")
        .and_then(|rest| rest.strip_suffix("\n</guardrails>"))
        .expect("标签结构");
    assert!(
        share::token_budget::estimate_tokens(body) <= GUARDRAILS_SECTION_MAX_TOKENS,
        "正文必须受预算约束"
    );
}

#[test]
fn tool_guidance_section_wraps_content_with_source_tag() {
    let section = render_section(
        "tool_guidance",
        TOOL_GUIDANCE_SECTION_MAX_TOKENS,
        "/home/u/.aemeath/tool_guidance.md",
        "先读错误再改 payload",
    );
    assert!(section.contains("<tool_guidance source=\"/home/u/.aemeath/tool_guidance.md\">"));
    assert!(section.contains("先读错误再改 payload"));
    assert!(section.contains("</tool_guidance>"));
}

#[test]
fn tool_guidance_section_truncates_at_budget_with_marker() {
    let oversized = "行".repeat(TOOL_GUIDANCE_SECTION_MAX_TOKENS * 2);
    let section = render_section(
        "tool_guidance",
        TOOL_GUIDANCE_SECTION_MAX_TOKENS,
        "p",
        &oversized,
    );
    assert!(section.contains("（截断）"), "超预算必须带截断标记");
    let body = section
        .strip_prefix("<tool_guidance source=\"p\">\n")
        .and_then(|rest| rest.strip_suffix("\n</tool_guidance>"))
        .expect("标签结构");
    assert!(
        share::token_budget::estimate_tokens(body) <= TOOL_GUIDANCE_SECTION_MAX_TOKENS,
        "正文必须受预算约束"
    );
}

/// 单个测试内顺序验证两个组件与 `/clear` 重组（`AEMEATH_HOME_DIR` 是进程级 env，
/// 并行 fixture 会互相污染，故 MUST 合并为一次）。
#[test]
fn components_missing_then_loaded_and_rebuild_reflects_changes() {
    use runtime::PromptRebuildPort;

    let fixture = HomeFixture::new("components");
    let port = hook_port();

    assert!(block_on(load_guardrails_section(&port, &fixture.root)).is_none());
    assert!(block_on(load_tool_guidance_section(&port, &fixture.root)).is_none());

    let rebuild =
        crate::prompt_rebuild::CompositionPromptRebuild::new(fixture.root.clone(), port.clone());
    let inputs = runtime::PromptRebuildInputs {
        model_id: "test/model".to_string(),
        reasoning: false,
        config_snapshot: ConfigSnapshot::new(Config::default()),
    };

    // 组件文件缺失时：重组产物不含用户组件段，但内置 tool guidance 恒在。
    let before = block_on(rebuild.rebuild(inputs.clone())).expect("rebuild 必须成功");
    assert!(!before.system_prompt_text.contains("<guardrails source="));
    assert!(before.system_prompt_text.contains("Tool usage"));

    fixture.write("guardrails.md", "NEVER 原样重试");
    fixture.write("tool_guidance.md", "先读错误再改 payload");

    let guardrails =
        block_on(load_guardrails_section(&port, &fixture.root)).expect("存在文件必须加载");
    assert!(guardrails.contains("<guardrails source="));
    assert!(guardrails.contains("NEVER 原样重试"));

    let tool_guidance =
        block_on(load_tool_guidance_section(&port, &fixture.root)).expect("存在文件必须加载");
    assert!(tool_guidance.contains("<tool_guidance source="));
    assert!(tool_guidance.contains("先读错误再改 payload"));

    // #2208：/clear 重组反映组件文件变更，且内置 tool guidance 在用户段之前。
    let after = block_on(rebuild.rebuild(inputs)).expect("rebuild 必须成功");
    assert!(after.system_prompt_text.contains("<guardrails source="));
    assert!(after.system_prompt_text.contains("NEVER 原样重试"));
    assert!(after.system_prompt_text.contains("<tool_guidance source="));
    let builtin_index = after
        .system_prompt_text
        .find("Tool usage")
        .expect("内置 tool guidance 恒在");
    let user_index = after
        .system_prompt_text
        .find("<tool_guidance source=")
        .expect("用户 tool_guidance 段");
    assert!(
        builtin_index < user_index,
        "内置 tool guidance 必须在用户段之前"
    );
    assert_eq!(after.prompt_model_id, "test/model");
}
