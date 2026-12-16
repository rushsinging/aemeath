use super::super::testing::{input, TuiScenarioHarness};
use crossterm::event::{KeyCode, KeyModifiers};

fn pending_mermaid() -> TuiScenarioHarness {
    let mut harness = TuiScenarioHarness::new(80, 32);
    let context = sdk::ChatEventContext::new(
        sdk::ChatId::new("chat-mermaid"),
        sdk::ChatRunId::new("turn-mermaid"),
    );
    let source = mermaid_source();
    harness.sdk_runtime_batch([sdk::ChatEvent::Token {
        context: context.clone(),
        text: source.into(),
    }]);
    harness.render();
    assert!(
        harness.screen().contains("flowchart LR"),
        "{}",
        harness.screen()
    );
    harness.sdk_runtime_batch([
        sdk::ChatEvent::Token {
            context: context.clone(),
            text: "```".into(),
        },
        sdk::ChatEvent::BlockComplete {
            context: context.clone(),
            text: format!("{source}```"),
        },
        sdk::ChatEvent::Done { context },
    ]);
    harness.render();
    assert!(harness.screen().contains("flowchart LR"));
    harness
}

fn select_source(harness: &mut TuiScenarioHarness) {
    let app = &mut harness.app;
    let doc = app.output_area.document();
    let start = doc
        .iter_lines()
        .position(|line| line.plain == "```mermaid")
        .unwrap();
    let end = doc
        .iter_lines()
        .position(|line| line.plain == "```")
        .unwrap();
    app.view_state
        .output
        .begin_selection(start, sdk::CharIdx::new(0));
    app.view_state
        .output
        .update_selection(end, sdk::CharIdx::new(3));
    let copy = app
        .output_area
        .selected_text_for_view(&app.view_state.output, &app.live_status_view_model());
    assert_eq!(copy, Some(format!("{}```", mermaid_source())));
}

fn mermaid_source() -> &'static str {
    "```mermaid\nflowchart LR\nA[输入 InputValidator] --> B[输出 OutputRenderer]\n"
}

#[test]
fn mermaid_resumed_history_keeps_selectable_source_even_if_job_finishes_late() {
    use crate::tui::adapter::runtime_view::{TuiChatMessage, TuiResumedSessionStep};
    use crate::tui::adapter::tui_runtime_event::TuiRuntimeEvent;
    let mut harness = TuiScenarioHarness::new(80, 32);
    harness.runtime_event(TuiRuntimeEvent::SessionResumed {
        workspace: super::test_workspace(),
        display_history: None,
        steps: vec![TuiResumedSessionStep {
            run_id: "mermaid-run".into(),
            step_id: "mermaid-step".into(),
            agent_sub_sessions: Default::default(),
            messages: vec![TuiChatMessage::assistant_text(format!(
                "{}```",
                mermaid_source()
            ))],
            finalize_cause: None,
            duration_ms: None,
        }],
        session_id: "mermaid-session".into(),
        created_at: 0,
        compacted: false,
    });
    harness.render();
    let toggle = input::press(KeyCode::Char('o'), KeyModifiers::CONTROL);
    harness.key(toggle);
    harness.finish_mermaid();
    select_source(&mut harness);
    harness.key(toggle);
    harness.render();
    assert!(harness.screen().contains("Ctrl+O"));
}

#[test]
fn mermaid_ctrl_o_selects_source_and_restores_cached_layout() {
    let mut harness = pending_mermaid();
    harness.finish_mermaid();
    let toggle = input::press(KeyCode::Char('o'), KeyModifiers::CONTROL);
    harness.key(toggle);
    harness.render();
    assert!(
        harness.screen().contains("flowchart LR"),
        "{}",
        harness.screen()
    );
    select_source(&mut harness);
    harness.key(toggle);
    harness.render();
    assert!(harness.app.view_state.output.selection_range().is_none());
    assert!(harness.screen().contains("Ctrl+O"));
    assert!(harness
        .app
        .output_document_renderer
        .next_mermaid_job()
        .is_none());
}

#[test]
fn mermaid_resize_ignores_late_layout_and_copies_wrapped_source() {
    let mut harness = pending_mermaid();
    harness.resize(40, 32);
    harness.render();
    assert_eq!(harness.app.layout.output_area_rect.width, 40);
    harness.finish_mermaid();
    assert!(!harness.screen().contains("Ctrl+O"), "{}", harness.screen());
    select_source(&mut harness);
    harness.resize(80, 32);
    harness.render();
    assert!(harness.screen().contains("Ctrl+O"));
    harness.finish_mermaid();
    assert!(harness.screen().contains("Ctrl+O"));
    harness.resize(8, 4);
    harness.render();
    harness.resize(80, 32);
    harness.render();
    assert!(harness.screen().contains("Ctrl+O"), "{}", harness.screen());
}

#[test]
fn mermaid_adapts_direction_without_rewriting_source_or_toggle() {
    let mut harness = TuiScenarioHarness::new(50, 60);
    let context = sdk::ChatEventContext::new(
        sdk::ChatId::new("chat-mermaid-adapt"),
        sdk::ChatRunId::new("turn-mermaid-adapt"),
    );
    let source = "```mermaid\nflowchart LR\n  subgraph Left[\"左侧子系统\"]\n    A[Alpha 输入] --> C[共享处理]\n    B[Beta 输入] --> C\n  end\n  subgraph Right[\"右侧子系统\"]\n    D[Gamma 输出] --> E[Delta 输出]\n  end\n  C --> D\n```";
    harness.sdk_runtime_batch([
        sdk::ChatEvent::Token {
            context: context.clone(),
            text: source.into(),
        },
        sdk::ChatEvent::BlockComplete {
            context: context.clone(),
            text: source.into(),
        },
        sdk::ChatEvent::Done { context },
    ]);
    harness.render();
    harness.finish_mermaid();
    let screen = harness.screen();
    let compact = screen.replace(' ', "");
    assert!(
        screen.contains("Ctrl+O") && compact.contains("TB适配"),
        "{screen}"
    );
    assert!(compact.contains("共享处理"), "{screen}");
    harness.key(input::press(KeyCode::Char('o'), KeyModifiers::CONTROL));
    harness.render();
    assert!(
        harness.screen().contains("flowchart LR"),
        "{}",
        harness.screen()
    );
    harness.key(input::press(KeyCode::Char('o'), KeyModifiers::CONTROL));
    harness.render();
    assert!(
        harness.screen().replace(' ', "").contains("TB适配"),
        "{}",
        harness.screen()
    );
}

#[test]
fn mermaid_wide_diagram_scrolls_horizontally_and_resets_on_source_toggle() {
    let source = "```mermaid\nflowchart TB\n  subgraph Left[\"左侧子系统 较长的分区标题\"]\n    A[Alpha 输入 服务端点] --> C[共享处理 公共层]\n    B[Beta 输入 服务端点] --> C\n  end\n  subgraph Right[\"右侧子系统 较长的分区标题\"]\n    D[Gamma 输出 服务端点] --> E[Delta 输出 服务端点]\n  end\n  C --> D\n```";
    let mut harness = TuiScenarioHarness::new(55, 70);
    let context = sdk::ChatEventContext::new(
        sdk::ChatId::new("chat-mermaid-wide"),
        sdk::ChatRunId::new("turn-mermaid-wide"),
    );
    harness.sdk_runtime_batch([
        sdk::ChatEvent::Token {
            context: context.clone(),
            text: source.into(),
        },
        sdk::ChatEvent::BlockComplete {
            context: context.clone(),
            text: source.into(),
        },
        sdk::ChatEvent::Done { context },
    ]);
    harness.render();
    harness.finish_mermaid();
    harness.key(input::press(KeyCode::Home, KeyModifiers::SHIFT));
    harness.render();
    let before = harness.screen();
    assert!(before.contains("Ctrl+O"), "{before}");
    assert!(before.replace(' ', "").contains("1-51/70"), "{before}");
    harness.key(input::press(KeyCode::Right, KeyModifiers::SHIFT));
    harness.render();
    let after = harness.screen();
    assert!(after.replace(' ', "").contains("5-55/70"), "{after}");
    assert_ne!(before, after);
    let left = input::press(KeyCode::Left, KeyModifiers::SHIFT);
    harness.key(left);
    harness.render();
    assert!(harness.screen().replace(' ', "").contains("1-51/70"));
    harness.key(input::press(KeyCode::Char('o'), KeyModifiers::CONTROL));
    harness.render();
    assert!(harness.screen().contains("flowchart TB"));
    harness.key(input::press(KeyCode::Char('o'), KeyModifiers::CONTROL));
    harness.render();
    assert!(harness.screen().replace(' ', "").contains("1-51/70"));
}

#[test]
fn mermaid_stream_switches_from_source_to_diagram_after_closing() {
    let mut harness = pending_mermaid();
    harness.finish_mermaid();
    let screen = harness.screen();
    assert!(!screen.contains("flowchart LR"), "{screen}");
    assert!(
        screen.contains('─') && screen.contains("Ctrl+O"),
        "{screen}"
    );
    let compact = screen.replace(' ', "");
    assert!(compact.contains("输入") && compact.contains("输出"));
}

#[test]
fn mermaid_failure_keeps_source_and_shows_reason_after_job_finishes() {
    let mut harness = TuiScenarioHarness::new(80, 32);
    let context = sdk::ChatEventContext::new(
        sdk::ChatId::new("chat-mermaid-failure"),
        sdk::ChatRunId::new("turn-mermaid-failure"),
    );
    let source = "```mermaid\nnot-a-diagram\n```";
    harness.sdk_runtime_batch([
        sdk::ChatEvent::Token {
            context: context.clone(),
            text: source.into(),
        },
        sdk::ChatEvent::BlockComplete {
            context: context.clone(),
            text: source.into(),
        },
        sdk::ChatEvent::Done { context },
    ]);
    harness.render();
    assert!(harness.screen().contains("not-a-diagram"));
    assert!(!harness.screen().contains("语法无法解析"));
    harness.finish_mermaid();
    let screen = harness.screen();
    let compact = screen.replace(' ', "");
    assert!(
        compact.contains("Mermaid:Mermaid语法无法解析（已保留源码）"),
        "{screen}"
    );
    assert!(screen.contains("not-a-diagram"), "{screen}");
    assert!(!screen.contains("Ctrl+O"), "{screen}");
}
