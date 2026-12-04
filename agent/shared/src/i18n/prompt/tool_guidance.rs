//! 内置 system tool guidance（#2208）：专用工具优先、禁止 Bash 做编辑的事、后台进程纪律。
//!
//! 编译期固定、无文件承载、无 `ComponentId`，**NEVER** 进 harness registry 可写面；
//! RSI **MUST NOT** 复述本段已覆盖的纪律（见 harness 06 分片 §1.1）。
//! 主会话与子 agent 共用同一份文案（子 agent 不注入用户可定义 tool_guidance）。

pub use super::constants::{
    BACKGROUND_PROCESSES_GUIDANCE_EN, BACKGROUND_PROCESSES_GUIDANCE_ZH, SYSTEM_TOOL_GUIDANCE_EN,
    SYSTEM_TOOL_GUIDANCE_ZH,
};

/// 按语言选择内置 system tool guidance。未知 lang 回退英文。
pub fn system_tool_guidance(lang: &str) -> &'static str {
    match lang {
        "zh" => SYSTEM_TOOL_GUIDANCE_ZH,
        _ => SYSTEM_TOOL_GUIDANCE_EN,
    }
}

/// 按语言选择后台进程纪律段；仅 `tool_background_threshold_secs > 0` 时由调用方注入。
pub fn background_processes_guidance(lang: &str) -> &'static str {
    match lang {
        "zh" => BACKGROUND_PROCESSES_GUIDANCE_ZH,
        _ => BACKGROUND_PROCESSES_GUIDANCE_EN,
    }
}

#[cfg(test)]
#[path = "tool_guidance_tests.rs"]
mod tests;
