//! Task domain 常量（#1146 双轨归位）。

pub(crate) const LEGACY_GOAL_ORIGIN_PREFIX: &str = "legacy_batch:";
pub(crate) const CLASSIC_PROTECTED_FIELD: &str = "该字段受用户纠正保护，必须通过提案解锁后再修改";
pub(crate) const CLASSIC_COMPLETION_REQUIRES_PROPOSAL: &str =
    "多目标追踪下的任务完成必须通过提案提交依据";
pub(crate) const CLASSIC_DELETE_REQUIRES_PROPOSAL: &str = "多目标追踪下的任务删除必须通过提案执行";
pub(crate) const CLASSIC_TASK_OWNERSHIP: &str = "多目标追踪下无法安全判定该写入的任务归属";
pub(crate) const CLASSIC_GOAL_INACTIVE: &str =
    "该任务所属目标当前不处于活动状态，经典写入只能修改活动目标成员";
pub(crate) const CLASSIC_TERMINAL_TASK_WRITE: &str =
    "已完成或已取消任务的工作内容不能通过经典工具修改";
pub(crate) const CLASSIC_UNFINISHED_FORMAL_GOAL: &str =
    "仍有未完成的正式目标或受追踪任务，不能归档当前批次或切换到新列表";
pub(crate) const CLASSIC_GOAL_ID_EXHAUSTED: &str = "目标 ID 已耗尽";
pub(crate) const RECENT_LIMIT: usize = 2;
pub(crate) const READY_LIMIT: usize = 2;
