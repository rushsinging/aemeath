use std::{path::PathBuf, rc::Rc};

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{layout::Rect, text::Span};

use crate::tui::{
    app::App,
    effect::effect::{Effect, LinkOpener},
    render::output::rendered::{LinkSpan, RenderedBlock, RenderedDocument, RenderedLine},
};

fn app_with_link() -> App {
    let mut app = App::new(
        "test-session".into(),
        PathBuf::from("/workspace"),
        "test-model".into(),
    );
    let area = Rect::new(0, 0, 80, 10);
    app.layout.output_area_rect = area;
    app.output_area.replace_document(RenderedDocument {
        blocks: vec![RenderedBlock {
            block_id: "link".into(),
            lines: Rc::new(vec![RenderedLine::with_plain_and_links(
                vec![Span::raw("docs")],
                "docs".into(),
                vec![LinkSpan {
                    col_start: 0,
                    col_end: 4,
                    url: "https://example.com/docs".into(),
                }],
            )]),
        }],
        root_group_block_counts: Vec::new(),
        block_line_ends: Vec::new(),
    });
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    let view = crate::tui::view_state::OutputViewState {
        last_visible_height: area.height as usize,
        ..Default::default()
    };
    app.output_area
        .render(area, &mut buffer, &view, &Default::default());
    app
}

fn left_click(modifiers: KeyModifiers) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: 0,
        modifiers,
    }
}

fn scroll_up() -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 1,
        row: 0,
        modifiers: KeyModifiers::NONE,
    }
}

fn scroll_down() -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 1,
        row: 0,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn scrollbar_gutter_never_starts_selection_or_a_double_click() {
    let mut app = app_with_link();
    let area = app.layout.output_area_rect;
    for column in [area.right() - 1, area.right() - 2] {
        let event = MouseEvent {
            column,
            ..left_click(KeyModifiers::NONE)
        };
        assert!(app.handle_mouse_event(event, area).is_empty());
        assert!(!app.view_state.output.is_selecting);
        assert!(app.input.last_click.is_none());
    }
    app.handle_mouse_event(left_click(KeyModifiers::NONE), area);
    assert!(app.view_state.output.is_selecting);
}

#[test]
fn consecutive_mouse_scroll_up_events_load_multiple_viewport_sized_batches() {
    let mut app = app_with_link();
    app.view_state.output.last_visible_height = 20;
    app.view_state.output.source_total_lines = 5_000;

    app.handle_mouse_event(scroll_up(), Rect::new(0, 0, 80, 10));
    assert_eq!(app.view_state.output.render_line_limit(), 1_015);

    app.handle_mouse_event(scroll_up(), Rect::new(0, 0, 80, 10));
    assert_eq!(app.view_state.output.render_line_limit(), 1_030);
}

#[test]
fn wheel_scroll_keeps_body_contiguous_when_status_leaves_only_two_rows() {
    let mut app = app_with_link();
    let area = app.layout.output_area_rect;
    app.output_area.set_plain_document_lines(12);
    app.view_state.output.last_visible_height = 2;
    app.handle_mouse_event(scroll_up(), area);
    assert_eq!(app.view_state.output.scroll_offset, 1);
    app.handle_mouse_event(scroll_down(), area);
    assert_eq!(app.view_state.output.scroll_offset, 0);
}

#[test]
fn mouse_scroll_down_moves_older_history_window_toward_latest() {
    let mut app = app_with_link();
    app.view_state.output.auto_scroll = false;
    app.view_state.output.scroll_offset = 2;
    app.view_state.output.render_line_limit = 3_000;
    app.view_state.output.source_total_lines = 10_000;
    app.view_state.output.history_window_tail_offset = 1_200;

    let effects = app.handle_mouse_event(scroll_down(), Rect::new(0, 0, 80, 10));

    assert!(effects.is_empty());
    assert_eq!(app.view_state.output.history_window_tail_offset, 1_185);
    assert_eq!(app.view_state.output.scroll_offset, 14);
    assert!(!app.view_state.output.auto_scroll);
}

#[test]
fn mouse_scroll_down_at_latest_bottom_restores_initial_window_and_marks_output_dirty() {
    let mut app = app_with_link();
    app.view_state.output.auto_scroll = false;
    app.view_state.output.scroll_offset = 3;
    app.view_state.output.render_line_limit = 3_000;
    app.view_state.output.source_total_lines = 10_000;
    app.view_state.output.history_window_tail_offset = 0;
    app.view_state.dirty.clear_output();

    let effects = app.handle_mouse_event(scroll_down(), Rect::new(0, 0, 80, 10));

    assert!(effects.is_empty());
    assert_eq!(app.view_state.output.scroll_offset, 0);
    assert!(app.view_state.output.auto_scroll);
    assert_eq!(app.view_state.output.render_line_limit(), 1_000);
    assert!(app.view_state.dirty.output);
}

#[test]
fn ordinary_click_on_link_begins_output_selection_without_opening_url() {
    let mut app = app_with_link();
    let effects = app.handle_mouse_event(left_click(KeyModifiers::NONE), Rect::new(0, 0, 80, 10));

    assert!(effects.is_empty());
    assert!(app.view_state.output.is_selecting());
}

#[test]
fn super_click_on_link_opens_url_without_starting_selection() {
    let mut app = app_with_link();
    let effects = app.handle_mouse_event(left_click(KeyModifiers::SUPER), Rect::new(0, 0, 80, 10));

    assert_eq!(
        effects,
        vec![Effect::OpenUrl {
            url: "https://example.com/docs".into(),
            opener: LinkOpener::PreferTerminal,
        }]
    );
    assert!(!app.view_state.output.is_selecting());
}

#[test]
fn control_click_preserves_a_distinct_open_intent_even_with_alt() {
    let click = |modifiers| {
        app_with_link().handle_mouse_event(left_click(modifiers), Rect::new(0, 0, 80, 10))
    };
    let system = click(KeyModifiers::CONTROL);
    assert_ne!(system, click(KeyModifiers::ALT));
    assert_eq!(system, click(KeyModifiers::CONTROL | KeyModifiers::ALT));
}

#[test]
fn control_click_on_link_opens_url_without_starting_selection() {
    let mut app = app_with_link();
    let effects =
        app.handle_mouse_event(left_click(KeyModifiers::CONTROL), Rect::new(0, 0, 80, 10));

    assert_eq!(
        effects,
        vec![Effect::OpenUrl {
            url: "https://example.com/docs".into(),
            opener: LinkOpener::System,
        }]
    );
    assert!(!app.view_state.output.is_selecting());
}

#[test]
fn alt_click_on_link_opens_url_without_starting_selection() {
    let mut app = app_with_link();
    let effects = app.handle_mouse_event(left_click(KeyModifiers::ALT), Rect::new(0, 0, 80, 10));

    assert_eq!(
        effects,
        vec![Effect::OpenUrl {
            url: "https://example.com/docs".into(),
            opener: LinkOpener::PreferTerminal,
        }]
    );
    assert!(!app.view_state.output.is_selecting());
}

#[test]
fn plain_click_on_link_starts_selection_without_opening_url() {
    let mut app = app_with_link();
    let effects = app.handle_mouse_event(left_click(KeyModifiers::NONE), Rect::new(0, 0, 80, 10));

    assert!(effects.is_empty());
    assert!(app.view_state.output.is_selecting());
}

fn app_with_table() -> App {
    let mut app = App::new(
        "test-session".into(),
        PathBuf::from("/workspace"),
        "test-model".into(),
    );
    let area = Rect::new(0, 0, 80, 10);
    app.layout.output_area_rect = area;
    app.output_area.replace_document(RenderedDocument {
        blocks: vec![RenderedBlock {
            block_id: "table".into(),
            lines: Rc::new(vec![
                RenderedLine::new(vec![Span::raw(" Name │ Value ")]).with_table_row_fixture(0),
                RenderedLine::new(vec![Span::raw("──────┼───────")]),
                RenderedLine::new(vec![Span::raw(" foo  │ bar   ")]).with_table_row_fixture(1),
            ]),
        }],
        root_group_block_counts: Vec::new(),
        block_line_ends: Vec::new(),
    });
    app.output_area.screen_line_map = vec![
        (0, sdk::CharIdx::new(0), sdk::CharIdx::new(17)),
        (1, sdk::CharIdx::new(0), sdk::CharIdx::new(14)),
        (2, sdk::CharIdx::new(0), sdk::CharIdx::new(14)),
    ];
    app
}

fn mouse_event(kind: MouseEventKind, row: u16, column: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn table_drag_copies_rectangular_cells_with_tabs() {
    let mut app = app_with_table();
    let area = app.layout.output_area_rect;

    // 按下在数据行第 0 列（'f'）。
    app.handle_mouse_event(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 1),
        area,
    );
    assert!(app.view_state.output.is_cell_selecting());

    // 拖到第 1 列（'b'）。
    app.handle_mouse_event(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 2, 8),
        area,
    );

    let effects = app.handle_mouse_event(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 2, 8),
        area,
    );

    assert_eq!(
        effects,
        vec![Effect::CopyToClipboard {
            text: "foo\tbar".to_string()
        }]
    );
    assert!(!app.view_state.output.is_cell_selecting());
}

#[test]
fn table_click_with_modifier_keeps_char_selection() {
    let mut app = app_with_table();
    let area = app.layout.output_area_rect;

    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: 2,
        modifiers: KeyModifiers::ALT,
    };
    app.handle_mouse_event(event, area);

    assert!(!app.view_state.output.is_cell_selecting());
    assert!(app.view_state.output.is_selecting());
}
