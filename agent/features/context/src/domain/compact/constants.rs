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

/// 主用户祈使请求句首动词表（用于拆分动词与宾语，避免无宾语短指令覆写任务对象）。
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
    "watch",
    "monitor",
    "inspect",
    "investigate",
    "diagnose",
    "debug",
    "explain",
    "analyze",
    "analyse",
    "trace",
    "trigger",
    "deploy",
    "merge",
    "clean",
    "cleanup",
    "rollback",
    "revert",
    "publish",
    "release",
    "update",
    "upgrade",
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
    "处理",
    "解决",
    "修改",
    "修正",
    "审计",
    "观察",
    "监控",
    "排查",
    "定位",
    "诊断",
    "调试",
    "分析",
    "解释",
    "查明",
    "查一下",
    "查下",
    "查看",
    "看下",
    "看一下",
    "看看",
    "触发",
    "部署",
    "合入",
    "合并",
    "清理",
    "回滚",
    "发布",
    "更新",
    "升级",
];

pub(super) const STATUS_INQUIRY_PREFIXES: &[&str] = &[
    "进度如何",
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
    "check status",
    "check the status",
    "check progress",
];

pub(super) const STATUS_INQUIRY_OBJECTS: &[&str] = &["进度", "进展", "状态", "status", "progress"];

/// 故障/异常排查请求所需的询问或诊断线索（与症状线索同时命中才判定为排查请求）。
pub(super) const DIAGNOSTIC_INQUIRY_CUES: &[&str] = &[
    "为什么",
    "为何",
    "怎么",
    "为啥",
    "原因",
    "哪出错",
    "哪里错",
    "什么问题",
    "啥问题",
    "排查",
    "诊断",
    "定位",
    "why",
    "how come",
    "what caused",
    "what went wrong",
    "reason",
    "root cause",
    "diagnose",
    "investigate",
    "debug",
    "troubleshoot",
];

pub(super) const DIAGNOSTIC_FAILURE_CUES: &[&str] = &[
    "失败",
    "报错",
    "错误",
    "异常",
    "崩溃",
    "挂了",
    "挂的",
    "卡住",
    "超时",
    "不工作",
    "无法",
    "没生效",
    "未生效",
    "不对",
    "不合理",
    "缺页",
    "缺少",
    "缺失",
    "断了",
    "退化",
    "回归",
    "红了",
    "不通过",
    "没过",
    "未通过",
    "fail",
    "failed",
    "failing",
    "failure",
    "error",
    "broken",
    "crash",
    "crashed",
    "timeout",
    "timed out",
    "stuck",
    "hang",
    "hung",
    "exception",
    "panic",
    "regression",
    "not working",
    "doesn't work",
    "didn't work",
];

pub(super) const DIAGNOSTIC_NEGATED_SYMPTOMS: &[&str] = &[
    "没有错误",
    "没报错",
    "未报错",
    "没有报错",
    "没失败",
    "未失败",
    "没有失败",
    "no error",
    "no failure",
    "not failed",
];

/// 判断排查请求是否携带独立新对象时剥离的虚词、副词与代词。
pub(super) const DIAGNOSTIC_SUBJECT_FILLERS: &[&str] = &[
    "还是",
    "仍然",
    "依然",
    "一直",
    "老是",
    "总是",
    "一下",
    "一下子",
    "这个",
    "那个",
    "这里",
    "那里",
    "它们",
    "帮我",
    "请",
    "又",
    "还",
    "总",
    "老",
    "的",
    "了",
    "呢",
    "吗",
    "啊",
    "呀",
    "吧",
    "这",
    "那",
    "它",
    "会",
    "是",
    "still",
    "again",
    "keep",
    "keeps",
    "did",
    "does",
    "do",
    "is",
    "are",
    "was",
    "were",
    "the",
    "this",
    "that",
    "it",
    "them",
    "they",
    "please",
    "can",
    "could",
    "you",
    "a",
    "an",
];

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
