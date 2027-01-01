//! 普通压缩编排的重试和本地降级预算。

pub(super) const MAX_REDUCE_REFRESH_ROUNDS: usize = 3;
/// 单个阶段格式无效时，最多额外请求一次模型修复结构。
pub(super) const MAX_TYPED_OUTPUT_REPAIR_ATTEMPTS: usize = 1;

/// 每个压缩请求最多重试五次，累计等待不含模型生成时间。
pub(super) const COMPACT_PROVIDER_RETRY_LIMIT: u32 = 5;
pub(super) const COMPACT_PROVIDER_WAIT_BUDGET: std::time::Duration =
    std::time::Duration::from_secs(90);
pub(super) const COMPACT_RATE_LIMIT_BASE_MS: u64 = 2_000;
pub(super) const COMPACT_TRANSIENT_BASE_MS: u64 = 500;

/// 本地降级按 UTF-8 边界截取单条文本，最终摘要仍受整体预算约束。
pub(super) const FALLBACK_TEXT_BLOCK_MAX_BYTES: usize = 2_000;
pub(super) const FALLBACK_TOOL_RESULT_MAX_BYTES: usize = 4_000;
/// 局部 map 分块降级为其余分块事实与用户原话轨迹预留的 token 空间。
pub(super) const CHUNK_FALLBACK_RESERVE_TOKENS: usize = 800;
/// 提交前附加工具回执、历史视图 framing 头与任务快照时，在 LLM 精简阶段预留的 token 余量。
pub(super) const MECHANICAL_FRAMING_RESERVE_TOKENS: usize = 160;
