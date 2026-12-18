//! 会话级任务追踪消费与通知确认状态。
//!
//! `TaskProgress` 随 `CanonicalSession` 同代持久化：envelope 与 generation
//! state member 共用本模块的 wire 编解码。任务追踪事件属于 TaskData BC，但
//! 运行时实体没有 serde 表示，因此这里用私有 DTO 做完整双向转换；读取旧档
//! 缺少字段时由外层 `#[serde(default)]` 回落为空状态。

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeSet;
use task::tracking::{Field, GoalId, GoalStatus, Phase, TrackingEvent};
use task::TaskIdData;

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskNotice {
    /// 该通知覆盖到的消费序号。
    pub through: u64,
    /// 通知产生时的 task revision。
    pub revision: u64,
    /// 本批非空追踪事件。
    pub events: Vec<TrackingEvent>,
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
}

impl From<&TaskNotice> for TaskNoticeWire {
    fn from(notice: &TaskNotice) -> Self {
        Self {
            through: notice.through,
            revision: notice.revision,
            events: notice.events.iter().map(TrackingEventWire::from).collect(),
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

#[cfg(test)]
#[path = "task_progress_tests.rs"]
mod tests;
