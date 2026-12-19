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
fn document_events_resolve_headings_containers_and_shared_targets() {
    let lines = render("### 验证结果 ###\n\n> - **[查看][dest]**\n\n小结\n===\n\n[dest]: https://example.org/change", MarkdownSpacingPolicy::compact());
    let text: Vec<_> = lines.iter().map(|line| line.plain.as_str()).collect();
    assert_eq!(text, ["验证结果", "│ • 查看", "小结"]);
    assert!(lines[0].spans[0]
        .style
        .add_modifier
        .contains(ratatui::style::Modifier::BOLD));
    assert_eq!(lines[1].links[0].url, "https://example.org/change");
    assert_eq!(lines[1].links[0].col_start, 4);
}

#[test]
fn document_events_keep_escaped_pipes_and_reference_links_inside_cells() {
    let lines = render(
        "名称 | 地址\n--- | ---\n甲\\|乙 | **[入口][dest]**\n\n[dest]: https://example.org/table",
        MarkdownSpacingPolicy::default(),
    );
    assert_eq!(lines.len(), 3);
    let row = &lines[2];
    assert!(row.plain.contains("甲|乙"));
    assert_eq!(row.table_row.as_ref().unwrap().cells.len(), 2);
    let link = &row.links[0];
    assert_eq!(link.url, "https://example.org/table");
    assert_eq!(
        row.plain
            .chars()
            .skip(link.col_start)
            .take(link.col_end - link.col_start)
            .collect::<String>(),
        "入口"
    );
}

#[test]
fn code_events_keep_indentation_and_literal_content_out_of_link_detection() {
    let lines = render(
        "    **[原文](https://example.org)**\n    next\n\n~~~rust extra\nlet x = 1;\n~~~\n\n---",
        MarkdownSpacingPolicy::compact(),
    );
    let plain: Vec<_> = lines.iter().map(|line| line.plain.as_str()).collect();
    assert_eq!(
        plain,
        [
            "**[原文](https://example.org)**",
            "next",
            "~~~rust extra",
            "let x = 1;",
            "~~~",
            "---"
        ]
    );
    assert!(lines.iter().all(|line| line.links.is_empty()));
}

#[test]
fn html_blocks_are_literal_physical_lines_and_do_not_swallow_the_next_paragraph() {
    let lines = render(
        "<div>\n**literal**\n</div>\n\n**正文**",
        MarkdownSpacingPolicy::default(),
    );
    assert_eq!(
        lines
            .iter()
            .map(|line| line.plain.as_str())
            .collect::<Vec<_>>(),
        ["<div>", "**literal**", "</div>", "", "正文"]
    );
}

#[test]
fn inline_events_keep_styles_across_hard_and_soft_breaks() {
    let lines = render(
        "**[第一\n第二](https://example.org)  \n结束**",
        MarkdownSpacingPolicy::default(),
    );
    assert_eq!(
        lines
            .iter()
            .map(|line| line.plain.as_str())
            .collect::<Vec<_>>(),
        ["第一", "第二", "结束"]
    );
    assert!(lines.iter().all(|line| line.spans[0]
        .style
        .add_modifier
        .contains(ratatui::style::Modifier::BOLD)));
    assert!(lines
        .iter()
        .take(2)
        .all(|line| line.links[0].col_start == 0 && line.links[0].col_end == 2));
    assert!(lines[2].links.is_empty());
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
fn mermaid_preserves_element_colors_with_duplicate_labels() {
    use crate::tui::render::output::mermaid::MermaidLayouts;
    use ratatui::style::Color::Rgb;
    let layouts = std::cell::RefCell::new(MermaidLayouts::default());
    let mut ctx = RenderCtx::for_width(80);
    ctx.diagrams = Some(&layouts);
    let source = "```mermaid\nflowchart LR\nA[包]:::old --> B[包]\nclassDef old fill:#116633,stroke:#22cc44,color:#ffffff\nstyle B fill:#2255aa,color:#ffeecc\nlinkStyle 0 stroke:#ff9900\n```";
    let draw = || render_fenced_markdown(source, Style::default(), "colors", &ctx);
    draw();
    let diagram = layouts.borrow().next_job().unwrap().render().unwrap();
    layouts.borrow_mut().finish(Ok(diagram));
    let lines = draw();
    let spans = || lines.iter().flat_map(|line| &line.spans);
    for (bg, fg) in [
        (Rgb(17, 102, 51), Rgb(255, 255, 255)),
        (Rgb(34, 85, 170), Rgb(255, 238, 204)),
    ] {
        assert!(
            spans().any(|s| s.content.contains('包')
                && s.style.bg == Some(bg)
                && s.style.fg == Some(fg)),
            "{:?}",
            spans().collect::<Vec<_>>()
        );
    }
    for color in [Rgb(34, 204, 68), Rgb(255, 153, 0)] {
        assert!(
            spans().any(|s| s.content.contains('─') && s.style.fg == Some(color)),
            "{color:?}"
        );
    }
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
                lines: vec!["┌─┐".into()],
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
