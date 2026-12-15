//! fenced markdown block orchestration.

use crate::tui::render::output::primitives::{
    blocks::{is_mermaid, parse_blocks, MarkdownBlock},
    markdown::markdown,
    table::table,
    unified_diff::render_unified_diff,
    wrap::wrap_spans_to_rendered_lines,
};
use crate::tui::render::output::rendered::{RenderCtx, RenderedLine};
use crate::tui::render::output::spacing::MarkdownElement;
#[cfg(test)]
use crate::tui::render::output::spacing::MarkdownSpacingPolicy;
use crate::tui::render::{syntax, theme};
use ratatui::style::Style;
use ratatui::text::Span;

pub fn render_fenced_markdown(
    text: &str,
    base_style: Style,
    block_id: &str,
    ctx: &RenderCtx,
) -> Vec<RenderedLine> {
    let policy = &ctx.markdown_spacing;
    let blocks = parse_blocks(text);
    let mut output = Vec::new();

    // 同一消息可含多个表格：序号只在本块内递增，供选区按表格实例分组。
    let mut table_index = 0usize;
    // 每块最多提交一队图表。避免一条长消息的图表互相逐出，完成后又无限排队。
    let mut diagram_slots = crate::tui::render::output::constants::MERMAID_QUEUE_CAPACITY;
    let mut ctx = *ctx;
    for (index, block) in blocks.iter().enumerate() {
        let gap = if index == 0 {
            policy.leading_gap(block.kind)
        } else {
            policy.boundary_gap(blocks[index - 1].kind, block.kind, block.source_gap_before)
        };
        output.extend(std::iter::repeat_with(RenderedLine::default).take(gap as usize));
        output.extend(render_block(block, base_style, block_id, &ctx, table_index));
        if is_mermaid(block.fence_language.as_deref()) && diagram_slots > 0 {
            diagram_slots -= 1;
            if diagram_slots == 0 {
                ctx.diagrams = None;
            }
        }
        if matches!(block.kind, MarkdownElement::Table) {
            table_index += 1;
        }
    }

    if let Some(last) = blocks.last() {
        output.extend(
            std::iter::repeat_with(RenderedLine::default)
                .take(policy.trailing_gap(last.kind) as usize),
        );
    }
    output
}

fn render_block(
    block: &MarkdownBlock<'_>,
    base_style: Style,
    block_id: &str,
    ctx: &RenderCtx,
    table_index: usize,
) -> Vec<RenderedLine> {
    let width = ctx.text_width;
    match block.kind {
        MarkdownElement::Table
            if width >= crate::tui::render::output::constants::NARROW_DISABLE_TABLE_THRESHOLD =>
        {
            table(&block.lines, base_style, width, table_index)
        }
        MarkdownElement::CodeBlock => render_code_block(block, base_style, block_id, ctx),
        _ => markdown(&block.lines.join("\n"), base_style, width),
    }
}

fn render_code_block(
    block: &MarkdownBlock<'_>,
    base_style: Style,
    block_id: &str,
    ctx: &RenderCtx,
) -> Vec<RenderedLine> {
    let width = ctx.text_width;
    let language = block.fence_language.as_deref();
    let hide_markers = language == Some("text");
    let has_closing = block.fence_closed;
    let content_end = block.lines.len().saturating_sub(usize::from(has_closing));
    let content = &block.lines[1.min(block.lines.len())..content_end];
    let mut output = Vec::new();
    let mermaid = is_mermaid(language);
    if has_closing && mermaid {
        if let Some(lookup) = ctx
            .diagrams
            .map(|layouts| layouts.borrow_mut().lookup(block_id, content, width))
        {
            match lookup {
                crate::tui::render::output::mermaid::MermaidLookup::Ready(diagram) => {
                    let mut hints = if let Some(direction) = diagram.adapted_direction {
                        vec![
                            format!("Mermaid · {direction} 适配 · Ctrl+O 源码"),
                            format!("Mermaid · {direction} 适配 · Ctrl+O"),
                            "Ctrl+O".to_string(),
                        ]
                    } else {
                        vec!["Mermaid · Ctrl+O 源码".to_string(), "Ctrl+O".to_string()]
                    };
                    hints.retain(|text| {
                        crate::tui::render::display::safe_text::str_display_width(text)
                            <= usize::from(width)
                    });
                    if let Some(hint) = hints.into_iter().next() {
                        output.push(
                            RenderedLine::new(vec![Span::styled(
                                hint,
                                Style::default().fg(theme::TEXT_DIM),
                            )])
                            .with_diagram_display(
                                crate::tui::render::output::rendered::DiagramDisplay::Hint {
                                    width: diagram.width,
                                    adapted_direction: diagram.adapted_direction,
                                },
                            ),
                        )
                    }
                    // 图中空格和连线共同决定坐标，不再逐行解析 Markdown 或自动折行。
                    output.extend(diagram.diagram.lines().map(|line| {
                        RenderedLine::new(vec![Span::styled(line.to_owned(), base_style)])
                            .with_diagram_display(
                                crate::tui::render::output::rendered::DiagramDisplay::Graph {
                                    width: diagram.width,
                                },
                            )
                    }));
                    return output;
                }
                crate::tui::render::output::mermaid::MermaidLookup::Failed(failure) => {
                    output.push(RenderedLine::new(vec![Span::styled(
                        format!("Mermaid: {}", failure.message()),
                        Style::default().fg(theme::WARNING),
                    )]));
                }
                crate::tui::render::output::mermaid::MermaidLookup::Pending => {}
            }
        }
    }

    if !hide_markers {
        if let Some(opening) = block.lines.first() {
            output.push(RenderedLine::new(vec![Span::styled(
                (*opening).to_string(),
                Style::default().fg(theme::TEXT_DIM),
            )]));
        }
    }

    for line in content {
        if hide_markers {
            output.extend(markdown(line, base_style, width));
        } else if language == Some("diff") {
            output.extend(render_unified_diff(line, None, width));
        } else {
            let syntax_ref = language.and_then(syntax::language_by_fence_info);
            let spans = match syntax::highlight_line(line, syntax_ref.as_ref()) {
                Some(parts) => crate::tui::render::output::primitives::spanparts_to_spans(&parts),
                None => vec![Span::styled(
                    (*line).to_string(),
                    Style::default().fg(theme::CODE),
                )],
            };
            let mut wrapped = wrap_spans_to_rendered_lines(spans, usize::from(width));
            if mermaid {
                for continuation in wrapped.iter_mut().skip(1) {
                    continuation.source_continuation = true;
                }
            }
            output.extend(wrapped);
        }
    }

    if !hide_markers && has_closing {
        output.push(RenderedLine::new(vec![Span::styled(
            block.lines.last().unwrap().to_string(),
            Style::default().fg(theme::TEXT_DIM),
        )]));
    }
    output
}

#[cfg(test)]
#[path = "fenced_tests.rs"]
mod tests;
