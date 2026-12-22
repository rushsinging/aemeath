use std::collections::HashMap;
use std::sync::Arc;

use super::item::{
    tool_call_item_id, tool_result_item_id, OutputTimelineItem, TimelineToolCallRef,
};
use super::position_index::{
    register_item_position, shift_positions_down, shift_positions_up, unregister_item_position,
    ToolPresenceIndex, ToolPresenceKey,
};
use crate::tui::model::conversation::ids::{ChatId, ChatRunId, ToolCallId};
use crate::tui::model::conversation::output_view_change::OutputViewChange;

#[derive(Clone, Debug, Default)]
pub struct OutputTimelineModel {
    items: Vec<OutputTimelineItem>,
    pending_view_changes: Vec<OutputViewChange>,
    /// ToolCall / ToolResult / OrphanToolResult 存在性计数：push/retain/update 维护，move 不破坏。
    tool_presence: ToolPresenceIndex,
    /// item 展示 id 按位置缓存；工具项动态 id 只在 push / 修改 id 时生成。
    item_ids_by_position: Vec<Arc<str>>,
    /// 展示 id -> 升序位置列表；重复 id 保留全部位置，item() 取最小位置（首个匹配）。
    positions_by_item_id: HashMap<Arc<str>, Vec<usize>>,
}

impl PartialEq for OutputTimelineModel {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items && self.pending_view_changes == other.pending_view_changes
    }
}

impl Eq for OutputTimelineModel {}

impl OutputTimelineModel {
    pub fn items(&self) -> &[OutputTimelineItem] {
        &self.items
    }

    #[cfg(test)]
    pub(crate) fn reset_identity_read_count(&self) {
        super::item::ID_READS.set(0);
    }

    #[cfg(test)]
    pub(crate) fn identity_read_count(&self) -> usize {
        super::item::ID_READS.get()
    }

    pub fn item(&self, id: &str) -> Option<&OutputTimelineItem> {
        let position = *self.positions_by_item_id.get(id)?.first()?;
        debug_assert!(self
            .item_ids_by_position
            .get(position)
            .is_some_and(|cached_id| cached_id.as_ref() == id));
        self.items.get(position)
    }

    pub(crate) fn update_item<R>(
        &mut self,
        id: &str,
        update: impl FnOnce(&mut OutputTimelineItem) -> R,
    ) -> Option<R> {
        let position = *self.positions_by_item_id.get(id)?.first()?;
        Some(self.update_item_at(position, update))
    }

    pub(crate) fn update_first_matching<R>(
        &mut self,
        mut predicate: impl FnMut(&OutputTimelineItem) -> bool,
        update: impl FnOnce(&mut OutputTimelineItem) -> R,
    ) -> Option<R> {
        let position = self.items.iter().position(&mut predicate)?;
        Some(self.update_item_at(position, update))
    }

    pub(crate) fn update_last<R>(
        &mut self,
        update: impl FnOnce(&mut OutputTimelineItem) -> R,
    ) -> Option<R> {
        let position = self.items.len().checked_sub(1)?;
        Some(self.update_item_at(position, update))
    }

    fn update_item_at<R>(
        &mut self,
        position: usize,
        update: impl FnOnce(&mut OutputTimelineItem) -> R,
    ) -> R {
        let previous_tool_key = ToolPresenceKey::for_item(&self.items[position]);
        let result = update(&mut self.items[position]);
        let changed_id = {
            let current_id = self.items[position].id();
            if current_id.as_ref() == self.item_ids_by_position[position].as_ref() {
                None
            } else {
                Some(Arc::<str>::from(current_id.as_ref()))
            }
        };
        if let Some(new_id) = changed_id {
            let previous_id = Arc::clone(&self.item_ids_by_position[position]);
            unregister_item_position(&mut self.positions_by_item_id, position, &previous_id);
            register_item_position(&mut self.positions_by_item_id, position, &new_id);
            self.item_ids_by_position[position] = new_id;
        }
        let current_tool_key = ToolPresenceKey::for_item(&self.items[position]);
        if previous_tool_key != current_tool_key {
            if let Some(previous_key) = previous_tool_key {
                self.tool_presence.remove(previous_key);
            }
            if let Some(current_key) = current_tool_key {
                self.tool_presence.add(current_key);
            }
        }
        result
    }

    pub(crate) fn take_pending_view_changes(&mut self) -> Vec<OutputViewChange> {
        std::mem::take(&mut self.pending_view_changes)
    }

    pub fn push(&mut self, item: OutputTimelineItem) {
        let item_id = item.id().into_owned();
        self.tool_presence.add_item(&item);
        let position = self.items.len();
        let cached_id = Arc::<str>::from(item_id.as_str());
        register_item_position(&mut self.positions_by_item_id, position, &cached_id);
        self.item_ids_by_position.push(cached_id);
        self.items.push(item);
        self.pending_view_changes
            .push(OutputViewChange::Append { item_id });
    }

    pub fn retain<F>(&mut self, mut keep: F)
    where
        F: FnMut(&OutputTimelineItem) -> bool,
    {
        {
            let Self {
                items,
                pending_view_changes,
                item_ids_by_position,
                ..
            } = self;
            let mut kept_items = Vec::with_capacity(items.len());
            let mut kept_ids = Vec::with_capacity(item_ids_by_position.len());
            let mut removed_ids = Vec::new();
            for (item, item_id) in items.drain(..).zip(item_ids_by_position.drain(..)) {
                if keep(&item) {
                    kept_items.push(item);
                    kept_ids.push(item_id);
                } else {
                    removed_ids.push(item_id.to_string());
                }
            }
            *items = kept_items;
            *item_ids_by_position = kept_ids;
            if removed_ids.is_empty() {
                return;
            }
            pending_view_changes.extend(
                removed_ids
                    .into_iter()
                    .map(|item_id| OutputViewChange::Remove { item_id }),
            );
        }
        self.rebuild_index();
    }

    fn rebuild_index(&mut self) {
        let Self {
            items,
            tool_presence,
            item_ids_by_position,
            positions_by_item_id,
            ..
        } = self;
        debug_assert_eq!(items.len(), item_ids_by_position.len());
        tool_presence.clear();
        positions_by_item_id.clear();
        positions_by_item_id.reserve(item_ids_by_position.len());
        for (position, item) in items.iter().enumerate() {
            tool_presence.add_item(item);
            let item_id = &item_ids_by_position[position];
            if let Some(positions) = positions_by_item_id.get_mut(item_id) {
                positions.push(position);
            } else {
                positions_by_item_id.insert(Arc::clone(item_id), vec![position]);
            }
        }
    }

    pub fn contains_tool_call(&self, chat_id: &ChatId, run_id: &ChatRunId, id: &str) -> bool {
        let reference = TimelineToolCallRef::new(
            chat_id.clone(),
            run_id.clone(),
            ToolCallId::from_legacy_or_new(id),
        );
        self.tool_presence.contains_tool_call(&reference)
    }

    #[cfg(test)]
    pub fn contains_tool_result(&self, chat_id: &ChatId, run_id: &ChatRunId, id: &str) -> bool {
        let reference = TimelineToolCallRef::new(
            chat_id.clone(),
            run_id.clone(),
            ToolCallId::from_legacy_or_new(id),
        );
        self.tool_presence.contains_tool_result(&reference)
    }

    /// OrphanToolResult 是否存在（key 为 provider tool id）。
    pub fn contains_orphan(&self, id: &str) -> bool {
        self.tool_presence.contains_orphan(id)
    }

    pub fn push_tool_call_ref(
        &mut self,
        chat_id: ChatId,
        run_id: ChatRunId,
        tool_call_id: ToolCallId,
    ) {
        let reference = TimelineToolCallRef::new(chat_id, run_id, tool_call_id);
        if !self.tool_presence.contains_tool_call(&reference) {
            self.push(OutputTimelineItem::ToolCall { reference });
        }
    }

    pub fn push_tool_result_ref(
        &mut self,
        chat_id: ChatId,
        run_id: ChatRunId,
        tool_call_id: ToolCallId,
    ) {
        let reference = TimelineToolCallRef::new(chat_id, run_id, tool_call_id);
        if !self.tool_presence.contains_tool_result(&reference) {
            self.push(OutputTimelineItem::ToolResult { reference });
        }
    }

    pub fn move_tool_result_after_tool_call(
        &mut self,
        chat_id: &ChatId,
        run_id: &ChatRunId,
        tool_call_id: &ToolCallId,
    ) {
        let reference =
            TimelineToolCallRef::new(chat_id.clone(), run_id.clone(), tool_call_id.clone());
        if !self.tool_presence.contains_tool_result(&reference) {
            return;
        }
        let Some(result_position) = self.tool_result_position(&reference) else {
            return;
        };
        let Some(call_position) = self.tool_call_position(&reference) else {
            return;
        };
        let result_id = Arc::clone(&self.item_ids_by_position[result_position]);
        // 只更新移动区间，避免逐次平移整个尾部。向右平移时从右向左更新，
        // 防止相邻重复 ID 在覆盖旧位置后被再次匹配。
        if result_position < call_position {
            let range = result_position..=call_position;
            self.items[range.clone()].rotate_left(1);
            self.item_ids_by_position[range].rotate_left(1);
            shift_positions_down(
                &self.item_ids_by_position,
                &mut self.positions_by_item_id,
                result_position,
                call_position,
            );
        } else if result_position > call_position + 1 {
            let range = call_position + 1..=result_position;
            self.items[range.clone()].rotate_right(1);
            self.item_ids_by_position[range].rotate_right(1);
            shift_positions_up(
                &self.item_ids_by_position,
                &mut self.positions_by_item_id,
                call_position + 1,
                result_position,
            );
        }
        let result_id = result_id.to_string();
        self.pending_view_changes.push(OutputViewChange::Remove {
            item_id: result_id.clone(),
        });
        self.pending_view_changes
            .push(OutputViewChange::Append { item_id: result_id });
    }

    fn tool_result_position(&self, reference: &TimelineToolCallRef) -> Option<usize> {
        let item_id = tool_result_item_id(reference);
        self.positions_by_item_id
            .get(item_id.as_str())?
            .iter()
            .copied()
            .find(|position| {
                matches!(
                    &self.items[*position],
                    OutputTimelineItem::ToolResult {
                        reference: candidate
                    } if candidate == reference
                )
            })
    }

    fn tool_call_position(&self, reference: &TimelineToolCallRef) -> Option<usize> {
        let item_id = tool_call_item_id(reference);
        self.positions_by_item_id
            .get(item_id.as_str())?
            .iter()
            .copied()
            .find(|position| {
                matches!(
                    &self.items[*position],
                    OutputTimelineItem::ToolCall {
                        reference: candidate
                    } if candidate == reference
                )
            })
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
