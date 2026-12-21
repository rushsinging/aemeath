//! Context domain 层共享生产常量（#1146 双轨归位）。

pub(crate) const HEURISTIC_CALIBRATION_RANGE: std::ops::RangeInclusive<f64> = 0.5..=2.0;

/// Provider usage 相对本地估算的可信区间（与校准 clamp 对齐）。
/// `api / heuristic` 落在该闭区间内才采信 API；否则预判改用本地估算。
pub(crate) const PROVIDER_USAGE_TRUST_RATIO_RANGE: std::ops::RangeInclusive<f64> =
    HEURISTIC_CALIBRATION_RANGE;

/// fallback/护栏中 previous_summary 允许嵌入的最大字符数（#1486）。
///
/// 多次 compact 时 previous_summary 若被全文 verbatim 嵌入会线性累加，
/// 最终撑爆 system prompt（真实事故：92 万字符 summary）。超过此上限时
/// 只保留 previous_summary 的关键尾部（最新状态），头部信息允许丢弃。
/// 定义在 domain 层，供 adapter（compact_summary）与 application
/// （active_summary 注入护栏）共同引用，避免 COLA 分层越界。
/// fallback/护栏中 previous_summary 允许嵌入的最大字符数（#1486）。
///
/// 多次 compact 时 previous_summary 若被全文 verbatim 嵌入会线性累加，
/// 最终撑爆 system prompt（真实事故：92 万字符 summary）。超过此上限时
/// 只保留 previous_summary 的关键尾部（最新状态），头部信息允许丢弃。
/// 定义在 domain 层，供 adapter（compact_summary）与 application
/// （active_summary 注入护栏）共同引用，避免 COLA 分层越界。
pub const FALLBACK_PREVIOUS_SUMMARY_CAP: usize = 20_000;

/// Compact 保留 tail（recent messages）的 token 预算封顶占窗口的百分数（#1773）。
///
/// 3% 刻意不用整数除法表达：`context_size / 33` 这类魔法除数会在 33 与 34
/// 之间反复横跳（33.3% 与 2.94% 混用），且调整比例时无法从代码看出意图。
/// Compact 保留 tail（recent messages）的 token 预算封顶占窗口的百分数（#1773）。
///
/// 3% 刻意不用整数除法表达：`context_size / 33` 这类魔法除数会在 33 与 34
/// 之间反复横跳（33.3% 与 2.94% 混用），且调整比例时无法从代码看出意图。
pub const COMPACT_TAIL_WINDOW_PERCENT: usize = 3;

/// clamp 后 effective window 仍低于此值时判定窗口配置错误（#1626）。
///
/// 低于该值的可用窗口连 system prompt 都无法稳定容纳，auto-compact
/// 只会风暴；此时应禁用 auto-compact 并告警（见 `MisconfiguredWindow`）。
/// clamp 后 effective window 仍低于此值时判定窗口配置错误（#1626）。
///
/// 低于该值的可用窗口连 system prompt 都无法稳定容纳，auto-compact
/// 只会风暴；此时应禁用 auto-compact 并告警（见 `MisconfiguredWindow`）。
pub const MIN_EFFECTIVE_WINDOW: usize = 1_024;

/// max_output 预留占窗口的比例上限（#1626）。
///
/// 未设护栏时 `max_output >= 窗口×98%`（如 8k 窗口 + 默认 8192 output）
/// max_output 预留占窗口的比例上限（#1626）。
///
/// 未设护栏时 `max_output >= 窗口×98%`（如 8k 窗口 + 默认 8192 output）
/// 会让 effective 归零、threshold 归零，任意一轮对话即恒触发
/// auto-compact，形成 compact 风暴直至熔断。预留 clamp 到窗口 25% 后
/// threshold 永不为 0；大窗口常规配置（如 200k 窗口 + 16k output）不受影响。
pub const MAX_OUTPUT_WINDOW_RATIO_CAP: usize = 4;

// ---------------------------------------------------------------------------
// Reminder 统一管线（domain/reminder.rs）——kind 标识、优先级缺省与 envelope 版本
// ---------------------------------------------------------------------------

/// reminder kind：任务进度（周期重注入，快照类）。
pub const KIND_TASK_PROGRESS: &str = "task_progress";

/// reminder kind：记忆更新（事件类）。
pub const KIND_MEMORY_UPDATED: &str = "memory_updated";

/// per-message 记忆主动召回（System One 重排后的相关记忆）。
pub const KIND_MEMORY_RECALL: &str = "memory_recall";

/// 后台进程完成通知（#252，事件类，OnEvent 触发）。
pub const KIND_BACKGROUND_PROCESS: &str = "background_process";
/// StuckGuard 重复行为提醒（工具重复 / 周期循环 / 文本停滞）：事件类，
/// 把「你已经重复了」这一事实告知模型，由模型自行纠偏。
pub const KIND_STUCK_GUARD: &str = "stuck_guard";

/// 注入优先级缺省：事件类（后台进程完成、memory 更新）最高。
pub const PRIORITY_EVENT: i32 = 300;

/// 注入优先级缺省：任务状态类。
pub const PRIORITY_TASK_STATE: i32 = 200;

/// 注入优先级缺省：环境类（guidance 变化、模型不匹配）最低。
pub const PRIORITY_ENVIRONMENT: i32 = 100;

/// 记忆召回 reminder：辅助上下文，低于任务状态（先砍它保任务态）。
pub const PRIORITY_MEMORY_RECALL: i32 = 150;

/// 统一 envelope 的格式版本：解析兼容与格式演进的依据。
pub const ENVELOPE_VERSION: u32 = 1;

/// 单次 build_window 的 reminder 注入 token 预算封顶（07-reminder-pipeline.md）。
///
/// reminder 是注意力补偿通道而非正文载体：超预算的低优先级块按
/// priority 截断滞留，下一轮优先补入。
pub const REMINDER_INJECTION_TOKEN_BUDGET: usize = 512;

// 留足中英文标题、尾注与 XML envelope 的空间，整条提醒须能独立送达。
pub(super) const REMINDER_MAX_CHARS: usize = 720;
pub(super) const REMINDER_ENTITY_MAX_CHARS: usize = 300;
pub(super) const REMINDER_VALUE_MAX_CHARS: usize = 80;
pub(super) const STORED_VALUE_MAX_CHARS: usize = 512;

/// LLM 视图的 user 输入时间前缀格式（渲染与剥离共用的唯一真源）。
///
/// canonical message 与落盘 JSON 不消费该格式：只有 Context window 渲染
/// （`domain::user_input_timestamp::render_user_input_timestamp_prefix`）与
/// compact 摘要剥离（`...::strip_user_input_timestamp_prefix`）引用它。
pub const USER_INPUT_TIMESTAMP_FORMAT: &str = "%Y-%m-%d %H:%M %z";
