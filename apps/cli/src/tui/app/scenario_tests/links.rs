use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::tui::adapter::tui_runtime_event::{TuiRunContext, TuiRuntimeEvent};
use crate::tui::effect::effect::LinkOpener;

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
    let visible = harness.app.output_area.visible_links.clone();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].columns.len(), "example".len());
    harness.app.layout.active_dialog = Some(crate::tui::render::dialog::Dialog::select(
        "选项",
        vec!["关闭".into()],
    ));
    harness.render();
    assert!(harness.app.output_area.visible_links.is_empty());
    harness.app.layout.clear_dialog();
    harness.render();
    assert_eq!(harness.app.output_area.visible_links, visible);
    harness.resize(12, 5);
    harness.render();
    assert!(harness.app.output_area.visible_links.is_empty());
    harness.resize(100, 30);
    harness.render();
    assert_eq!(harness.app.output_area.visible_links, visible);
}

#[test]
fn streaming_scroll_and_resize_remove_hidden_targets_and_restore_visible_columns() {
    let mut harness = TuiScenarioHarness::new(84, 16);
    harness.runtime_event(TuiRuntimeEvent::TurnStarted { messages: vec![] });
    let first = "[开头](https://example.com/start)\n\n";
    harness.runtime_event(TuiRuntimeEvent::AssistantTextDelta {
        context: context(),
        delta: first.into(),
    });
    harness.render();
    let targets = |h: &TuiScenarioHarness| {
        h.app
            .output_area
            .visible_links
            .iter()
            .map(|link| link.url.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(targets(&harness), ["https://example.com/start"]);
    let rest = format!("{}[结尾](docs/end.md)", "下一行\n\n".repeat(20));
    harness.runtime_event(TuiRuntimeEvent::AssistantTextDelta {
        context: context(),
        delta: rest.clone(),
    });
    harness.runtime_event(TuiRuntimeEvent::BlockComplete {
        context: context(),
        text: format!("{first}{rest}"),
    });
    harness.runtime_event(TuiRuntimeEvent::Done {
        context: context(),
        duration_ms: None,
    });
    harness.render();
    assert_eq!(targets(&harness), ["docs/end.md"]);
    let area = harness.app.layout.output_area_rect;
    let end = harness.app.output_area.visible_links[0].clone();
    for _ in 0..24 {
        harness.app.handle_mouse_event(
            MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: area.x + 2,
                row: area.y + 2,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
    }
    harness.render();
    assert!(targets(&harness).iter().all(|url| url != "docs/end.md"));
    assert_ne!(
        harness
            .app
            .output_area
            .link_at(end.row, end.columns.start, &area),
        Some("docs/end.md")
    );
    harness.resize(96, 72);
    harness.render();
    assert_eq!(
        targets(&harness),
        ["https://example.com/start", "docs/end.md"]
    );
}

#[test]
fn streaming_nested_links_match_resumed_markdown_and_ignore_partial_targets() {
    use crate::tui::adapter::runtime_view::{TuiChatMessage, TuiResumedSessionStep};
    let mut live = TuiScenarioHarness::new(85, 32);
    live.runtime_event(TuiRuntimeEvent::TurnStarted { messages: vec![] });
    let chunks = [
        "完成，**[查看变更](https://example.org/cha",
        "nge) 已通过。**\n\n### 结论\n\n",
        "| 项目 | 结果 |\n|---|---|\n| 库 | **[源码][ref]** |",
        "\n\n[ref]: https://example.org/source",
    ];
    for (index, delta) in chunks.iter().enumerate() {
        live.runtime_event(TuiRuntimeEvent::AssistantTextDelta {
            context: context(),
            delta: (*delta).into(),
        });
        live.render();
        if index == 0 {
            assert!(
                live.app.output_area.visible_links.is_empty(),
                "{:?}",
                live.app.output_area.visible_links
            );
        }
    }
    let text = chunks.concat();
    live.runtime_event(TuiRuntimeEvent::BlockComplete {
        context: context(),
        text: text.clone(),
    });
    live.runtime_event(TuiRuntimeEvent::Done {
        context: context(),
        duration_ms: None,
    });
    live.render();
    let mut resumed = TuiScenarioHarness::new(85, 32);
    resumed.runtime_event(TuiRuntimeEvent::SessionResumed {
        workspace: super::test_workspace(),
        display_history: None,
        steps: vec![TuiResumedSessionStep {
            run_id: "run-link".into(),
            step_id: "step-link".into(),
            agent_sub_sessions: Default::default(),
            messages: vec![TuiChatMessage::assistant_text(text)],
            finalize_cause: None,
            duration_ms: None,
        }],
        session_id: "session-link".into(),
        created_at: 0,
        compacted: false,
    });
    resumed.render();
    let linked = |h: &TuiScenarioHarness| {
        h.app
            .output_area
            .document()
            .iter_lines()
            .filter(|line| !line.links.is_empty())
            .cloned()
            .collect::<Vec<_>>()
    };
    let rows = linked(&live);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows, linked(&resumed));
    for h in [&live, &resumed] {
        assert!(h
            .app
            .output_area
            .document()
            .iter_lines()
            .any(|line| line.plain == "完成，查看变更 已通过。"));
        // 增量绘制只写宽字首格。续格不独立显示，TestBackend 可能仍存着上一帧的符号。
        let buffer = h.screen_buffer();
        let row = h.app.output_area.visible_links[0].row;
        let mut column = 2;
        for ch in "完成，查看变更 已通过。".chars() {
            assert_eq!(buffer[(column, row)].symbol(), ch.to_string());
            column += unicode_width::UnicodeWidthChar::width(ch).unwrap_or_default() as u16;
        }
        assert!(!h.screen().contains("###"));
        assert_eq!(
            h.app
                .output_area
                .visible_links
                .iter()
                .map(|link| (link.url.to_string(), link.columns.len()))
                .collect::<Vec<_>>(),
            [
                ("https://example.org/change".into(), 8),
                ("https://example.org/source".into(), 4)
            ]
        );
    }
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
            let expected = if modifiers == KeyModifiers::CONTROL {
                LinkOpener::System
            } else {
                LinkOpener::PreferTerminal
            };
            assert!(
                matches!(effects.as_slice(), [Effect::OpenUrl { url, opener }] if url == uri && *opener == expected),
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
            crate::tui::effect::effect::Effect::OpenUrl { url, opener: LinkOpener::PreferTerminal } if url == "https://example.com"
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
            crate::tui::effect::effect::Effect::OpenUrl { url, opener: LinkOpener::PreferTerminal } if url == PLAN
        )),
        "Cmd+Click on inline code path should produce OpenUrl effect, got: {effects:?}"
    );
}
