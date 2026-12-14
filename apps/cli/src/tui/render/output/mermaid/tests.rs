use super::*;
use unicode_width::UnicodeWidthStr;

fn render(source: &str, width: u16) -> Option<String> {
    let mut layouts = MermaidLayouts::default();
    assert!(layouts.lookup("one", &[source], width).is_none());
    layouts.next_job()?.render()
}

#[test]
fn mermaid_renders_unicode_diagrams_within_display_width() {
    for (source, labels) in [
        ("flowchart LR\nA[输入] --> B[输出]", ["输入", "输出"]),
        (
            "sequenceDiagram\nClient->>Server: Hello",
            ["Client", "Server"],
        ),
        ("classDiagram\nAnimal <|-- Cat", ["Animal", "Cat"]),
        ("stateDiagram-v2\nIdle --> Ready", ["Idle", "Ready"]),
        ("erDiagram\nUSER ||--o{ ORDER : places", ["USER", "ORDER"]),
    ] {
        let diagram = render(source, 80).unwrap_or_else(|| panic!("{source}"));
        assert!(
            labels.iter().all(|label| diagram.contains(label)),
            "{diagram}"
        );
        assert!(diagram
            .lines()
            .all(|line| line.width() <= 80 && !line.contains(char::is_control)));
        assert!(diagram.contains('─') || diagram.contains('│'), "{diagram}");
    }
}

#[test]
fn mermaid_rejects_incomplete_unknown_oversized_and_overflowing_diagrams() {
    for source in [
        "",
        "not-a-diagram",
        "flowchart LR\nA[unclosed",
        "sankey-beta\nA,B,12",
    ] {
        assert!(render(source, 80).is_none(), "{source}");
    }
    assert!(render("graph LR\nA[很长的标题] --> B[另一个节点]", 6).is_none());
    let mut layouts = MermaidLayouts::default();
    assert!(layouts
        .lookup("big", &[&"x".repeat(MERMAID_SOURCE_BYTES + 1)], 80)
        .is_none());
    assert!(layouts.next_job().is_none());
}

#[test]
fn mermaid_deduplicates_waiters_and_caches_both_outcomes_by_width() {
    let mut layouts = MermaidLayouts::default();
    let source = ["graph LR", "A --> B"];
    for id in ["a", "a", "b"] {
        assert!(layouts.lookup(id, &source, 80).is_none());
    }
    let result = layouts.next_job().unwrap().render();
    let waiting = layouts.finish(result);
    assert_eq!(waiting.len(), 2);
    assert!(layouts.lookup("c", &source, 80).is_some());
    assert!(layouts.next_job().is_none());
    assert!(layouts.lookup("c", &source, 20).is_none());
    assert!(layouts.next_job().is_some());
    layouts.finish(None);
    assert!(layouts.lookup("c", &source, 20).is_none());
    assert!(layouts.next_job().is_none());
    assert!(layouts.lookup("c", &source, 80).is_some());
}
