//! 纯值常量（#1146 placement 归位）。

/// prompt 摘要的最大字符数（超出截断加省略号）。
/// prompt 摘要的最大字符数（超出截断加省略号）。
pub(crate) const PROMPT_SUMMARY_MAX_CHARS: usize = 60;

/// 在回执超时时明确提示结果未知，不重新派发请求。
pub(super) const OPEN_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// 不在工作目录或 PATH 中查找同名包装器。
pub(super) const CMUX_CLI: &str = "/Applications/cmux.app/Contents/Resources/bin/cmux";
