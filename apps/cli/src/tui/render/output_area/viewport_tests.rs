use super::OutputArea;
use crate::tui::render::output::document_renderer::OutputDocumentRenderer;
use crate::tui::render::output::rendered::{RenderedBlock, RenderedDocument, RenderedLine};
use crate::tui::render::output_area::selection::output_selection_view_for_test;
use crate::tui::render::theme;
use crate::tui::view_model::output::AskUserCompletionView;
use crate::tui::view_model::{
    AskUserBatchBlockView, AskUserPhaseView, BlockNode, LiveStatusViewModel, OutputBlockKind,
    OutputViewModel, SemanticStyle, TextBlockView,
};
use crate::tui::view_state::OutputViewState;
use ratatui::{buffer::Buffer, layout::Rect, text::Span};
use std::rc::Rc;

fn conversation(messages: &[(bool, &str)], width: u16) -> OutputArea {
    let roots = messages
        .iter()
        .enumerate()
        .map(|(index, &(user, text))| {
            let block_id = format!("message-{index}");
            let text = TextBlockView {
                key: block_id.clone(),
                text: text.into(),
                style: SemanticStyle::Normal,
            };
            let kind = if user {
                OutputBlockKind::UserMessage(text)
            } else {
                OutputBlockKind::AssistantMessage(text)
            };
            BlockNode {
                block_id,
                block_version: kind.cache_version(),
                kind,
                children: Vec::new(),
            }
        })
        .collect();
    let model = OutputViewModel::from_roots(roots, 1);
    let document = OutputDocumentRenderer::default()
        .render_tree(&model, width - super::SCROLLBAR_RESERVE_COLS);
    let mut output = OutputArea::new();
    output.replace_window(document, &model);
    output
}

fn row(buffer: &Buffer, y: u16) -> String {
    use ratatui::buffer::CellWidth;
    let mut text = String::new();
    let mut column = buffer.area.left();
    while column < buffer.area.right() {
        let symbol = buffer[(column, y)].symbol();
        text.push_str(symbol);
        column += symbol.cell_width().max(1);
    }
    text.trim_end().to_owned()
}

fn paint(output: &mut OutputArea, rect: Rect, offset: usize) -> Buffer {
    let view = OutputViewState {
        last_visible_height: rect.height.into(),
        scroll_offset: offset,
        auto_scroll: offset == 0,
        ..Default::default()
    };
    let mut buffer = Buffer::empty(rect);
    output.render(rect, &mut buffer, &view, &LiveStatusViewModel::default());
    buffer
}

#[test]
fn sticky_prompt_keeps_tail_and_maps_selection_and_link_below_it() {
    let rect = Rect::new(2, 4, 36, 4);
    let mut output = conversation(
        &[
            (true, "如何检查"),
            (
                false,
                "intro\n\nmore\n\n[docs](https://example.org)\n\ntail",
            ),
        ],
        rect.width,
    );
    let buffer = paint(&mut output, rect, 0);
    assert!(row(&buffer, 4).contains("如何检查"));
    assert_eq!(buffer[(rect.right() - 3, 4)].bg, theme::USER_BG);
    assert!(row(&buffer, 7).contains("tail"));
    let status = LiveStatusViewModel::default();
    assert!(output.screen_to_anchor(4, 4, &rect, &status).is_none());
    assert!(output.link_at(4, 4, &rect).is_none());
    assert_eq!(
        output.drag_boundary_anchor(4, &rect),
        output.screen_to_anchor(5, 2, &rect, &status)
    );
    let link = output.visible_links.first().expect("visible link");
    assert!(row(&buffer, link.row).contains("docs"));
    assert_eq!(
        output.link_at(link.row, link.columns.start, &rect),
        Some("https://example.org")
    );
    let start = output
        .screen_to_anchor(link.row, link.columns.start, &rect, &status)
        .unwrap();
    let end = output
        .screen_to_anchor(link.row, link.columns.end, &rect, &status)
        .unwrap();
    let selection = output_selection_view_for_test(start, end);
    assert_eq!(
        output
            .selected_text_for_view(&selection, &status)
            .as_deref(),
        Some("docs")
    );
}

#[test]
fn sticky_prompt_follows_history_and_never_duplicates_a_visible_question() {
    let rect = Rect::new(0, 0, 36, 4);
    let response = "one\n\ntwo\n\nthree\n\nfour\n\nfive";
    let mut output = conversation(
        &[
            (true, "first"),
            (false, response),
            (true, "second"),
            (false, response),
        ],
        rect.width,
    );
    let second = output.document().block_line_ends[1];
    let total = output.document().total_lines();
    let latest = paint(&mut output, rect, 0);
    assert!(row(&latest, 0).contains("second"));
    let older = paint(&mut output, rect, total - second);
    assert!(row(&older, 0).contains("first"));
    for offset in 0..=total - 4 {
        let frame = paint(&mut output, rect, offset);
        for question in ["first", "second"] {
            assert!(
                (0..4)
                    .filter(|y| row(&frame, *y).contains(question))
                    .count()
                    <= 1
            );
        }
    }
    let top = paint(&mut output, rect, total - 4);
    assert_eq!(output.screen_line_map[0].0, 0);
    assert_eq!(row(&top, 0), "");
}

#[test]
fn sticky_prompt_ellipsizes_wide_text_and_gives_the_last_row_to_body() {
    let mut output = conversation(
        &[
            (true, "需要核对的中文问题很长\n下一行"),
            (false, "a\n\nb\n\nc\n\nend"),
        ],
        14,
    );
    let frame = paint(&mut output, Rect::new(0, 0, 14, 3), 0);
    assert!(row(&frame, 0).contains("需要"));
    assert!(row(&frame, 0).ends_with('…'));
    assert_eq!(frame[(12, 0)].symbol(), " ");
    assert!(row(&paint(&mut output, Rect::new(0, 0, 14, 1), 0), 0).contains("end"));
}

#[test]
fn scrollbar_appears_only_on_manual_scroll_and_tracks_both_extremes() {
    let rect = Rect::new(1, 2, 20, 6);
    let mut output = OutputArea::new();
    output.set_plain_document_lines(18);
    let mut view = OutputViewState {
        last_visible_height: 6,
        ..Default::default()
    };
    let mut buffer = Buffer::empty(rect);
    let status = LiveStatusViewModel::default();
    output.render(rect, &mut buffer, &view, &status);
    assert_eq!(buffer[(20, 7)].symbol(), " ");
    view.scroll_up(12, 18);
    output.render(rect, &mut buffer, &view, &status);
    assert_eq!(buffer[(20, 2)].symbol(), "┃");
    assert_eq!(buffer[(20, 3)].symbol(), "┃");
    assert_eq!(buffer[(20, 4)].symbol(), "│");
    assert_eq!(buffer[(19, 2)].symbol(), " ");
    view.scroll_down(12);
    output.render(rect, &mut buffer, &view, &status);
    assert_eq!(buffer[(20, 2)].symbol(), "│");
    assert_eq!(buffer[(20, 7)].symbol(), "┃");
    // 请求落在完整保留的长回答内部，不能把请求偏移再计入窗口外行数。
    view.history_window_tail_offset = 12;
    view.auto_scroll = false;
    output.render(rect, &mut buffer, &view, &status);
    assert_eq!(buffer[(20, 7)].symbol(), "┃");
    view.history_window_tail_offset = 0;
    output.set_plain_document_lines(5);
    output.render(rect, &mut buffer, &view, &status);
    assert!((2..8).all(|y| buffer[(20, y)].symbol() == " "));
}

fn active_ask_model() -> OutputViewModel {
    let kind = OutputBlockKind::AskUserBatch(AskUserBatchBlockView {
        key: "ask".into(),
        slots: Vec::new(),
        active_index: 0,
        phase: AskUserPhaseView::Answering,
        cursor: 0,
        selected: Vec::new(),
        chat_input_active: false,
        chat_input_text: String::new(),
        chat_input_cursor: 0,
        confirm_cursor: 0,
        completion: AskUserCompletionView::Active,
    });
    let block_version = kind.cache_version();
    OutputViewModel::from_roots(
        vec![BlockNode {
            block_id: "ask".into(),
            block_version,
            kind,
            children: Vec::new(),
        }],
        1,
    )
}

#[test]
fn ask_focus_line_index_uses_final_document_coordinates() {
    let document = RenderedDocument::new(vec![RenderedBlock {
        block_id: "ask".into(),
        lines: Rc::new(vec![
            RenderedLine::new(vec![Span::raw("question")]),
            RenderedLine::new(vec![Span::raw("option")]).with_ask_focus(true),
            RenderedLine::new(vec![Span::raw("hint")]),
        ]),
    }]);
    let mut output = OutputArea::new();
    output.replace_window(document, &active_ask_model());
    assert_eq!(output.ask_focus_line(), Some(1));

    output.clear();
    assert_eq!(output.ask_focus_line(), None);
}

#[test]
fn sticky_prompt_rows_matches_rendered_header_occupancy() {
    let rect = Rect::new(0, 0, 36, 4);
    let response = "one\n\ntwo\n\nthree\n\nfour\n\nfive";
    let output = conversation(
        &[
            (true, "first"),
            (false, response),
            (true, "second"),
            (false, response),
        ],
        rect.width,
    );
    let second = output.document().block_line_ends[1];
    let total = output.document().total_lines();

    assert_eq!(
        output.sticky_prompt_rows((second - 4)..second, rect.width, false),
        1
    );
    assert_eq!(
        output.sticky_prompt_rows((total - 4)..total, rect.width, true),
        1
    );
    assert_eq!(output.sticky_prompt_rows(0..4, rect.width, false), 0);
    assert_eq!(
        output.sticky_prompt_rows((total - 4)..(total - 3), rect.width, true),
        0
    );
    assert_eq!(output.sticky_prompt_rows((total - 4)..total, 3, true), 0);
}
