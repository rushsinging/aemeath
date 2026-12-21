//! Structural guards for the session command driver.
//!
//! These assertions exist because the wrong value here is invisible at runtime:
//! the log context only reaches the formatter, so a mis-assigned field still
//! prints and only misleads whoever reads the log later.

const RUN_LAUNCH: &str = include_str!("run_launch.rs");
const RUN_SERVICES: &str = include_str!("../../run_services.rs");

/// `run_step` is the schema's LLM-step counter (`specs/3.15` field 7, `null` when
/// unset). The Main Run launch wrapper used to bind the session's Run ordinal to
/// it, so the same field meant "which LLM call" inside a Run and "how many Runs
/// so far" at Run level. Only the LLM scope may set it.
#[test]
fn run_launch_never_binds_the_run_ordinal_to_the_run_step_log_field() {
    assert!(
        !RUN_LAUNCH.contains("run_step: logging::FieldPatch::Set("),
        "Run-level logs must leave run_step unset; only run_services.rs may set it"
    );
}

/// The ordinal that drives the reflection interval is a Run counter, not a
/// step counter. The name is what let the wrong log assignment look correct.
#[test]
fn the_reflection_interval_ordinal_is_named_after_runs() {
    assert!(
        !RUN_LAUNCH.contains("step_count"),
        "the session-level Run ordinal must be named run_count"
    );
}

/// 仅正常主请求允许 task_progress 提醒：wakeup、manual compaction/reflection
/// 等非正常主请求不得注入任务变化提醒。
#[test]
fn task_progress_reminder_is_allowed_only_for_normal_main_requests() {
    use super::run_launch::main_request_allows_task_progress;

    assert!(main_request_allows_task_progress(false, false, false));
    assert!(!main_request_allows_task_progress(false, false, true));
    assert!(!main_request_allows_task_progress(true, false, false));
    assert!(!main_request_allows_task_progress(false, true, false));
}

/// 主运行仍保留 task_progress 白名单（变化提醒由 Context 从 session 读取生成），
/// 但 Runtime 不再构造全表快照 source，也不在周期/step 边界推送或失效旧快照。
#[test]
fn runtime_no_longer_produces_task_progress_snapshot_facts() {
    assert!(
        RUN_LAUNCH.contains("ReminderKind::task_progress()"),
        "normal main request must keep task_progress in its reminder whitelist"
    );
    assert!(
        RUN_LAUNCH.contains("if main_request_allows_task_progress("),
        "task_progress whitelist must be gated by the normal-main-request predicate"
    );
    assert!(
        !RUN_LAUNCH.contains("TaskProgressReminderSource"),
        "run_launch must not construct the legacy task progress snapshot source"
    );
    assert!(
        !RUN_LAUNCH.contains("task_progress_source"),
        "run_launch must not produce task progress snapshot facts"
    );
    assert!(
        !RUN_LAUNCH.contains("remove_reminder_fact(&context::ReminderKind::task_progress"),
        "run_launch must not invalidate task progress facts owned by Context"
    );
    assert!(
        !RUN_SERVICES.contains("TaskProgressReminderSource"),
        "periodic step boundary must not construct the legacy task progress source"
    );
    assert!(
        !RUN_SERVICES.contains("ReminderKind::task_progress"),
        "periodic step boundary must not push or remove legacy task progress facts"
    );
}
