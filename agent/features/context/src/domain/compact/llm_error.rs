//! compact LLM 摘要的内部错误。

/// LLM 摘要失败：provider 调用错误或 compact 语义（空响应 / 无效摘要）。
#[derive(Debug)]
pub(crate) enum CompactLlmError {
    Provider(provider::ProviderError),
    /// 空响应可重试原请求，结构无效走一次修复。
    EmptyResponse,
    InvalidSummary(String),
}

impl CompactLlmError {
    /// 降级原因标签（quality 载荷展示用）。
    pub(crate) fn kind_label(&self) -> &'static str {
        match self {
            Self::Provider(_) => "Provider",
            Self::EmptyResponse | Self::InvalidSummary(_) => "InvalidSummary",
        }
    }
}

impl std::fmt::Display for CompactLlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provider(error) => write!(f, "LLM 调用失败：{error}"),
            Self::EmptyResponse => f.write_str("LLM 返回了空的 compact 摘要响应"),
            Self::InvalidSummary(message) => write!(f, "compact 摘要输出无效：{message}"),
        }
    }
}
