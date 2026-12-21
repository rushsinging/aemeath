//! Typed result for the `task_list` tool (non-core tool).

use serde::{Deserialize, Serialize};

/// One goal that owns records in a task list, with its progress scope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskListGoalSummary {
    /// Goal ID within the task list.
    pub id: u64,
    /// Goal lifecycle state: active, paused, completed, or cancelled.
    pub status: String,
    /// Records of this goal counted toward progress totals.
    pub progress_total: usize,
    /// All live records kept for this goal, including historical members.
    pub record_total: usize,
    /// Records kept as history but excluded from progress totals.
    pub excluded_total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskListMetadata {
    pub id: String,
    pub summary: String,
    pub status: String,
    pub created_at: u64,
    pub last_active_turn: u64,
    pub silence_turns: u64,
    /// Goals that own records in this list; empty for an untracked list.
    #[serde(default)]
    pub goals: Vec<TaskListGoalSummary>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct TaskListStats {
    /// Progress total kept for older consumers; equals `progress_total`.
    pub total: usize,
    pub pending: usize,
    pub in_progress: usize,
    pub completed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<usize>,
    /// Records counted toward progress totals.
    #[serde(default)]
    pub progress_total: usize,
    /// All live records kept in the list, including historical members.
    #[serde(default)]
    pub record_total: usize,
    /// Historical records kept in the list but excluded from progress totals.
    #[serde(default)]
    pub excluded_total: usize,
}

impl From<&task::TaskBatchSnapshotData> for TaskListStats {
    fn from(snapshot: &task::TaskBatchSnapshotData) -> Self {
        let stats = snapshot.stats();
        Self {
            total: stats.total,
            pending: stats.pending,
            in_progress: stats.in_progress,
            completed: stats.completed,
            paused: (stats.paused > 0).then_some(stats.paused),
            blocked: (stats.blocked > 0).then_some(stats.blocked),
            progress_total: snapshot.progress_total(),
            record_total: snapshot.record_total(),
            excluded_total: snapshot.excluded_total(),
        }
    }
}

impl std::fmt::Display for TaskListStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} pending, {} in_progress, {} completed",
            self.pending, self.in_progress, self.completed
        )?;
        if let Some(count) = self.paused {
            write!(f, ", {count} paused")?;
        }
        if let Some(count) = self.blocked {
            write!(f, ", {count} blocked")?;
        }
        Ok(())
    }
}

/// Typed result returned by the `task_list` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskListResult {
    pub task_list: Option<TaskListMetadata>,
    pub stats: TaskListStats,
    /// Rows returned in `tasks` after applying the optional status filter.
    #[serde(default)]
    pub matched_tasks: usize,
    pub tasks: Vec<task::TaskViewData>,
}

/// Typed input for the `task_list` tool.
///
/// build.rs 由本 struct 生成 `input_schema`（字段 `///` 注释即 LLM 看到的参数描述）。
/// 所有字段可选（原 schema 无 required）。
#[derive(Debug, Clone, Deserialize, Default)]
pub struct TaskListInput {
    /// TaskData list ID to query; defaults to the current active list
    pub task_list_id: Option<String>,
    /// Filter by status (pending, in_progress, completed, blocked, paused, cancelled or deleted)
    pub status: Option<String>,
}

#[cfg(test)]
#[path = "task_list_tests.rs"]
mod tests;
