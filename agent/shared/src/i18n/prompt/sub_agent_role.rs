//! 子 agent role working_style（#2208）：按内置 role 差异化 base 下移的工作方式。
//!
//! base prompt 只保留框架硬约束（不可用工具、wall-clock 超时、StuckGuard、
//! context 预算来源）；可按角色差异化的内容（读文件上限、产出形态、是否可写）
//! 由本模块提供。config 自定义 role 走通用默认。
//!
//! 注入点：runtime `derived/setup.rs` 按 `resolved_agent.role_name` 追加，
//! 位于内置 system tool guidance 之后、`system_suffix` 之前。

pub use super::constants::{
    BUILTIN_SUB_AGENT_ROLES, SUB_AGENT_ROLE_STYLE_CODER_EN, SUB_AGENT_ROLE_STYLE_CODER_ZH,
    SUB_AGENT_ROLE_STYLE_DEFAULT_EN, SUB_AGENT_ROLE_STYLE_DEFAULT_ZH,
    SUB_AGENT_ROLE_STYLE_EXPLORER_EN, SUB_AGENT_ROLE_STYLE_EXPLORER_ZH,
    SUB_AGENT_ROLE_STYLE_PLANNER_EN, SUB_AGENT_ROLE_STYLE_PLANNER_ZH,
    SUB_AGENT_ROLE_STYLE_REVIEWER_EN, SUB_AGENT_ROLE_STYLE_REVIEWER_ZH,
    SUB_AGENT_ROLE_STYLE_TESTER_EN, SUB_AGENT_ROLE_STYLE_TESTER_ZH,
};

/// 按 role 名与语言选择 working_style；未知 role（含 config 自定义）走通用默认。
pub fn sub_agent_role_style(role: &str, lang: &str) -> &'static str {
    let (en, zh) = match role {
        "planner" => (
            SUB_AGENT_ROLE_STYLE_PLANNER_EN,
            SUB_AGENT_ROLE_STYLE_PLANNER_ZH,
        ),
        "coder" => (SUB_AGENT_ROLE_STYLE_CODER_EN, SUB_AGENT_ROLE_STYLE_CODER_ZH),
        "explorer" => (
            SUB_AGENT_ROLE_STYLE_EXPLORER_EN,
            SUB_AGENT_ROLE_STYLE_EXPLORER_ZH,
        ),
        "tester" => (
            SUB_AGENT_ROLE_STYLE_TESTER_EN,
            SUB_AGENT_ROLE_STYLE_TESTER_ZH,
        ),
        "reviewer" => (
            SUB_AGENT_ROLE_STYLE_REVIEWER_EN,
            SUB_AGENT_ROLE_STYLE_REVIEWER_ZH,
        ),
        _ => (
            SUB_AGENT_ROLE_STYLE_DEFAULT_EN,
            SUB_AGENT_ROLE_STYLE_DEFAULT_ZH,
        ),
    };
    match lang {
        "zh" => zh,
        _ => en,
    }
}

#[cfg(test)]
#[path = "sub_agent_role_tests.rs"]
mod tests;
