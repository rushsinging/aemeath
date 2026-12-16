//! 只保留当前视口中的文件。文件系统访问只发生在后台任务，绘制只读取已验证的 URI。
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use tokio::task::JoinSet;
use url::Url;

use crate::tui::effect::constants::{FILE_LINK_BATCH, FILE_LINK_RECHECK};
use crate::tui::effect::open_target::{resolve_open_target, OpenTarget};
use crate::tui::model::workspace_provider::WorkspaceProvider;
use crate::tui::render::output_area::ScreenLink;
use crate::tui::view_model::link::{parse_link, LinkTarget};

struct Entry {
    id: u64,
    uri: Option<Rc<str>>,
    check_at: Instant,
    visible: bool,
}

struct Resolution {
    raw: String,
    id: u64,
    uri: Option<String>,
}

#[derive(Default)]
pub(super) struct FileLinks {
    workspace: Option<WorkspaceProvider>,
    entries: HashMap<Rc<str>, Entry>,
    next_id: u64,
    worker: JoinSet<Vec<Resolution>>,
    pub(super) changed: bool,
}

impl FileLinks {
    pub(super) fn target(&self, raw: &str) -> Option<Rc<str>> {
        self.entries.get(raw)?.uri.clone()
    }

    pub(super) fn matches(&self, current: &WorkspaceProvider) -> bool {
        self.workspace.as_ref().is_some_and(|previous| {
            previous.revision() == current.revision()
                && previous.workspace_root() == current.workspace_root()
                && previous.path_base() == current.path_base()
                && previous.cwd() == current.cwd()
        })
    }

    pub(super) fn sync(
        &mut self,
        workspace: &WorkspaceProvider,
        visible: &[ScreenLink],
        now: Instant,
    ) {
        if !self.matches(workspace) {
            self.entries.clear();
            self.workspace = Some(workspace.clone());
        }
        for entry in self.entries.values_mut() {
            entry.visible = false;
        }
        for link in visible {
            if let Some(entry) = self.entries.get_mut(&link.url) {
                entry.visible = true;
            } else if matches!(parse_link(&link.url), Some(LinkTarget::Local { .. })) {
                self.next_id = self.next_id.wrapping_add(1);
                self.entries.insert(
                    link.url.clone(),
                    Entry {
                        id: self.next_id,
                        uri: None,
                        check_at: now,
                        visible: true,
                    },
                );
            }
        }
        self.entries.retain(|_, entry| entry.visible);
    }

    pub(super) fn pending(&self) -> bool {
        !self.worker.is_empty()
    }

    pub(super) fn start(&mut self, now: Instant) {
        if self.pending() || self.entries.is_empty() {
            return;
        }
        let Some(workspace) = self.workspace.as_ref() else {
            return;
        };
        let batch: Vec<_> = self
            .entries
            .iter_mut()
            .filter(|(_, entry)| entry.check_at <= now)
            .take(FILE_LINK_BATCH)
            .map(|(raw, entry)| {
                entry.check_at = now + FILE_LINK_RECHECK;
                (raw.to_string(), entry.id)
            })
            .collect();
        if batch.is_empty() {
            return;
        }
        let workspace = workspace.clone();
        self.worker.spawn_blocking(move || {
            let process_cwd = std::env::current_dir().ok();
            batch
                .into_iter()
                .map(|(raw, id)| {
                    let uri = match resolve_open_target(
                        &raw,
                        workspace.workspace_root(),
                        workspace.path_base(),
                        workspace.cwd(),
                        process_cwd.as_deref(),
                    ) {
                        Ok(OpenTarget::Local { resolved, .. })
                            if resolved.is_file()
                                && resolved
                                    .to_str()
                                    .is_some_and(|path| !path.chars().any(char::is_control)) =>
                        {
                            Url::from_file_path(resolved).ok().map(String::from)
                        }
                        _ => None,
                    };
                    Resolution { raw, id, uri }
                })
                .collect()
        });
    }

    pub(super) async fn receive(&mut self) {
        let Some(Ok(results)) = self.worker.join_next().await else {
            return;
        };
        for result in results {
            // 即使旧工作区和新工作区显示同名文件，也只有连续可见的同一条目能接收结果。
            if let Some(entry) = self.entries.get_mut(result.raw.as_str()) {
                if entry.id == result.id && entry.uri.as_deref() != result.uri.as_deref() {
                    entry.uri = result.uri.map(Rc::from);
                    self.changed = true;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "file_links_tests.rs"]
mod tests;
