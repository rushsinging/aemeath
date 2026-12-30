//! 压缩管线观测指标（#2132）。
//!
//! 字段语义与 `[compact] ...` 日志一一对应：形状（分块/并发/波次）、
//! 阶段耗时（map/reduce/refresh/总）、降级计数。日志负责事后排查，
//! 本结构负责结构化消费（评测 harness / 事件），两条路径同一真相源。

/// 传输层调用指标。并行请求的等待分别计时，其和可能大于墙钟耗时。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct CompactProviderMetricsData {
    /// 实际进入 invoke_text 的次数，含空输出重发、格式修复和预算精简。
    pub provider_calls: u64,
    /// 同时返回输入和输出用量的次数。小于 provider_calls 时总量只有部分覆盖。
    pub usage_calls: u64,
    pub usage_input_tokens: Option<u64>,
    pub usage_output_tokens: Option<u64>,
    pub usage_reasoning_tokens: Option<u64>,
    pub usage_cache_read_tokens: Option<u64>,
    pub usage_cache_write_tokens: Option<u64>,
    /// 发生可重试传输错误后实际再次发出的请求数。
    pub provider_retries: u64,
    /// 实际收到的限流错误数，含最后一次失败。
    pub rate_limits: u64,
    /// 全部请求的退避与共享冷却实际等待毫秒数。
    pub retry_wait_ms: u64,
    /// 其中由其他请求的限流延长或触发的等待毫秒数。
    pub shared_wait_ms: u64,
    /// 用尽重试次数的请求数。
    pub retry_limit_exhausted: u64,
    /// 等待下限超过剩余预算的请求数，含因共享冷却未能首次发出的请求。
    pub retry_budget_exhausted: u64,
}

/// 单次压缩的观测指标；`Default` 表示"未采集"。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct CompactMetricsData {
    #[serde(flatten)]
    pub provider: CompactProviderMetricsData,
    /// 实际调用的压缩模型（`provider/model`）；本地压缩为 `None`。
    pub model: Option<String>,
    /// 压缩模型输出上限。
    pub max_output_tokens: Option<u32>,
    /// 压缩前消息总数。
    pub total_messages: usize,
    /// 参与摘要的早期消息数。
    pub early_messages: usize,
    /// 参与摘要的早期消息 token 估算。
    pub early_tokens: usize,
    /// map 分块数（未走 map-reduce 时为 0）。
    pub chunk_count: usize,
    /// map 并发上限。
    pub concurrency: usize,
    /// map 波次 = ceil(chunk_count / concurrency)。
    pub waves: usize,
    /// 各块耗时之和：用于计算并行效率，识别"串行等待"。
    pub chunk_ms_sum: u64,
    /// 单块耗时 p50。
    pub chunk_ms_p50: u64,
    /// 单块耗时 p95。
    pub chunk_ms_p95: u64,
    /// 最慢单块耗时。
    pub chunk_ms_max: u64,
    /// map 阶段墙钟耗时。
    pub map_ms: u64,
    /// reduce 阶段耗时（本地归并 + 渲染）。
    pub reduce_ms: u64,
    /// refresh 收敛轮数。
    pub refresh_rounds: usize,
    /// refresh 累计耗时。
    pub refresh_ms: u64,
    /// 降级到本地摘要的块数。
    pub degraded_chunks: usize,
    /// 按脱敏原因统计本地回退，包含分块、整轮和预算精简。
    pub degradation_reasons: std::collections::BTreeMap<String, usize>,
    /// verify_sources 因证据不匹配而拒绝的 fact 数。
    pub source_rejected: usize,
    /// 通过来源核验的用户约束候选数，含临时约束和撤销。
    pub matched_user_constraints: usize,
    /// 最终快照中可恢复的有效会话约束数，含继承项。未检查时为 None。
    pub active_user_constraints: Option<usize>,
    /// 约束撤销/替换因目标缺失或目标不唯一而无法应用的次数。
    pub constraint_conflicts: usize,
    /// 目标比对结果：`None` 表示未发生比对；
    /// `Some(true)` 表示从主用户原文兜底恢复，`Some(false)` 表示模型目标与原文匹配。
    pub objective_restored: Option<bool>,
    /// 压缩整体墙钟耗时。
    pub total_ms: u64,
}

impl CompactMetricsData {
    /// 并行效率：各块耗时之和 / map 墙钟（理想值≈`concurrency`）。
    ///
    /// 明显低于并发上限说明 map 实际是串行等待（provider 限流/单连接），
    /// 而不是模型本身慢。
    pub fn parallel_efficiency(&self) -> f64 {
        if self.map_ms == 0 {
            0.0
        } else {
            self.chunk_ms_sum as f64 / self.map_ms as f64
        }
    }

    /// 压缩率：摘要 token / 早期消息 token（>1 表示摘要反而变长）。
    pub fn compression_ratio(&self, summary_tokens: usize) -> f64 {
        if self.early_tokens == 0 {
            0.0
        } else {
            summary_tokens as f64 / self.early_tokens as f64
        }
    }
}

#[cfg(test)]
#[path = "metrics_tests.rs"]
mod metrics_tests;
