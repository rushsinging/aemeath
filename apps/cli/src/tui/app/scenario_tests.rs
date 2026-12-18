#![cfg(test)]

mod agent_activity;
mod ask_user_back;
mod ask_user_paste;
mod chat;
mod completion;
mod config_status;
mod driver;
mod frame_performance;
mod harness;
mod history_window;
mod hook_notice;
mod image_paste;
mod input;
mod interaction;
mod links;
mod markdown_spacing;
mod mermaid;
mod p1;
mod resume_sdk_delivery;
mod snapshot;
mod startup;
mod terminal_notification;

fn test_workspace() -> crate::tui::adapter::tui_runtime_event::TuiWorkspaceSnapshot {
    crate::tui::adapter::tui_runtime_event::TuiWorkspaceSnapshot {
        path_base: "/workspace".into(),
        workspace_root: "/workspace".into(),
        context_stack: Vec::new(),
    }
}
