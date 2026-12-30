//! compact 子域常量（#1146 双轨归位）。

/// 跳闸后先冷却，再允许一次半开探测，避免持续重试。
pub(super) const AUTO_COMPACT_RECOVERY_COOLDOWN: std::time::Duration =
    std::time::Duration::from_secs(30);
pub(super) const AUTO_COMPACT_RECOVERY_PROBES: u8 = 1;

pub(super) const PROHIBITION_PREFIXES: &[&str] = &[
    "禁止",
    "不得",
    "不能",
    "不可",
    "不允许",
    "不准",
    "不要",
    "不许",
    "never ",
    "do not ",
    "don't ",
    "must not ",
];
pub(super) const REVALIDATE_OBJECTIVE: &str =
    "Revalidate the latest user objective before continuing.";
pub(super) const TOOL_RECEIPT_PREFIX: &str = "tool-receipt-v1 ";
pub(super) const TOOL_RECEIPT_DISPLAY_PREFIX: &str = "Tool receipt: ";
pub(super) static TOOL_RECEIPT_LINE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?ix)^\s*(?:[a-z0-9_.:/-]+[\s,，、;；]*)?",
            r"(?:(?:call\s*=\s*[0-9.]+|is_error\s*=\s*(?:true|false|unknown)|",
            r"未?报错|状态未知|\((?:ok|error|unknown)\))[\s,，、;；]*)+[?？。.!！]*$",
        ))
        .expect("valid tool receipt display grammar")
    });
pub(super) const TOOL_RECEIPT_LIMIT: usize = 4;
pub(super) const TOOL_RECEIPT_NAME_BYTES: usize = 128;
pub(super) const ONE_USE_PREFIX: &str = "one-use-v1 ";
pub(super) const CONFIRMATION_PREFIX: &str = "user-confirmation-v1 ";
pub(super) const SHORT_AFFIRMATIVE_LEADS: &[&str] = &[
    "嗯",
    "好",
    "好的",
    "可以",
    "同意",
    "行",
    "收到",
    "明白",
    "了解",
    "ok",
    "yes",
    "sure",
    "sounds good",
    "lgtm",
];
pub(super) const LATEST_INPUT_PREFIX: &str = "Latest user input: ";
pub(super) const SUSPENDED_TASK_PREFIX: &str = "Suspended task: ";
pub(super) const TASK_ACTION_PREFIX: &str = "User action for current task: ";
pub(super) const SUSPENDED_ACTION_PREFIX: &str = "Suspended user action: ";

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
