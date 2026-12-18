use super::App;
use crate::tui::app::state::TerminalSize;

impl App {
    pub(crate) fn handle_resize(&mut self, width: u16, height: u16) {
        let size = TerminalSize { width, height };
        let expected_text_width = (width as usize).saturating_sub(2);
        if self.layout.last_terminal_size == Some(size)
            && self.output_area.term_width == expected_text_width
        {
            return;
        }

        self.layout.last_terminal_size = Some(size);
        // 先让当前问卷回到待渲染的历史窗口，再按新尺寸定位焦点行。
        if self.model.conversation.ask_user_slot_count().is_some() {
            self.view_state.output.request_ask_focus_visible();
        }
        // 垂直布局不变式：output 区域宽度恒等于终端宽度。这里立即同步 rect，使紧随
        // resize 之后的 document 重建拿到新宽度，而不是等 draw 结束后的 update_areas。
        self.layout.output_area_rect.width = width;
        self.output_area.handle_resize(width);
        let mut area = self.layout.output_area_rect;
        area.height = area.height.max(height.saturating_sub(7));
        let visible_height = self
            .output_area
            .visible_height(area, &self.live_status_view_model());
        self.view_state
            .output
            .sync_document_metrics(self.output_area.document().total_lines(), visible_height);
        // 选区真相归 view_state：resize 时清三区选区真相，否则 widget 的镜像清空会被下一帧
        // adapter 用旧 view_state 选区复活（resize 仅作用于 widget 镜像，不动真相）。
        self.view_state.output.clear_selection();
        self.view_state.status_sel.clear_selection();
        self.view_state.input_sel.clear_selection();
        // resize 改变渲染宽度 → document 必须按新宽度重 wrap（仅 refresh 能做）。
        // 显式标脏 output，不再依赖 SpinnerTick 每帧标脏的便车（A1 后 idle 不再标脏）。
        self.mark_output_dirty();
    }
}

#[cfg(test)]
#[path = "resize_tests.rs"]
mod tests;
