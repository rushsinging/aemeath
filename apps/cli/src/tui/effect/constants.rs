//! 纯值常量（#1146 placement 归位）。

/// prompt 摘要的最大字符数（超出截断加省略号）。
/// prompt 摘要的最大字符数（超出截断加省略号）。
pub(crate) const PROMPT_SUMMARY_MAX_CHARS: usize = 60;

/// 在回执超时时明确提示结果未知，不重新派发请求。
pub(super) const OPEN_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// 不在工作目录或 PATH 中查找同名包装器。
pub(super) const CMUX_CLI: &str = "/Applications/cmux.app/Contents/Resources/bin/cmux";

/// OSC 8 空 URI 结束当前终端链接。使用 ST，避免响铃。
pub(super) const OSC8_CLOSE: &[u8] = b"\x1b]8;;\x1b\\";

/// 持续可见的本地目标也可能被创建、删除或被优先级更高的同名文件替换。
pub(super) const FILE_LINK_RECHECK: std::time::Duration = std::time::Duration::from_secs(2);
/// 每次只提交一小批，避免长列表阻塞新视口的解析请求。
pub(super) const FILE_LINK_BATCH: usize = 32;
