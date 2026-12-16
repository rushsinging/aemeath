//! compact 子域常量（#1146 双轨归位）。

pub(crate) const EXPLORATORY_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "WebFetch",
    "WebSearch",
    "LS",
    "ToolSearch",
];
pub(crate) const SNIPPABLE_TOOLS: &[&str] = &["Read", "Grep", "Glob"];
pub(crate) const WRITE_TOOLS: &[&str] = &["Edit", "Write"];
/// 历史 session summary 的旧标题，解析侧必须兼容。
pub(crate) const LEGACY_TASK_STATE_HEADING: &str = "\n\n## Current TaskData State\n";

/// task companion 的当前写入标题（写入侧与解析侧共用的唯一真相）。
pub const TASK_STATE_HEADING: &str = "\n\n## Current Task State\n";

pub(crate) const CONTENT_ESCAPE_PREFIX: &str = "\\";

pub(crate) const SECTION_HEADINGS: [&str; 10] = [
    "Immutable Constraints",
    "Current Objective",
    "Committed Facts",
    "Uncommitted Working Set",
    "Open Decisions / Risks",
    "Resume Cursor",
    "Required Revalidation",
    "Committed Decisions",
    "Archived Milestones",
    "Continuation Status",
];

/// 可选分区：旧 summary（尚无该分区）允许缺失，缺失按空处理；
/// 出现时仍参与顺序校验。当前仅 `Committed Decisions`。
pub(crate) const OPTIONAL_SECTION_INDICES: [usize; 1] = [7];

/// #2213：Resume Cursor 与 Current Objective 对齐判断时忽略的高频词。
pub(crate) const RESUME_ALIGNMENT_STOP_WORDS: [&str; 17] = [
    "the",
    "and",
    "with",
    "from",
    "that",
    "this",
    "then",
    "into",
    "only",
    "have",
    "were",
    "will",
    "must",
    "next",
    "action",
    "current",
    "objective",
];
