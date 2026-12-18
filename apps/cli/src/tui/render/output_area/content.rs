impl super::OutputArea {
    /// 清空所有内容
    pub fn clear(&mut self) {
        self.document = Default::default();
        self.ask_focus_line = None;
        self.prompts = Default::default();
        self.folded_newer_lines = 0;
        self.queued_layout = Default::default();
        self.reset_runtime_state();
    }

    /// 重置输出区域的运行态临时数据
    pub fn reset_runtime_state(&mut self) {
        self.screen_line_map.clear();
        self.visible_links.clear();
        self.todo_subject_cache.clear();
    }
}
