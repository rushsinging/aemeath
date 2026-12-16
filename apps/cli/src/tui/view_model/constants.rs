//! 纯值常量（#1146 placement 归位）。

/// 最大嵌套深度：top(0) → tool_call(1) → result-content(2)。深度从 0 计，最深合法子层级为 2。
/// 最大嵌套深度：top(0) → tool_call(1) → result-content(2)。深度从 0 计，最深合法子层级为 2。
pub const MAX_BLOCK_DEPTH: usize = 3;

/// 没有目录分隔符时，允许自动识别的文件扩展名。
pub(super) const LINK_FILE_EXTENSIONS: &[&str] = &[
    "rs", "toml", "md", "json", "yaml", "yml", "txt", "sh", "py", "ts", "js", "tsx", "jsx", "go",
    "c", "h", "cpp", "hpp", "png", "jpg", "jpeg", "gif", "webp", "pdf", "html", "htm", "markdown",
];
