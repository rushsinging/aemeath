//! TaskData state ACL：从 `TaskAccess` 构造结构化 SDK 状态，以及 compact 使用的
//! typed 任务快照。LLM 任务变化提醒已改由 Context 从已提交 session 状态读取生成，
//! 不再在此渲染全表 reminder。
//!
//! 放在 business 层而非 core/client 层（COLA 分层：business 不可依赖 core，
//! core 可依赖 business；详见 `docs/design/02-architecture-guards.md`）。

use std::collections::HashMap;

use sdk::{
    TaskBatchStatusView, TaskBatchView, TaskItemStatusView, TaskItemView, TaskPriorityView,
    TaskStateView,
};
use share::config::TaskListConfig;
use task::{BatchStatusData, TaskAccess, TaskData, TaskIdData, TaskPriorityData, TaskStatusData};

/// 从 `TaskAccess` 的一次一致快照构造带 Session/revision 的完整结构化 TaskData state。
pub(crate) fn build_task_state_view(
    access: &dyn TaskAccess,
    session_id: impl Into<String>,
) -> TaskStateView {
    build_task_state_view_from_snapshot(&access.tracking_snapshot(), session_id)
}

/// 从已冻结的聚合快照单次构造 SDK 状态视图，不让 revision、当前批次与
/// 批次任务来自不同版本。
pub(crate) fn build_task_state_view_from_snapshot(
    snapshot: &task::TaskSnapshotData,
    session_id: impl Into<String>,
) -> TaskStateView {
    build_task_event_view(snapshot, session_id, None)
}

/// Only the completion event may show its just-archived batch. Normal reads
/// and restores continue to report no active list after automatic archival.
pub(crate) fn build_task_event_view(
    snapshot: &task::TaskSnapshotData,
    session_id: impl Into<String>,
    completed: Option<TaskIdData>,
) -> TaskStateView {
    let session_id = session_id.into();
    let revision = snapshot.revision().get();
    let displayed_batch = snapshot.current_batch().or_else(|| {
        let id = completed?;
        let item = snapshot
            .tasks()
            .iter()
            .find(|item| item.id() == id && item.phase() == task::tracking::Phase::Completed)?;
        snapshot
            .batches()
            .iter()
            .find(|batch| batch.id() == item.batch() && batch.status() == BatchStatusData::Archived)
            .map(|batch| batch.id())
    });
    let Some(current_batch_id) = displayed_batch else {
        return TaskStateView::empty(session_id, revision);
    };
    let Some(batch) = snapshot
        .batches()
        .iter()
        .find(|batch| batch.id() == current_batch_id)
    else {
        return TaskStateView::empty(session_id, revision);
    };
    let mut tasks: Vec<&TaskData> = snapshot.progress_items(current_batch_id).collect();
    tasks.sort_unstable_by_key(|task| task.id());
    let total = tasks
        .iter()
        .filter(|task| task.phase() != task::tracking::Phase::Cancelled)
        .count();
    let mut completed_tasks: Vec<&TaskData> = tasks
        .iter()
        .copied()
        .filter(|task| task.status() == TaskStatusData::Completed)
        .collect();
    let mut in_progress_tasks: Vec<&TaskData> = tasks
        .iter()
        .copied()
        .filter(|task| task.status() == TaskStatusData::InProgress)
        .collect();
    let mut pending_tasks: Vec<&TaskData> = tasks
        .iter()
        .copied()
        .filter(|task| task.status() == TaskStatusData::Pending)
        .collect();
    completed_tasks.sort_by_key(|task| task.updated_at());
    in_progress_tasks.sort_by_key(|task| task.updated_at());
    pending_tasks.sort_by_key(|task| task.id());
    let completed = completed_tasks.len();
    let in_progress = in_progress_tasks.len();
    let max_items = TaskListConfig::default().max_lines;
    let visible_tasks = if tasks.len() <= max_items {
        ordered_tasks(completed_tasks, in_progress_tasks, pending_tasks)
    } else {
        select_task_window(completed_tasks, in_progress_tasks, pending_tasks, max_items)
    };
    let hidden_count = tasks.len().saturating_sub(visible_tasks.len());
    let sequence_by_id = batch_sequences(snapshot, current_batch_id);
    let items = visible_tasks
        .into_iter()
        .map(|task| TaskItemView {
            id: task.id().get(),
            sequence: task.seq(),
            subject: task.subject().to_owned(),
            status: match task.phase() {
                task::tracking::Phase::Pending => TaskItemStatusView::Pending,
                task::tracking::Phase::InProgress => TaskItemStatusView::InProgress,
                task::tracking::Phase::Completed => TaskItemStatusView::Completed,
                task::tracking::Phase::Blocked => TaskItemStatusView::Blocked,
                task::tracking::Phase::Paused => TaskItemStatusView::Paused,
                task::tracking::Phase::Cancelled => TaskItemStatusView::Cancelled,
                task::tracking::Phase::Deleted => {
                    unreachable!("batch snapshot excludes deleted tasks")
                }
            },
            priority: match task.priority() {
                TaskPriorityData::Low => TaskPriorityView::Low,
                TaskPriorityData::Normal => TaskPriorityView::Normal,
                TaskPriorityData::High => TaskPriorityView::High,
                TaskPriorityData::Urgent => TaskPriorityView::Urgent,
            },
            blocked_by_sequences: task
                .blocked_by()
                .iter()
                .filter_map(|task_id| sequence_by_id.get(task_id).copied())
                .collect(),
        })
        .collect();
    TaskStateView {
        session_id,
        revision,
        current_batch: Some(TaskBatchView {
            id: batch.id().get(),
            summary: batch.summary().map(str::to_owned),
            status: match batch.status() {
                BatchStatusData::Active => TaskBatchStatusView::Active,
                BatchStatusData::Paused => TaskBatchStatusView::Paused,
                BatchStatusData::Archived => TaskBatchStatusView::Archived,
            },
        }),
        total,
        completed,
        in_progress,
        items,
        hidden_count,
    }
}

// An unfinished prerequisite under a terminal goal can still block a task
// in another goal. Resolve references before filtering the progress view.
fn batch_sequences(
    snapshot: &task::TaskSnapshotData,
    batch: task::BatchIdData,
) -> HashMap<TaskIdData, u64> {
    snapshot
        .tasks()
        .iter()
        .filter(|item| item.batch() == batch && item.is_blocking_prerequisite())
        .map(|item| (item.id(), item.seq()))
        .collect()
}

/// 将当前 TaskData aggregate 冻结为 Context-owned typed compact snapshot。
pub(crate) fn build_compact_task_snapshot(
    access: &dyn TaskAccess,
) -> Option<task::CompactTaskSnapshotData> {
    let snapshot = access.tracking_snapshot();
    let batch_id = snapshot.current_batch()?;
    let batch = snapshot
        .batches()
        .iter()
        .find(|batch| batch.id() == batch_id)?;
    let batch_summary = batch.summary()?.trim();
    if batch_summary.is_empty() {
        return None;
    }
    let status = match batch.status() {
        BatchStatusData::Active => task::CompactTaskBatchStatusData::Active,
        BatchStatusData::Paused => task::CompactTaskBatchStatusData::Paused,
        BatchStatusData::Archived => task::CompactTaskBatchStatusData::Archived,
    };
    let sequence_by_id = batch_sequences(&snapshot, batch_id);
    let items = snapshot
        .progress_items(batch_id)
        .map(|task| {
            task::CompactTaskItemData::new(
                task.seq(),
                task.subject(),
                match task.phase() {
                    task::tracking::Phase::Pending => task::CompactTaskStatusData::Pending,
                    task::tracking::Phase::InProgress => task::CompactTaskStatusData::InProgress,
                    task::tracking::Phase::Completed => task::CompactTaskStatusData::Completed,
                    task::tracking::Phase::Blocked => task::CompactTaskStatusData::Blocked,
                    task::tracking::Phase::Paused => task::CompactTaskStatusData::Paused,
                    task::tracking::Phase::Cancelled => task::CompactTaskStatusData::Cancelled,
                    task::tracking::Phase::Deleted => unreachable!("deleted tasks were filtered"),
                },
                task.blocked_by()
                    .iter()
                    .filter_map(|task_id| sequence_by_id.get(task_id).copied())
                    .collect(),
            )
        })
        .collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    Some(task::CompactTaskSnapshotData::new(
        snapshot.revision().get(),
        batch.id().get(),
        batch_summary,
        status,
        items,
    ))
}

fn ordered_tasks<'a>(
    completed: Vec<&'a TaskData>,
    in_progress: Vec<&'a TaskData>,
    pending: Vec<&'a TaskData>,
) -> Vec<&'a TaskData> {
    completed
        .into_iter()
        .chain(in_progress)
        .chain(pending)
        .collect()
}

fn select_task_window<'a>(
    completed: Vec<&'a TaskData>,
    in_progress: Vec<&'a TaskData>,
    pending: Vec<&'a TaskData>,
    max_lines: usize,
) -> Vec<&'a TaskData> {
    let mut visible = Vec::with_capacity(max_lines);
    if max_lines == 0 {
        return visible;
    }

    // Priority: completed (most recent N, ascending) → in_progress → pending
    // Reserve at least 1 slot for completed (if any exist)
    let mut completed_len = max_lines
        .saturating_sub(in_progress.len())
        .saturating_sub(pending.len());
    if !completed.is_empty() {
        completed_len = completed_len.max(1);
    }
    let skip = completed.len().saturating_sub(completed_len);
    visible.extend(completed.iter().skip(skip).take(completed_len).copied());
    let remaining = max_lines.saturating_sub(visible.len());
    visible.extend(in_progress.into_iter().take(remaining));
    let remaining = max_lines.saturating_sub(visible.len());
    visible.extend(pending.into_iter().take(remaining));
    visible
}

#[cfg(test)]
#[path = "task_snapshot_tests.rs"]
mod tests;
