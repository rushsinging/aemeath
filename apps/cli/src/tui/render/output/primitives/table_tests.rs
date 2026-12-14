use super::*;
use ratatui::style::Style;

#[test]
fn test_table_renders_rows_with_aligned_plain() {
    let src = ["| a | bb |", "|---|----|", "| 1 | 2 |"];
    let lines = table(&src, Style::default(), 40, 0);

    assert!(!lines.is_empty());
    assert!(lines
        .iter()
        .any(|line| line.plain.contains('│') || line.plain.contains('|')));
}

/// 行内 link 在该物理行 plain 中覆盖的可见文字。
fn link_covered_text(
    line: &crate::tui::render::output::rendered::RenderedLine,
    url: &str,
) -> String {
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

#[test]
fn hidden_link_destination_does_not_squeeze_adjacent_header() {
    let src = [
        "| Type | Target |",
        "|---|---|",
        "| PNG | [Pic2231](file:///C:/tmp/aemeath-2231-test/route%202231.png) |",
    ];
    let lines = table(&src, Style::default(), 24, 0);
    assert_eq!(lines.len(), 3);
    assert!(lines[0].plain.contains("Type"));
    assert_eq!(
        link_covered_text(
            &lines[2],
            "file:///C:/tmp/aemeath-2231-test/route%202231.png"
        ),
        "Pic2231"
    );
}

#[test]
fn long_link_after_text_wraps_within_cell() {
    use unicode_width::UnicodeWidthStr;
    let src = [
        "| a | b |",
        "|---|---|",
        "| 1 | 图[中文链接标签](https://example.org/path) |",
    ];
    let lines = table(&src, Style::default(), 13, 0);
    assert!(lines.iter().all(|line| line.plain.width() <= 13));
    let covered: String = lines
        .iter()
        .map(|line| link_covered_text(line, "https://example.org/path"))
        .collect();
    assert_eq!(covered, "中文链接标签");
}

/// 表格单元格内的 markdown 链接必须保留为 LinkSpan，且偏移落在标签文字上，
/// 而不是单元格 padding 或分隔符。
#[test]
fn table_cell_markdown_link_maps_to_cell_content() {
    let src = [
        "| 类型 | 截图 |",
        "|---|---|",
        "| 链接 | [中文](https://example.org/path) |",
    ];
    let lines = table(&src, Style::default(), 80, 0);

    let covered: String = lines
        .iter()
        .map(|line| link_covered_text(line, "https://example.org/path"))
        .collect();
    assert_eq!(
        covered,
        "中文",
        "表格单元格链接偏移应覆盖标签本身, lines={:?}",
        lines.iter().map(|line| &line.plain).collect::<Vec<_>>()
    );
}

/// 单元格按列宽折行时，链接区间要按物理行拆分，拼接后仍等于完整标签。
#[test]
fn table_cell_markdown_link_splits_across_cell_wrap() {
    let src = [
        "| a | [中文链接标签](https://example.org/path) |",
        "|---|---|",
        "| 1 | 2 |",
    ];
    let lines = table(&src, Style::default(), 10, 0);

    assert!(
        lines.len() > 3,
        "窄表格应把单元格折成多条物理行, got {lines:?}"
    );
    let covered: String = lines
        .iter()
        .map(|line| link_covered_text(line, "https://example.org/path"))
        .collect();
    assert_eq!(
        covered,
        "中文链接标签",
        "折行单元格 link 片段拼接后应等于完整标签, lines={:?}",
        lines.iter().map(|line| &line.plain).collect::<Vec<_>>()
    );
}
