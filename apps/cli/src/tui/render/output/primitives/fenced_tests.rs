use super::*;
use crate::tui::render::output::spacing::{
    ElementSpacing, MarkdownSpacingMode, MarkdownSpacingOverrides,
};

fn render(text: &str, policy: MarkdownSpacingPolicy) -> Vec<RenderedLine> {
    let mut ctx = RenderCtx::for_width(80);
    ctx.markdown_spacing = policy;
    render_fenced_markdown(text, Style::default().fg(theme::TEXT), "test", &ctx)
}

#[test]
fn normal_preserves_single_source_gap_and_compact_removes_it() {
    let normal = render("one\n\n\ntwo", MarkdownSpacingPolicy::default());
    let compact = render("one\n\n\ntwo", MarkdownSpacingPolicy::compact());

    assert_eq!(
        normal.iter().filter(|line| line.plain.is_empty()).count(),
        1
    );
    assert_eq!(
        compact.iter().filter(|line| line.plain.is_empty()).count(),
        0
    );
}

#[test]
fn overrides_take_precedence_and_adjacent_edges_use_max() {
    let policy = MarkdownSpacingPolicy::new_for_test(
        MarkdownSpacingMode::Compact,
        MarkdownSpacingOverrides {
            heading: Some(ElementSpacing {
                before: Some(1),
                after: Some(2),
            }),
            paragraph: Some(ElementSpacing {
                before: Some(1),
                after: Some(0),
            }),
            ..Default::default()
        },
    );
    let lines = render("# title\nparagraph", policy);

    assert!(lines[0].plain.is_empty());
    assert_eq!(
        lines.iter().filter(|line| line.plain.is_empty()).count(),
        3,
        "leading 1 + max(heading.after=2, paragraph.before=1)"
    );
}

#[test]
fn fence_internal_blank_lines_survive_compact_and_style_does_not_leak() {
    let lines = render(
        "before\n\n```\ncode\n\nmore\n```\n\nafter",
        MarkdownSpacingPolicy::compact(),
    );

    assert_eq!(lines.iter().filter(|line| line.plain.is_empty()).count(), 1);
    let after = lines.last().unwrap();
    assert_eq!(after.plain, "after");
    assert_ne!(after.spans[0].style.fg, Some(theme::CODE));
}

#[test]
fn mermaid_only_schedules_a_matching_closer_and_reuses_layout_across_stream_suffixes() {
    use crate::tui::render::output::mermaid::MermaidLayouts;
    let layouts = std::cell::RefCell::new(MermaidLayouts::default());
    let mut ctx = RenderCtx::for_width(80);
    ctx.diagrams = Some(&layouts);
    let draw = |text: &str| render_fenced_markdown(text, Style::default(), "stream", &ctx);
    for source in [
        "```rust\ngraph LR\nA --> B\n```",
        "```mermaid\ngraph LR\nA --> B\n```rust",
        "````mermaid\ngraph LR\nA --> B\n```",
    ] {
        assert!(draw(source).iter().any(|line| line.plain == "graph LR"));
        assert!(layouts.borrow().next_job().is_none(), "{source}");
    }
    let fenced = "````MeRmAiD\ngraph LR\nA --> B\n````";
    draw(fenced);
    let diagram = layouts.borrow().next_job().unwrap().render().unwrap();
    layouts.borrow_mut().finish(Ok(diagram));
    for suffix in ["tail", "tail extended"] {
        let lines = draw(&format!("{fenced}\n{suffix}"));
        assert!(lines.iter().any(|line| line.plain.contains("Ctrl+O")));
        assert!(lines.iter().any(|line| line.plain == suffix));
        assert!(layouts.borrow().next_job().is_none());
    }
}

#[test]
fn mermaid_excess_diagrams_in_one_message_settle_without_an_eviction_loop() {
    use crate::tui::render::output::constants::MERMAID_CACHE_CAPACITY;
    use crate::tui::render::output::mermaid::MermaidLayouts;
    let layouts = std::cell::RefCell::new(MermaidLayouts::default());
    let mut ctx = RenderCtx::for_width(80);
    ctx.diagrams = Some(&layouts);
    let text = (0..=MERMAID_CACHE_CAPACITY)
        .map(|n| format!("```mermaid\ngraph LR\nA --> B{n}\n```\n"))
        .collect::<String>();
    for _ in 0..=MERMAID_CACHE_CAPACITY {
        let lines = render_fenced_markdown(&text, Style::default(), "many", &ctx);
        if layouts.borrow().next_job().is_none() {
            assert!(lines.iter().any(|line| line.plain == "graph LR"));
            assert!(lines.iter().any(|line| line.plain == "┌─┐"));
            return;
        }
        layouts
            .borrow_mut()
            .finish(Ok(crate::tui::render::output::mermaid::MermaidOutput {
                diagram: "┌─┐".into(),
                width: 3,
                adapted_direction: None,
            }));
    }
    panic!("超额图表必须保留源码，不能因逐出布局而无限重新排队");
}

#[test]
fn narrow_table_falls_back_without_dropping_separator_or_rows() {
    let lines = render_fenced_markdown(
        "| a | b |\n|---|---|\n| 1 | 2 |",
        Style::default().fg(theme::TEXT),
        "test",
        &RenderCtx::for_width(20),
    );
    let plains = lines
        .iter()
        .map(|line| line.plain.as_str())
        .collect::<Vec<_>>();

    assert_eq!(plains, vec!["| a | b |", "|---|---|", "| 1 | 2 |"]);
}

#[test]
fn table_and_diff_fence_keep_existing_rendering() {
    let table_lines = render(
        "| a | b |\n|---|---|\n| 1 | 2 |",
        MarkdownSpacingPolicy::default(),
    );
    assert!(table_lines.iter().any(|line| line.plain.contains('│')));

    let diff_lines = render(
        "```diff\n@@ -1 +1 @@\n-old\n+new\n```",
        MarkdownSpacingPolicy::default(),
    );
    assert!(diff_lines.iter().any(|line| {
        line.spans
            .iter()
            .any(|span| span.style.fg == Some(theme::DIFF_ADD_FG))
    }));
}

#[test]
fn text_fence_hides_markers_and_renders_markdown() {
    let lines = render(
        "```text\n**bold**\n- item\n```",
        MarkdownSpacingPolicy::default(),
    );
    let plains = lines
        .iter()
        .map(|line| line.plain.as_str())
        .collect::<Vec<_>>();

    assert_eq!(plains, vec!["bold", "• item"]);
}
