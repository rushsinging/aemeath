//! Workflow crate 常量（归位约定：模块级纯值常量集中于此）。
/// 本 crate 日志 target；路由登记见 `packages/global/logging` routing_guard。
pub(crate) const LOG_TARGET: &str = "aemeath:agent:workflow";

/// 轨迹 journal 单行字节上限（§15.9）。
pub(crate) const MAX_JOURNAL_LINE_BYTES: usize = 4 * 1024;
