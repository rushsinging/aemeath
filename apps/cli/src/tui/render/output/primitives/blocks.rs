//! 一次解析整条消息。保留块内事件，跨段定义的链接也由同一个解析器解析。
use pulldown_cmark::{CodeBlockKind, Event, Tag, TagEnd};

use super::constants::{BULLET, QUOTE_BAR};
use crate::tui::render::output::markdown::parser;
use crate::tui::render::output::spacing::MarkdownElement;

pub(super) struct MarkdownBlock<'a> {
    pub kind: MarkdownElement,
    pub source_gap_before: bool,
    pub prefix: String,
    pub continuation: String,
    pub source: &'a str,
    pub events: Vec<Event<'a>>,
    pub fence_language: Option<String>,
    pub fence_closed: bool,
    pub fenced: bool,
}

pub(super) fn is_mermaid(language: Option<&str>) -> bool {
    language.is_some_and(|name| name.eq_ignore_ascii_case("mermaid"))
}

#[derive(Default)]
struct Containers {
    // 前缀只来自已识别的容器。列表首行显示标记，后续块和折行只显示缩进。
    levels: Vec<(String, String)>,
    lists: Vec<Option<u64>>,
}

impl Containers {
    fn item(&mut self, source: &str) {
        use crate::tui::text::split_at_ascii;
        // Item 已由解析器确认，保留模型给出的原序号（可能跳号或含前导零）。
        let (indent, rest) = split_at_ascii(source, |ch| ch == ' ');
        let marker = if matches!(self.lists.last(), Some(Some(_))) {
            let (digits, _) = split_at_ascii(rest, |ch| ch.is_ascii_digit());
            format!("{digits}. ")
        } else {
            BULLET.to_owned()
        };
        self.levels.push((
            format!("{indent}{marker}"),
            " ".repeat(indent.len() + marker.chars().count()),
        ));
    }

    fn prefixes(&mut self) -> (String, String) {
        let mut first = String::new();
        let mut rest = String::new();
        for (marker, pad) in &mut self.levels {
            first.push_str(marker);
            rest.push_str(pad);
            if marker != pad {
                marker.clone_from(pad);
            }
        }
        (first, rest)
    }
}

pub(super) fn parse_blocks(text: &str) -> Vec<MarkdownBlock<'_>> {
    let mut input = parser(text).into_offset_iter().peekable();
    let mut blocks = Vec::new();
    let mut containers = Containers::default();
    let mut previous_end = None;
    while let Some((event, range)) = input.next() {
        let source = text.get(range.clone()).unwrap_or_default();
        let mut fenced = false;
        let mut fence_language = None;
        let mut events = Vec::new();
        let mut end = range.end;
        let mut content_end = range.start;
        let kind = match event {
            Event::Start(Tag::List(start)) => {
                containers.lists.push(start);
                continue;
            }
            Event::End(TagEnd::List(_)) => {
                containers.lists.pop();
                continue;
            }
            Event::Start(Tag::Item) => {
                containers.item(source);
                continue;
            }
            Event::Start(Tag::BlockQuote(_)) => {
                containers.levels.push((QUOTE_BAR.into(), QUOTE_BAR.into()));
                continue;
            }
            Event::End(TagEnd::BlockQuote(_) | TagEnd::Item) => {
                containers.levels.pop();
                continue;
            }
            Event::Start(
                tag @ (Tag::Paragraph
                | Tag::Heading { .. }
                | Tag::CodeBlock(_)
                | Tag::Table(_)
                | Tag::HtmlBlock),
            ) => {
                let closing = tag.to_end();
                for (child, span) in input.by_ref() {
                    if child == Event::End(closing) {
                        break;
                    }
                    content_end = span.end;
                    events.push(child);
                }
                match tag {
                    Tag::Heading { .. } => MarkdownElement::Heading,
                    Tag::HtmlBlock => {
                        // HTML 仅作原文显示。每个物理行独立折行，换行符不放入 Ratatui 单元格。
                        let raw: String = events
                            .iter()
                            .filter_map(|event| match event {
                                Event::Html(raw) => Some(raw.as_ref()),
                                _ => None,
                            })
                            .collect();
                        events.clear();
                        for (index, line) in raw.lines().enumerate() {
                            if index != 0 {
                                events.push(Event::SoftBreak);
                            }
                            events.push(Event::Html(line.to_owned().into()));
                        }
                        MarkdownElement::Paragraph
                    }
                    Tag::Table(_) => MarkdownElement::Table,
                    Tag::CodeBlock(code) => {
                        if let CodeBlockKind::Fenced(info) = code {
                            fenced = true;
                            fence_language = info.split_whitespace().next().map(str::to_owned);
                        }
                        MarkdownElement::CodeBlock
                    }
                    _ => MarkdownElement::Paragraph,
                }
            }
            Event::Rule => {
                events.push(Event::Text(source.trim_end().into()));
                MarkdownElement::Paragraph
            }
            // 紧凑列表项没有 Paragraph 包装，保留整段行内事件，遇到子容器再分块。
            _ => {
                events.push(event);
                while let Some((child, span)) = input.next_if(|(next, _)| {
                    !matches!(
                        next,
                        Event::End(TagEnd::Item)
                            | Event::Rule
                            | Event::Start(
                                Tag::List(_)
                                    | Tag::BlockQuote(_)
                                    | Tag::CodeBlock(_)
                                    | Tag::Table(_)
                                    | Tag::Heading { .. }
                                    | Tag::HtmlBlock
                                    | Tag::Paragraph
                            )
                    )
                }) {
                    end = span.end;
                    events.push(child);
                }
                MarkdownElement::Paragraph
            }
        };
        let (prefix, continuation) = containers.prefixes();
        let kind = match kind {
            MarkdownElement::Paragraph if !containers.lists.is_empty() => MarkdownElement::List,
            MarkdownElement::Paragraph if !prefix.is_empty() => MarkdownElement::Blockquote,
            other => other,
        };
        let source = text.get(range.start..end).unwrap_or_default();
        // EOF 也会产生 End(CodeBlock)。真正的闭合符必须在最后一个代码事件之外，
        // 因而缩进过深、过短、异种围栏或含尾注的源码行都不能触发布局。
        let fence_closed = fenced
            && source.contains('\n')
            && text.get(content_end..end).is_some_and(|tail| {
                let marker = source.chars().next().unwrap_or_default();
                tail.trim_end().ends_with(marker)
                    && (content_end > range.start || tail.lines().count() > 1)
            });
        let source_gap_before = previous_end
            .and_then(|start| text.get(start..range.start))
            .is_some_and(|gap| gap.bytes().filter(|byte| *byte == b'\n').nth(1).is_some());
        previous_end = Some(range.start + source.trim_end().len());
        blocks.push(MarkdownBlock {
            kind,
            prefix,
            continuation,
            source,
            source_gap_before,
            events,
            fence_language,
            fence_closed,
            fenced,
        });
    }
    blocks
}

#[cfg(test)]
#[path = "blocks_tests.rs"]
mod tests;
