//! compact LLM 摘要的内部错误（#1863 反转后专用）。

/// LLM 摘要失败：provider 调用错误或 compact 语义（空响应/JSON 无效）。
#[derive(Debug)]
pub(crate) enum CompactLlmError {
    Provider(provider::ProviderError),
    /// 空响应可重试原请求，解码错误只走结构修复。
    EmptyResponse,
    InvalidJson(String),
    InvalidSummary(String),
    /// 已通过证据校验的保护分区不能安全缩减，不允许丢弃后重做本地摘要。
    ProtectedBudgetExceeded,
}

impl CompactLlmError {
    /// 降级原因标签（quality 载荷展示用）。
    pub(crate) fn kind_label(&self) -> &'static str {
        match self {
            Self::Provider(_) => "Provider",
            Self::EmptyResponse | Self::InvalidJson(_) | Self::InvalidSummary(_) => {
                "InvalidSummary"
            }
            Self::ProtectedBudgetExceeded => "ProtectedBudgetExceeded",
        }
    }
}

impl std::fmt::Display for CompactLlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provider(error) => write!(f, "LLM 调用失败：{error}"),
            Self::EmptyResponse => f.write_str("LLM 返回了空的 compact 结构化响应"),
            Self::InvalidJson(message) | Self::InvalidSummary(message) => {
                write!(f, "compact 输出无效：{message}")
            }
            Self::ProtectedBudgetExceeded => f.write_str("受保护摘要超过预算"),
        }
    }
}
