use super::{MemoryCategory, MemoryEntry, MemoryError, MemoryId, MemoryLayer};
use crate::domain::policy::{jaccard_token_sets, token_set};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

fn null_as_empty_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<Vec<T>>::deserialize(deserializer).map(Option::unwrap_or_default)
}

fn default_memory_layer() -> MemoryLayer {
    MemoryLayer::Project
}

/// 观测/日志用的引用 token 截断：模型编造的引用可能是很长的内容片段，
/// 日志只保留可辨识前缀，避免污染日志与泄露正文。
pub(crate) fn truncate_reference_token(token: &str, max_chars: usize) -> String {
    if token.chars().count() <= max_chars {
        return token.to_string();
    }
    let mut truncated: String = token.chars().take(max_chars).collect();
    truncated.push('…');
    truncated
}

/// A candidate memory produced by Reflection, before it becomes a `MemoryEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySuggestion {
    #[serde(default = "default_memory_layer")]
    pub layer: MemoryLayer,
    pub category: MemoryCategory,
    pub content: String,
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub reason: String,
    /// 本建议取代哪些已有记忆（apply 时建立 `superseded_by = 留存条目 id`）。
    /// 只由 apply 消费，不直接写库（#1774）。
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    pub supersedes: Vec<MemoryId>,
    /// 本建议归纳自哪些已有记忆（apply 后成为新条目的 `evidence`，且置
    /// `kind = Synthesized`）。少于两条来源不是归纳而是复制，M13 要求
    /// 降级为普通建议（#1776）。
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    pub synthesizes: Vec<MemoryId>,
    /// #2007：条目级 TTL（秒）覆盖全局默认；`0` = 永不过期；缺省沿用全局
    /// 默认（memory.default_ttl_secs）。时效性事实建议短 TTL，长期决策省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

/// The complete published-language response expected from a Reflection model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflectionOutput {
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    pub deviations: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    pub suggested_memories: Vec<MemorySuggestion>,
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    pub outdated_memories: Vec<String>,
}

#[derive(Debug, Error)]
pub enum ReflectionError {
    #[error("reflection response JSON is invalid")]
    Parse,
    #[error("reflection response could not be parsed as JSON")]
    Unparseable,
    #[error("invalid reflection memory suggestion: {0}")]
    InvalidSuggestion(String),
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

pub type ReflectionResult<T> = Result<T, ReflectionError>;

/// Reflect prompt 容量预算：注入当前 active 数、收敛目标与硬上限。
///
/// `target_active_entries` 是 LLM 应收敛到的目标；`max_entries` 是层硬上限。
/// 二者差值是后续 `memory add` 缓冲。NEVER 用本结构做输入截断。
/// #1987：corpus 现状里的高相似重复对（行序号与 prompt 引用契约同源）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReflectionDuplicatePair {
    pub left_ordinal: usize,
    pub right_ordinal: usize,
    pub score: f64,
}

/// #1987：注入 prompt 的 corpus 现状快照（project 层）。
#[derive(Debug, Clone, PartialEq)]
pub struct ReflectionCorpusStatus {
    pub archive_count: usize,
    /// 按 decision/fact/preference/pattern/pitfall 固定序，只含计数 > 0 的类目。
    pub category_counts: Vec<(MemoryCategory, usize)>,
    pub duplicate_pairs: Vec<ReflectionDuplicatePair>,
}

/// `target_active_entries` 是 LLM 应收敛到的目标；`max_entries` 是层硬上限。
/// 二者差值是后续 `memory add` 缓冲。NEVER 用本结构做输入截断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReflectionCapacityBudget {
    pub active_count: usize,
    pub target_active_entries: usize,
    pub max_entries: usize,
}

/// 反思输入引用表：本次运行内稳定的行序号（从 1 起）→ 已有记忆 id。
///
/// 反思模型只看得到行首序号（`[M1]`、`[M2]`…），NEVER 看到 UUID；解析模型输出
/// 时经本表把序号映射回真实 id。序号仅在产生它的那次反思运行内有效。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReflectionReferenceTable {
    references: Vec<(u32, MemoryId)>,
}

impl ReflectionReferenceTable {
    /// 行序 MUST 与 [`ReflectionEngine::format_memory_summary`] 的渲染顺序一致
    /// （两者都以同一 `entries` 切片为基准）。
    pub fn from_entries(entries: &[MemoryEntry]) -> Self {
        Self {
            references: entries
                .iter()
                .enumerate()
                .map(|(index, entry)| (index as u32 + 1, entry.id))
                .collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.references.len()
    }

    pub fn is_empty(&self) -> bool {
        self.references.is_empty()
    }

    /// 解析一条模型引用。接受两类形式：
    /// - 完整 UUID（兼容模型直填真实 id 的情况）；
    /// - 本表行序号：`M3` / `m3` / `[M3]` / `#3` / `3`。
    ///
    /// 无法解析时返回 `None`，由调用方降级（跳过并记录），NEVER 失败整批。
    pub fn resolve(&self, token: &str) -> Option<MemoryId> {
        let trimmed = token.trim();
        if let Ok(id) = MemoryId::new(trimmed) {
            return Some(id);
        }
        let ordinal = parse_reference_ordinal(trimmed)?;
        self.references
            .iter()
            .find(|(candidate, _)| *candidate == ordinal)
            .map(|(_, id)| *id)
    }
}

fn parse_reference_ordinal(token: &str) -> Option<u32> {
    let stripped = token.trim();
    let stripped = stripped.strip_prefix('[').unwrap_or(stripped);
    let stripped = stripped.strip_suffix(']').unwrap_or(stripped);
    let stripped = stripped.trim();
    let stripped = stripped
        .strip_prefix('M')
        .or_else(|| stripped.strip_prefix('m'))
        .or_else(|| stripped.strip_prefix('#'))
        .unwrap_or(stripped);
    stripped
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|ordinal| *ordinal > 0)
}

/// 逐条解析建议里的引用 token：可解析者映射为真实 id，无法解析者跳过并记录
/// （NEVER 失败整批）。
fn resolve_reference_tokens(
    tokens: Vec<String>,
    references: &ReflectionReferenceTable,
    field: ReflectionReferenceField,
    unresolved: &mut Vec<UnresolvedReflectionReference>,
) -> Vec<MemoryId> {
    tokens
        .into_iter()
        .filter_map(|token| match references.resolve(&token) {
            Some(id) => Some(id),
            None => {
                unresolved.push(UnresolvedReflectionReference {
                    field,
                    token: truncate_reference_token(&token, 80),
                });
                None
            }
        })
        .collect()
}

/// 反思输入构造产物：prompt 文本 + 引用表（解析模型输出时使用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionPrompt {
    pub text: String,
    pub references: ReflectionReferenceTable,
}

/// 无法解析的引用所属字段（观测分类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflectionReferenceField {
    Outdated,
    Supersedes,
    Synthesizes,
}

/// 一条无法解析的模型引用：原始 token 截断后保留，供日志观测。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedReflectionReference {
    pub field: ReflectionReferenceField,
    pub token: String,
}

/// 解析后的反思输出：引用（序号/UUID）已映射为真实 id；`unresolved` 记录被
/// 跳过的引用（NEVER 因单条坏引用使整批失败，也 NEVER 丢弃合法建议）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedReflectionOutput {
    pub output: ReflectionOutput,
    pub unresolved: Vec<UnresolvedReflectionReference>,
}

/// 模型输出的 wire 投影：引用字段以字符串承载（序号、UUID 或任意编造串），
/// 经引用表解析后才进入领域类型 [`ReflectionOutput`]。
#[derive(Debug, Clone, Deserialize)]
struct RawReflectionOutput {
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    deviations: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    suggested_memories: Vec<RawMemorySuggestion>,
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    outdated_memories: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawMemorySuggestion {
    #[serde(default = "default_memory_layer")]
    layer: MemoryLayer,
    category: MemoryCategory,
    content: String,
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    tags: Vec<String>,
    #[serde(default)]
    reason: String,
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    supersedes: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    synthesizes: Vec<String>,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

/// A provider-independent message projection used by the pure Reflection service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionMessage {
    pub role: String,
    pub text: String,
}

impl ReflectionMessage {
    pub fn new(role: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            text: text.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflectionTokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReflectionTrigger {
    Interval,
    PreCompact,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReflectionStatus {
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReflectionErrorCategory {
    LlmCall,
    EmptyResponse,
    Parse,
    InvalidSuggestion,
    Apply,
    History,
    Cancelled,
    TimedOut,
    /// 进程被终止（崩溃/重启）导致 Running 事实未收口，由悬挂收口（reap）写入。
    Interrupted,
    /// apply 后 project active 仍 > target；整批未写。
    CapacityNotMet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReflectionApplyStatus {
    NotApplied,
    Applied,
    PartiallyApplied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflectionSafeSummary {
    pub id: String,
    pub timestamp: u64,
    pub trigger: ReflectionTrigger,
    pub status: ReflectionStatus,
    pub deviations: usize,
    pub suggestions: usize,
    pub outdated: usize,
    pub apply_status: ReflectionApplyStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_category: Option<ReflectionErrorCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<ReflectionTokenUsage>,
    pub duration_ms: u64,
    /// 反思游标（元数据非内容，Safe 边界允许携带）：见 `ReflectionRecord::coverage_end`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_end: Option<u64>,
    /// 持久化消息坐标，见 `ReflectionRecord::coverage_position`。
    /// 元数据非内容，Safe 边界允许携带；失败/取消记录为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_position: Option<share::message::MessagePosition>,
    /// 偏差观察文本：仅 `safe_summary_with_content()` 显式投影时携带（本地
    /// /reflect 查询）；默认 `safe_summary()` 为 None（Safe 边界不携带内容）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deviation_texts: Option<Vec<String>>,
    /// 建议记忆内容：同 `deviation_texts` 的显式投影口径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_memories: Option<Vec<MemorySuggestion>>,
}

/// 申请结果值对象：Reflection 建议的应用完成度（原摆放于 ports，依赖方向回归 domain）。
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ReflectionApplyResult {
    /// Number of requested operations (suggestions plus outdated-memory marks).
    pub attempted: usize,
    /// Number of operations durably completed. This can be smaller than
    /// `attempted` when a cross-layer apply returns `MemoryError::PartialApply`.
    pub completed: usize,
    pub suggestions_added: usize,
    pub outdated_marked: usize,
    /// Supersede relations durably established (#1774). A relation rejected by
    /// the cycle guard (M9) counts in neither this nor `completed`, so
    /// `attempted - completed` stays the honest skipped-operation count.
    pub superseded: usize,
    /// 应用完成后 project 层的有效 active 数（outdated/superseded/TTL 之外），
    /// 供反思收敛率评测直接从 apply 结果读取；解析失败等未触达 apply 的
    /// 路径保持 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_after: Option<usize>,
    /// 本次 apply 所依据的容量目标（policy.target_active_entries）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_target: Option<usize>,
}

/// One completed Reflection result. Persistence is supplied by a separate adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflectionRecord {
    pub id: String,
    pub timestamp: u64,
    pub trigger: ReflectionTrigger,
    pub status: ReflectionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<ReflectionOutput>,
    pub apply_result: Option<ReflectionApplyResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_category: Option<ReflectionErrorCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<ReflectionTokenUsage>,
    pub duration_ms: u64,
    /// 快照内的覆盖消息计数，仅用于诊断及兼容旧记录。跨窗口去重只认原始位置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_end: Option<u64>,
    /// 持久化消息坐标，本次反思覆盖到的最后一条会话消息的
    /// （session, run, step, index）。与 `coverage_end` 数值同源写入，供会话
    /// 恢复/压缩丢弃段与反思去重共享同一坐标系；旧记录缺该字段按 None。
    /// 仅 Succeeded 终态推进；失败/取消保持 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_position: Option<share::message::MessagePosition>,
    /// 执行编排 sweep_stale 实际归档的失效残留条数（未触达 sweep 的路径
    /// 保持 None）；与 apply_result 的去噪计数相互独立。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_swept: Option<u32>,
    /// 失败明细（诊断用）：截断后的原始错误文案，仅 Failed 记录可能填充。
    ///
    /// 只记 `error_category` 无法回答「哪一步失败、上游说了什么」，故在失败
    /// 落盘时随记录保留详情；旧记录缺该字段按 None 兼容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<String>,
}

impl ReflectionRecord {
    pub fn running(id: impl Into<String>, timestamp: u64, trigger: ReflectionTrigger) -> Self {
        Self {
            id: id.into(),
            timestamp,
            trigger,
            status: ReflectionStatus::Running,
            output: None,
            apply_result: None,
            error_category: None,
            token_usage: None,
            duration_ms: 0,
            coverage_end: None,
            coverage_position: None,
            stale_swept: None,
            error_detail: None,
        }
    }

    pub fn failed(
        id: impl Into<String>,
        timestamp: u64,
        trigger: ReflectionTrigger,
        error_category: ReflectionErrorCategory,
        duration_ms: u64,
    ) -> Self {
        Self {
            id: id.into(),
            timestamp,
            trigger,
            status: ReflectionStatus::Failed,
            output: None,
            apply_result: None,
            error_category: Some(error_category),
            token_usage: None,
            duration_ms,
            coverage_end: None,
            coverage_position: None,
            stale_swept: None,
            error_detail: None,
        }
    }

    /// 附加失败明细（诊断用）。`None` 保持原样，序列化时字段整体省略。
    #[must_use]
    pub fn with_error_detail(mut self, detail: Option<String>) -> Self {
        self.error_detail = detail;
        self
    }

    pub fn safe_summary(&self) -> ReflectionSafeSummary {
        let (deviations, suggestions, outdated) = self
            .output
            .as_ref()
            .map(|output| {
                (
                    output.deviations.len(),
                    output.suggested_memories.len(),
                    output.outdated_memories.len(),
                )
            })
            .unwrap_or_default();
        let apply_status = match &self.apply_result {
            None => ReflectionApplyStatus::NotApplied,
            Some(result) if result.completed < result.attempted => {
                ReflectionApplyStatus::PartiallyApplied
            }
            Some(_) => ReflectionApplyStatus::Applied,
        };
        ReflectionSafeSummary {
            id: self.id.clone(),
            timestamp: self.timestamp,
            trigger: self.trigger,
            status: self.status,
            deviations,
            suggestions,
            outdated,
            apply_status,
            error_category: self.error_category,
            token_usage: self.token_usage,
            duration_ms: self.duration_ms,
            coverage_end: self.coverage_end,
            coverage_position: self.coverage_position.clone(),
            deviation_texts: None,
            suggested_memories: None,
        }
    }

    /// 显式内容投影：在 `safe_summary()` 基础上携带偏差文本与建议内容。
    /// 仅供本地 /reflect 历史查询使用——Safe 边界（默认摘要不携带内容）不变。
    pub fn safe_summary_with_content(&self) -> ReflectionSafeSummary {
        let mut summary = self.safe_summary();
        if let Some(output) = &self.output {
            summary.deviation_texts = Some(output.deviations.clone());
            summary.suggested_memories = Some(output.suggested_memories.clone());
        }
        summary
    }
}

/// Stateless implementation of the Memory Reflection domain service.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReflectionEngine;

impl ReflectionEngine {
    fn extract_json_object(text: &str) -> Option<&str> {
        let start = text.find('{')?;
        let mut depth = 0usize;
        let mut in_string = false;
        let mut escaped = false;

        for (offset, ch) in text[start..].char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' if in_string => escaped = true,
                '"' => in_string = !in_string,
                '{' if !in_string => depth += 1,
                '}' if !in_string => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        // 偏移累计自 char_indices 的 len_utf8()，边界由遍历构造保证。
                        return Some(&text[start..start + offset + ch.len_utf8()]);
                        // allow unsafe_text_op
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn prompt_template(lang: &str) -> &'static str {
        if lang == "zh" {
            r#"你是 Aemeath 的 Reflection 引擎。请根据当前项目记忆和最近对话摘要，检查行为偏差、提出应写入的长期记忆、识别过时记忆。

要求：
- 只输出 JSON，不要输出 Markdown。
- 即使记忆列表为空、或没有任何条目需要处理，也必须只输出符合 schema 的 JSON
  对象（各数组填空数组），NEVER 输出解释、说明或任何文字。
- suggested_memories[].layer 只能是 project 或 global，默认优先使用 project。
- suggested_memories[].category 只能是 fact、decision、preference、pattern、pitfall。
- suggested_memories[].content 单条不超过 500 字符；信息过多时拆分为多条，NEVER
  超长输出（超长条目会被系统拒绝落盘）。
- 引用已有记忆只能使用「当前项目记忆」列表行首的序号（形如 M3，对应行首 [M3]）。
  NEVER 编造列表中不存在的序号，NEVER 用标签、正文或任何其他标识充当引用。
  正确示例："outdated_memories": ["M2"]。
  错误示例："outdated_memories": ["[Decision][some-tag]"] 或 ["some-tag-slug"]。
- outdated_memories 填应清除的条目序号，三类依据：
  ① 被新事实推翻、不应再注入；② 噪音：单次交付流水账（squash/CLOSED/清分支/
  安装版本推进）、已时过境迁的状态快照（磁盘空间、待 CI、进度百分比等）；
  ③ 越界：与本项目无关的内容（其它项目、通用环境琐事）——它们不属于本 corpus。
  清除噪音与越界条目不算「为凑数强制淘汰」，是维护 corpus 卫生的正当理由。
- suggested_memories[].synthesizes 只在**归纳多条已有记忆**时填这些条目序号。
- suggested_memories[].ttl_secs 是可选的条目级 TTL（秒）：时效性事实（版本号、
  进行中状态）建议短 TTL（如 604800=7 天）；长期决策省略该字段（沿用全局默认）；
  0 表示永不过期。
  单条来源不是归纳（那只是改写），此时留空数组——不足两条来源的归纳 MUST NOT
  产出。结论被新证据修正时在正文里写「曾…现…」，不要输出置信度数字。
- suggested_memories[].supersedes 只在**新记忆明确取代某条已有记忆**时填该
    条目序号（例如部署方式、端口、结论被新事实推翻）。两条记忆只是补充关系、或
    旧记忆仍然成立时，**必须留空数组**——误取代会让仍有价值的记忆停止注入。
  - 容量：当前项目记忆 active={active_count}，收敛目标 target={target_active_entries}（= floor(hard_cap×0.75)），硬上限 hard_cap={max_entries}。
    成功落盘后 active MUST ≤ target。当 active > target 时，MUST 通过 outdated_memories（将过时条目归档出 active）/
    supersedes / synthesizes 收敛；系统不会机械裁剪凑数，未达标整批不写。
    当 active ≤ target 时不要为凑数而强制淘汰；仅标记真正过时或被取代的条目。
  - 每轮 MUST 先审查存量：即使最近对话摘要为空、active ≤ target，也 MUST
    通读「当前项目记忆」，合并互补信息、提纯重复表述、保留有价值的事实；
    高相似对只是线索而非合并前提，未检出高相似对 NEVER 作为跳过存量归纳
    的理由；无须变更时允许空输出，NEVER 为凑数新增或机械淘汰。
  - 新旧结论取代：输出新建议时检查存量是否已有同主题旧结论；若新结论修正了旧口径，
    supersedes 中引用旧条目；发现盘上已存在新旧并存而本轮未通过 outdated_memories
    处理的，把旧条加入 outdated_memories——同一主题 NEVER 同时保留两个有效版本。
  - 判断重复/合并时，issue/PR 编号、日期、版本号本身不构成语义相似性依据——同编号的两条未必重复，编号不同的两条可能重复；以内容实质判断。
  - 超长提纯：带 [Overlong] 标注的条目 MUST 输出压缩版新建议（≤500 字符：保留结论
    与边界，删除过程叙述、流水账与重复例证）并在 supersedes 中引用原条目；确有不可
    压缩理由时说明，NEVER 原样保留。
  - suggested_memories[].content MUST NOT 携带 issue/PR 编号、commit hash、
    日期戳、版本串等标识性流水信息；归纳旧条目时只提取结论本身（结构性
    事实、口径、教训），NEVER 复制其交付痕迹。
  - 禁止建议 ephemeral fact：单次 PR squash/CLOSED/清分支、CLI 安装版本推进等流水账；此类应进 outdated_memories 或根本不写。
  - 没有内容时输出空数组。

JSON 格式：
{{
    "deviations": ["偏差描述"],
    "suggested_memories": [{{"layer":"project","category":"decision","content":"记忆内容","tags":["可选标签"],"reason":"为什么建议添加","supersedes":[],"synthesizes":[]}}],
    "outdated_memories": ["M3"]
}}

{corpus_status}
# 当前项目记忆
{project_memory}

# 最近对话摘要
{recent_summary}"#
        } else {
            r#"You are the Aemeath Reflection engine. Based on the current project memory and recent conversation summary, detect behavioral deviations, suggest long-term memories to write, and identify outdated memories.

Requirements:
- Output JSON only, no Markdown.
- Even if the list is empty or nothing needs processing, you must still output
  only a schema-valid JSON object (with empty arrays); NEVER answer with prose
  or explanations.
- suggested_memories[].layer must be project or global; prefer project by default.
- suggested_memories[].category must be fact, decision, preference, pattern, or pitfall.
- Each suggested_memories[].content must stay within 500 characters; split into
  multiple entries instead of exceeding it (over-length entries are rejected).
- Overlong refinement: entries marked [Overlong] MUST get a condensed replacement
  suggestion (≤500 characters: keep conclusions and boundaries, drop procedural
  narrative, delivery logs, and repeated examples) whose supersedes cites the
  original entry; state the reason only when it is truly incompressible — NEVER
  keep it as is.
- Reference existing memories ONLY by the ordinal shown at the start of each
  "Current project memory" line (e.g. M3 for a line beginning with [M3]).
  NEVER invent an ordinal that is not in the list; NEVER use tags, content, or
  any other identifier as a reference.
  Good: "outdated_memories": ["M2"].
  Bad: "outdated_memories": ["[Decision][some-tag]"] or ["some-tag-slug"].
- outdated_memories lists the ordinals of entries to remove, on three grounds:
  ① superseded by new facts and must stop being injected; ② noise entries:
  one-off delivery logs (squash/CLOSED/branch cleanup, install version bumps)
  and stale status snapshots (disk space, pending CI, progress percentages);
  ③ off-project content unrelated to this project (other projects, generic
  environment trivia) — it does not belong in this corpus. Removing noise and
  off-project entries is corpus hygiene, not quota-forced eviction.
- Fill suggested_memories[].synthesizes with the ordinals ONLY when this
  suggestion combines several existing memories into a new conclusion. A single
  source is not a synthesis — it is a restatement — so leave it empty; a
  synthesis over fewer than two sources must not be produced. When new evidence
  corrects a conclusion, phrase the change in the content ("used to …, now …")
  instead of emitting a confidence number.
- Set suggested_memories[].ttl_secs ONLY for time-sensitive facts (version
  numbers, in-flight status): a short TTL in seconds (e.g. 604800 = 7 days)
  schedules the entry for reflection review once it goes quiet; omit it for
  durable decisions (global default applies); 0 means never expires.
- Fill suggested_memories[].supersedes with an ordinal ONLY when the
    new memory explicitly replaces it (a changed deploy target, port, or reversed
    conclusion). Leave it empty when the two memories merely complement each
    other or the old one still holds — a wrong supersede stops a still-valuable
    memory from being injected.
  - Capacity: current project memory active={active_count}, converge target={target_active_entries} (= floor(hard_cap×0.75)), hard_cap={max_entries}.
    After a successful commit active MUST be ≤ target. When active > target, MUST converge via outdated_memories
    (archives outdated entries out of active) / supersedes / synthesizes; the system never mechanically trims to target,
    and a miss fails the whole apply with no writes.
    When active ≤ target, do not force eviction just to hit a quota; only mark truly outdated or replaced entries.
  - Every round MUST review the existing corpus first: even when the recent
    conversation summary is empty and active ≤ target, you MUST
    read the whole Current project memory list, merge complementary
    information, distill overlapping phrasing, and keep still-valuable
    facts; high-similarity pairs are only a clue, not a precondition for
    merging — the absence of such pairs is NEVER a reason to skip the
    corpus review; an empty output is allowed when nothing needs to change;
    NEVER add or evict mechanically to hit a quota.
  - New-conclusion supersession: before emitting a suggestion, check whether an
    older conclusion on the same topic already exists; if the suggestion corrects
    the old convention, its supersedes must cite the superseded entry. If old and
    new versions of the same topic already coexist on disk and the old one is not
    handled via outdated_memories this round, add the old entry to
    outdated_memories — a topic NEVER keeps two valid versions at once.
  - When judging duplicates or merges, issue/PR numbers, dates, and version
    strings do not by themselves establish semantic similarity — two entries
    sharing a number may differ, two entries with different numbers may be
    duplicates; judge by substance of the content.
  - suggested_memories[].content MUST NOT carry issue/PR numbers, commit
    hashes, date stamps, or version strings as identification debris; when
    synthesizing older entries, extract only the conclusion itself (structural
    facts, decisions, lessons) and NEVER copy their delivery traces.
  - Never suggest ephemeral facts: one-off PR squash/CLOSED/branch cleanup, CLI install version bumps, etc.
    Put those in outdated_memories or omit them.
  - Output empty arrays when there is nothing.

JSON format:
{{
    "deviations": ["deviation description"],
    "suggested_memories": [{{"layer":"project","category":"decision","content":"memory content","tags":["optional tag"],"reason":"why this is suggested","supersedes":[],"synthesizes":[]}}],
    "outdated_memories": ["M3"]
}}

{corpus_status}
# Current project memory
{project_memory}

# Recent conversation summary
{recent_summary}"#
        }
    }
}

impl ReflectionEngine {
    pub fn build_prompt(
        &self,
        project_memory: &str,
        recent_summary: &str,
        lang: &str,
        capacity: ReflectionCapacityBudget,
        corpus_status: Option<&ReflectionCorpusStatus>,
    ) -> String {
        let corpus_status = corpus_status
            .map(|status| Self::corpus_status_section(status, lang))
            .unwrap_or_default();
        Self::prompt_template(lang)
            .replace("{corpus_status}", &corpus_status)
            .replace("{project_memory}", project_memory)
            .replace("{recent_summary}", recent_summary)
            .replace("{active_count}", &capacity.active_count.to_string())
            .replace(
                "{target_active_entries}",
                &capacity.target_active_entries.to_string(),
            )
            .replace("{max_entries}", &capacity.max_entries.to_string())
    }

    /// 解析模型输出并把引用（序号/UUID）映射为真实 id。
    ///
    /// 单条无法解析的引用被跳过并记录到 `unresolved`——NEVER 使整批失败，
    /// NEVER 丢弃合法建议（引用契约事故形态的根因修复）。
    pub fn parse_output(
        &self,
        raw: &str,
        references: &ReflectionReferenceTable,
    ) -> ReflectionResult<ResolvedReflectionOutput> {
        self.parse_output_diagnostic(raw, references)
            .map_err(|(error, _)| error)
    }

    /// 保留现有领域错误，同时向执行层提供不含响应正文的解析位置。
    pub(crate) fn parse_output_diagnostic(
        &self,
        raw: &str,
        references: &ReflectionReferenceTable,
    ) -> Result<ResolvedReflectionOutput, (ReflectionError, Option<String>)> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err((ReflectionError::Unparseable, None));
        }

        let fenced = trimmed
            .split_once("```json")
            .and_then(|(_, rest)| rest.split_once("```").map(|(json, _)| json.trim()));
        let source = if let Some(json) = fenced {
            json
        } else if let Some(json) = Self::extract_json_object(trimmed) {
            json
        } else if trimmed.starts_with('{') {
            // Preserve serde's structural error for JSON-looking, incomplete input.
            trimmed
        } else {
            return Err((ReflectionError::Unparseable, None));
        };

        let raw_output: RawReflectionOutput = serde_json::from_str(source).map_err(|error| {
            let detail = format!(
                "category={:?} line={} column={}",
                error.classify(),
                error.line(),
                error.column(),
            );
            (ReflectionError::Parse, Some(detail))
        })?;
        let mut unresolved = Vec::new();
        let mut suggested_memories = Vec::with_capacity(raw_output.suggested_memories.len());
        for (index, suggestion) in raw_output.suggested_memories.into_iter().enumerate() {
            if suggestion.content.trim().is_empty() {
                return Err((
                    ReflectionError::InvalidSuggestion(format!(
                        "suggested_memories[{index}].content must not be empty"
                    )),
                    None,
                ));
            }
            suggested_memories.push(MemorySuggestion {
                layer: suggestion.layer,
                category: suggestion.category,
                content: suggestion.content,
                tags: suggestion.tags,
                reason: suggestion.reason,
                ttl_secs: suggestion.ttl_secs,
                supersedes: resolve_reference_tokens(
                    suggestion.supersedes,
                    references,
                    ReflectionReferenceField::Supersedes,
                    &mut unresolved,
                ),
                synthesizes: resolve_reference_tokens(
                    suggestion.synthesizes,
                    references,
                    ReflectionReferenceField::Synthesizes,
                    &mut unresolved,
                ),
            });
        }
        let outdated_memories = raw_output
            .outdated_memories
            .into_iter()
            .filter_map(|token| match references.resolve(&token) {
                Some(id) => Some(id.to_string()),
                None => {
                    unresolved.push(UnresolvedReflectionReference {
                        field: ReflectionReferenceField::Outdated,
                        token: truncate_reference_token(&token, 80),
                    });
                    None
                }
            })
            .collect();

        Ok(ResolvedReflectionOutput {
            output: ReflectionOutput {
                deviations: raw_output.deviations,
                suggested_memories,
                outdated_memories,
            },
            unresolved,
        })
    }

    /// #1987：全量两两词法相似度（预分词集合），返回 ≥ 阈值的 top-K 对
    /// （score 降序、行序号升序 tie-break）。序号与 `format_memory_summary`
    /// 的 M 序号同源（同一 entries 切片按下标 +1）。
    pub fn top_similar_pairs(
        entries: &[MemoryEntry],
        threshold: f64,
        top_k: usize,
    ) -> Vec<ReflectionDuplicatePair> {
        let token_sets: Vec<_> = entries
            .iter()
            .map(|entry| token_set(&entry.content))
            .collect();
        let mut pairs = Vec::new();
        for left in 0..entries.len() {
            for right in (left + 1)..entries.len() {
                let score = jaccard_token_sets(&token_sets[left], &token_sets[right]);
                if score >= threshold {
                    pairs.push(ReflectionDuplicatePair {
                        left_ordinal: left + 1,
                        right_ordinal: right + 1,
                        score,
                    });
                }
            }
        }
        pairs.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.left_ordinal.cmp(&right.left_ordinal))
                .then_with(|| left.right_ordinal.cmp(&right.right_ordinal))
        });
        pairs.truncate(top_k);
        pairs
    }

    /// #1987 两步反思的 Step 1（去噪）prompt：不带对话摘要（噪音判断靠
    /// 条目自身），输出仅 outdated_memories 单字段。
    pub fn build_noise_prompt(
        &self,
        project_memory: &str,
        lang: &str,
        capacity: ReflectionCapacityBudget,
        corpus_status: Option<&ReflectionCorpusStatus>,
    ) -> String {
        let corpus_status = corpus_status
            .map(|status| Self::corpus_status_section(status, lang))
            .unwrap_or_default();
        Self::noise_prompt_template(lang)
            .replace("{corpus_status}", &corpus_status)
            .replace("{project_memory}", project_memory)
            .replace("{active_count}", &capacity.active_count.to_string())
            .replace(
                "{target_active_entries}",
                &capacity.target_active_entries.to_string(),
            )
            .replace("{max_entries}", &capacity.max_entries.to_string())
    }

    fn noise_prompt_template(lang: &str) -> &'static str {
        if lang == "zh" {
            r#"你是 Aemeath 的 Reflection 去噪引擎。请审查当前项目记忆列表，找出应清除的条目。

清除依据（三类）：
① 被新事实推翻、不应再注入——同一主题存在更新版本的结论（参数值、单位、默认值、
  机制路径、公式口径已变化）时，旧版本即视为被推翻，MUST 加入 outdated_memories；
  NEVER 让同一主题的新旧两个口径同时保持有效，否则注入时会给出互相矛盾的指导；
② 噪音：单次交付流水账（squash/CLOSED/清分支/安装版本推进）、已时过境迁的状态快照（磁盘空间、待 CI、进度百分比等）；
③ 越界：与本项目无关的内容（其它项目、通用环境琐事）——它们不属于本 corpus。
判断时 issue/PR 编号、日期、版本号本身不构成保留或清除的依据，以内容实质判断。
当前 active={active_count}，收敛目标 target={target_active_entries}，硬上限 hard_cap={max_entries}。
本步只做清除、NEVER 新增：清除是 corpus 卫生，不算为凑数强制淘汰；没有可清除条目时输出空数组。
即使记忆列表为空、或没有任何条目需要清除，也必须只输出上述 JSON 对象（outdated_memories 为空数组），NEVER 输出解释、说明或任何文字。

只输出 JSON，不要输出 Markdown：
{{
    "outdated_memories": ["M3"]
}}

{corpus_status}
# 当前项目记忆
{project_memory}"#
        } else {
            r#"You are the Aemeath Reflection noise-removal engine. Review the current project memory list and identify entries to remove.

Removal grounds (three):
① superseded by new facts and must stop being injected — when a newer conclusion on
  the same topic exists (parameter values, units, defaults, mechanism paths, or
  formula conventions have changed), the old version counts as superseded and MUST
  go into outdated_memories; NEVER let old and new versions both stay valid, or
  injection would give contradictory guidance;
② noise entries: one-off delivery logs (squash/CLOSED/branch cleanup, install version bumps) and stale status snapshots (disk space, pending CI, progress percentages);
③ off-project content unrelated to this project (other projects, generic environment trivia) — it does not belong in this corpus.
Issue/PR numbers, dates, and version strings by themselves are neither grounds to keep nor to remove; judge by substance.
Current active={active_count}, converge target={target_active_entries}, hard cap={max_entries}.
This step only removes and NEVER adds: removal is corpus hygiene, not quota-forced eviction; output an empty array when nothing qualifies.
Even if the list is empty or nothing qualifies for removal, you must still output only the JSON object above (with an empty array); NEVER answer with prose or explanations.

Output JSON only, no Markdown:
{{
    "outdated_memories": ["M3"]
}}

{corpus_status}
# Current project memory
{project_memory}"#
        }
    }

    /// #1987：渲染 corpus 现状段（含标题与收敛指令）；随 `lang` 双语。
    pub fn corpus_status_section(status: &ReflectionCorpusStatus, lang: &str) -> String {
        let total: usize = status.category_counts.iter().map(|(_, count)| count).sum();
        let distribution = status
            .category_counts
            .iter()
            .map(|(category, count)| format!("{}={}", Self::category_label(*category), count))
            .collect::<Vec<_>>()
            .join(", ");
        if lang == "zh" {
            let pairs = if status.duplicate_pairs.is_empty() {
                "  - 未检出高相似对".to_string()
            } else {
                status
                    .duplicate_pairs
                    .iter()
                    .map(|pair| {
                        format!(
                            "  - M{} × M{}（{:.2}）",
                            pair.left_ordinal, pair.right_ordinal, pair.score
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    )
            };
            format!(
                "# 记忆库现状
- active 分类分布：{distribution}（共 {total}）
- archive={}
- 高相似对（J ≥ {:.2}，建议合并）：
{pairs}
- 高相似对清单中每一对，MUST 给出 synthesizes（合并为一条新记忆并引用两侧行号），或说明为何保留两条。
- 相似度只是线索、不是合并或保留的依据：即使未检出高相似对，也 MUST 通读存量
  全部条目，按内容实质审查互补与重复；无须变更时允许空输出，NEVER 机械淘汰凑数。
- 当 active ≥ target 时，新增建议需搭配等量淘汰（outdated_memories / supersedes），NEVER 只增不减。",
                status.archive_count,
                crate::domain::constants::REFLECT_DUPLICATE_PAIR_THRESHOLD,
            )
        } else {
            let pairs = if status.duplicate_pairs.is_empty() {
                "  - no high-similarity pairs detected".to_string()
            } else {
                status
                    .duplicate_pairs
                    .iter()
                    .map(|pair| {
                        format!(
                            "  - M{} × M{} ({:.2})",
                            pair.left_ordinal, pair.right_ordinal, pair.score
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    )
            };
            format!(
                "# Corpus status
- active category distribution: {distribution} (total {total})
- archive={}
- High-similarity pairs (J ≥ {:.2}, merge candidates):
{pairs}
- For every listed pair you must produce a synthesizes suggestion merging both sides (citing both ordinals), or explain why both must stay.
- Similarity is only a clue, never grounds for merging or keeping: even with
  no high-similarity pairs you must still read the whole corpus and judge
  complementarity and duplication by substance; an empty output is allowed
  when nothing needs to change; NEVER evict mechanically to meet a quota.
- When active ≥ target, each new suggestion must be paired with an equal amount of eviction (outdated_memories / supersedes); NEVER add without reducing.",
                status.archive_count,
                crate::domain::constants::REFLECT_DUPLICATE_PAIR_THRESHOLD,
            )
        }
    }

    fn category_label(category: MemoryCategory) -> &'static str {
        match category {
            MemoryCategory::Decision => "decision",
            MemoryCategory::Fact => "fact",
            MemoryCategory::Preference => "preference",
            MemoryCategory::Pattern => "pattern",
            MemoryCategory::Pitfall => "pitfall",
        }
    }

    /// 渲染反思输入的记忆列表：每行以本次运行内稳定的行序号开头
    /// （`- [M1] [Decision][tag] content`），同时返回序号表。模型 NEVER 看到
    /// UUID；解析模型输出时经 [`ReflectionReferenceTable`] 映射回真实 id。
    ///
    /// 行文本与引用表由同一 `entries` 切片推导（序号单一来源），顺序 MUST 一致。
    pub fn format_memory_summary(
        &self,
        entries: &[MemoryEntry],
    ) -> (String, ReflectionReferenceTable) {
        let references = ReflectionReferenceTable::from_entries(entries);
        let text = references
            .references
            .iter()
            .zip(entries.iter())
            .map(|((ordinal, _), entry)| {
                format!(
                    "- [M{}] [{:?}][{}] {}",
                    ordinal,
                    entry.category,
                    entry.tags.join(","),
                    entry.content
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        (text, references)
    }

    /// #2007：反思输入全可见的两段渲染——live 段沿用现有行格式，lapsed 段
    /// （outdated / 被取代，含 pinned 驻留）单独成段仅供裁决：确认淘汰（加入
    /// `outdated_memories`）或保留驻留。序号表覆盖全量（live 在前、lapsed
    /// 连续编号），失效条目因此仍可被 `outdated_memories` 引用。
    pub fn format_memory_summary_with_lapsed(
        &self,
        live: &[MemoryEntry],
        lapsed: &[MemoryEntry],
        now: u64,
        default_ttl_secs: u64,
    ) -> (String, ReflectionReferenceTable) {
        if lapsed.is_empty() {
            let references = ReflectionReferenceTable::from_entries(live);
            let text = references
                .references
                .iter()
                .zip(live.iter())
                .map(|((ordinal, _), entry)| {
                    format!(
                        "- [M{}] [{:?}][{}]{} {}",
                        ordinal,
                        entry.category,
                        entry.tags.join(","),
                        ttl_expired_mark(entry, now, default_ttl_secs),
                        entry.content
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            return (text, references);
        }
        let mut all = live.to_vec();
        all.extend_from_slice(lapsed);
        let references = ReflectionReferenceTable::from_entries(&all);
        let render = |entry: &MemoryEntry, ordinal: u32, lapsed_marks: Option<&str>| {
            let marks = match lapsed_marks {
                Some(marks) => format!("[{}]", marks),
                None => ttl_expired_mark(entry, now, default_ttl_secs),
            };
            format!(
                "- [M{}] [{:?}][{}]{} {}",
                ordinal,
                entry.category,
                entry.tags.join(","),
                marks,
                entry.content
            )
        };
        let live_lines = references
            .references
            .iter()
            .zip(all.iter())
            .take(live.len())
            .map(|((ordinal, _), entry)| render(entry, *ordinal, None))
            .collect::<Vec<_>>()
            .join("\n");
        let lapsed_lines = references
            .references
            .iter()
            .zip(all.iter())
            .skip(live.len())
            .map(|((ordinal, _), entry)| {
                let mut marks = Vec::new();
                if entry.pinned {
                    marks.push("pinned");
                }
                if entry.outdated {
                    marks.push("outdated");
                }
                if entry.superseded_by.is_some() {
                    marks.push("superseded");
                }
                let marks = marks.join("|");
                render(entry, *ordinal, Some(&marks))
            })
            .collect::<Vec<_>>()
            .join("\n");
        let text = format!(
            "{live_lines}\n\n# Lapsed entries (adjudication only)\n\
             Entries below are lapsed (superseded or outdated) but still resident, some \
             pin-protected. Adjudicate each: confirm removal via outdated_memories, or keep \
             it resident. NEVER use this section as evidence for new suggestions.\n\
             {lapsed_lines}"
        );
        (text, references)
    }

    pub fn recent_messages_summary(
        &self,
        messages: &[ReflectionMessage],
        max_chars: usize,
    ) -> String {
        if max_chars == 0 {
            return String::new();
        }

        let mut recent = Vec::new();
        for message in messages.iter().rev() {
            if message.text.trim().is_empty() {
                continue;
            }
            let role = if message.role.eq_ignore_ascii_case("user") {
                "User"
            } else if message.role.eq_ignore_ascii_case("assistant") {
                "Assistant"
            } else {
                message.role.as_str()
            };
            recent.push(format!("[{role}]: {}", message.text));
            let summary = recent.iter().rev().cloned().collect::<Vec<_>>().join("\n");
            if summary.chars().count() >= max_chars {
                return summary.chars().take(max_chars).collect();
            }
        }
        recent.into_iter().rev().collect::<Vec<_>>().join("\n")
    }
}

#[cfg(test)]
#[path = "reflection_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "reflection_corpus_status_tests.rs"]
mod corpus_status_tests;

/// #2007 D1：TTL 过期标注——live 条目静默过期时行内 `[TTL expired]`，催促
/// 反思 LLM 裁决（标记 outdated 或保留）；未过期返回空串。条目级 `ttl`
/// 优先，未设置时用全局默认（`0` = 禁用）。
fn ttl_expired_mark(entry: &MemoryEntry, now: u64, default_ttl_secs: u64) -> String {
    let mut marks = String::new();
    if entry.is_ttl_expired_with_default(now, default_ttl_secs) {
        marks.push_str("[TTL expired] ");
    }
    if entry.content.chars().count() > crate::constants::MEMORY_CONTENT_MAX_CHARS {
        marks.push_str("[Overlong] ");
    }
    marks
}
