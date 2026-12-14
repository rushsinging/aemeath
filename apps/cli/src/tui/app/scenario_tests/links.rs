use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::tui::adapter::tui_runtime_event::{TuiRunContext, TuiRuntimeEvent};

use super::super::testing::TuiScenarioHarness;

fn context() -> TuiRunContext {
    TuiRunContext {
        chat_id: "chat-link".into(),
        run_id: "turn-link".into(),
    }
}

#[test]
fn markdown_link_in_assistant_message_produces_clickable_linkspan() {
    let mut harness = TuiScenarioHarness::new(100, 30);
    harness.runtime_event(TuiRuntimeEvent::TurnStarted { messages: vec![] });
    harness.runtime_event(TuiRuntimeEvent::AssistantTextDelta {
        context: context(),
        delta: "see [example](https://example.com) here".into(),
    });
    harness.runtime_event(TuiRuntimeEvent::BlockComplete {
        context: context(),
        text: "see [example](https://example.com) here".into(),
    });
    harness.runtime_event(TuiRuntimeEvent::Done {
        context: context(),
        duration_ms: None,
    });
    harness.render();

    // 检查渲染后的 document 中是否存在 links
    let has_link = harness
        .app
        .output_area
        .document()
        .iter_lines()
        .any(|line| line.links.iter().any(|ls| ls.url == "https://example.com"));

    assert!(
        has_link,
        "document should contain a LinkSpan with url https://example.com"
    );
}

#[test]
fn modified_click_uses_visible_columns_for_file_links() {
    use crate::tui::effect::effect::Effect;
    let uri = "file:///C:/tmp/example%201.png";
    for (text, marker) in [
        (format!("- 列表 [查看]({uri})"), "看"),
        (format!("> 引用 [图片]({uri})"), "片"),
        (
            format!("| 类型 | 截图 |\n|---|---|\n| 链接 | [表格]({uri}) |"),
            "格",
        ),
        (format!("地址：{uri}"), "x"),
    ] {
        let mut harness = TuiScenarioHarness::new(80, 24);
        harness.runtime_event(TuiRuntimeEvent::TurnStarted { messages: vec![] });
        harness.runtime_event(TuiRuntimeEvent::AssistantTextDelta {
            context: context(),
            delta: text.clone(),
        });
        harness.runtime_event(TuiRuntimeEvent::BlockComplete {
            context: context(),
            text,
        });
        harness.runtime_event(TuiRuntimeEvent::Done {
            context: context(),
            duration_ms: None,
        });
        harness.render();
        let area = harness.app.layout.output_area_rect;
        let buffer = harness.screen_buffer();
        let (column, row) = (area.top()..area.bottom())
            .find_map(|y| {
                (area.left()..area.right())
                    .find(|&x| buffer[(x, y)].symbol() == marker)
                    .map(|x| (x, y))
            })
            .unwrap_or_else(|| panic!("missing {marker:?} in {}", harness.screen()));
        for modifiers in [KeyModifiers::ALT, KeyModifiers::CONTROL] {
            let mouse = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers,
            };
            let effects = harness.app.handle_mouse_event(mouse, area);
            assert!(
                matches!(effects.as_slice(), [Effect::OpenUrl { url }] if url == uri),
                "marker={marker}, effects={effects:?}"
            );
        }
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            let mouse = MouseEvent {
                kind,
                row,
                column: if matches!(kind, MouseEventKind::Down(_)) {
                    column
                } else {
                    column + 2
                },
                modifiers: KeyModifiers::NONE,
            };
            let effects = harness.app.handle_mouse_event(mouse, area);
            assert!(
                !effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::OpenUrl { .. })),
                "普通选区不应打开链接"
            );
        }
    }
}

#[test]
fn cmd_click_on_markdown_link_opens_url_after_full_render() {
    let mut harness = TuiScenarioHarness::new(100, 30);
    harness.runtime_event(TuiRuntimeEvent::TurnStarted { messages: vec![] });
    harness.runtime_event(TuiRuntimeEvent::AssistantTextDelta {
        context: context(),
        delta: "see [example](https://example.com) here".into(),
    });
    harness.runtime_event(TuiRuntimeEvent::BlockComplete {
        context: context(),
        text: "see [example](https://example.com) here".into(),
    });
    harness.runtime_event(TuiRuntimeEvent::Done {
        context: context(),
        duration_ms: None,
    });
    harness.render();

    // 找到包含链接的 logic_idx 及其 link 信息
    let (logic_idx, gutter_cols, col_start, _col_end) = harness
        .app
        .output_area
        .document()
        .iter_lines()
        .enumerate()
        .find_map(|(idx, line)| {
            line.links
                .iter()
                .find(|ls| ls.url == "https://example.com")
                .map(|ls| (idx, line.gutter_cols, ls.col_start, ls.col_end))
        })
        .expect("link should exist in document");

    // 通过 screen_line_map 找到 logic_idx 对应的屏幕行
    let screen_row = harness
        .app
        .output_area
        .screen_line_map
        .iter()
        .position(|(idx, _, _)| *idx == logic_idx)
        .expect("logic_idx should be in screen_line_map") as u16;

    // 点击链接文本中间位置：屏幕列 = gutter_cols + col_start + 2
    let click_col = (gutter_cols + col_start + 2) as u16;
    let output_area = harness.app.layout.output_area_rect;
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: output_area.x + click_col,
        row: output_area.y + screen_row,
        modifiers: KeyModifiers::SUPER,
    };
    let effects = harness.app.handle_mouse_event(mouse, output_area);
    assert!(
        effects.iter().any(|e| matches!(
            e,
            crate::tui::effect::effect::Effect::OpenUrl { url } if url == "https://example.com"
        )),
        "Cmd+Click on link should produce OpenUrl effect, got: {:?}",
        effects
    );
}

/// #2196：markdown 文件路径以行内代码形式出现时必须可点击（用户实际场景）。
#[test]
fn inline_code_markdown_path_produces_clickable_linkspan() {
    const PLAN: &str = "docs/snapshots/plans/2026-11-12-kubernetes-cluster-ready-plan.md";
    let mut harness = TuiScenarioHarness::new(120, 30);
    harness.runtime_event(TuiRuntimeEvent::TurnStarted { messages: vec![] });
    harness.runtime_event(TuiRuntimeEvent::AssistantTextDelta {
        context: context(),
        delta: format!("plan saved: `{PLAN}` ready"),
    });
    harness.runtime_event(TuiRuntimeEvent::BlockComplete {
        context: context(),
        text: format!("plan saved: `{PLAN}` ready"),
    });
    harness.runtime_event(TuiRuntimeEvent::Done {
        context: context(),
        duration_ms: None,
    });
    harness.render();

    let (logic_idx, gutter_cols, col_start) = harness
        .app
        .output_area
        .document()
        .iter_lines()
        .enumerate()
        .find_map(|(idx, line)| {
            line.links
                .iter()
                .find(|ls| ls.url == PLAN)
                .map(|ls| (idx, line.gutter_cols, ls.col_start))
        })
        .expect("inline code markdown path should become a LinkSpan");

    let screen_row = harness
        .app
        .output_area
        .screen_line_map
        .iter()
        .position(|(idx, _, _)| *idx == logic_idx)
        .expect("logic_idx should be in screen_line_map") as u16;
    let click_col = (gutter_cols + col_start + 2) as u16;
    let output_area = harness.app.layout.output_area_rect;
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: output_area.x + click_col,
        row: output_area.y + screen_row,
        modifiers: KeyModifiers::SUPER,
    };
    let effects = harness.app.handle_mouse_event(mouse, output_area);
    assert!(
        effects.iter().any(|e| matches!(
            e,
            crate::tui::effect::effect::Effect::OpenUrl { url } if url == PLAN
        )),
        "Cmd+Click on inline code path should produce OpenUrl effect, got: {effects:?}"
    );
}
