//! 子 agent static prompt（#2208）：按角色分化，替代 main 的 `STATIC_SYSTEM_PROMPT`。
//!
//! sub 与 main 共用同一 context 装配（`SystemPromptAssembly::materialize`）；
//! 本模块只负责 sub 静态内容的占位替换与角色段拼接。`agents.names.<name>.system_suffix`
//! 追加在最末（用户自定义覆盖层，语义上最后生效）。

pub use super::constants::{SUB_AGENT_STATIC_PROMPT_EN, SUB_AGENT_STATIC_PROMPT_ZH};

use super::sub_agent_role::sub_agent_role_style;

/// 组装子 agent static prompt：替换 `{cwd_str}` / `{is_git}` / `{timeout_secs}` /
/// `{role_style}`，并把 `system_suffix` 追加在最末（空/纯空白不追加）。
pub fn sub_agent_static_prompt(
    lang: &str,
    cwd_str: &str,
    is_git: bool,
    timeout_secs: u64,
    role: &str,
    system_suffix: Option<&str>,
) -> String {
    let template = match lang {
        "zh" => SUB_AGENT_STATIC_PROMPT_ZH,
        _ => SUB_AGENT_STATIC_PROMPT_EN,
    };
    let mut prompt = template
        .replace("{cwd_str}", cwd_str)
        .replace("{is_git}", &is_git.to_string())
        .replace("{timeout_secs}", &timeout_secs.to_string())
        .replace("{role_style}", sub_agent_role_style(role, lang));
    if let Some(suffix) = system_suffix
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        prompt.push_str("\n\n");
        prompt.push_str(suffix);
    }
    prompt
}

#[cfg(test)]
#[path = "sub_agent_static_tests.rs"]
mod tests;
