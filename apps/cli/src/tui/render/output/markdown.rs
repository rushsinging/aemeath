use ratatui::style::{Modifier, Style};
#[cfg(test)]
use ratatui::text::Line;
use ratatui::text::Span;

#[cfg(test)]
use crate::tui::render::output::primitives::wrap::{wrap_spans_with_prefix, WrapMode};
use crate::tui::render::output::rendered::LinkSpan;
use crate::tui::render::theme;
use crate::tui::view_model::link::parse_link;

mod table;
#[cfg(test)]
mod tests;

pub use table::{is_table_row, is_table_separator, render_table_block_with_rows};

/// 将 Markdown 文本解析为 styled Span 后再按显示宽度切分成屏幕行。
///
/// 必须先解析 Markdown 再换行，避免行内代码标记（如反引号）恰好跨越
/// wrap 边界时被当成未闭合标记，导致背景截断或文字溢出。
#[cfg(test)]
pub fn inline_markdown_lines(
    text: &str,
    base_style: Style,
    max_width: usize,
) -> Vec<Line<'static>> {
    wrap_spans(inline_markdown_spans(text, base_style), max_width)
}

#[cfg(test)]
fn wrap_spans(spans: Vec<Span<'static>>, max_width: usize) -> Vec<Line<'static>> {
    wrap_spans_with_prefix(spans, max_width, None, WrapMode::Word)
        .into_iter()
        .map(|line| Line::from(line.spans))
        .collect()
}

#[cfg(test)]
fn inline_markdown_spans(text: &str, base_style: Style) -> Vec<Span<'static>> {
    inline_markdown_spans_with_links(text, base_style).0
}

/// 将行内 Markdown 转换为显示用的 Span 列表及其链接目标。
///
/// 支持的语法：
/// - `**bold**`, `__bold__` → Bold
/// - `*italic*`, `_italic_` → Italic
/// - `` `code` `` → Code (强调色)
/// - `~~strikethrough~~` → Strikethrough
/// - `[text](url)` → 链接（青色+下划线样式）
/// - 格式不完整时原样显示原始文本
///
/// `col_start` / `col_end` 是在产出 spans 拼接后的 **plain 文本** 中的字符偏移。
pub fn inline_markdown_spans_with_links(
    text: &str,
    base_style: Style,
) -> (Vec<Span<'static>>, Vec<LinkSpan>) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut links: Vec<LinkSpan> = Vec::new();
    // 在记录字符坐标前展开制表符，和折行、表格使用同一份可见文本。
    let normalized;
    let text = if text.contains('\t') {
        normalized = crate::tui::view_model::display_text::normalize_display_control_chars(text);
        &normalized
    } else {
        text
    };
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                push_delimited(
                    &mut spans,
                    &mut buf,
                    &mut chars,
                    "**",
                    base_style.add_modifier(Modifier::BOLD),
                    base_style,
                    "**",
                );
            }
            '_' if chars.peek() == Some(&'_') => {
                chars.next();
                push_delimited(
                    &mut spans,
                    &mut buf,
                    &mut chars,
                    "__",
                    base_style.add_modifier(Modifier::BOLD),
                    base_style,
                    "__",
                );
            }
            '*' => push_delimited(
                &mut spans,
                &mut buf,
                &mut chars,
                "*",
                base_style.add_modifier(Modifier::ITALIC),
                base_style,
                "*",
            ),
            '_' if is_flanking(buf.chars().last(), chars.peek().copied()) => push_delimited(
                &mut spans,
                &mut buf,
                &mut chars,
                "_",
                base_style.add_modifier(Modifier::ITALIC),
                base_style,
                "_",
            ),
            '_' => buf.push('_'),
            '`' => push_code_with_link(&mut spans, &mut buf, &mut chars, base_style, &mut links),
            '~' if chars.peek() == Some(&'~') => {
                chars.next();
                push_delimited(
                    &mut spans,
                    &mut buf,
                    &mut chars,
                    "~~",
                    base_style.add_modifier(Modifier::CROSSED_OUT),
                    base_style,
                    "~~",
                );
            }
            '[' => {
                if !push_link(&mut spans, &mut buf, &mut chars, base_style, &mut links) {
                    buf.push('[');
                }
            }
            'h' | 'H' | 'f' | 'F'
                if buf.is_empty()
                    || buf.ends_with([' ', '\t', '：', '（', '(', '<', '「', '《']) =>
            {
                let candidate: String = std::iter::once(ch)
                    .chain(
                        chars
                            .clone()
                            .take_while(|character| !character.is_whitespace()),
                    )
                    .collect();
                if let Some((url, url_len)) = extract_bare_url(&candidate) {
                    flush_plain(&mut spans, &mut buf, base_style);
                    let col_start: usize = spans.iter().map(|s| s.content.chars().count()).sum();
                    let col_end = col_start + url.chars().count();
                    spans.push(Span::styled(
                        url.clone(),
                        base_style
                            .fg(theme::LINK)
                            .add_modifier(Modifier::UNDERLINED),
                    ));
                    links.push(LinkSpan {
                        col_start,
                        col_end,
                        url,
                    });
                    advance_chars(&mut chars, url_len - 1);
                } else {
                    buf.push(ch);
                }
            }
            other => buf.push(other),
        }
    }

    flush_plain(&mut spans, &mut buf, base_style);
    (spans, links)
}

fn push_delimited(
    spans: &mut Vec<Span<'static>>,
    buf: &mut String,
    chars: &mut std::iter::Peekable<std::str::Chars>,
    marker: &str,
    style: Style,
    base_style: Style,
    literal: &str,
) {
    match find_closing(chars, marker) {
        Some(inner) => {
            flush_plain(spans, buf, base_style);
            spans.push(Span::styled(inner.clone(), style));
            advance_chars(chars, inner.chars().count() + marker.chars().count());
        }
        None => buf.push_str(literal),
    }
}

fn push_link(
    spans: &mut Vec<Span<'static>>,
    buf: &mut String,
    chars: &mut std::iter::Peekable<std::str::Chars>,
    base_style: Style,
    links: &mut Vec<LinkSpan>,
) -> bool {
    let rest: String = chars.clone().collect();
    let Some(close_bracket) = rest.find(']') else {
        return false;
    };
    let after_bracket = rest.get(close_bracket + 1..).unwrap_or("");
    if !after_bracket.starts_with('(') {
        return false;
    }
    let url_start = close_bracket + 2;
    let url_rest = rest.get(url_start..).unwrap_or("");
    let Some(close_paren) = url_rest.find(')') else {
        return false;
    };
    let inner = rest.get(0..close_bracket).unwrap_or("");
    let url = rest.get(url_start..url_start + close_paren).unwrap_or("");
    if inner.is_empty() || parse_link(url).is_none() {
        return false;
    }

    flush_plain(spans, buf, base_style);
    // 记录 link 在 plain 文本中的位置：当前 buf 已 flush，起始偏移 = 已产出 spans 的文本总宽。
    let col_start: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    let col_end = col_start + inner.chars().count();
    spans.push(Span::styled(
        inner.to_string(),
        base_style
            .fg(theme::LINK)
            .add_modifier(Modifier::UNDERLINED),
    ));
    links.push(LinkSpan {
        col_start,
        col_end,
        url: url.to_string(),
    });
    advance_chars(
        chars,
        inner.chars().count() + 1 + 1 + url.chars().count() + 1,
    );
    true
}

/// 行内代码 `` `code` ``：如果内容看起来是文件路径，同时生成 link 元数据。
fn push_code_with_link(
    spans: &mut Vec<Span<'static>>,
    buf: &mut String,
    chars: &mut std::iter::Peekable<std::str::Chars>,
    base_style: Style,
    links: &mut Vec<LinkSpan>,
) {
    match find_closing(chars, "`") {
        Some(inner) => {
            flush_plain(spans, buf, base_style);
            let col_start: usize = spans.iter().map(|s| s.content.chars().count()).sum();
            let col_end = col_start + inner.chars().count();
            spans.push(Span::styled(inner.clone(), base_style.fg(theme::CODE)));
            // 行内代码中的命令行参数不应被误判成路径。
            if (!inner.contains(' ') || std::path::Path::new(&inner).is_absolute())
                && parse_link(&inner).is_some()
            {
                links.push(LinkSpan {
                    col_start,
                    col_end,
                    url: inner.clone(),
                });
            }
            advance_chars(chars, inner.chars().count() + 1);
        }
        None => buf.push('`'),
    }
}

/// 从正文提取裸 URI。保留原文供复制，交给与点击时相同的解析器校验。
fn extract_bare_url(text: &str) -> Option<(String, usize)> {
    let (scheme, rest) = text.split_once(':')?;
    if !rest.starts_with('/')
        || !["file", "https", "http"]
            .iter()
            .any(|item| scheme.eq_ignore_ascii_case(item))
    {
        return None;
    }
    let url = text
        .split([
            '`', '(', ')', '（', '）', '<', '>', '"', '\'', '「', '」', '《', '》', '，', '。',
            '、', '；',
        ])
        .next()?;
    parse_link(url)?;
    Some((url.to_owned(), url.chars().count()))
}

/// 在迭代器的剩余字符串中查找 closing 标记。如果找到，返回标记前的文本。
/// **不会**消耗迭代器（使用 clone 做前瞻）。
fn find_closing(chars: &std::iter::Peekable<std::str::Chars>, close: &str) -> Option<String> {
    let rest: String = chars.clone().collect();
    rest.find(close).map(|end| rest[..end].to_string())
}

/// 将迭代器前进 n 个字符
fn advance_chars(chars: &mut std::iter::Peekable<std::str::Chars>, n: usize) {
    for _ in 0..n {
        chars.next();
    }
}

/// 判断 `_` 是否处于 flanking 位置（可作为斜体标记）。
/// 左侧 flanking：前面是 None(行首)/空白/标点，后面是字母/数字。
/// 右侧 flanking：后面是 None(行尾)/空白/标点。
/// `_` 只在左 flanking 时才作为开标记触发。
fn is_flanking(prev: Option<char>, next: Option<char>) -> bool {
    let left_ok = prev.is_none_or(|c| !c.is_alphanumeric());
    let right_ok = next.is_some_and(|c| !c.is_whitespace() && !is_punctuation(c));
    left_ok && right_ok
}

fn is_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '!' | '"'
            | '#'
            | '$'
            | '%'
            | '&'
            | '\''
            | '('
            | ')'
            | '*'
            | '+'
            | ','
            | '-'
            | '.'
            | '/'
            | ':'
            | ';'
            | '<'
            | '='
            | '>'
            | '?'
            | '@'
            | '['
            | '\\'
            | ']'
            | '^'
            | '_'
            | '`'
            | '{'
            | '|'
            | '}'
            | '~'
    )
}

/// 将累积的纯文本刷出为一个 Span
fn flush_plain(spans: &mut Vec<Span<'static>>, buf: &mut String, base_style: Style) {
    if !buf.is_empty() {
        spans.push(Span::styled(std::mem::take(buf), base_style));
    }
}
