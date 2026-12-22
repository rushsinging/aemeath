use std::collections::HashMap;
use std::sync::Arc;

use super::item::{OutputTimelineItem, TimelineToolCallRef};

#[derive(Clone, Debug, Default)]
pub(super) struct ToolPresenceIndex {
    tool_calls: HashMap<TimelineToolCallRef, usize>,
    tool_results: HashMap<TimelineToolCallRef, usize>,
    orphans: HashMap<String, usize>,
}

impl ToolPresenceIndex {
    pub(super) fn clear(&mut self) {
        self.tool_calls.clear();
        self.tool_results.clear();
        self.orphans.clear();
    }

    pub(super) fn add_item(&mut self, item: &OutputTimelineItem) {
        if let Some(key) = ToolPresenceKey::for_item(item) {
            self.add(key);
        }
    }

    pub(super) fn add(&mut self, key: ToolPresenceKey) {
        match key {
            ToolPresenceKey::ToolCall(reference) => {
                *self.tool_calls.entry(reference).or_default() += 1;
            }
            ToolPresenceKey::ToolResult(reference) => {
                *self.tool_results.entry(reference).or_default() += 1;
            }
            ToolPresenceKey::Orphan(id) => {
                *self.orphans.entry(id).or_default() += 1;
            }
        }
    }

    pub(super) fn remove(&mut self, key: ToolPresenceKey) {
        match key {
            ToolPresenceKey::ToolCall(reference) => {
                decrement_presence_count(&mut self.tool_calls, reference);
            }
            ToolPresenceKey::ToolResult(reference) => {
                decrement_presence_count(&mut self.tool_results, reference);
            }
            ToolPresenceKey::Orphan(id) => {
                decrement_presence_count(&mut self.orphans, id);
            }
        }
    }

    pub(super) fn contains_tool_call(&self, reference: &TimelineToolCallRef) -> bool {
        self.tool_calls.contains_key(reference)
    }

    pub(super) fn contains_tool_result(&self, reference: &TimelineToolCallRef) -> bool {
        self.tool_results.contains_key(reference)
    }

    pub(super) fn contains_orphan(&self, id: &str) -> bool {
        self.orphans.contains_key(id)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ToolPresenceKey {
    ToolCall(TimelineToolCallRef),
    ToolResult(TimelineToolCallRef),
    Orphan(String),
}

impl ToolPresenceKey {
    pub(super) fn for_item(item: &OutputTimelineItem) -> Option<Self> {
        match item {
            OutputTimelineItem::ToolCall { reference } => Some(Self::ToolCall(reference.clone())),
            OutputTimelineItem::ToolResult { reference } => {
                Some(Self::ToolResult(reference.clone()))
            }
            OutputTimelineItem::OrphanToolResult { id, .. } => Some(Self::Orphan(id.clone())),
            _ => None,
        }
    }
}

fn decrement_presence_count<PresenceKey>(counts: &mut HashMap<PresenceKey, usize>, key: PresenceKey)
where
    PresenceKey: Eq + std::hash::Hash,
{
    let should_remove = {
        let Some(count) = counts.get_mut(&key) else {
            return;
        };
        if *count <= 1 {
            true
        } else {
            *count -= 1;
            false
        }
    };
    if should_remove {
        counts.remove(&key);
    }
}

pub(super) fn register_item_position(
    positions_by_item_id: &mut HashMap<Arc<str>, Vec<usize>>,
    position: usize,
    item_id: &Arc<str>,
) {
    let positions = positions_by_item_id.entry(Arc::clone(item_id)).or_default();
    let insertion_index = positions.partition_point(|existing| *existing < position);
    positions.insert(insertion_index, position);
}

pub(super) fn unregister_item_position(
    positions_by_item_id: &mut HashMap<Arc<str>, Vec<usize>>,
    position: usize,
    item_id: &Arc<str>,
) {
    let is_empty = {
        let Some(positions) = positions_by_item_id.get_mut(item_id) else {
            return;
        };
        if let Some(index) = positions.iter().position(|existing| *existing == position) {
            positions.remove(index);
        }
        positions.is_empty()
    };
    if is_empty {
        positions_by_item_id.remove(item_id);
    }
}

pub(super) fn shift_positions_down(
    item_ids_by_position: &[Arc<str>],
    positions_by_item_id: &mut HashMap<Arc<str>, Vec<usize>>,
    start: usize,
    end: usize,
) {
    let moved = &item_ids_by_position[end];
    unregister_item_position(positions_by_item_id, start, moved);
    for (position, id) in item_ids_by_position
        .iter()
        .enumerate()
        .take(end)
        .skip(start)
    {
        shift_position(positions_by_item_id, id, position + 1, position);
    }
    register_item_position(positions_by_item_id, end, moved);
}

pub(super) fn shift_positions_up(
    item_ids_by_position: &[Arc<str>],
    positions_by_item_id: &mut HashMap<Arc<str>, Vec<usize>>,
    start: usize,
    end: usize,
) {
    let moved = &item_ids_by_position[start];
    unregister_item_position(positions_by_item_id, end, moved);
    for (offset, id) in item_ids_by_position[start + 1..=end]
        .iter()
        .enumerate()
        .rev()
    {
        let position = start + offset;
        shift_position(positions_by_item_id, id, position, position + 1);
    }
    register_item_position(positions_by_item_id, start, moved);
}

fn shift_position(
    index: &mut HashMap<Arc<str>, Vec<usize>>,
    id: &Arc<str>,
    old: usize,
    new: usize,
) {
    let positions = index.get_mut(id).expect("timeline item is indexed");
    let slot = positions
        .binary_search(&old)
        .expect("timeline position is indexed");
    positions[slot] = new;
}
