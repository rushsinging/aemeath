use super::App;
use crate::tui::model::conversation::intent::*;
use crate::tui::model::runtime::status_notice::StatusNotice;
use crate::tui::update::intent::AgentIntent;

impl App {
    /// Reset per-conversation runtime state while preserving model/provider/session environment.
    pub(crate) fn reset_runtime_state(&mut self) {
        self.chat.reset_runtime_state();
        // 单一真相源：清空 ConversationModel，使输出文档随之回到空状态。
        self.model.conversation.reset();
        self.model.display_history.clear();
        self.layout.close_drilldown();
        // reset 后 revision 会归零；同时重置 retained cursor/window index，避免复用旧窗口。
        self.output_view = super::OutputViewState::default();
        self.mark_output_dirty();
        self.output_area.reset_runtime_state();
        // 滚动真相归 view_state：清空时同步复位，避免下一帧 adapter 用旧滚动态覆盖 widget。
        self.view_state.output.scroll_to_bottom();
        // 选区真相同样归 view_state：清空时一并清三区选区，避免下一帧 adapter 用旧选区复活 widget 镜像。
        self.view_state.output.clear_selection();
        self.view_state.status_sel.clear_selection();
        self.view_state.input_sel.clear_selection();
        self.apply_agent_intent(AgentIntent::Conversation(
            ConversationIntent::SetStatusNotice(SetStatusNotice(StatusNotice::ready())),
        ));
        // Reset 事件由 runtime gate 处理（清 chain + clear_tasks）。
        self.apply_agent_intent(AgentIntent::Conversation(
            ConversationIntent::UpdateTaskLines(UpdateTaskLines(Vec::new())),
        ));
    }
    pub fn set_commands(
        &mut self,
        catalog: std::sync::Arc<dyn sdk::CommandCatalogPort>,
        router: std::sync::Arc<dyn sdk::CommandRouterPort>,
    ) {
        self.command_catalog = Some(catalog);
        self.command_router = Some(router);
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
