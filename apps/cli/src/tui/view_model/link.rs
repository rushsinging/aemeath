//! 渲染与点击共用的目标分类。这里只解析文本，文件存在性由 effect 检查。

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use url::Url;

use super::constants::LINK_FILE_EXTENSIONS;

pub(in crate::tui) enum LinkTarget<'a> {
    Web(&'a str),
    Local {
        path: Cow<'a, Path>,
        fragment: Option<&'a str>,
    },
}

pub(in crate::tui) fn parse_link(raw: &str) -> Option<LinkTarget<'_>> {
    if raw.is_empty() || raw.chars().any(char::is_control) || raw.trim() != raw {
        return None;
    }
    if let Some((scheme, rest)) = raw.split_once(':') {
        if scheme.eq_ignore_ascii_case("file") {
            return local_file_url(raw, rest).map(|path| LinkTarget::Local {
                path: Cow::Owned(path),
                fragment: None,
            });
        }
        if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
            let authority = rest.strip_prefix("//")?;
            if authority.starts_with(['/', '?', '#']) || raw.contains('\\') || raw.contains(' ') {
                return None;
            }
            let url = Url::parse(raw).ok()?;
            return url.has_host().then_some(LinkTarget::Web(raw));
        }
        // 盘符后的冒号是路径的一部分。其他协议不允许作为工作区文件重试。
        if !(scheme.contains(['/', '\\'])
            || (scheme.len() == 1
                && scheme.as_bytes()[0].is_ascii_alphabetic()
                && rest.starts_with(['/', '\\'])))
        {
            return None;
        }
    }
    if raw.starts_with('#') || raw.starts_with("//") || raw.starts_with("\\\\") {
        return None;
    }
    // 先按路径部分判断扩展名，同时保留原本含井号的文件名（如 image#1.png）。
    let (path, fragment) = match raw.split_once('#') {
        Some((path, fragment)) if looks_like_path(path) => (path, Some(fragment)),
        _ if looks_like_path(raw) => (raw, None),
        _ => return None,
    };
    Some(LinkTarget::Local {
        path: Cow::Borrowed(Path::new(path)),
        fragment,
    })
}

fn looks_like_path(raw: &str) -> bool {
    raw.contains(['/', '\\'])
        || Path::new(raw)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                LINK_FILE_EXTENSIONS
                    .iter()
                    .any(|candidate| ext.eq_ignore_ascii_case(candidate))
            })
}

fn local_file_url(raw: &str, rest: &str) -> Option<PathBuf> {
    // 在 URL 规范化前检查 authority，避免把远端共享目录降级成本地路径。
    let path = match rest.strip_prefix("//") {
        Some(with_host) => {
            let (host, _) = with_host.split_once('/')?;
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                return None;
            }
            with_host.strip_prefix(host)?
        }
        None => rest,
    };
    if !path.starts_with('/') || path.starts_with("//") || path.contains('\\') {
        return None;
    }
    let path_part = path.split(['?', '#']).next()?;
    // URL 解析器会折叠路径开头的重复分隔符，检查必须发生在规范化之前。
    if path_part.contains("//") {
        return None;
    }
    for (index, _) in path_part.match_indices('%') {
        let digits = path_part.get(index + 1..index + 3)?;
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let byte = u8::from_str_radix(digits, 16).ok()?;
        if byte.is_ascii_control() || matches!(byte, b'/' | b'\\') {
            return None;
        }
    }
    let url = Url::parse(raw).ok()?;
    // 规范化 `..` 后还可能露出双斜线，必须在转换为平台路径前复核。
    if url.host().is_some() || url.path().starts_with("//") {
        return None;
    }
    let decoded = url.to_file_path().ok()?;
    (decoded.is_absolute() && !decoded.to_str()?.chars().any(char::is_control)).then_some(decoded)
}
