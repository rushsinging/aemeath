use super::*;
use ratatui::style::{Modifier, Style};

#[test]
fn test_markdown_bold_sets_modifier_and_plain_strips_markers() {
    let lines = markdown("a **b** c", Style::default(), 80);

    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].plain, "a b c");
    assert!(lines[0].spans.iter().any(
        |span| span.content.as_ref() == "b" && span.style.add_modifier.contains(Modifier::BOLD)
    ));
}

#[test]
fn test_markdown_wraps_by_width() {
    let lines = markdown("aaaa bbbb", Style::default(), 4);

    assert!(lines.len() >= 2, "超宽应换行");
}

#[test]
fn test_markdown_plain_invariant_matches_spans_visible_text() {
    let lines = markdown("`code` and *em*", Style::default(), 80);

    for line in &lines {
        let visible = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(!line.plain.contains('`'));
        assert!(!visible.is_empty() || line.plain.is_empty());
    }
}

#[test]
fn test_markdown_blockquote_renders_bar_and_dim() {
    let lines = markdown("> hello", Style::default(), 80);

    assert_eq!(lines.len(), 1);
    assert!(lines[0].plain.starts_with("│ "), "应以竖线开头");
    assert!(lines[0].plain.ends_with("hello"));
    // 首个 span 是弱化色竖线。
    assert_eq!(lines[0].spans[0].style.fg, Some(theme::TEXT_DIM));
}

#[test]
fn test_markdown_blockquote_nested_two_bars() {
    let lines = markdown("> > deep", Style::default(), 80);

    assert!(lines[0].plain.starts_with("│ │ "), "两层引用两根竖线");
    assert!(lines[0].plain.ends_with("deep"));
}

#[test]
fn test_markdown_blockquote_keeps_inline_bold() {
    let lines = markdown("> see **this**", Style::default(), 80);

    assert!(lines[0].plain.contains("see this"));
    assert!(lines[0]
        .spans
        .iter()
        .any(|s| s.content.as_ref() == "this" && s.style.add_modifier.contains(Modifier::BOLD)));
}

#[test]
fn test_markdown_unordered_list_renders_bullet() {
    let lines = markdown("- item", Style::default(), 80);

    assert!(lines[0].plain.starts_with("• "), "无序项应渲染圆点");
    assert!(lines[0].plain.ends_with("item"));
    assert_eq!(lines[0].spans[0].style.fg, Some(theme::ACCENT));
}

#[test]
fn test_markdown_nested_list_preserves_indent() {
    let lines = markdown("  - nested", Style::default(), 80);

    assert!(
        lines[0].plain.starts_with("  • "),
        "嵌套项应保留缩进再加圆点, got: {:?}",
        lines[0].plain
    );
}

#[test]
fn test_markdown_ordered_list_keeps_number() {
    let lines = markdown("1. first", Style::default(), 80);

    assert!(
        lines[0].plain.starts_with("1. "),
        "有序项保留序号, got: {:?}",
        lines[0].plain
    );
    assert!(lines[0].plain.ends_with("first"));
}

#[test]
fn ordered_items_preserve_explicit_numbers_and_nested_indent() {
    let lines = markdown("3. 三\n7. 七\n   - 子项", Style::default(), 80);
    assert_eq!(
        lines
            .iter()
            .map(|line| line.plain.as_str())
            .collect::<Vec<_>>(),
        ["3. 三", "7. 七", "   • 子项"]
    );
}

#[test]
fn test_markdown_list_item_keeps_inline_code() {
    let lines = markdown("- use `cargo`", Style::default(), 80);

    assert!(lines[0].plain.contains("use cargo"));
    assert!(lines[0]
        .spans
        .iter()
        .any(|s| s.content.as_ref() == "cargo" && s.style.fg == Some(theme::CODE)));
}

#[test]
fn test_markdown_dash_without_space_is_not_list() {
    // 边界：`-` 后无空格不算列表标记，原样走 inline。
    let lines = markdown("-notalist", Style::default(), 80);

    assert!(!lines[0].plain.starts_with("• "));
    assert!(lines[0].plain.contains("-notalist"));
}

#[test]
fn markdown_link_survives_render_pipeline() {
    let lines = markdown(
        "see [example](https://example.com) here",
        Style::default(),
        80,
    );
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert!(
        line.links.iter().any(|ls| ls.url == "https://example.com"),
        "links should survive markdown() render: got {:?}",
        line.links
    );
}

#[test]
fn markdown_link_survives_gutter() {
    use crate::tui::render::output::gutter::apply_gutter;
    use crate::tui::view_model::output::{OutputBlockKind, TextBlockView};
    use crate::tui::view_model::style::SemanticStyle;

    let lines = markdown(
        "see [example](https://example.com) here",
        Style::default(),
        80,
    );
    let view = TextBlockView {
        key: "t".into(),
        text: "".into(),
        style: SemanticStyle::Normal,
    };
    let gutted = apply_gutter(&OutputBlockKind::AssistantMessage(view), 0, lines);
    assert!(
        gutted[0]
            .links
            .iter()
            .any(|ls| ls.url == "https://example.com"),
        "links should survive gutter: got {:?}",
        gutted[0].links
    );
}

/// 该行内指定 URL 的 link 区间按 plain 字符切出的可见文字。
fn link_covered_text(line: &RenderedLine, url: &str) -> String {
    line.links
        .iter()
        .filter(|link| link.url == url)
        .map(|link| {
            line.plain
                .chars()
                .skip(link.col_start)
                .take(link.col_end.saturating_sub(link.col_start))
                .collect::<String>()
        })
        .collect()
}

/// 所有行内指定 URL 的 link 区间按 plain 字符切出的可见文字（跨行拼接）。
fn all_link_covered_text(lines: &[RenderedLine], url: &str) -> String {
    lines
        .iter()
        .map(|line| link_covered_text(line, url))
        .collect()
}

#[test]
fn link_after_dropped_space_starts_at_first_visible_character() {
    let url = "https://example.org/";
    for gap in [" ", "  ", "\t"] {
        let lines = markdown(&format!("abcd{gap}[xy]({url})!"), Style::default(), 4);
        assert_eq!(all_link_covered_text(&lines, url), "xy", "gap={gap:?}");
    }
}

/// 块级前缀（引用竖线 / 列表 marker）进入 plain 后，link 偏移必须跟随平移，
/// 否则 Cmd+Click 会命中前缀或错位的文字。
#[test]
fn markdown_blockquote_link_span_tracks_bar_prefix() {
    let lines = markdown(
        "> 引用 [中文](https://example.org/path)",
        Style::default(),
        80,
    );

    assert_eq!(lines.len(), 1);
    assert_eq!(
        link_covered_text(&lines[0], "https://example.org/path"),
        "中文",
        "引用行 link 偏移应覆盖标签本身, plain={:?}, links={:?}",
        lines[0].plain,
        lines[0].links
    );
}

#[test]
fn markdown_list_item_link_span_tracks_marker_prefix() {
    let lines = markdown(
        "- 列表 [中文](https://example.org/path)",
        Style::default(),
        80,
    );

    assert_eq!(lines.len(), 1);
    assert_eq!(
        link_covered_text(&lines[0], "https://example.org/path"),
        "中文",
        "列表行 link 偏移应覆盖标签本身, plain={:?}, links={:?}",
        lines[0].plain,
        lines[0].links
    );
}

/// 链接标签被软折行拆开时，各物理行的 link 区间应恰好覆盖本行片段，拼起来等于完整标签。
#[test]
fn markdown_link_span_splits_across_wrapped_lines() {
    let lines = markdown(
        "- [中文链接标签](https://example.org/path)",
        Style::default(),
        8,
    );

    assert!(lines.len() >= 2, "标签应按宽度折行, got {lines:?}");
    assert_eq!(
        all_link_covered_text(&lines, "https://example.org/path"),
        "中文链接标签",
        "跨行 link 片段拼接后应等于完整标签, lines={lines:?}"
    );
}

#[test]
fn test_markdown_multiline_mixed_blocks() {
    // 多行混合：引用 + 列表 + 普通行各成独立渲染行。
    let lines = markdown("> quote\n- item\nplain", Style::default(), 80);

    assert_eq!(lines.len(), 3);
    assert!(lines[0].plain.starts_with("│ "));
    assert!(lines[1].plain.starts_with("• "));
    assert_eq!(lines[2].plain, "plain");
}
