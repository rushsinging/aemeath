use super::*;

fn base() -> Style {
    Style::default()
}

#[test]
fn plain_text() {
    let spans = inline_markdown_spans("hello world", base());
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content, "hello world");
}

#[test]
fn bold_text() {
    let spans = inline_markdown_spans("**bold**", base());
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content, "bold");
    assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn italic_text() {
    let spans = inline_markdown_spans("*italic*", base());
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content, "italic");
}

#[test]
fn inline_code() {
    let spans = inline_markdown_spans("use `HashMap` here", base());
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].content, "use ");
    assert_eq!(spans[1].content, "HashMap");
    assert_eq!(spans[1].style.fg, Some(theme::CODE));
    assert_eq!(spans[1].style.bg, None);
    assert_eq!(spans[2].content, " here");
}

#[test]
fn mixed_formatting() {
    let spans = inline_markdown_spans("**bold** and *italic*", base());
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].content, "bold");
    assert_eq!(spans[1].content, " and ");
    assert_eq!(spans[2].content, "italic");
}

#[test]
fn strikethrough() {
    let spans = inline_markdown_spans("~~deleted~~", base());
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content, "deleted");
}

#[test]
fn unclosed_marker_outputs_literal() {
    let spans = inline_markdown_spans("**unclosed", base());
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content, "**unclosed");
}

#[test]
fn link() {
    let spans = inline_markdown_spans("click [here](https://example.com) now", base());
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].content, "click ");
    assert_eq!(spans[1].content, "here");
    assert_eq!(spans[2].content, " now");
}

#[test]
fn nested_links_preserve_visible_ranges_and_outer_styles() {
    let (spans, links) = inline_markdown_spans_with_links(
        "完成，**[查看变更](https://example.org/change) 已通过。**",
        base(),
    );
    let plain: String = spans.iter().map(|span| span.content.as_ref()).collect();
    assert_eq!(plain, "完成，查看变更 已通过。");
    assert_eq!(links.len(), 1);
    assert_eq!((links[0].col_start, links[0].col_end), (3, 7));
    assert_eq!(links[0].url, "https://example.org/change");
    assert!(spans[1]
        .style
        .add_modifier
        .contains(Modifier::BOLD | Modifier::UNDERLINED));
    assert!(spans[2].style.add_modifier.contains(Modifier::BOLD));
    assert_eq!(spans[2].style.fg, base().fg);
}

#[test]
fn nested_label_keeps_one_target_across_styles_and_code() {
    let (spans, links) = inline_markdown_spans_with_links(
        r"\*x\* [**粗** *斜* `src/x.rs` ~~旧~~](https://example.org/a(b)?x=1&amp;y=2) 后",
        base(),
    );
    let plain: String = spans.iter().map(|span| span.content.as_ref()).collect();
    assert_eq!(plain, "*x* 粗 斜 src/x.rs 旧 后");
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].url, "https://example.org/a(b)?x=1&y=2");
    assert_eq!(links[0].col_start, 4);
    assert_eq!(links[0].col_end, plain.chars().count() - 2);
    for (text, modifier) in [
        ("粗", Modifier::BOLD),
        ("斜", Modifier::ITALIC),
        ("旧", Modifier::CROSSED_OUT),
    ] {
        assert!(spans.iter().any(|span| span.content == text
            && span
                .style
                .add_modifier
                .contains(modifier | Modifier::UNDERLINED)));
    }
}

#[test]
fn link_with_cjk_text() {
    let spans = inline_markdown_spans("click [你好](https://example.com) now", base());
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].content, "click ");
    assert_eq!(spans[1].content, "你好");
    assert_eq!(spans[2].content, " now");
}

#[test]
fn file_uri_is_clickable_in_prose_code_and_labels() {
    let uri = "file:///C:/tmp/截图%201.png";
    let text = format!("见：{uri}。 `{uri}` [图片]({uri})");
    let (spans, links) = inline_markdown_spans_with_links(&text, base());
    let plain = spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    let visible: Vec<String> = links
        .iter()
        .map(|link| {
            assert_eq!(link.url, uri);
            plain
                .chars()
                .skip(link.col_start)
                .take(link.col_end - link.col_start)
                .collect()
        })
        .collect();
    assert_eq!(visible, [uri, uri, "图片"]);
}

#[test]
fn only_complete_destinations_are_clickable_during_streaming() {
    for input in [
        "[文档](https://example.org/a",
        "[文档]( https://example.org/a",
        "[文档](<https://example.org/a",
        "[文档](file:///tmp/a",
    ] {
        assert!(
            inline_markdown_spans_with_links(input, base()).1.is_empty(),
            "{input}"
        );
    }
    let (_, links) =
        inline_markdown_spans_with_links("(https://example.org/a) （file:///tmp/foo）", base());
    assert_eq!(links.len(), 2);
}

#[test]
fn linked_image_uses_outer_destination_and_inline_code_tabs_count_as_spaces() {
    let (_, links) =
        inline_markdown_spans_with_links("[![图](img.png)](https://example.org/view)", base());
    assert_eq!(links[0].url, "https://example.org/view");
    let (_, links) = inline_markdown_spans_with_links("`a\tb` [后](docs/page.md)", base());
    assert_eq!(links[0].col_start, 7);
}

#[test]
fn unsupported_schemes_never_turn_into_local_click_targets() {
    let (_, links) = inline_markdown_spans_with_links(
        "`file://remote/tmp/img.png` `ssh://host/a` [bad](ftp://host/a) file:///tmp/%00.png",
        base(),
    );
    assert!(links.is_empty());
}

#[test]
fn empty_string() {
    let spans = inline_markdown_spans("", base());
    assert_eq!(spans.len(), 0);
}

#[test]
fn multiple_bold_spans() {
    let spans = inline_markdown_spans("**a** and **b**", base());
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].content, "a");
    assert_eq!(spans[1].content, " and ");
    assert_eq!(spans[2].content, "b");
}

#[test]
fn inline_code_wrap_preserves_code_style_across_boundary() {
    let lines = inline_markdown_lines("prefix `RedisSessionStore` suffix", base(), 16);

    assert_eq!(lines.len(), 2);
    assert_eq!(line_text(&lines[0]), "prefix RedisSess");
    assert_eq!(line_text(&lines[1]), "ionStore suffix");
    assert_eq!(code_cells(&lines[0]), "RedisSess");
    assert_eq!(code_cells(&lines[1]), "ionStore");
}

#[test]
fn inline_markdown_wrap_handles_marker_on_boundary() {
    let lines = inline_markdown_lines("123456789`RedisSessionSto`", base(), 10);

    assert_eq!(line_text(&lines[0]), "123456789R");
    assert_eq!(line_text(&lines[1]), "edisSessio");
    assert_eq!(line_text(&lines[2]), "nSto");
    assert_eq!(code_cells(&lines[0]), "R");
    assert_eq!(code_cells(&lines[1]), "edisSessio");
    assert_eq!(code_cells(&lines[2]), "nSto");
}

#[test]
fn inline_markdown_wrap_empty_string_keeps_one_line() {
    let lines = inline_markdown_lines("", base(), 10);

    assert_eq!(lines.len(), 1);
    assert_eq!(line_text(&lines[0]), "");
}

fn line_text(line: &ratatui::text::Line<'static>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn code_cells(line: &ratatui::text::Line<'static>) -> String {
    line.spans
        .iter()
        .filter(|span| span.style.fg == Some(theme::CODE))
        .map(|span| span.content.as_ref())
        .collect()
}

// ── Table tests ──

#[test]
fn table_separator_detection() {
    for (heading, separator) in [
        ("a|b", "|---|---|"),
        ("a|b", "| --- | --- |"),
        ("a|b|c", "|:---|:---:|---:|"),
        ("a|b|c", "| --- | :---: | ---: |"),
    ] {
        let input = format!("{heading}\n{separator}");
        assert!(matches!(
            parser(&input).next(),
            Some(Event::Start(Tag::Table(_)))
        ));
    }
}

#[test]
fn table_row_detection() {
    for text in [
        "| hello | world |",
        "| a | b | c |",
        "just text",
        "|---|---|",
    ] {
        assert!(!matches!(
            parser(text).next(),
            Some(Event::Start(Tag::Table(_)))
        ));
    }
}

#[test]
fn test_parse_table_cells() {
    for (input, expected) in [
        ("| hello | world |\n|---|---|", vec!["hello", "world"]),
        ("| a | b | c |\n|---|---|---|", vec!["a", "b", "c"]),
        ("| single |\n|---|", vec!["single"]),
    ] {
        let rows = table_rows(parser(input), base());
        assert_eq!(
            rows[0]
                .iter()
                .map(|cell| cell.spans[0].content.as_ref())
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn test_render_simple_table() {
    let base = Style::default().fg(theme::SUCCESS);
    let lines = &["| Name | Value |", "| --- | --- |", "| foo  | bar   |"];
    let rendered = render_table_block_with_rows(lines, base, 80).0;
    assert_eq!(rendered.len(), 3);
    // header should be bold
    let header_spans = &rendered[0];
    assert!(header_spans.iter().any(|s| s.content.contains("Name")));
}
