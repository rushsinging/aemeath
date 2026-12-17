use super::conversation::resumed_history::{
    ResumedHistoryBacking, ResumedHistoryItem, ResumedHistoryStep,
};
use crate::tui::adapter::runtime_view::TuiDisplayHistoryWindow;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DisplayHistoryModel {
    backing: ResumedHistoryBacking,
    pending_drilldown: Option<std::sync::Arc<str>>,
}

impl DisplayHistoryModel {
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn replace(&mut self, backing: ResumedHistoryBacking) {
        self.cancel_drilldown();
        self.backing = backing;
    }

    /// 每次请求独占一个分配，即使重开同一子会话，旧结果也不能消费新请求。
    pub(crate) fn begin_drilldown(&mut self, id: String) -> std::sync::Arc<str> {
        let request = std::sync::Arc::<str>::from(id);
        self.pending_drilldown = Some(request.clone());
        request
    }

    pub(crate) fn cancel_drilldown(&mut self) {
        self.pending_drilldown = None;
    }

    pub(crate) fn finish_drilldown(&mut self, request: &std::sync::Arc<str>) -> bool {
        self.pending_drilldown
            .take_if(|pending| std::sync::Arc::ptr_eq(pending, request))
            .is_some()
    }

    pub(crate) fn step(&self, index: usize) -> Option<&ResumedHistoryStep> {
        self.backing.step(index)
    }

    #[cfg(test)]
    pub(crate) fn loaded_step_count_for_test(&self) -> usize {
        self.backing.loaded_step_count_for_test()
    }

    pub(crate) fn latest_sub_run_session_id(&self) -> Option<String> {
        self.backing.latest_sub_run_session_id()
    }

    pub(crate) fn last_indexed_input(&self, step_index: usize) -> Option<&str> {
        self.backing.last_indexed_input(step_index)
    }

    pub(crate) fn items(&self) -> &[ResumedHistoryItem] {
        self.backing.items()
    }

    pub(crate) fn item(&self, id: &str) -> Option<&ResumedHistoryItem> {
        self.backing.item(id)
    }

    pub(crate) fn window_request(
        &self,
        item_ids: &[String],
    ) -> Option<sdk::DisplayHistoryWindowRequest> {
        self.backing.history_window_request(item_ids)
    }

    pub(crate) fn apply_window(&mut self, window: TuiDisplayHistoryWindow) -> bool {
        self.backing.apply_window(window)
    }
}
