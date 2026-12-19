use super::*;
use unicode_width::UnicodeWidthStr;

impl MermaidOutput {
    fn plain(&self) -> String {
        self.lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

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
        .map(|output| output.plain())
}

#[test]
fn mermaid_dependency_graph_keeps_fill_on_labels_and_off_links() {
    use ratatui::style::Color::Rgb;
    let source = "flowchart LR
        A[template-task] --> B[template-contracts]
        C[headless-preview] --> F[concurrency]
        D[asset-processor] --> F
        E[asset-blob-store] --> F
        classDef existing fill:#116633
        classDef added fill:#2255aa
        class A,C,D,E existing
        class B,F added";
    let mut layouts = MermaidLayouts::default();
    layouts.lookup("deps", &[source], 96);
    let output = layouts.next_job().unwrap().render().unwrap();
    let spans = || output.lines.iter().flat_map(|line| &line.spans);
    for label in [
        "template-task",
        "headless-preview",
        "asset-processor",
        "asset-blob-store",
        "template-contracts",
        "concurrency",
    ] {
        let bg = match label {
            "template-contracts" | "concurrency" => Rgb(34, 85, 170),
            _ => Rgb(17, 102, 51),
        };
        assert!(
            spans().any(|span| span.content.contains(label) && span.style.bg == Some(bg)),
            "{label}: {:?}",
            output.lines
        );
    }
    assert!(spans().any(|span| span.content.contains('►') && span.style.bg.is_none()));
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

fn cross_linked_cycle(pages: usize, jump: usize, direction: &str, width: u16) -> MermaidJob {
    let mut source = format!("flowchart {direction}");
    for index in 0..pages {
        let next = (index + 1) % pages;
        source.push_str(&format!("\nP{index}[Page {index}] --> P{next}"));
    }
    for index in 0..pages {
        let target = (index + jump) % pages;
        source.push_str(&format!("\nP{index} -->|route {index}| P{target}"));
    }
    MermaidJob {
        source: source.into(),
        width,
    }
}

fn render_cycle(job: MermaidJob) -> MermaidOutput {
    // 调试构建放宽计时以隔离工作量上限，release 使用生产截止时间。
    if cfg!(debug_assertions) {
        job.render_with_timeout(Duration::from_secs(30))
    } else {
        job.render()
    }
    .expect("cross-linked cycle should fit the layout budget")
}

#[test]
fn mermaid_keeps_scrollable_alternate_after_layout_limit() {
    // 原始方向耗尽 2,000 万工作单元，LR 可生成超宽图。
    let output = render_cycle(cross_linked_cycle(9, 4, "TB", 80));
    assert_eq!(output.adapted_direction, Some("LR"));
    assert!(output.width > 80);
    assert!(output.plain().contains("Page 8"));
}

#[test]
fn mermaid_changes_direction_after_routing_search_exhaustion() {
    // LR 的交叉边无法完成布线，TB 可完整显示。
    let output = render_cycle(cross_linked_cycle(13, 11, "LR", 80));
    assert_eq!(output.adapted_direction, Some("TB"));
    assert!(output.width <= 80);
    assert!(output.plain().contains("Page 12"));
}

#[test]
fn mermaid_preserves_wide_original_when_alternate_cannot_route() {
    let output = render_cycle(cross_linked_cycle(13, 11, "TB", 50));
    assert_eq!(output.adapted_direction, None);
    assert!(output.width > 50);
    assert!(output.plain().contains("Page 12"));
}

#[test]
fn mermaid_direction_fallback_shares_three_second_deadline() {
    assert_eq!(MERMAID_LAYOUT_TIMEOUT, Duration::from_secs(3));
    let started = Instant::now() - Duration::from_secs(3);
    assert_eq!(
        remaining_timeout(started, MERMAID_LAYOUT_TIMEOUT),
        Err(MermaidFailure::TimedOut)
    );
}

#[test]
fn mermaid_renders_cyclic_flowchart_with_cross_links() {
    // 十个节点的交叉环超过一千万工作单元，应直接按原方向渲染。
    for pages in [8, 10] {
        let output = render_cycle(cross_linked_cycle(pages, 3, "TB", 227));
        assert_eq!(output.adapted_direction, None);
        for index in 0..pages {
            assert!(output.plain().contains(&format!("Page {index}")));
        }
    }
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
    assert!(output.plain().contains("Alpha"));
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
    assert!(output.plain().contains("Alpha"));
}

#[test]
fn mermaid_keeps_compact_spacing_when_scrolling_the_original() {
    let job = MermaidJob {
        source: "flowchart TB\nA[Input] --> B[Output]\nC[Start] --> D[Done]".into(),
        width: 15,
    };
    let output = job.render().expect("both directions exceed the viewport");
    assert_eq!(output.adapted_direction, None);
    // 标准间距占 24 列，原方向的紧凑布局只需 22 列。
    assert_eq!(output.width, 22);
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
