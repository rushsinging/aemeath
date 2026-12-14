use crate::tui::render::output::rendered::{normalize_span_texts, LinkSpan, RenderedLine};
use ratatui::text::Span;
use unicode_width::UnicodeWidthChar;

/// 断行模式。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WrapMode {
    /// 逐字符断行（代码块、状态行等不应破坏词边界的场景）。
    Char,
    /// 词边界优先断行，超长词回退字符断（正文、选项描述等可读性优先场景）。
    Word,
}

pub fn wrap_spans_to_rendered_lines(
    spans: Vec<Span<'static>>,
    max_width: usize,
) -> Vec<RenderedLine> {
    wrap_spans_with_prefix(spans, max_width, None, WrapMode::Char)
}

/// 把一段纯文本按宽度换行（Word 模式），保留文本自身的显式换行。
///
/// 这是提示类文本块（SystemNotice / DiagnosticNotice / HookNotice）的**唯一**换行实现：
/// 它们此前各自 `text.lines()` 一行一条输出、完全忽略宽度，导致长 URL 单行溢出。
pub fn wrap_styled_text(
    text: &str,
    style: ratatui::style::Style,
    max_width: usize,
) -> Vec<RenderedLine> {
    let mut out = Vec::new();
    for line in text.lines() {
        out.extend(wrap_spans_with_prefix(
            vec![Span::styled(line.to_string(), style)],
            max_width,
            None,
            WrapMode::Word,
        ));
    }
    out
}

pub fn wrap_spans_with_prefix(
    spans: Vec<Span<'static>>,
    max_width: usize,
    continuation_prefix: Option<Span<'static>>,
    mode: WrapMode,
) -> Vec<RenderedLine> {
    // issue #1670：宽度敏感处理前先归一化控制字符，保证 tab 不以 0 宽参与断行计算。
    let spans = normalize_span_texts(spans);
    if max_width == 0 {
        return vec![RenderedLine::new(spans)];
    }

    match mode {
        WrapMode::Char => wrap_char(&spans, max_width, continuation_prefix.as_ref()),
        WrapMode::Word => wrap_word(&spans, max_width, continuation_prefix.as_ref(), &[]),
    }
}

/// Char 模式：逐字符断行（保持原行为）。
fn wrap_char(
    spans: &[Span<'static>],
    max_width: usize,
    continuation_prefix: Option<&Span<'static>>,
) -> Vec<RenderedLine> {
    let mut out: Vec<RenderedLine> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut current_text = String::new();
    let mut current_style = None;
    let mut current_width = 0usize;
    let mut line_started = false;

    for span in spans {
        for ch in span.content.chars() {
            let ch_width = ch.width().unwrap_or(0);
            if line_started && current_width + ch_width > max_width {
                flush_span(&mut current, &mut current_text, &mut current_style);
                out.push(RenderedLine::new(std::mem::take(&mut current)));
                current_width = 0;
                if let Some(prefix) = continuation_prefix {
                    push_span_text(&mut current, &mut current_width, prefix.clone());
                }
            }
            if current_style != Some(span.style) {
                flush_span(&mut current, &mut current_text, &mut current_style);
                current_style = Some(span.style);
            }
            current_text.push(ch);
            current_width += ch_width;
            line_started = true;
        }
    }

    flush_span(&mut current, &mut current_text, &mut current_style);
    if !current.is_empty() || out.is_empty() {
        out.push(RenderedLine::new(current));
    }
    out
}

pub(super) fn wrap_with_links(
    spans: Vec<Span<'static>>,
    width: usize,
    links: Vec<LinkSpan>,
) -> Vec<RenderedLine> {
    let spans = normalize_span_texts(spans);
    if width == 0 {
        let mut line = RenderedLine::new(spans);
        line.links = links;
        return vec![line];
    }
    wrap_word(&spans, width, None, &links)
}

/// Word 模式：优先在空格处断行，超长词回退字符断。
fn wrap_word(
    spans: &[Span<'static>],
    max_width: usize,
    continuation_prefix: Option<&Span<'static>>,
    links: &[LinkSpan],
) -> Vec<RenderedLine> {
    // 展平为 (char, style)
    let chars: Vec<(char, ratatui::style::Style)> = spans
        .iter()
        .flat_map(|span| span.content.chars().map(move |c| (c, span.style)))
        .collect();

    let prefix_width = continuation_prefix
        .map(|p| p.content.chars().filter_map(|c| c.width()).sum::<usize>())
        .unwrap_or(0);

    let mut out: Vec<RenderedLine> = Vec::new();
    let mut line_chars: Vec<(char, ratatui::style::Style)> = Vec::new();
    let mut line_width = prefix_width;

    // 行首补 prefix
    if let Some(p) = continuation_prefix {
        for c in p.content.chars() {
            line_chars.push((c, p.style));
        }
    }

    let prefix_chars = continuation_prefix.map_or(0, |p| p.content.chars().count());
    let mut source_start = 0;
    let mut new_line = |line_chars: &mut Vec<(char, ratatui::style::Style)>,
                        line_width: &mut usize,
                        skipped: usize| {
        let source_end = source_start + line_chars.len() - prefix_chars;
        let spans = collapse_to_spans(std::mem::take(line_chars));
        let mut line = RenderedLine::new(spans);
        line.links.extend(
            links
                .iter()
                .filter_map(|link| link.project(source_start, source_end, prefix_chars)),
        );
        out.push(line);
        source_start = source_end + skipped;
        *line_width = prefix_width;
        if let Some(p) = continuation_prefix {
            for c in p.content.chars() {
                line_chars.push((c, p.style));
            }
        }
    };

    let mut iter = chars.into_iter().peekable();
    while let Some((ch, style)) = iter.next() {
        let ch_width = ch.width().unwrap_or(0);

        if ch == ' ' {
            // 空格：尝试放入当前行尾
            if line_width + ch_width > max_width {
                // 丢弃的空格仍占源文本的一个字符位置。
                new_line(&mut line_chars, &mut line_width, 1);
                continue;
            }
            line_chars.push((ch, style));
            line_width += ch_width;
            continue;
        }

        // 非空格：贪婪累积一个完整词（直到空格或结尾）
        let mut word: Vec<(char, ratatui::style::Style)> = vec![(ch, style)];
        let mut word_w = ch_width;
        while let Some(&(nc, _)) = iter.peek() {
            if nc == ' ' {
                break;
            }
            let (nc, ns) = iter.next().unwrap();
            word_w += nc.width().unwrap_or(0);
            word.push((nc, ns));
        }

        // 尝试把整个词放入当前行
        if line_width + word_w <= max_width {
            line_chars.extend(word);
            line_width += word_w;
        } else if word_w <= max_width.saturating_sub(prefix_width) {
            // 词放不下当前行但能放下一行：断行
            new_line(&mut line_chars, &mut line_width, 0);
            line_chars.extend(word);
            line_width += word_w;
        } else {
            // 词本身超过可用宽度：字符断
            for (wc, ws) in word {
                let ww = wc.width().unwrap_or(0);
                if line_width + ww > max_width && line_width > prefix_width {
                    new_line(&mut line_chars, &mut line_width, 0);
                }
                line_chars.push((wc, ws));
                line_width += ww;
            }
        }
    }

    new_line(&mut line_chars, &mut line_width, 0);
    out
}

/// 把 (char, style) 序列合并为连续相同样式的 spans。
fn collapse_to_spans(chars: Vec<(char, ratatui::style::Style)>) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut cur_style: Option<ratatui::style::Style> = None;
    for (ch, style) in chars {
        if cur_style != Some(style) {
            if !buf.is_empty() {
                spans.push(Span::styled(
                    std::mem::take(&mut buf),
                    cur_style.unwrap_or_default(),
                ));
            }
            cur_style = Some(style);
        }
        buf.push(ch);
    }
    if !buf.is_empty() {
        spans.push(Span::styled(buf, cur_style.unwrap_or_default()));
    }
    spans
}

/// 将纯文本按指定显示宽度断行为多行字符串（String 级入口，供 display 等使用）。
#[cfg(test)]
pub fn wrap_text_to_strings(text: &str, max_width: usize, mode: WrapMode) -> Vec<String> {
    let lines = wrap_spans_with_prefix(vec![Span::raw(text.to_string())], max_width, None, mode);
    lines.into_iter().map(|l| l.plain).collect()
}

fn push_span_text(
    current: &mut Vec<Span<'static>>,
    current_width: &mut usize,
    span: Span<'static>,
) {
    *current_width += span
        .content
        .chars()
        .filter_map(|ch| ch.width())
        .sum::<usize>();
    current.push(span);
}

fn flush_span(
    spans: &mut Vec<Span<'static>>,
    text: &mut String,
    style: &mut Option<ratatui::style::Style>,
) {
    if text.is_empty() {
        return;
    }
    spans.push(Span::styled(
        std::mem::take(text),
        style.unwrap_or_default(),
    ));
}

#[cfg(test)]
#[path = "wrap_tests.rs"]
mod tests;
