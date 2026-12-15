use super::*;
use unicode_width::UnicodeWidthStr;

fn render(source: &str, width: u16) -> Option<String> {
    let mut layouts = MermaidLayouts::default();
    assert!(!matches!(
        layouts.lookup("one", &[source], width),
        MermaidLookup::Ready(_)
    ));
    layouts
        .next_job()?
        .render()
        .ok()
        .map(|output| output.diagram)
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
fn mermaid_renders_cyclic_flowchart_with_cross_links() {
    let mut source = String::from("flowchart TB");
    for index in 0..8 {
        let next = (index + 1) % 8;
        source.push_str(&format!("\nP{index}[Page {index}] --> P{next}"));
    }
    for index in 0..8 {
        let target = (index + 3) % 8;
        source.push_str(&format!("\nP{index} -->|route {index}| P{target}"));
    }

    // 只验证布局工作量上限，给调试构建留出计时余量。
    let job = MermaidJob {
        source: source.into(),
        width: 227,
    };
    let diagram = job
        .render_with_timeout(std::time::Duration::from_secs(10))
        .expect("cross-linked cycle should fit the layout budget")
        .diagram;
    assert!(diagram.contains("Page 0") && diagram.contains("Page 7"));
}

#[test]
fn mermaid_adapts_flowchart_direction_when_original_overflows() {
    let source = "flowchart LR\n  subgraph Left[\"左侧子系统\"]\n    A[Alpha 输入] --> C[共享处理]\n    B[Beta 输入] --> C\n  end\n  subgraph Right[\"右侧子系统\"]\n    D[Gamma 输出] --> E[Delta 输出]\n  end\n  C --> D";
    let job = MermaidJob {
        source: source.into(),
        width: 50,
    };
    let output = job.render().expect("TB direction should fit");
    assert_eq!(output.adapted_direction, Some("TB"));
    assert!(output.width <= 50);
    assert!(output.diagram.contains("Alpha"));
}

#[test]
fn mermaid_keeps_wide_diagram_when_both_directions_overflow() {
    let source = "flowchart TB\n  subgraph Left[\"左侧子系统\"]\n    A[Alpha 输入] --> C[共享处理]\n    B[Beta 输入] --> C\n  end\n  subgraph Right[\"右侧子系统\"]\n    D[Gamma 输出] --> E[Delta 输出]\n  end\n  C --> D";
    let job = MermaidJob {
        source: source.into(),
        width: 30,
    };
    let output = job.render().expect("wide diagram should stay scrollable");
    assert_eq!(output.adapted_direction, None);
    assert!(output.width > 30);
    assert!(output.diagram.contains("Alpha"));
}

#[test]
fn mermaid_alternate_direction_preserves_comments_and_newlines() {
    let source = "%% caption\r\n  flowchart TB; A[TB label] --> B\r\n";
    let (rotated, direction) = alternate_flowchart_source(source).expect("flowchart direction");
    assert_eq!(direction, "LR");
    assert_eq!(
        rotated,
        "%% caption\r\n  flowchart LR; A[TB label] --> B\r\n"
    );
    assert!(alternate_flowchart_source("sequenceDiagram\nA ->> B: hi").is_none());
}

#[test]
fn mermaid_reports_reason_for_invalid_source() {
    let job = MermaidJob {
        source: "not-a-diagram".into(),
        width: 80,
    };
    assert!(matches!(job.render(), Err(MermaidFailure::Parse)));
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
    let wide = render("graph LR\nA[很长的标题] --> B[另一个节点]", 6)
        .expect("two-direction overflow stays scrollable instead of discarding the diagram");
    assert!(wide.lines().map(UnicodeWidthStr::width).max().unwrap_or(0) > 6);
    let mut layouts = MermaidLayouts::default();
    assert!(matches!(
        layouts.lookup("big", &[&"x".repeat(MERMAID_SOURCE_BYTES + 1)], 80),
        MermaidLookup::Failed(MermaidFailure::TooLarge)
    ));
    assert!(layouts.next_job().is_none());
}

#[test]
fn mermaid_deduplicates_waiters_and_caches_both_outcomes_by_width() {
    let mut layouts = MermaidLayouts::default();
    let source = ["graph LR", "A --> B"];
    for id in ["a", "a", "b"] {
        assert!(matches!(
            layouts.lookup(id, &source, 80),
            MermaidLookup::Pending
        ));
    }
    let result = layouts.next_job().unwrap().render();
    let waiting = layouts.finish(result);
    assert_eq!(waiting.len(), 2);
    assert!(matches!(
        layouts.lookup("c", &source, 80),
        MermaidLookup::Ready(_)
    ));
    assert!(layouts.next_job().is_none());
    assert!(matches!(
        layouts.lookup("c", &source, 20),
        MermaidLookup::Pending
    ));
    assert!(layouts.next_job().is_some());
    layouts.finish(Err(MermaidFailure::Parse));
    assert!(matches!(
        layouts.lookup("c", &source, 20),
        MermaidLookup::Failed(MermaidFailure::Parse)
    ));
    assert!(layouts.next_job().is_none());
    assert!(matches!(
        layouts.lookup("c", &source, 80),
        MermaidLookup::Ready(_)
    ));
}
