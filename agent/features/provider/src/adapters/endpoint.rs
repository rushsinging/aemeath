//! Provider 请求 endpoint 语义与 URL 规范化。
//!
//! 区分两类输入：
//! - `BaseUrl`：API 根路径，driver 按自身约定剥尾并拼 endpoint suffix；
//! - `FinalUrl`：调用方给出的精确完整 endpoint（含网关自定义路径），
//!   原样直连，绝不剥尾或重复拼接 `/v1/messages`、`/v1/responses`、`/api/chat`。

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProviderEndpoint {
    BaseUrl(String),
    FinalUrl(String),
}

impl ProviderEndpoint {
    pub(crate) fn base_url(url: impl Into<String>) -> Self {
        Self::BaseUrl(url.into())
    }

    pub(crate) fn final_url(url: impl Into<String>) -> Self {
        Self::FinalUrl(url.into())
    }
}

/// 去掉 endpoint 末尾的 `/`；用于 base URL 拼接前的规范化。
pub(crate) fn trim_trailing_slashes(url: &str) -> &str {
    url.trim_end_matches('/')
}

/// 在首个 `?` 或 `#` 处切分 URL：前半是 scheme/authority/path，后半是 query/fragment。
fn split_query_fragment(url: &str) -> (&str, &str) {
    url.find(['?', '#'])
        .and_then(|boundary| url.split_at_checked(boundary))
        .unwrap_or((url, ""))
}

/// 去掉 URL path 末尾的 `/`，保留 query 与 fragment。
pub(crate) fn trim_path_trailing_slashes(url: &str) -> String {
    let (path_part, suffix_part) = split_query_fragment(url);
    format!("{}{suffix_part}", trim_trailing_slashes(path_part))
}

/// 剥掉 URL path 末尾的 `suffix`（可重复出现）并去掉 path 尾部 `/`，
/// 保留 query 与 fragment。
pub(crate) fn trim_path_suffix(url: &str, suffix: &str) -> String {
    debug_assert!(!suffix.is_empty());
    let (path_part, suffix_part) = split_query_fragment(url);
    let mut path_part = trim_trailing_slashes(path_part);
    while let Some(stripped) = path_part.strip_suffix(suffix) {
        path_part = trim_trailing_slashes(stripped);
    }
    format!("{path_part}{suffix_part}")
}

/// 判断 URL 的 path 是否已经以 `suffix`（以 `/` 开头）结束。
///
/// query/fragment 不参与 path 判定；无法按 URL 解析时退回 path 部分的字符串结尾检查。
pub(crate) fn path_ends_with(url: &str, suffix: &str) -> bool {
    debug_assert!(suffix.starts_with('/'));
    if let Ok(parsed) = reqwest::Url::parse(url) {
        return parsed.path().trim_end_matches('/').ends_with(suffix);
    }
    let (path_part, _) = split_query_fragment(url);
    trim_trailing_slashes(path_part).ends_with(suffix)
}

/// 以 base URL 拼接 suffix，容忍 base 末尾的 `/`，保留 query 与 fragment。
pub(crate) fn join_url(base_url: &str, suffix: &str) -> String {
    let (path_part, suffix_part) = split_query_fragment(base_url);
    let path_part = trim_trailing_slashes(path_part);
    let suffix = suffix.trim_start_matches('/');
    if suffix.is_empty() {
        format!("{path_part}{suffix_part}")
    } else {
        format!("{path_part}/{suffix}{suffix_part}")
    }
}
