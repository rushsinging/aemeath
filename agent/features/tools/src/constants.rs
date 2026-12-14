//! Tools crate 身份常量（#1146 双轨归位）。

pub(crate) const LOG_TARGET: &str = "aemeath:agent:tools";

/// 词法高置信阈值：命中分数 ≥ 该值（exact=100 / name contains=80）短路评分。
pub(crate) const LEXICAL_CONFIDENT_THRESHOLD: f64 = 80.0;

/// ToolSearch 语义重排候选文案字符上限（与 memory 重排同口径，prose 评分头截断防爆 token）。
pub(crate) const TOOL_SEARCH_CRITERIA_MAX_CHARS: usize = 500;

/// ToolSearch 语义重排 instructions（Qwen3-Reranker instruct 定向口径）。
pub(crate) const TOOL_SEARCH_INSTRUCTIONS: &str =
    "Given a tool search query from a coding agent, select the most relevant tools.";

/// Selecting 状态约束下放行的 workflow 工具（#2160）。
///
/// 只读工具一律放行：`workflow_query` 读图，`workflow_locate_trace` /
/// `workflow_fetch_trace` 读历史执行轨迹——已完成 workflow 的结论与过程仍须
/// 可回查，Selecting 不该把只读检索挡在门外（端到端验收发现）。
pub(crate) const WORKFLOW_SELECTING_ALLOWED_TOOLS: [&str; 5] = [
    "workflow_create",
    "workflow_list",
    "workflow_query",
    "workflow_locate_trace",
    "workflow_fetch_trace",
];
/// Selecting 下只放行单一动作工具的 name（#2160）。
pub(crate) const WORKFLOW_SELECTING_ACTION_GATED_TOOL: &str = "workflow_update";
/// Selecting 下该工具唯一放行的 action（#2160）。
pub(crate) const WORKFLOW_SELECTING_ALLOWED_ACTION: &str = "activate";

/// `workflow_fetch_trace` 单条消息预算（8KB）。
pub(crate) const TRACE_SINGLE_MESSAGE_LIMIT: usize = 8 * 1024;

/// `workflow_fetch_trace` 单页预算（16KB）。
pub(crate) const TRACE_PAGE_LIMIT: usize = 16 * 1024;

/// 统一续读游标格式版本与前缀。
pub(crate) const TRACE_CURSOR_VERSION: u8 = 1;
pub(crate) const TRACE_CURSOR_PREFIX: &str = "v1.";
