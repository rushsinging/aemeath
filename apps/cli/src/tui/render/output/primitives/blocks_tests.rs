use super::parse_blocks;
use crate::tui::render::output::spacing::MarkdownElement;

#[test]
fn classifier_recognizes_six_blocks_and_source_gaps() {
    let blocks = parse_blocks(
        "# title\n\nparagraph\n\n- item\n  continuation\n\n> quote\n\n| a |\n|---|\n| b |\n\n```rust\n\nfn main() {}\n```",
    );

    assert_eq!(
        blocks.iter().map(|block| block.kind).collect::<Vec<_>>(),
        vec![
            MarkdownElement::Heading,
            MarkdownElement::Paragraph,
            MarkdownElement::List,
            MarkdownElement::Blockquote,
            MarkdownElement::Table,
            MarkdownElement::CodeBlock,
        ]
    );
    assert!(!blocks[0].source_gap_before);
    assert!(blocks.iter().skip(1).all(|block| block.source_gap_before));
    assert_eq!(blocks[5].fence_language.as_deref(), Some("rust"));
    assert!(blocks[5].source.lines().any(|line| line.is_empty()));
}

#[test]
fn only_a_closing_fence_consumed_by_the_parser_is_explicit() {
    for (text, closed) in [
        ("~~~mermaid\nflowchart LR\n~~~", true),
        ("```mermaid\ngraph LR\n    ```", false),
        ("```mermaid\ngraph LR\n~~~", false),
        ("```mermaid\n", false),
        ("```mermaid\n```", true),
        ("> ~~~mermaid\n> graph LR\n> ~~~", true),
    ] {
        let blocks = parse_blocks(text);
        assert_eq!(blocks[0].kind, MarkdownElement::CodeBlock);
        assert_eq!(blocks[0].fence_closed, closed, "{text:?}");
    }
}

#[test]
fn classifier_treats_hash_without_space_and_unclosed_fence_correctly() {
    let blocks = parse_blocks("#tag\n\n```\ncode\n\nmore");

    assert_eq!(blocks[0].kind, MarkdownElement::Paragraph);
    assert_eq!(blocks[1].kind, MarkdownElement::CodeBlock);
    assert_eq!(blocks[1].source.lines().last(), Some("more"));
}
