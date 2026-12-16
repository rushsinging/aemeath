//! Markdown 行内事件转换。源码范围仅用于文档分块，链接范围以显示文本的字符为单位。
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::tui::render::output::rendered::LinkSpan;
use crate::tui::render::theme;
use crate::tui::view_model::display_text::normalize_display_control_chars;
use crate::tui::view_model::link::parse_link;

mod table;
#[cfg(test)]
mod tests;

#[cfg(test)]
use table::render_table_block_with_rows;
pub(super) use table::{render_rows, table_rows};

pub(super) fn parser(text: &str) -> Parser<'_> {
    Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH)
}

#[derive(Default)]
pub(super) struct InlineLine {
    pub spans: Vec<Span<'static>>,
    pub links: Vec<LinkSpan>,
}

struct InlineWriter {
    style: Style,
    parents: Vec<Style>,
    // 不支持的显式目标也占据一层，避免标签内的文件或网址被误认成另一个链接。
    targets: Vec<Option<String>>,
    line: InlineLine,
    offset: usize,
    pending: String,
}

impl InlineWriter {
    fn new(style: Style) -> Self {
        Self {
            style,
            parents: Vec::new(),
            targets: Vec::new(),
            line: InlineLine::default(),
            offset: 0,
            pending: String::new(),
        }
    }

    fn push(&mut self, text: &str, style: Style, target: Option<&str>) {
        if text.is_empty() {
            return;
        }
        let text = normalize_display_control_chars(text);
        let start = self.offset;
        self.offset += text.chars().count();
        if let Some(url) = target {
            if let Some(last) = self
                .line
                .links
                .last_mut()
                .filter(|link| link.col_end == start && link.url == url)
            {
                last.col_end = self.offset;
            } else {
                self.line.links.push(LinkSpan {
                    col_start: start,
                    col_end: self.offset,
                    url: url.to_owned(),
                });
            }
        }
        self.line.spans.push(Span::styled(text, style));
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.pending);
        // 图片位于链接中时，整个标签仍属于外层目标。
        if let Some(target) = self.targets.first().cloned() {
            self.push(&text, self.style, target.as_deref());
            return;
        }
        // 只在普通文本中补充未加尖括号的裸 URI，转义和实体形成的相邻 Text 已拼合。
        let mut start = 0;
        let mut boundary = true;
        for (index, ch) in text.char_indices() {
            if index < start {
                continue;
            }
            if boundary && matches!(ch, 'h' | 'H' | 'f' | 'F') {
                let rest = text.get(index..).unwrap_or_default();
                let head = text.get(..index).unwrap_or_default().trim_end();
                let partial = head
                    .strip_suffix('<')
                    .unwrap_or(head)
                    .trim_end()
                    .ends_with("](");
                if let Some(url) = bare_url(rest).filter(|_| !partial) {
                    self.push(text.get(start..index).unwrap_or_default(), self.style, None);
                    self.push(url, link_style(self.style), Some(url));
                    start = index + url.len();
                    boundary = false;
                    continue;
                }
            }
            boundary = ch.is_whitespace() || matches!(ch, '：' | '（' | '(' | '<' | '「' | '《');
        }
        self.push(text.get(start..).unwrap_or_default(), self.style, None);
    }

    fn finish_line(&mut self) -> InlineLine {
        self.flush();
        self.offset = 0;
        std::mem::take(&mut self.line)
    }

    fn event(&mut self, event: Event<'_>) {
        if let Event::Text(text) = event {
            self.pending.push_str(&text);
            return;
        }
        self.flush();
        match event {
            Event::Start(tag) => {
                self.parents.push(self.style);
                self.style = match tag {
                    Tag::Strong => self.style.add_modifier(Modifier::BOLD),
                    Tag::Emphasis => self.style.add_modifier(Modifier::ITALIC),
                    Tag::Strikethrough => self.style.add_modifier(Modifier::CROSSED_OUT),
                    Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                        let target = parse_link(&dest_url).map(|_| dest_url.to_string());
                        let style = if target.is_some() {
                            link_style(self.style)
                        } else {
                            self.style
                        };
                        self.targets.push(target);
                        style
                    }
                    _ => self.style,
                };
            }
            Event::End(tag) => {
                if matches!(tag, TagEnd::Link | TagEnd::Image) {
                    self.targets.pop();
                }
                if let Some(parent) = self.parents.pop() {
                    self.style = parent;
                }
            }
            Event::Code(text) => {
                let target = self.targets.first().cloned().unwrap_or_else(|| {
                    let path_like =
                        !text.contains(' ') || std::path::Path::new(text.as_ref()).is_absolute();
                    (path_like && parse_link(&text).is_some()).then(|| text.to_string())
                });
                let style = if self.targets.is_empty() {
                    self.style.fg(theme::CODE)
                } else {
                    self.style
                };
                self.push(&text, style, target.as_deref());
            }
            Event::InlineHtml(raw) | Event::Html(raw) => self.push(&raw, self.style, None),
            _ => {}
        }
    }
}

fn link_style(style: Style) -> Style {
    style.fg(theme::LINK).add_modifier(Modifier::UNDERLINED)
}

fn bare_url(text: &str) -> Option<&str> {
    if !["http:/", "https:/", "file:/"].iter().any(|prefix| {
        text.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    }) {
        return None;
    }
    let url = text
        .split(|ch: char| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '`' | '('
                        | ')'
                        | '（'
                        | '）'
                        | '<'
                        | '>'
                        | '"'
                        | '\''
                        | '「'
                        | '」'
                        | '《'
                        | '》'
                        | '，'
                        | '。'
                        | '、'
                        | '；'
                )
        })
        .next()?;
    parse_link(url)?;
    Some(url)
}

pub(super) fn inline_lines<'a>(
    events: impl IntoIterator<Item = Event<'a>>,
    style: Style,
) -> Vec<InlineLine> {
    let mut writer = InlineWriter::new(style);
    let mut lines = Vec::new();
    for event in events {
        if matches!(event, Event::SoftBreak | Event::HardBreak) {
            lines.push(writer.finish_line());
        } else {
            writer.event(event);
        }
    }
    lines.push(writer.finish_line());
    lines
}

#[cfg(test)]
fn inline_markdown_spans_with_links(
    text: &str,
    style: Style,
) -> (Vec<Span<'static>>, Vec<LinkSpan>) {
    let line = inline_lines(parser(text), style).pop().unwrap_or_default();
    (line.spans, line.links)
}

#[cfg(test)]
use ratatui::text::Line;

#[cfg(test)]
fn inline_markdown_lines(text: &str, style: Style, width: usize) -> Vec<Line<'static>> {
    use super::primitives::wrap::{wrap_spans_with_prefix, WrapMode};
    wrap_spans_with_prefix(
        inline_markdown_spans(text, style),
        width,
        None,
        WrapMode::Word,
    )
    .into_iter()
    .map(|line| Line::from(line.spans))
    .collect()
}

#[cfg(test)]
fn inline_markdown_spans(text: &str, style: Style) -> Vec<Span<'static>> {
    inline_markdown_spans_with_links(text, style).0
}
