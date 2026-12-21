//! 会话级任务追踪消费与通知确认状态。
//!
//! `TaskProgress` 随 `CanonicalSession` 同代持久化：envelope 与 generation
//! state member 共用本模块的 wire 编解码。任务追踪事件属于 TaskData BC，但
//! 运行时实体没有 serde 表示，因此这里用私有 DTO 做完整双向转换；读取旧档
//! 缺少字段时由外层 `#[serde(default)]` 回落为空状态。

use crate::domain::reminder::escape_reminder_text;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};
use task::tracking::{Field, GoalId, GoalStatus, Phase, TrackingEvent};
use task::{TaskIdData, TaskSnapshotData};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskProgress {
    /// 已消费到的最新任务追踪序号。
    pub through: u64,
    /// 已消费去重键集合。
    pub consumed: BTreeSet<String>,
    /// 通知已确认至的消费序号。
    pub acknowledged: u64,
    /// 按消费序号升序排列的待送通知。
    pub pending: Vec<TaskNotice>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskNoticeChange {
    /// 被本批事件触及的实体类型。
    pub(crate) entity: TaskNoticeEntity,
    /// 稳定的 Goal / Task 数值 ID。
    pub(crate) id: u64,
    /// 可见字段；每个字段独立做净差与后续覆盖校验。
    pub(crate) field: TaskNoticeField,
    /// 本批开始前的可见值；`None` 表示实体或字段此前不存在。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) before: Option<String>,
    /// 本批结束时的可见值；`None` 表示实体或字段此后不存在。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskNoticeEntity {
    Goal,
    Task,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskNoticeField {
    GoalDescription,
    GoalCriteria,
    GoalStatus,
    GoalProtection,
    GoalFocus,
    TaskTitle,
    TaskDescription,
    TaskStatus,
    TaskGoal,
    TaskBlockedBy,
    TaskBlocks,
    TaskCriteria,
    TaskProtection,
    TaskMergedInto,
}

impl TaskNoticeField {
    fn entity(self) -> TaskNoticeEntity {
        match self {
            Self::GoalDescription
            | Self::GoalCriteria
            | Self::GoalStatus
            | Self::GoalProtection
            | Self::GoalFocus => TaskNoticeEntity::Goal,
            Self::TaskTitle
            | Self::TaskDescription
            | Self::TaskStatus
            | Self::TaskGoal
            | Self::TaskBlockedBy
            | Self::TaskBlocks
            | Self::TaskCriteria
            | Self::TaskProtection
            | Self::TaskMergedInto => TaskNoticeEntity::Task,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskNotice {
    /// 该通知覆盖到的消费序号。
    pub through: u64,
    /// 通知产生时的 task revision。
    pub revision: u64,
    /// 本批非空追踪事件。
    pub events: Vec<TrackingEvent>,
    /// 本批触及实体的可见值前后差异；`None` 表示旧 T5 数据未携带增量，
    /// 由 [`TaskProgress::reminder_body`] 按 events + current 恢复；
    /// `Some(vec![])` 表示已捕获且确无净变化。
    pub(crate) changes: Option<Vec<TaskNoticeChange>>,
}

impl TaskProgress {
    fn check_revision(previous: u64, revision: u64) -> Result<(), String> {
        if revision <= previous {
            return Err("任务通知修订号未推进".into());
        }
        Ok(())
    }

    /// 取消或关闭可在序号之间留空，提交不得包含已消费的输入。
    pub fn record(
        &mut self,
        through: u64,
        consumed: &[String],
        revision: u64,
        events: &[TrackingEvent],
    ) -> Result<(), String> {
        let keys: BTreeSet<_> = consumed.iter().collect();
        if consumed.is_empty()
            || through.saturating_sub(self.through) < consumed.len() as u64
            || keys.len() != consumed.len()
            || consumed.iter().any(|key| {
                key.trim().is_empty()
                    || key.chars().any(char::is_control)
                    || self.consumed.contains(key)
            })
        {
            return Err("无效或重复的任务输入区间".into());
        }
        if !events.is_empty() {
            Self::check_revision(
                self.pending.last().map_or(0, |notice| notice.revision),
                revision,
            )?;
            self.pending.push(TaskNotice {
                through,
                revision,
                events: events.to_vec(),
                changes: None,
            });
        }
        self.through = through;
        self.consumed.extend(consumed.iter().cloned());
        Ok(())
    }

    /// 空状态不写入旧快照/旧 generation state，保持只读无写回。
    pub fn is_empty(&self) -> bool {
        self.through == 0
            && self.consumed.is_empty()
            && self.acknowledged == 0
            && self.pending.is_empty()
    }

    /// A future notice would prevent the next real revision from being recorded.
    /// Pending notices are already validated in strictly increasing order.
    pub(super) fn validate_snapshot(
        &self,
        tasks: &super::SessionSnapshotState<task::TaskSnapshotData>,
    ) -> Result<(), String> {
        let revision = match tasks {
            super::SessionSnapshotState::Captured(snapshot) => snapshot.revision().get(),
            _ => 0,
        };
        if self
            .pending
            .last()
            .is_some_and(|notice| notice.revision > revision)
        {
            return Err("待送通知修订号超过任务快照修订号".into());
        }
        Ok(())
    }

    /// 校验消费位置、确认位置、待送通知顺序、事件与去重键。
    pub fn validate(&self) -> Result<(), String> {
        if self.acknowledged > self.through {
            return Err(format!(
                "任务进度确认序号 {} 超过已消费序号 {}",
                self.acknowledged, self.through
            ));
        }
        if self.consumed.len() as u64 > self.through {
            return Err("任务进度去重键数量超过已消费位置".into());
        }
        for key in &self.consumed {
            if key.trim().is_empty() || key.chars().any(char::is_control) {
                return Err(format!("任务进度包含非法去重键：{key:?}"));
            }
        }
        let mut previous_through = self.acknowledged;
        let mut previous_revision = 0;
        for notice in &self.pending {
            Self::check_revision(previous_revision, notice.revision)?;
            previous_revision = notice.revision;
            if notice.through <= previous_through {
                return Err(format!(
                    "待送通知序号 {} 必须晚于前一项 {}",
                    notice.through, previous_through
                ));
            }
            if notice.through > self.through {
                return Err(format!(
                    "待送通知序号 {} 超过已消费序号 {}",
                    notice.through, self.through
                ));
            }
            if notice.events.is_empty() {
                return Err(format!("待送通知 {} 不包含任务事件", notice.through));
            }
            for change in notice.changes.iter().flatten() {
                if change.id == 0 {
                    return Err(format!("待送通知 {} 包含零值实体 ID", notice.through));
                }
                if change.field.entity() != change.entity {
                    return Err(format!(
                        "待送通知 {} 的字段 {:?} 与实体 {:?} 不匹配",
                        notice.through, change.field, change.entity
                    ));
                }
                if change.before == change.after {
                    return Err(format!(
                        "待送通知 {} 的增量字段 {:?} 未发生变化",
                        notice.through, change.field
                    ));
                }
            }
            previous_through = notice.through;
        }
        Ok(())
    }

    /// 确认到确切的待送前缀末端；重复确认返回 `false`，越界或不存在返回错误。
    ///
    /// 不允许跨过未投递的通知序号：`through` 必须精确等于某个待送通知的序号，
    /// 且确认会移除该通知及其之前的全部前缀通知。
    pub fn acknowledge(&mut self, through: u64) -> Result<bool, String> {
        self.validate()?;
        if through == self.acknowledged {
            return Ok(false);
        }
        if through < self.acknowledged {
            return Err(format!(
                "任务进度确认序号不能回退：{} < {}",
                through, self.acknowledged
            ));
        }
        if through > self.through {
            return Err(format!(
                "任务进度确认序号 {} 超过已消费序号 {}",
                through, self.through
            ));
        }
        let Some(index) = self
            .pending
            .iter()
            .position(|notice| notice.through == through)
        else {
            return Err(format!("不存在序号为 {through} 的待送任务通知"));
        };
        self.pending.drain(..=index);
        self.acknowledged = through;
        self.validate()?;
        Ok(true)
    }
}

impl Serialize for TaskProgress {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.validate().map_err(serde::ser::Error::custom)?;
        TaskProgressWire::from(self).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TaskProgress {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = TaskProgressWire::deserialize(deserializer)?;
        TaskProgress::from_wire(wire).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskProgressWire {
    through: u64,
    consumed: Vec<String>,
    acknowledged: u64,
    pending: Vec<TaskNoticeWire>,
}

impl From<&TaskProgress> for TaskProgressWire {
    fn from(progress: &TaskProgress) -> Self {
        Self {
            through: progress.through,
            consumed: progress.consumed.iter().cloned().collect(),
            acknowledged: progress.acknowledged,
            pending: progress.pending.iter().map(TaskNoticeWire::from).collect(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskNoticeWire {
    through: u64,
    revision: u64,
    events: Vec<TrackingEventWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    changes: Option<Vec<TaskNoticeChange>>,
}

impl From<&TaskNotice> for TaskNoticeWire {
    fn from(notice: &TaskNotice) -> Self {
        Self {
            through: notice.through,
            revision: notice.revision,
            events: notice.events.iter().map(TrackingEventWire::from).collect(),
            changes: notice.changes.clone(),
        }
    }
}

impl TaskProgress {
    fn from_wire(wire: TaskProgressWire) -> Result<Self, String> {
        let mut consumed = BTreeSet::new();
        for key in wire.consumed {
            if !consumed.insert(key.clone()) {
                return Err(format!("任务进度包含重复的已消费去重键：{key:?}"));
            }
        }
        let mut pending = Vec::with_capacity(wire.pending.len());
        for notice in wire.pending {
            if notice.events.is_empty() {
                return Err(format!("待送通知 {} 不包含任务事件", notice.through));
            }
            pending.push(TaskNotice {
                through: notice.through,
                revision: notice.revision,
                events: notice.events.into_iter().map(TrackingEvent::from).collect(),
                changes: notice.changes,
            });
        }
        let progress = Self {
            through: wire.through,
            consumed,
            acknowledged: wire.acknowledged,
            pending,
        };
        progress.validate()?;
        Ok(progress)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum TrackingEventWire {
    GoalCreated {
        goal: u64,
    },
    GoalRevised {
        goal: u64,
    },
    GoalStatusChanged {
        goal: u64,
        from: GoalStatusWire,
        to: GoalStatusWire,
    },
    FocusChanged {
        goal: u64,
    },
    TaskCreated {
        task: u64,
        goal: u64,
    },
    TaskChanged {
        task: u64,
        field: FieldWire,
    },
    TaskStatusChanged {
        task: u64,
        from: PhaseWire,
        to: PhaseWire,
    },
    TaskReassigned {
        task: u64,
        goal: u64,
    },
    TaskMerged {
        keep: u64,
        remove: u64,
    },
    DependencyAdded {
        task: u64,
        dependency: u64,
    },
    DependencyRemoved {
        task: u64,
        dependency: u64,
    },
    TaskUnlocked {
        task: u64,
        field: FieldWire,
    },
    GoalUnlocked {
        goal: u64,
        field: FieldWire,
    },
}

impl From<&TrackingEvent> for TrackingEventWire {
    fn from(event: &TrackingEvent) -> Self {
        match event {
            TrackingEvent::GoalCreated(goal) => Self::GoalCreated { goal: goal.0 },
            TrackingEvent::GoalRevised(goal) => Self::GoalRevised { goal: goal.0 },
            TrackingEvent::GoalStatusChanged(goal, from, to) => Self::GoalStatusChanged {
                goal: goal.0,
                from: (*from).into(),
                to: (*to).into(),
            },
            TrackingEvent::FocusChanged(goal) => Self::FocusChanged { goal: goal.0 },
            TrackingEvent::TaskCreated(task, goal) => Self::TaskCreated {
                task: task.get(),
                goal: goal.0,
            },
            TrackingEvent::TaskChanged(task, field) => Self::TaskChanged {
                task: task.get(),
                field: (*field).into(),
            },
            TrackingEvent::TaskStatusChanged(task, from, to) => Self::TaskStatusChanged {
                task: task.get(),
                from: (*from).into(),
                to: (*to).into(),
            },
            TrackingEvent::TaskReassigned(task, goal) => Self::TaskReassigned {
                task: task.get(),
                goal: goal.0,
            },
            TrackingEvent::TaskMerged { keep, remove } => Self::TaskMerged {
                keep: keep.get(),
                remove: remove.get(),
            },
            TrackingEvent::DependencyAdded(task, dependency) => Self::DependencyAdded {
                task: task.get(),
                dependency: dependency.get(),
            },
            TrackingEvent::DependencyRemoved(task, dependency) => Self::DependencyRemoved {
                task: task.get(),
                dependency: dependency.get(),
            },
            TrackingEvent::TaskUnlocked(task, field) => Self::TaskUnlocked {
                task: task.get(),
                field: (*field).into(),
            },
            TrackingEvent::GoalUnlocked(goal, field) => Self::GoalUnlocked {
                goal: goal.0,
                field: (*field).into(),
            },
        }
    }
}

impl From<TrackingEventWire> for TrackingEvent {
    fn from(event: TrackingEventWire) -> Self {
        match event {
            TrackingEventWire::GoalCreated { goal } => Self::GoalCreated(GoalId(goal)),
            TrackingEventWire::GoalRevised { goal } => Self::GoalRevised(GoalId(goal)),
            TrackingEventWire::GoalStatusChanged { goal, from, to } => {
                Self::GoalStatusChanged(GoalId(goal), from.into(), to.into())
            }
            TrackingEventWire::FocusChanged { goal } => Self::FocusChanged(GoalId(goal)),
            TrackingEventWire::TaskCreated { task, goal } => {
                Self::TaskCreated(TaskIdData::new(task), GoalId(goal))
            }
            TrackingEventWire::TaskChanged { task, field } => {
                Self::TaskChanged(TaskIdData::new(task), field.into())
            }
            TrackingEventWire::TaskStatusChanged { task, from, to } => {
                Self::TaskStatusChanged(TaskIdData::new(task), from.into(), to.into())
            }
            TrackingEventWire::TaskReassigned { task, goal } => {
                Self::TaskReassigned(TaskIdData::new(task), GoalId(goal))
            }
            TrackingEventWire::TaskMerged { keep, remove } => Self::TaskMerged {
                keep: TaskIdData::new(keep),
                remove: TaskIdData::new(remove),
            },
            TrackingEventWire::DependencyAdded { task, dependency } => {
                Self::DependencyAdded(TaskIdData::new(task), TaskIdData::new(dependency))
            }
            TrackingEventWire::DependencyRemoved { task, dependency } => {
                Self::DependencyRemoved(TaskIdData::new(task), TaskIdData::new(dependency))
            }
            TrackingEventWire::TaskUnlocked { task, field } => {
                Self::TaskUnlocked(TaskIdData::new(task), field.into())
            }
            TrackingEventWire::GoalUnlocked { goal, field } => {
                Self::GoalUnlocked(GoalId(goal), field.into())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GoalStatusWire {
    Active,
    Paused,
    Completed,
    Cancelled,
}

impl From<GoalStatus> for GoalStatusWire {
    fn from(status: GoalStatus) -> Self {
        match status {
            GoalStatus::Active => Self::Active,
            GoalStatus::Paused => Self::Paused,
            GoalStatus::Completed => Self::Completed,
            GoalStatus::Cancelled => Self::Cancelled,
        }
    }
}

impl From<GoalStatusWire> for GoalStatus {
    fn from(status: GoalStatusWire) -> Self {
        match status {
            GoalStatusWire::Active => Self::Active,
            GoalStatusWire::Paused => Self::Paused,
            GoalStatusWire::Completed => Self::Completed,
            GoalStatusWire::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PhaseWire {
    Pending,
    InProgress,
    Blocked,
    Paused,
    Completed,
    Cancelled,
    Deleted,
}

impl From<Phase> for PhaseWire {
    fn from(phase: Phase) -> Self {
        match phase {
            Phase::Pending => Self::Pending,
            Phase::InProgress => Self::InProgress,
            Phase::Blocked => Self::Blocked,
            Phase::Paused => Self::Paused,
            Phase::Completed => Self::Completed,
            Phase::Cancelled => Self::Cancelled,
            Phase::Deleted => Self::Deleted,
        }
    }
}

impl From<PhaseWire> for Phase {
    fn from(phase: PhaseWire) -> Self {
        match phase {
            PhaseWire::Pending => Self::Pending,
            PhaseWire::InProgress => Self::InProgress,
            PhaseWire::Blocked => Self::Blocked,
            PhaseWire::Paused => Self::Paused,
            PhaseWire::Completed => Self::Completed,
            PhaseWire::Cancelled => Self::Cancelled,
            PhaseWire::Deleted => Self::Deleted,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FieldWire {
    Subject,
    Description,
    Status,
    Owner,
    Dependencies,
    Requirements,
}

impl From<Field> for FieldWire {
    fn from(field: Field) -> Self {
        match field {
            Field::Subject => Self::Subject,
            Field::Description => Self::Description,
            Field::Status => Self::Status,
            Field::Owner => Self::Owner,
            Field::Dependencies => Self::Dependencies,
            Field::Requirements => Self::Requirements,
        }
    }
}

impl From<FieldWire> for Field {
    fn from(field: FieldWire) -> Self {
        match field {
            FieldWire::Subject => Self::Subject,
            FieldWire::Description => Self::Description,
            FieldWire::Status => Self::Status,
            FieldWire::Owner => Self::Owner,
            FieldWire::Dependencies => Self::Dependencies,
            FieldWire::Requirements => Self::Requirements,
        }
    }
}

use crate::domain::constants::{
    REMINDER_ENTITY_MAX_CHARS, REMINDER_MAX_CHARS, REMINDER_VALUE_MAX_CHARS, STORED_VALUE_MAX_CHARS,
};

/// 标记实际送入窗口的变化范围。超出本轮预算的实体仍留在原通知中。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TaskNoticeCursor {
    pub(crate) through: u64,
    pub(crate) revision: u64,
    deferred: BTreeSet<(TaskNoticeEntity, u64, TaskNoticeField)>,
    legacy_deferred: BTreeSet<(u64, usize)>,
}

struct NoticeDelta {
    entity: TaskNoticeEntity,
    field: TaskNoticeField,
    before: Option<String>,
    after: Option<String>,
}

impl TaskProgress {
    /// 把最新一条待送通知限定为本批事件触及实体的可见值净差。
    ///
    /// 调用方在 `record` 成功且确已新增 pending 后调用；`before` 是提交前
    /// 快照，`after` 是提交候选。正常工具（非追踪事件）造成的字段差异不在
    /// 触及字段集合内，因此不会被写入；同一字段后续被传统工具覆盖时由
    /// [`TaskProgress::reminder_body`] 依据当前快照剔除，其他字段不受影响。
    pub(crate) fn capture_changes(
        &mut self,
        before: Option<&task::TaskSnapshotData>,
        after: &task::TaskSnapshotData,
    ) {
        let Some(notice) = self.pending.last_mut() else {
            return;
        };
        let empty = TaskSnapshotData::empty();
        let before = before.unwrap_or(&empty);
        let mut seen = BTreeSet::new();
        let mut changes = Vec::new();
        for event in &notice.events {
            for (entity, id, field) in touched_fields(event, before, after) {
                if !seen.insert((entity, id, field)) {
                    continue;
                }
                let before_value = visible_value(before, entity, id, field);
                let after_value = visible_value(after, entity, id, field);
                if before_value != after_value {
                    changes.push(TaskNoticeChange {
                        entity,
                        id,
                        field,
                        before: before_value,
                        after: after_value,
                    });
                }
            }
        }
        notice.changes = Some(changes);
    }

    /// 将当前全部 pending 合并为一条中英双语短提醒；无净变化返回 `None`。
    ///
    /// 合并按稳定的 Goal/Task ID 与字段粒度进行：相邻通知中值连续推进的
    /// 字段折叠为最早 before → 最新 after，回原值即消除；不连续的字段以
    /// 最新一段为准，避免把传统工具直接修改混入提醒。合并结果再与 `current`
    /// 核验，已被后续传统工具覆盖或回滚的字段单独丢弃。
    #[cfg(test)]
    pub(crate) fn reminder_body(
        &self,
        current: &task::TaskSnapshotData,
        language: &str,
    ) -> Option<String> {
        self.delivery(current, language)?.1
    }

    pub(crate) fn delivery(
        &self,
        current: &TaskSnapshotData,
        language: &str,
    ) -> Option<(TaskNoticeCursor, Option<String>)> {
        let last = self.pending.last()?;
        let mut cursor = TaskNoticeCursor {
            through: last.through,
            revision: last.revision,
            ..Default::default()
        };
        let zh = language == "zh";
        type FieldKey = (TaskNoticeEntity, u64, TaskNoticeField);
        let mut merged = BTreeMap::<FieldKey, (Option<String>, Option<String>)>::new();
        let mut touched_fields_by_entity: BTreeMap<
            (TaskNoticeEntity, u64),
            BTreeSet<TaskNoticeField>,
        > = BTreeMap::new();
        let mut legacy = legacy::LegacyEvents::default();
        for notice in &self.pending {
            let recovered;
            let changes = if let Some(changes) = &notice.changes {
                changes
            } else {
                recovered = legacy.collect(notice.through, &notice.events);
                &recovered
            };
            for change in changes {
                let key = (change.entity, change.id, change.field);
                touched_fields_by_entity
                    .entry((change.entity, change.id))
                    .or_default()
                    .insert(change.field);
                match merged.get_mut(&key) {
                    Some((before, after)) => {
                        if *after == change.before {
                            *after = change.after.clone();
                        } else {
                            *before = change.before.clone();
                            *after = change.after.clone();
                        }
                    }
                    None => {
                        merged.insert(key, (change.before.clone(), change.after.clone()));
                    }
                }
                if matches!(merged.get(&key), Some((before, after)) if before == after) {
                    merged.remove(&key);
                }
            }
        }

        let mut groups: BTreeMap<(TaskNoticeEntity, u64), Vec<NoticeDelta>> = BTreeMap::new();
        for ((entity, id, field), (before, after)) in merged {
            if before == after {
                continue;
            }
            if visible_value(current, entity, id, field) != after {
                continue;
            }
            groups.entry((entity, id)).or_default().push(NoticeDelta {
                entity,
                field,
                before,
                after,
            });
        }

        let header = if zh {
            "━━ 任务变化 ━━"
        } else {
            "━━ Task updates ━━"
        };
        let mut lines = vec![header.to_owned()];
        let mut used = text_len(header) + 1;
        let body_budget = REMINDER_MAX_CHARS.saturating_sub(140);
        let mut omitted = 0usize;
        let mut body_count = 0usize;
        for ((entity, id), deltas) in &groups {
            let title_field = match entity {
                TaskNoticeEntity::Task => TaskNoticeField::TaskTitle,
                TaskNoticeEntity::Goal => TaskNoticeField::GoalDescription,
            };
            let touched_title = touched_fields_by_entity
                .get(&(*entity, *id))
                .is_some_and(|fields| fields.contains(&title_field));
            let title_kept = deltas.iter().any(|delta| delta.field == title_field);
            let title_filtered = touched_title && !title_kept;
            let (line, skipped_fields) =
                render_entity(*entity, *id, deltas, title_filtered, current, zh);
            if line.is_empty() {
                continue;
            }
            let line = bounded_line(line, zh);
            let line_chars = text_len(&line);
            if used + line_chars + 1 > body_budget {
                for delta in deltas {
                    cursor.deferred.insert((*entity, *id, delta.field));
                }
                omitted += deltas.len();
                continue;
            }
            for &field in &skipped_fields {
                cursor.deferred.insert((*entity, *id, field));
            }
            used += line_chars + 1;
            lines.push(line);
            omitted += skipped_fields.len();
            body_count += 1;
        }
        for key in &cursor.deferred {
            cursor.legacy_deferred.extend(legacy.deferred(key));
        }
        let legacy_lines = legacy.remaining(|(entity, id, field)| {
            touched_fields_by_entity
                .get(&(entity, id))
                .is_some_and(|fields| fields.contains(&field))
        });
        for (key, event) in legacy_lines {
            let Some(line) = legacy_event_lines(std::slice::from_ref(event), current, zh)
                .into_iter()
                .next()
            else {
                continue;
            };
            let line = bounded_line(line, zh);
            let line_chars = text_len(&line);
            if used + line_chars + 1 > body_budget {
                cursor.legacy_deferred.insert(key);
                omitted += 1;
                continue;
            }
            used += line_chars + 1;
            lines.push(line);
            body_count += 1;
        }
        if body_count == 0 && omitted == 0 {
            return Some((cursor, None));
        }
        if omitted > 0 {
            lines.push(if zh {
                format!("（其余 {omitted} 项变化未展开，完整任务列表请用 TaskListGet 查询）")
            } else {
                format!("({omitted} more updates omitted; use TaskListGet for the full task list)")
            });
        }
        Some((cursor, Some(lines.join("\n"))))
    }

    /// 部分投递只消耗已呈现的实体。保留原通知序号和修订，最后一条即使
    /// 暂时为空也保留为确认边界。并发新增的通知完全不参与本次确认。
    pub(crate) fn confirm_delivery(&mut self, cursor: &TaskNoticeCursor) -> Result<(), String> {
        if cursor.deferred.is_empty() && cursor.legacy_deferred.is_empty() {
            return self.acknowledge(cursor.through).map(|_| ());
        }
        for notice in self
            .pending
            .iter_mut()
            .take_while(|n| n.through <= cursor.through)
        {
            if let Some(changes) = &mut notice.changes {
                changes.retain(|change| {
                    cursor
                        .deferred
                        .contains(&(change.entity, change.id, change.field))
                });
            } else {
                let events = notice
                    .events
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| cursor.legacy_deferred.contains(&(notice.through, *index)))
                    .map(|(_, event)| event.clone())
                    .collect::<Vec<_>>();
                if events.is_empty() {
                    notice.changes = Some(Vec::new());
                } else {
                    notice.events = events;
                }
            }
        }
        let complete = self
            .pending
            .iter()
            .take_while(|n| {
                n.through < cursor.through && n.changes.as_ref().is_some_and(Vec::is_empty)
            })
            .last()
            .map(|n| n.through);
        if let Some(through) = complete {
            self.acknowledge(through)?;
        }
        self.validate()
    }
}

fn bounded_line(line: String, zh: bool) -> String {
    if text_len(&line) <= REMINDER_ENTITY_MAX_CHARS {
        return line;
    }
    let prefix = truncated_chars(&line, REMINDER_ENTITY_MAX_CHARS.saturating_sub(40));
    if zh {
        format!("{prefix}（详见 TaskListGet）")
    } else {
        format!("{prefix} (see TaskListGet)")
    }
}

fn text_len(text: &str) -> usize {
    text.chars().count()
}

fn push_fields(
    touched: &mut Vec<(TaskNoticeEntity, u64, TaskNoticeField)>,
    entity: TaskNoticeEntity,
    id: u64,
    fields: &[TaskNoticeField],
) {
    for &field in fields {
        touched.push((entity, id, field));
    }
}

fn touched_fields(
    event: &TrackingEvent,
    before: &TaskSnapshotData,
    after: &TaskSnapshotData,
) -> Vec<(TaskNoticeEntity, u64, TaskNoticeField)> {
    use TaskNoticeEntity::{Goal, Task};
    use TaskNoticeField::{
        GoalCriteria, GoalDescription, GoalFocus, GoalProtection, GoalStatus, TaskBlockedBy,
        TaskBlocks, TaskCriteria, TaskDescription, TaskGoal, TaskMergedInto, TaskProtection,
        TaskStatus, TaskTitle,
    };
    let mut touched = Vec::new();
    match event {
        TrackingEvent::GoalCreated(id) => push_fields(
            &mut touched,
            Goal,
            id.0,
            &[GoalDescription, GoalCriteria, GoalStatus, GoalProtection],
        ),
        TrackingEvent::GoalRevised(id) => {
            push_fields(
                &mut touched,
                Goal,
                id.0,
                &[GoalDescription, GoalCriteria, GoalStatus, GoalProtection],
            );
            for task in after.tasks() {
                if after
                    .tracking()
                    .task(task.id())
                    .is_some_and(|tracked| tracked.goal == *id)
                {
                    push_fields(&mut touched, Task, task.id().get(), &[TaskCriteria]);
                }
            }
            for task in before.tasks() {
                if before
                    .tracking()
                    .task(task.id())
                    .is_some_and(|tracked| tracked.goal == *id)
                {
                    push_fields(&mut touched, Task, task.id().get(), &[TaskCriteria]);
                }
            }
        }
        TrackingEvent::GoalStatusChanged(id, _, _) => {
            push_fields(&mut touched, Goal, id.0, &[GoalStatus])
        }
        TrackingEvent::FocusChanged(id) => {
            push_fields(&mut touched, Goal, id.0, &[GoalFocus]);
            if let Some(previous) = before.tracking().focus() {
                if previous != *id {
                    push_fields(&mut touched, Goal, previous.0, &[GoalFocus]);
                }
            }
        }
        TrackingEvent::TaskCreated(id, _) => push_fields(
            &mut touched,
            Task,
            id.get(),
            &[
                TaskTitle,
                TaskDescription,
                TaskStatus,
                TaskGoal,
                TaskBlockedBy,
                TaskBlocks,
                TaskCriteria,
                TaskProtection,
            ],
        ),
        TrackingEvent::TaskChanged(id, field) => {
            let mapped: &[TaskNoticeField] = match field {
                Field::Subject => &[TaskTitle],
                Field::Description => &[TaskDescription],
                Field::Status => &[TaskStatus],
                Field::Owner => &[TaskGoal],
                Field::Dependencies => &[TaskBlockedBy, TaskBlocks],
                Field::Requirements => &[TaskCriteria],
            };
            push_fields(&mut touched, Task, id.get(), mapped);
            push_fields(&mut touched, Task, id.get(), &[TaskProtection]);
        }
        TrackingEvent::TaskStatusChanged(id, _, _) => {
            push_fields(&mut touched, Task, id.get(), &[TaskStatus, TaskProtection])
        }
        TrackingEvent::TaskReassigned(id, _) => push_fields(
            &mut touched,
            Task,
            id.get(),
            &[TaskGoal, TaskCriteria, TaskProtection],
        ),
        TrackingEvent::TaskMerged { keep, remove } => {
            push_fields(
                &mut touched,
                Task,
                keep.get(),
                &[TaskBlockedBy, TaskBlocks, TaskMergedInto],
            );
            push_fields(
                &mut touched,
                Task,
                remove.get(),
                &[TaskMergedInto, TaskTitle, TaskStatus],
            );
        }
        TrackingEvent::DependencyAdded(id, blocker)
        | TrackingEvent::DependencyRemoved(id, blocker) => {
            push_fields(&mut touched, Task, id.get(), &[TaskBlockedBy, TaskBlocks]);
            push_fields(
                &mut touched,
                Task,
                blocker.get(),
                &[TaskBlockedBy, TaskBlocks],
            );
        }
        TrackingEvent::TaskUnlocked(id, _) => {
            push_fields(&mut touched, Task, id.get(), &[TaskProtection])
        }
        TrackingEvent::GoalUnlocked(id, _) => {
            push_fields(&mut touched, Goal, id.0, &[GoalProtection])
        }
    }
    touched
}

fn clean_text(text: &str) -> String {
    let mut cleaned = String::new();
    let mut pending_space = false;
    for ch in text.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped.is_whitespace() {
            if !cleaned.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                cleaned.push(' ');
                pending_space = false;
            }
            cleaned.push(mapped);
        }
    }
    truncated_chars(&cleaned, STORED_VALUE_MAX_CHARS)
}

fn truncated_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

fn join_ids(ids: &[TaskIdData]) -> String {
    let mut values: Vec<u64> = ids.iter().map(|id| id.get()).collect();
    values.sort_unstable();
    values.dedup();
    values
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn join_criteria(criteria: &[String]) -> String {
    criteria
        .iter()
        .map(|criterion| clean_text(criterion))
        .filter(|criterion| !criterion.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn field_name(field: Field) -> &'static str {
    match field {
        Field::Subject => "subject",
        Field::Description => "description",
        Field::Status => "status",
        Field::Owner => "owner",
        Field::Dependencies => "dependencies",
        Field::Requirements => "requirements",
    }
}

fn join_protected<'a>(fields: impl Iterator<Item = &'a Field>) -> String {
    let mut names: Vec<&'static str> = fields.map(|field| field_name(*field)).collect();
    names.sort_unstable();
    names.dedup();
    names.join(",")
}

fn phase_code(phase: Phase) -> &'static str {
    phase.as_str()
}

fn goal_status_code(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Active => "active",
        GoalStatus::Paused => "paused",
        GoalStatus::Completed => "completed",
        GoalStatus::Cancelled => "cancelled",
    }
}

fn find_task(snapshot: &TaskSnapshotData, id: u64) -> Option<&task::TaskData> {
    snapshot.tasks().iter().find(|task| task.id().get() == id)
}

fn task_value(snapshot: &TaskSnapshotData, id: u64, field: TaskNoticeField) -> Option<String> {
    use TaskNoticeField::{
        TaskBlockedBy, TaskBlocks, TaskCriteria, TaskDescription, TaskGoal, TaskMergedInto,
        TaskProtection, TaskStatus, TaskTitle,
    };
    let task_id = TaskIdData::new(id);
    let task = find_task(snapshot, id)?;
    let tracked = snapshot.tracking().task(task_id);
    Some(match field {
        TaskTitle => clean_text(task.subject()),
        TaskDescription => clean_text(task.description()),
        TaskStatus => phase_code(task.phase()).to_owned(),
        TaskGoal => tracked
            .map(|tracked| tracked.goal.0.to_string())
            .unwrap_or_default(),
        TaskBlockedBy => join_ids(task.blocked_by()),
        TaskBlocks => join_ids(task.blocks()),
        TaskCriteria => tracked
            .map(|tracked| join_criteria(&tracked.criteria))
            .unwrap_or_default(),
        TaskProtection => tracked
            .map(|tracked| join_protected(tracked.corrections.keys()))
            .unwrap_or_default(),
        TaskMergedInto => tracked
            .and_then(|tracked| tracked.merged_into)
            .map(|keep| keep.get().to_string())
            .unwrap_or_default(),
        _ => return None,
    })
}

fn goal_value(snapshot: &TaskSnapshotData, id: u64, field: TaskNoticeField) -> Option<String> {
    use TaskNoticeField::{GoalCriteria, GoalDescription, GoalFocus, GoalProtection, GoalStatus};
    let goal_id = GoalId(id);
    let goal = snapshot.tracking().goal(goal_id)?;
    Some(match field {
        GoalDescription => clean_text(&goal.description),
        GoalCriteria => join_criteria(&goal.criteria),
        GoalStatus => goal_status_code(goal.status).to_owned(),
        GoalProtection => join_protected(goal.corrections.keys()),
        GoalFocus => {
            if snapshot.tracking().focus() == Some(goal_id) {
                "1".to_owned()
            } else {
                String::new()
            }
        }
        _ => return None,
    })
}

fn visible_value(
    snapshot: &TaskSnapshotData,
    entity: TaskNoticeEntity,
    id: u64,
    field: TaskNoticeField,
) -> Option<String> {
    if field.entity() != entity {
        return None;
    }
    match entity {
        TaskNoticeEntity::Goal => goal_value(snapshot, id, field),
        TaskNoticeEntity::Task => task_value(snapshot, id, field),
    }
}

fn display_value(raw: &str, max: usize) -> String {
    let cleaned = clean_text(raw);
    let escaped = escape_reminder_text(&cleaned);
    if max == 0 {
        return String::new();
    }
    if text_len(&escaped) <= max {
        return escaped;
    }
    let budget = max.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in cleaned.chars() {
        let piece_len = match ch {
            '&' => 5,
            '<' | '>' => 4,
            _ => 1,
        };
        if used + piece_len > budget {
            break;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
        used += piece_len;
    }
    out.push('…');
    out
}

fn display_opt(value: Option<&str>, zh: bool) -> String {
    match value {
        Some(raw) if !raw.is_empty() => display_value(raw, REMINDER_VALUE_MAX_CHARS),
        Some(_) => String::new(),
        None => {
            if zh {
                "未设置".to_owned()
            } else {
                "unset".to_owned()
            }
        }
    }
}

fn phase_label(code: &str, zh: bool) -> String {
    match (code, zh) {
        ("pending", true) => "待办".into(),
        ("pending", false) => "pending".into(),
        ("in_progress", true) => "进行中".into(),
        ("in_progress", false) => "in progress".into(),
        ("blocked", true) => "阻塞".into(),
        ("blocked", false) => "blocked".into(),
        ("paused", true) => "已暂停".into(),
        ("paused", false) => "paused".into(),
        ("completed", true) => "已完成".into(),
        ("completed", false) => "completed".into(),
        ("cancelled", true) => "已取消".into(),
        ("cancelled", false) => "cancelled".into(),
        ("deleted", true) => "已删除".into(),
        ("deleted", false) => "deleted".into(),
        (other, _) => display_value(other, REMINDER_VALUE_MAX_CHARS),
    }
}

fn goal_status_label(code: &str, zh: bool) -> String {
    match (code, zh) {
        ("active", true) => "活跃".into(),
        ("active", false) => "active".into(),
        ("paused", true) => "已暂停/归档".into(),
        ("paused", false) => "paused/archived".into(),
        ("completed", true) => "已完成".into(),
        ("completed", false) => "completed".into(),
        ("cancelled", true) => "已取消".into(),
        ("cancelled", false) => "cancelled".into(),
        (other, _) => display_value(other, REMINDER_VALUE_MAX_CHARS),
    }
}

fn goal_context(current: &TaskSnapshotData, raw: Option<&str>, zh: bool) -> String {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return if zh {
            "未归属".to_owned()
        } else {
            "unassigned".to_owned()
        };
    };
    match raw.parse::<u64>() {
        Ok(id) => match current.tracking().goal(GoalId(id)) {
            Some(goal) => {
                let desc = display_value(&goal.description, 40);
                if zh {
                    format!("目标 #{id}「{desc}」")
                } else {
                    format!("Goal #{id} \"{desc}\"")
                }
            }
            None => {
                if zh {
                    format!("目标 #{id}")
                } else {
                    format!("Goal #{id}")
                }
            }
        },
        Err(_) => display_value(raw, REMINDER_VALUE_MAX_CHARS),
    }
}

fn parse_id_set(raw: Option<&str>) -> BTreeSet<u64> {
    raw.unwrap_or("")
        .split(',')
        .filter_map(|item| item.trim().parse::<u64>().ok())
        .collect()
}

fn format_ids(ids: &[u64], zh: bool, current: &TaskSnapshotData) -> String {
    ids.iter()
        .map(|id| render::task_reference_phrase(current, *id, zh))
        .collect::<Vec<_>>()
        .join(if zh { "、" } else { ", " })
}

fn dependency_segment(
    label_zh: &str,
    label_en: &str,
    before: Option<&str>,
    after: Option<&str>,
    current: &TaskSnapshotData,
    zh: bool,
) -> String {
    let before = parse_id_set(before);
    let after = parse_id_set(after);
    let added: Vec<u64> = after.difference(&before).copied().collect();
    let removed: Vec<u64> = before.difference(&after).copied().collect();
    let mut parts = Vec::new();
    if !added.is_empty() {
        let ids = format_ids(&added, zh, current);
        parts.push(if zh {
            format!("新增 {ids}")
        } else {
            format!("added {ids}")
        });
    }
    if !removed.is_empty() {
        let ids = format_ids(&removed, zh, current);
        parts.push(if zh {
            format!("移除 {ids}")
        } else {
            format!("removed {ids}")
        });
    }
    if parts.is_empty() {
        return String::new();
    }
    if zh {
        format!("{label_zh} {}", parts.join("；"))
    } else {
        format!("{label_en} {}", parts.join("; "))
    }
}

fn protected_field_label(field: &str, entity: TaskNoticeEntity, zh: bool) -> String {
    let label = match (field, zh) {
        ("subject", true) => "标题",
        ("subject", false) => "title",
        ("description", true) => "描述",
        ("description", false) => "description",
        ("status", true) => "状态",
        ("status", false) => "status",
        ("owner", true) => "归属",
        ("owner", false) => "owner",
        ("dependencies", true) => "依赖",
        ("dependencies", false) => "dependencies",
        ("requirements", true) if entity == TaskNoticeEntity::Goal => "目标要求",
        ("requirements", true) => "要求",
        ("requirements", false) if entity == TaskNoticeEntity::Goal => "goal requirements",
        ("requirements", false) => "requirements",
        (other, _) => other,
    };
    label.to_owned()
}

fn protection_segment(
    entity: TaskNoticeEntity,
    before: Option<&str>,
    after: Option<&str>,
    zh: bool,
) -> String {
    let before: BTreeSet<&str> = before
        .unwrap_or("")
        .split(',')
        .filter(|field| !field.is_empty())
        .collect();
    let after: BTreeSet<&str> = after
        .unwrap_or("")
        .split(',')
        .filter(|field| !field.is_empty())
        .collect();
    let unlocked: Vec<String> = before
        .difference(&after)
        .map(|field| protected_field_label(field, entity, zh))
        .collect();
    let added: Vec<String> = after
        .difference(&before)
        .map(|field| protected_field_label(field, entity, zh))
        .collect();
    let mut parts = Vec::new();
    if !unlocked.is_empty() {
        parts.push(if zh {
            format!("解除「{}」", unlocked.join("、"))
        } else {
            format!("unlocked \"{}\"", unlocked.join(", "))
        });
    }
    if !added.is_empty() {
        parts.push(if zh {
            format!("新增「{}」", added.join("、"))
        } else {
            format!("protected \"{}\"", added.join(", "))
        });
    }
    if parts.is_empty() {
        return String::new();
    }
    if zh {
        format!("用户保护 {}", parts.join("、"))
    } else {
        format!("user protection {}", parts.join("; "))
    }
}

fn criteria_summary(raw: Option<&str>, zh: bool) -> String {
    let Some(raw) = raw else {
        return if zh {
            "未设置".to_owned()
        } else {
            "unset".to_owned()
        };
    };
    if raw.is_empty() {
        return if zh {
            "无".to_owned()
        } else {
            "none".to_owned()
        };
    }
    let items: Vec<String> = raw
        .split('\n')
        .filter(|item| !item.is_empty())
        .map(|item| display_value(item, 30))
        .collect();
    let total = items.len();
    let shown = items
        .into_iter()
        .take(3)
        .collect::<Vec<_>>()
        .join(if zh { "、" } else { ", " });
    if total > 3 {
        format!("{shown}{}", if zh { "…" } else { ", ..." })
    } else {
        shown
    }
}

fn transition_segment(
    label_zh: &str,
    label_en: &str,
    zh: bool,
    before: String,
    after: String,
) -> String {
    if zh {
        format!("{label_zh}「{before}」→「{after}」")
    } else {
        format!("{label_en} \"{before}\" -> \"{after}\"")
    }
}

mod legacy;
mod render;
use render::{legacy_event_lines, render_entity};

#[cfg(test)]
#[path = "task_progress_tests.rs"]
mod tests;
