use super::{
    criteria_summary, dependency_segment, display_opt, display_value, field_name, find_task,
    goal_context, goal_status_code, goal_status_label, join_criteria, phase_code, phase_label,
    protected_field_label, protection_segment, text_len, transition_segment, NoticeDelta,
    TaskNoticeEntity, TaskNoticeField,
};
use crate::domain::constants::{REMINDER_ENTITY_MAX_CHARS, REMINDER_VALUE_MAX_CHARS};
use task::tracking::{Field, GoalId, TrackingEvent};
use task::{TaskData, TaskIdData, TaskSnapshotData};

#[derive(Clone, Copy)]
struct TaskDisplay {
    seq: u64,
    list: u64,
}

impl TaskDisplay {
    fn from_task(task: &TaskData) -> Self {
        Self {
            seq: task.seq(),
            list: task.batch().get(),
        }
    }

    fn resolve(current: &TaskSnapshotData, global_id: u64) -> Option<Self> {
        find_task(current, global_id).map(Self::from_task)
    }

    fn zh(self) -> String {
        format!("任务 #{}（列表 #{}）", self.seq, self.list)
    }

    fn capital(self) -> String {
        format!("Task #{} (list #{})", self.seq, self.list)
    }

    fn lower(self) -> String {
        format!("task #{} (list #{})", self.seq, self.list)
    }

    fn label(self, zh: bool) -> String {
        if zh {
            self.zh()
        } else {
            self.capital()
        }
    }
}

fn unknown_task(zh: bool) -> String {
    if zh {
        "未知任务".to_owned()
    } else {
        "unknown task".to_owned()
    }
}

pub(super) fn task_reference_phrase(
    current: &TaskSnapshotData,
    global_id: u64,
    zh: bool,
) -> String {
    match TaskDisplay::resolve(current, global_id) {
        Some(display) if zh => display.zh(),
        Some(display) => display.lower(),
        None => unknown_task(zh),
    }
}

fn join_task_references(current: &TaskSnapshotData, ids: &[TaskIdData], zh: bool) -> String {
    let mut values: Vec<u64> = ids.iter().map(|id| id.get()).collect();
    values.sort_unstable();
    values.dedup();
    values
        .iter()
        .map(|id| task_reference_phrase(current, *id, zh))
        .collect::<Vec<_>>()
        .join(if zh { "、" } else { ", " })
}

fn render_field_change(delta: &NoticeDelta, current: &TaskSnapshotData, zh: bool) -> String {
    use TaskNoticeField::{
        GoalCriteria, GoalDescription, GoalFocus, GoalProtection, GoalStatus, TaskBlockedBy,
        TaskBlocks, TaskCriteria, TaskDescription, TaskGoal, TaskMergedInto, TaskProtection,
        TaskStatus, TaskTitle,
    };
    match delta.field {
        TaskTitle | TaskDescription | GoalDescription | TaskStatus | GoalStatus => {
            let (label_zh, label_en) = match delta.field {
                TaskTitle => ("标题", "title"),
                TaskDescription => ("描述", "description"),
                GoalDescription => ("目标描述", "goal description"),
                TaskStatus => ("状态", "status"),
                GoalStatus => ("状态", "status"),
                _ => unreachable!(),
            };
            let before = match delta.field {
                TaskStatus => phase_label(delta.before.as_deref().unwrap_or(""), zh),
                GoalStatus => goal_status_label(delta.before.as_deref().unwrap_or(""), zh),
                _ => display_opt(delta.before.as_deref(), zh),
            };
            let after = match delta.field {
                TaskStatus => phase_label(delta.after.as_deref().unwrap_or(""), zh),
                GoalStatus => goal_status_label(delta.after.as_deref().unwrap_or(""), zh),
                _ => display_opt(delta.after.as_deref(), zh),
            };
            transition_segment(label_zh, label_en, zh, before, after)
        }
        GoalCriteria | TaskCriteria => {
            let (label_zh, label_en) = if delta.field == GoalCriteria {
                ("目标要求", "goal requirements")
            } else {
                ("任务要求", "task requirements")
            };
            let before = criteria_summary(delta.before.as_deref(), zh);
            let after = criteria_summary(delta.after.as_deref(), zh);
            transition_segment(label_zh, label_en, zh, before, after)
        }
        TaskGoal => {
            let before = goal_context(current, delta.before.as_deref(), zh);
            let after = goal_context(current, delta.after.as_deref(), zh);
            if zh {
                format!("归属 {before} → {after}")
            } else {
                format!("owner {before} -> {after}")
            }
        }
        TaskBlockedBy => dependency_segment(
            "依赖",
            "dependencies",
            delta.before.as_deref(),
            delta.after.as_deref(),
            current,
            zh,
        ),
        TaskBlocks => dependency_segment(
            "被依赖",
            "blocks",
            delta.before.as_deref(),
            delta.after.as_deref(),
            current,
            zh,
        ),
        TaskProtection | GoalProtection => protection_segment(
            delta.entity,
            delta.before.as_deref(),
            delta.after.as_deref(),
            zh,
        ),
        GoalFocus => {
            if delta.after.as_deref() == Some("1") {
                if zh {
                    "成为当前焦点".to_owned()
                } else {
                    "now focused".to_owned()
                }
            } else if zh {
                "不再作为焦点".to_owned()
            } else {
                "no longer focused".to_owned()
            }
        }
        TaskMergedInto => match delta
            .after
            .as_deref()
            .filter(|keep| !keep.is_empty())
            .and_then(|keep| keep.parse::<u64>().ok())
        {
            Some(keep) => {
                let context = find_task(current, keep)
                    .map(|task| {
                        let title = display_value(task.subject(), 60);
                        if zh {
                            format!("「{title}」")
                        } else {
                            format!(" \"{title}\"")
                        }
                    })
                    .unwrap_or_default();
                match TaskDisplay::resolve(current, keep) {
                    Some(display) if zh => format!("已合并至{}{context}", display.zh()),
                    Some(display) => format!("merged into {}{context}", display.lower()),
                    None if zh => "已合并至未知任务".to_owned(),
                    None => "merged into unknown task".to_owned(),
                }
            }
            None => {
                if zh {
                    "合并关系已消除".to_owned()
                } else {
                    "merge link cleared".to_owned()
                }
            }
        },
    }
}

fn delta_after(deltas: &[NoticeDelta], field: TaskNoticeField) -> Option<&str> {
    deltas
        .iter()
        .find(|delta| delta.field == field)
        .and_then(|delta| delta.after.as_deref())
}

fn render_created_task(
    id: u64,
    deltas: &[NoticeDelta],
    current: &TaskSnapshotData,
    zh: bool,
) -> (String, Vec<TaskNoticeField>) {
    use TaskNoticeField::TaskTitle;
    let title = delta_after(deltas, TaskTitle)
        .map(|raw| display_value(raw, REMINDER_VALUE_MAX_CHARS))
        .unwrap_or_default();
    let head = match TaskDisplay::resolve(current, id) {
        Some(display) if zh => format!("新增{}「{title}」", display.zh()),
        Some(display) => format!("New {} \"{title}\"", display.lower()),
        None if zh => format!("新增任务「{title}」"),
        None => format!("New task \"{title}\""),
    };
    append_segments_bounded(
        head,
        created_segments(TaskNoticeEntity::Task, deltas, current, zh),
        zh,
        if zh { "（" } else { " (" },
        if zh { "）" } else { ")" },
    )
}

fn render_created_goal(
    id: u64,
    deltas: &[NoticeDelta],
    current: &TaskSnapshotData,
    zh: bool,
) -> (String, Vec<TaskNoticeField>) {
    use TaskNoticeField::GoalDescription;
    let description = delta_after(deltas, GoalDescription)
        .map(|raw| display_value(raw, REMINDER_VALUE_MAX_CHARS))
        .unwrap_or_default();
    let head = if zh {
        format!("新增目标 #{id}「{description}」")
    } else {
        format!("New goal #{id} \"{description}\"")
    };
    append_segments_bounded(
        head,
        created_segments(TaskNoticeEntity::Goal, deltas, current, zh),
        zh,
        if zh { "（" } else { " (" },
        if zh { "）" } else { ")" },
    )
}

/// 新建实体首报与延期补报共用的字段顺序：状态优先，其次是有意义的
/// 归属、描述、要求、依赖与保护；`Title/Description` 已作为行头展示。
fn created_segments(
    entity: TaskNoticeEntity,
    deltas: &[NoticeDelta],
    current: &TaskSnapshotData,
    zh: bool,
) -> Vec<(TaskNoticeField, String)> {
    use TaskNoticeField::{
        GoalCriteria, GoalFocus, GoalProtection, GoalStatus, TaskBlockedBy, TaskBlocks,
        TaskCriteria, TaskDescription, TaskGoal, TaskProtection, TaskStatus,
    };
    let order: &[TaskNoticeField] = match entity {
        TaskNoticeEntity::Task => &[
            TaskStatus,
            TaskGoal,
            TaskDescription,
            TaskCriteria,
            TaskBlockedBy,
            TaskBlocks,
            TaskProtection,
        ],
        TaskNoticeEntity::Goal => &[GoalStatus, GoalCriteria, GoalProtection, GoalFocus],
    };
    let head_field = match entity {
        TaskNoticeEntity::Task => TaskNoticeField::TaskTitle,
        TaskNoticeEntity::Goal => TaskNoticeField::GoalDescription,
    };
    let mut ordered: Vec<&NoticeDelta> = Vec::new();
    for field in order {
        if let Some(delta) = deltas.iter().find(|delta| delta.field == *field) {
            ordered.push(delta);
        }
    }
    for delta in deltas {
        if delta.field != head_field && !order.contains(&delta.field) {
            ordered.push(delta);
        }
    }
    ordered
        .into_iter()
        .map(|delta| (delta.field, supplement_segment(delta, current, zh)))
        .collect()
}

/// 渲染新建/延期字段的“当前值”形态，避免出现「未设置 → 值」的变更语法。
fn supplement_segment(delta: &NoticeDelta, current: &TaskSnapshotData, zh: bool) -> String {
    use TaskNoticeField::{
        GoalCriteria, GoalDescription, GoalFocus, GoalProtection, GoalStatus, TaskBlockedBy,
        TaskBlocks, TaskCriteria, TaskDescription, TaskGoal, TaskMergedInto, TaskProtection,
        TaskStatus, TaskTitle,
    };
    let Some(after) = delta.after.as_deref() else {
        return render_field_change(delta, current, zh);
    };
    match delta.field {
        TaskTitle => value_segment("标题", "title", after, zh),
        GoalDescription => value_segment("目标描述", "goal description", after, zh),
        TaskDescription => value_segment("描述", "description", after, zh),
        TaskStatus | GoalStatus => {
            if after.is_empty() {
                return String::new();
            }
            let label = if delta.field == TaskStatus {
                phase_label(after, zh)
            } else {
                goal_status_label(after, zh)
            };
            if zh {
                format!("状态：{label}")
            } else {
                format!("status: {label}")
            }
        }
        TaskGoal => {
            if after.is_empty() {
                return String::new();
            }
            let context = goal_context(current, Some(after), zh);
            if zh {
                format!("归属：{context}")
            } else {
                format!("owner: {context}")
            }
        }
        TaskCriteria => {
            if after.is_empty() {
                return String::new();
            }
            let summary = criteria_summary(Some(after), zh);
            if zh {
                format!("任务要求：{summary}")
            } else {
                format!("task requirements: {summary}")
            }
        }
        GoalCriteria => {
            if after.is_empty() {
                return String::new();
            }
            let summary = criteria_summary(Some(after), zh);
            if zh {
                format!("目标要求：{summary}")
            } else {
                format!("requirements: {summary}")
            }
        }
        TaskBlockedBy => dependency_segment("依赖", "dependencies", None, Some(after), current, zh),
        TaskBlocks => dependency_segment("被依赖", "blocks", None, Some(after), current, zh),
        TaskProtection => protection_segment(TaskNoticeEntity::Task, None, Some(after), zh),
        GoalProtection => protection_segment(TaskNoticeEntity::Goal, None, Some(after), zh),
        GoalFocus | TaskMergedInto => render_field_change(delta, current, zh),
    }
}

fn value_segment(label_zh: &str, label_en: &str, raw: &str, zh: bool) -> String {
    let value = display_value(raw, REMINDER_VALUE_MAX_CHARS);
    if value.is_empty() {
        return String::new();
    }
    if zh {
        format!("{label_zh}「{value}」")
    } else {
        format!("{label_en} \"{value}\"")
    }
}

/// 在实体预算内追加字段片段；已展示的前置内容（行头）不重复计算为字段。
/// 若首个片段也放不下，则安全截断后展示，避免单个超长字段永久阻塞。
fn append_segments_bounded(
    head: String,
    segments: Vec<(TaskNoticeField, String)>,
    zh: bool,
    open: &str,
    close: &str,
) -> (String, Vec<TaskNoticeField>) {
    let mut line = head;
    let mut used = text_len(&line);
    let reserve = text_len(close);
    let mut appended = false;
    let mut skipped = Vec::new();
    for (field, segment) in segments {
        if segment.is_empty() {
            continue;
        }
        let separator = if appended {
            if zh {
                "；"
            } else {
                "; "
            }
        } else {
            open
        };
        let separator_len = text_len(separator);
        let addition = separator_len + text_len(&segment);
        if used + addition + reserve <= REMINDER_ENTITY_MAX_CHARS {
            line.push_str(separator);
            line.push_str(&segment);
            used += addition;
            appended = true;
            continue;
        }
        if !appended {
            let available =
                REMINDER_ENTITY_MAX_CHARS.saturating_sub(used + separator_len + reserve);
            if available > 0 {
                let clipped = clip_escaped(&segment, available);
                if !clipped.is_empty() {
                    line.push_str(separator);
                    line.push_str(&clipped);
                    used += separator_len + text_len(&clipped);
                    appended = true;
                    continue;
                }
            }
        }
        skipped.push(field);
    }
    if appended {
        line.push_str(close);
    }
    (line, skipped)
}

/// 首报预算不足时，下一批只保留未展示字段。此时不再输出「新增…」或
/// 已展示的标题/字段，只按稳定实体标识补报剩余内容。
fn render_deferred_created(
    entity: TaskNoticeEntity,
    id: u64,
    deltas: &[NoticeDelta],
    current: &TaskSnapshotData,
    zh: bool,
) -> (String, Vec<TaskNoticeField>) {
    let head = match entity {
        TaskNoticeEntity::Task => {
            let Some(task) = find_task(current, id) else {
                return (String::new(), Vec::new());
            };
            TaskDisplay::from_task(task).label(zh)
        }
        TaskNoticeEntity::Goal => {
            if zh {
                format!("目标 #{id}")
            } else {
                format!("Goal #{id}")
            }
        }
    };
    let head = if zh {
        format!("{head}：")
    } else {
        format!("{head}: ")
    };
    let (line, skipped) = append_segments_bounded(
        head.clone(),
        created_segments(entity, deltas, current, zh),
        zh,
        "",
        "",
    );
    if line == head {
        // 没有可补报的内容时直接确认掉空字段，避免只输出实体标识或死循环。
        return (String::new(), Vec::new());
    }
    (line, skipped)
}

pub(super) fn render_entity(
    entity: TaskNoticeEntity,
    id: u64,
    deltas: &[NoticeDelta],
    title_filtered: bool,
    current: &TaskSnapshotData,
    zh: bool,
) -> (String, Vec<TaskNoticeField>) {
    if deltas.is_empty() {
        return (String::new(), Vec::new());
    }
    let created = deltas
        .iter()
        .all(|delta| delta.before.is_none() && delta.after.is_some());
    if created {
        let has_creation_head = deltas.iter().any(|delta| match entity {
            TaskNoticeEntity::Task => delta.field == TaskNoticeField::TaskTitle,
            TaskNoticeEntity::Goal => delta.field == TaskNoticeField::GoalDescription,
        });
        if has_creation_head {
            return match entity {
                TaskNoticeEntity::Task => render_created_task(id, deltas, current, zh),
                TaskNoticeEntity::Goal => render_created_goal(id, deltas, current, zh),
            };
        }
        return render_deferred_created(entity, id, deltas, current, zh);
    }
    let head = match entity {
        TaskNoticeEntity::Task => {
            let Some(task) = find_task(current, id) else {
                return (String::new(), Vec::new());
            };
            let display = TaskDisplay::from_task(task);
            let context = if title_filtered {
                String::new()
            } else {
                display_value(task.subject(), 60)
            };
            if context.is_empty() {
                display.label(zh)
            } else if zh {
                format!("{}「{context}」", display.zh())
            } else {
                format!("{} \"{context}\"", display.capital())
            }
        }
        TaskNoticeEntity::Goal => {
            let prefix = if zh { "目标" } else { "Goal" };
            let context = if title_filtered {
                String::new()
            } else {
                current
                    .tracking()
                    .goal(GoalId(id))
                    .map(|goal| display_value(&goal.description, 60))
                    .unwrap_or_default()
            };
            if context.is_empty() {
                format!("{prefix} #{id}")
            } else if zh {
                format!("{prefix} #{id}「{context}」")
            } else {
                format!("{prefix} #{id} \"{context}\"")
            }
        }
    };
    let mut line = if zh {
        format!("{head}：")
    } else {
        format!("{head}: ")
    };
    let mut used = text_len(&line);
    let mut appended = false;
    let mut skipped = Vec::new();
    let mut ordered: Vec<&NoticeDelta> = deltas.iter().collect();
    ordered.sort_by_key(|delta| match delta.field {
        TaskNoticeField::TaskStatus | TaskNoticeField::GoalStatus => 0,
        _ => 1,
    });
    for delta in ordered {
        let segment = render_field_change(delta, current, zh);
        if segment.is_empty() {
            continue;
        }
        let separator = if appended {
            if zh {
                "；"
            } else {
                "; "
            }
        } else {
            ""
        };
        let separator_len = text_len(separator);
        let addition = separator_len + text_len(&segment);
        if used + addition <= REMINDER_ENTITY_MAX_CHARS {
            line.push_str(separator);
            line.push_str(&segment);
            used += addition;
            appended = true;
            continue;
        }
        if !appended {
            let available = REMINDER_ENTITY_MAX_CHARS.saturating_sub(used + separator_len);
            if available > 0 {
                let clipped = clip_escaped(&segment, available);
                if !clipped.is_empty() {
                    line.push_str(separator);
                    line.push_str(&clipped);
                    used += separator_len + text_len(&clipped);
                    appended = true;
                    continue;
                }
            }
        }
        skipped.push(delta.field);
    }
    if !appended {
        return (String::new(), Vec::new());
    }
    (line, skipped)
}

fn clip_escaped(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text_len(text) <= max {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(max - 1).collect();
    if let Some((prefix, tail)) = clipped.rsplit_once('&') {
        if !tail.ends_with(';')
            && ["amp;", "lt;", "gt;"]
                .iter()
                .any(|entity| entity.starts_with(tail))
        {
            clipped.truncate(prefix.len());
        }
    }
    clipped.push('…');
    clipped
}

pub(super) fn legacy_event_lines(
    events: &[TrackingEvent],
    current: &TaskSnapshotData,
    zh: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    let mut push = |line: String| {
        if !line.trim().is_empty() {
            lines.push(line);
        }
    };
    for event in events {
        match event {
            TrackingEvent::GoalCreated(id) => {
                if let Some(goal) = current.tracking().goal(*id) {
                    let desc = display_value(&goal.description, REMINDER_VALUE_MAX_CHARS);
                    push(if zh {
                        format!("目标 #{}「{desc}」", id.0)
                    } else {
                        format!("Goal #{} \"{desc}\"", id.0)
                    });
                }
            }
            TrackingEvent::GoalRevised(id) => {
                if let Some(goal) = current.tracking().goal(*id) {
                    let desc = display_value(&goal.description, REMINDER_VALUE_MAX_CHARS);
                    let criteria = criteria_summary(Some(&join_criteria(&goal.criteria)), zh);
                    push(if zh {
                        format!("目标 #{}「{desc}」要求：{criteria}", id.0)
                    } else {
                        format!("Goal #{} \"{desc}\" requirements: {criteria}", id.0)
                    });
                }
            }
            TrackingEvent::GoalStatusChanged(id, _, _) => {
                if let Some(goal) = current.tracking().goal(*id) {
                    let status = goal_status_label(goal_status_code(goal.status), zh);
                    push(if zh {
                        format!("目标 #{} 状态：{status}", id.0)
                    } else {
                        format!("Goal #{} status: {status}", id.0)
                    });
                }
            }
            TrackingEvent::FocusChanged(id) => {
                if current.tracking().focus() == Some(*id) {
                    push(if zh {
                        format!("当前焦点：目标 #{}", id.0)
                    } else {
                        format!("Current focus: Goal #{}", id.0)
                    });
                }
            }
            TrackingEvent::TaskCreated(id, _) => {
                if let Some(task) = find_task(current, id.get()) {
                    let display = TaskDisplay::from_task(task);
                    let title = display_value(task.subject(), REMINDER_VALUE_MAX_CHARS);
                    push(if zh {
                        format!("新增{}「{title}」", display.zh())
                    } else {
                        format!("New {} \"{title}\"", display.lower())
                    });
                }
            }
            TrackingEvent::TaskChanged(id, field) => {
                let Some(task) = find_task(current, id.get()) else {
                    continue;
                };
                let display = TaskDisplay::from_task(task);
                let title = display_value(task.subject(), REMINDER_VALUE_MAX_CHARS);
                match field {
                    Field::Subject => push(if zh {
                        format!("{}「{title}」标题已更新", display.zh())
                    } else {
                        format!("{} \"{title}\" title updated", display.capital())
                    }),
                    Field::Description => {
                        let desc = display_value(task.description(), REMINDER_VALUE_MAX_CHARS);
                        push(if zh {
                            format!("{} 描述：{desc}", display.zh())
                        } else {
                            format!("{} description: {desc}", display.capital())
                        });
                    }
                    Field::Status => {
                        let status = phase_label(phase_code(task.phase()), zh);
                        push(if zh {
                            format!("{} 状态：{status}", display.zh())
                        } else {
                            format!("{} status: {status}", display.capital())
                        });
                    }
                    Field::Owner => {
                        let owner = current
                            .tracking()
                            .task(*id)
                            .map(|tracked| tracked.goal)
                            .map(|goal| goal_context(current, Some(&goal.0.to_string()), zh))
                            .unwrap_or_default();
                        push(if zh {
                            format!("{} 归属：{owner}", display.zh())
                        } else {
                            format!("{} owner: {owner}", display.capital())
                        });
                    }
                    Field::Dependencies => {
                        let blocked = join_task_references(current, task.blocked_by(), zh);
                        push(if zh {
                            format!("{} 依赖：{blocked}", display.zh())
                        } else {
                            format!("{} dependencies: {blocked}", display.capital())
                        });
                    }
                    Field::Requirements => {
                        let criteria = current
                            .tracking()
                            .task(*id)
                            .map(|tracked| {
                                criteria_summary(Some(&join_criteria(&tracked.criteria)), zh)
                            })
                            .unwrap_or_default();
                        push(if zh {
                            format!("{} 要求：{criteria}", display.zh())
                        } else {
                            format!("{} requirements: {criteria}", display.capital())
                        });
                    }
                }
            }
            TrackingEvent::TaskStatusChanged(id, _, _) => {
                if let Some(task) = find_task(current, id.get()) {
                    let display = TaskDisplay::from_task(task);
                    let title = display_value(task.subject(), REMINDER_VALUE_MAX_CHARS);
                    let status = phase_label(phase_code(task.phase()), zh);
                    push(if zh {
                        format!("{}「{title}」状态：{status}", display.zh())
                    } else {
                        format!("{} \"{title}\" status: {status}", display.capital())
                    });
                }
            }
            TrackingEvent::TaskReassigned(id, _) => {
                if let (Some(task), Some(tracked)) =
                    (find_task(current, id.get()), current.tracking().task(*id))
                {
                    let display = TaskDisplay::from_task(task);
                    let owner = goal_context(current, Some(&tracked.goal.0.to_string()), zh);
                    push(if zh {
                        format!("{} 归属：{owner}", display.zh())
                    } else {
                        format!("{} owner: {owner}", display.capital())
                    });
                }
            }
            TrackingEvent::TaskMerged { keep, remove } => {
                let keep_display = TaskDisplay::resolve(current, keep.get());
                let remove_display = TaskDisplay::resolve(current, remove.get());
                let context = find_task(current, keep.get())
                    .map(|task| {
                        let title = display_value(task.subject(), 60);
                        if zh {
                            format!("「{title}」")
                        } else {
                            format!(" \"{title}\"")
                        }
                    })
                    .unwrap_or_default();
                match (remove_display, keep_display) {
                    (Some(remove), Some(keep)) => push(if zh {
                        format!("{} 已合并至{}{context}", remove.zh(), keep.zh())
                    } else {
                        format!("{} merged into {}{context}", remove.capital(), keep.lower())
                    }),
                    (Some(remove), None) => push(if zh {
                        format!("{} 已合并至未知任务", remove.zh())
                    } else {
                        format!("{} merged into unknown task", remove.capital())
                    }),
                    (None, Some(keep)) => push(if zh {
                        format!("有任务已合并至{}{context}", keep.zh())
                    } else {
                        format!("A task merged into {}{context}", keep.lower())
                    }),
                    (None, None) => {}
                }
            }
            TrackingEvent::DependencyAdded(id, blocker) => {
                if let Some(task) = find_task(current, id.get()) {
                    let display = TaskDisplay::from_task(task);
                    let blocker = task_reference_phrase(current, blocker.get(), zh);
                    push(if zh {
                        format!("{} 依赖新增 {blocker}", display.zh())
                    } else {
                        format!("{} dependency added {blocker}", display.capital())
                    });
                }
            }
            TrackingEvent::DependencyRemoved(id, blocker) => {
                if let Some(task) = find_task(current, id.get()) {
                    let display = TaskDisplay::from_task(task);
                    let blocker = task_reference_phrase(current, blocker.get(), zh);
                    push(if zh {
                        format!("{} 依赖移除 {blocker}", display.zh())
                    } else {
                        format!("{} dependency removed {blocker}", display.capital())
                    });
                }
            }
            TrackingEvent::TaskUnlocked(id, field) => {
                if let Some(task) = find_task(current, id.get()) {
                    let display = TaskDisplay::from_task(task);
                    let label =
                        protected_field_label(field_name(*field), TaskNoticeEntity::Task, zh);
                    push(if zh {
                        format!("{} 解除保护：{label}", display.zh())
                    } else {
                        format!("{} protection unlocked: {label}", display.capital())
                    });
                }
            }
            TrackingEvent::GoalUnlocked(id, field) => {
                if current.tracking().goal(*id).is_some() {
                    let label =
                        protected_field_label(field_name(*field), TaskNoticeEntity::Goal, zh);
                    push(if zh {
                        format!("目标 #{} 解除保护：{label}", id.0)
                    } else {
                        format!("Goal #{} protection unlocked: {label}", id.0)
                    });
                }
            }
        }
    }
    lines
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
