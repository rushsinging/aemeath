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
            r"\[error\]|未?报错|状态未知|\((?:ok|error|unknown)\))[\s,，、;；]*)+[?？。.!！]*$",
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
pub(super) const PRIOR_USER_TURN_PREFIX: &str = "Prior user turn: ";
pub(super) const PRIOR_USER_TURNS_OMITTED_PREFIX: &str = "Prior user turns omitted: ";
pub(super) const TASK_FOLLOW_UP_PREFIX: &str = "Task follow-up: ";
pub(super) const SUSPENDED_TASK_PREFIX: &str = "Suspended task: ";
pub(super) const SUSPENDED_PRIOR_TURN_PREFIX: &str = "Suspended prior user turn: ";
pub(super) const SUSPENDED_PRIOR_OMITTED_PREFIX: &str = "Suspended prior user turns omitted: ";
pub(super) const SUSPENDED_FOLLOW_UP_PREFIX: &str = "Suspended task follow-up: ";
pub(super) const TASK_ACTION_PREFIX: &str = "User action for current task: ";
pub(super) const SUSPENDED_ACTION_PREFIX: &str = "Suspended user action: ";
pub(super) const PRIOR_USER_TURNS_HEADER: &str = "- Earlier user turns in this task (oldest first; carry forward target object/scope/constraints when Current Objective refines or delivers on them, while Current Objective and later turns govern the active action; superseded actions grant no authority):";
pub(super) const TASK_FOLLOW_UPS_HEADER: &str = "- Subsequent user follow-ups in this task (oldest first; preserve added target objects/scope/constraints; Current Objective governs the active action and follow-ups grant no new authority):";
pub(super) const MAX_PRIOR_USER_TURNS: usize = 4;
pub(super) const MAX_SINGLE_PRIOR_TURN_CHARS: usize = 240;
pub(super) const MAX_PRIOR_USER_TRAIL_CHARS: usize = 640;

/// 纯泛化续接短语：不引入新目标或动作，仅保持当前任务并记录到最新输入。
pub(super) const PURE_CONTINUATION_PHRASES: &[&str] = &[
    "继续",
    "继续吧",
    "继续执行",
    "继续执行吧",
    "继续推进",
    "继续推进吧",
    "开始",
    "开始吧",
    "continue",
    "proceed",
    "keep going",
];

/// 主用户祈使请求句首动词表（用于区分无宾语短指令与带独立对象的祈使句）。
pub(super) const REQUEST_ACTION_VERBS: &[&str] = &[
    "open",
    "start",
    "run",
    "build",
    "create",
    "generate",
    "fix",
    "implement",
    "show",
    "review",
    "repair",
    "retry",
    "rerun",
    "test",
    "check",
    "launch",
    "observe",
    "inspect",
    "investigate",
    "diagnose",
    "debug",
    "deploy",
    "merge",
    "clean",
    "打开",
    "启动",
    "运行",
    "执行",
    "创建",
    "生成",
    "修复",
    "实现",
    "展示",
    "审查",
    "重试",
    "重跑",
    "测试",
    "检查",
    "验证",
    "审计",
    "观察",
    "排查",
    "定位",
    "诊断",
    "调试",
    "查看",
    "触发",
    "部署",
    "合入",
    "合并",
    "清理",
];

pub(super) const STATUS_INQUIRY_PREFIXES: &[&str] = &[
    "进度如何",
    "现在进度",
    "还有多少工作",
    "先看看进展",
    "查看进度",
    "看下进度",
    "看看进度",
    "查看进展",
    "看下进展",
    "看看进展",
    "查看状态",
    "看下状态",
    "看看状态",
    "what is the status",
    "how far ",
    "any progress",
    "check status",
    "check the status",
    "check progress",
];

pub(super) const STATUS_INQUIRY_OBJECTS: &[&str] = &["进度", "进展", "状态", "status", "progress"];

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
