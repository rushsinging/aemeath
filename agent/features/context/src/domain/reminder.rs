//! Reminder 统一管线的领域层：kind / 广义 policy / source 契约 / Run 级队列。
//!
//! 设计真相源：`docs/design/02-modules/context-management/07-reminder-pipeline.md`。
//! 管线归 Context、事实来源归 Runtime：本模块只含纯逻辑（无 IO、无时钟），
//! 时间戳与渲染语言由 application 层在注入时提供。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::domain::constants::{
    ENVELOPE_VERSION, KIND_BACKGROUND_PROCESS, KIND_MEMORY_RECALL, KIND_MEMORY_UPDATED,
    KIND_STUCK_GUARD, KIND_TASK_PROGRESS, KIND_WORKFLOW_STATE, PRIORITY_ENVIRONMENT,
    PRIORITY_EVENT, PRIORITY_MEMORY_RECALL, PRIORITY_TASK_STATE, PRIORITY_WORKFLOW_STATE,
};

/// reminder kind 开放标识：新增 kind 只注册新 source，NEVER 扩展闭合 enum。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReminderKind(Arc<str>);

impl ReminderKind {
    pub fn new(value: impl Into<Arc<str>>) -> Self {
        Self(value.into())
    }

    pub fn task_progress() -> Self {
        Self::new(KIND_TASK_PROGRESS)
    }

    pub fn memory_updated() -> Self {
        Self::new(KIND_MEMORY_UPDATED)
    }

    pub fn memory_recall() -> Self {
        Self::new(KIND_MEMORY_RECALL)
    }

    pub fn background_process() -> Self {
        Self::new(KIND_BACKGROUND_PROCESS)
    }

    /// Workflow 状态提示（#2088）。
    pub fn workflow_state() -> Self {
        Self::new(KIND_WORKFLOW_STATE)
    }

    /// StuckGuard 重复行为提醒。
    pub fn stuck_guard() -> Self {
        Self::new(KIND_STUCK_GUARD)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 事件源标识（如 memory、background_process）：`OnEvent` 触发的来源句柄。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReminderEventSource(Arc<str>);

impl ReminderEventSource {
    pub fn new(value: impl Into<Arc<str>>) -> Self {
        Self(value.into())
    }

    pub fn background_process() -> Self {
        Self::new(KIND_BACKGROUND_PROCESS)
    }

    /// StuckGuard 提醒事件源（OnEvent 触发）。
    pub fn stuck_guard() -> Self {
        Self::new(KIND_STUCK_GUARD)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 何时 build reminder。
///
/// 变体名 `On*` 前缀是 07-reminder-pipeline.md 定稿的统一术语
/// （触发时机词汇族），NEVER 为满足机械 lint 规则拆散。
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshTrigger {
    OnRunStart,
    OnCompact,
    OnTaskMutation,
    /// 稳定 step 间隔周期重注入（对抗注意力衰减）。
    OnStepInterval(u32),
    /// 指定事件源到达时入队。
    OnEvent(ReminderEventSource),
    /// 每条用户消息到达时重建（per-message 相关性召回类）。
    OnUserMessage,
}

impl RefreshTrigger {
    /// 动态触发（Run 内内容会变）的 kind MUST 使用 `TailUserMessage`。
    fn is_dynamic(&self) -> bool {
        matches!(
            self,
            Self::OnStepInterval(_) | Self::OnEvent(_) | Self::OnUserMessage
        )
    }
}

/// 注入位置：尾部 pending user message（默认）或 system block 尾部。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderPlacement {
    TailUserMessage,
    SystemTail,
}

/// 去重模式：`SkipIfUnchanged`（默认）与最近已注入 fingerprint 相同则不注入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderDedup {
    SkipIfUnchanged,
    AlwaysInject,
}

/// 注入优先级：数值越大越先注入、越晚被预算截断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReminderPriority(i32);

impl ReminderPriority {
    pub const fn event() -> Self {
        Self(PRIORITY_EVENT)
    }

    pub const fn task_state() -> Self {
        Self(PRIORITY_TASK_STATE)
    }

    pub const fn environment() -> Self {
        Self(PRIORITY_ENVIRONMENT)
    }

    /// 记忆召回（辅助上下文，低于任务状态）。
    pub const fn memory_recall() -> Self {
        Self(PRIORITY_MEMORY_RECALL)
    }

    /// Workflow 状态提示（#2088）。
    pub const fn workflow_state() -> Self {
        Self(PRIORITY_WORKFLOW_STATE)
    }

    pub const fn value(self) -> i32 {
        self.0
    }
}

/// 注入行为：去重模式 + 优先级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InjectBehavior {
    pub dedup: ReminderDedup,
    pub priority: ReminderPriority,
}

/// auto-compact `Committed` 后的队列处置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactBehavior {
    /// 清空旧 entry，下次注入前从 source 现场重建。
    Rebuild,
    /// 保留最近快照，compact 后原样重新入队。
    Reinstate,
    /// 丢弃且本 Run 内同 kind 封锁。
    Drop,
}

/// 广义策略四维一体声明；注入机制只解释策略，NEVER 按 kind 硬编码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderPolicy {
    pub refresh: RefreshTrigger,
    pub placement: ReminderPlacement,
    pub inject: InjectBehavior,
    pub compact: CompactBehavior,
}

impl ReminderPolicy {
    /// 缓存不变量：动态 refresh（OnStepInterval / OnEvent）MUST NOT 使用 SystemTail。
    pub fn is_valid(&self) -> bool {
        !(self.refresh.is_dynamic() && self.placement == ReminderPlacement::SystemTail)
    }
}

/// source 私有的中性快照数据：队列只存它，渲染由 source 按语言完成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderSnapshot {
    pub data: String,
}

/// Runtime 推送的一条提醒事实（#2146 数据化接口：接口只接受本数据类型，
/// 无 trait 多态）：kind + 策略 + 渲染载荷。`data` 为 [`InvocationReminderData`]
/// 的 JSON 序列化——渲染模板由 Context 按 kind 内置
/// （[`render_invocation_reminder_body`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderFactData {
    pub kind: ReminderKind,
    pub policy: ReminderPolicy,
    /// 入队模式：快照替换（多数）或事件累积（后台完成类）。
    pub enqueue: ReminderEnqueue,
    /// 事实生命周期（失效契约）：决定它在 store 里如何存续/被清除。
    pub lifetime: ReminderFactLifetime,
    /// OneShot 事实的回滚标识（如后台任务 id，可有多条）：Run 收口时若仍
    /// 未注入，凭这些键在数据源侧撤销「已交付」标记，下个 Run 重新补注入。
    pub rollback_keys: Vec<String>,
    /// [`InvocationReminderData`] JSON 载荷。
    pub data: String,
}

/// 事实生命周期（失效契约）：每个 kind 必须显式声明，禁止默认「永久有效」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderFactLifetime {
    /// 一次性事实（事件型，如后台完成）：不入 store，入队即消费；
    /// Run 收口仍未注入 → 按 `rollback_key` 回滚，下个 Run 补注入。
    OneShot,
    /// 最新快照（如任务进度、召回预览）：驻留 store，同 kind 覆盖；
    /// 生产者「无内容」时 MUST 显式 `remove`，不得靠不推送隐式保留旧值。
    Snapshot,
    /// Run 作用域事实（如 config/模型变更判定）：驻留 store，
    /// Run 创建时清空，绝不跨 Run 残留。
    RunScoped,
}

/// Session 级事实存储（#2146 方案 A）：事实数据跨 Run 存活，
/// 生命周期与失效由 [`ReminderFactLifetime`] 显式声明。
///
/// 只有 `Snapshot` / `RunScoped` 档驻留本 store；`OneShot` 事实
/// 由管线直接入队（不入 store）。
#[derive(Debug, Default)]
pub struct ReminderFactStore {
    facts: HashMap<ReminderKind, ReminderFactData>,
}

impl ReminderFactStore {
    /// 写入事实：`Snapshot` / `RunScoped` 覆盖旧值；`OneShot` 不入 store。
    pub fn push(&mut self, fact: ReminderFactData) {
        if fact.lifetime == ReminderFactLifetime::OneShot {
            return;
        }
        self.facts.insert(fact.kind.clone(), fact);
    }

    /// 显式失效：生产者「无内容」时调用，清掉该 kind 的驻留事实。
    pub fn remove(&mut self, kind: &ReminderKind) {
        self.facts.remove(kind);
    }

    /// Run 创建时清空该 Run 允许的 `RunScoped` 事实。
    pub fn reset_run_scoped(&mut self, kinds: &[ReminderKind]) {
        self.facts.retain(|kind, fact| {
            !(fact.lifetime == ReminderFactLifetime::RunScoped && kinds.contains(kind))
        });
    }

    pub fn get(&self, kind: &ReminderKind) -> Option<&ReminderFactData> {
        self.facts.get(kind)
    }

    /// 当前驻留的全部事实（按 kind 去重的最新值）。
    pub fn facts(&self) -> impl Iterator<Item = &ReminderFactData> {
        self.facts.values()
    }
}

/// 事实入队模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderEnqueue {
    /// 快照替换：同 kind 新事实替换旧快照。
    Snapshot,
    /// 事件累积：后台完成类事实逐条累积。
    Event,
}

impl ReminderFactData {
    /// 校验事实自洽：动态 refresh 不得配 SystemTail；OneShot 必须带回滚键。
    pub fn is_valid(&self) -> bool {
        self.policy.is_valid()
            && !(self.lifetime == ReminderFactLifetime::OneShot && self.rollback_keys.is_empty())
    }
}

/// 队列 entry：kind + 快照 + 内容指纹 + 序号 + 注入行为。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderQueueEntry {
    pub kind: ReminderKind,
    pub snapshot: ReminderSnapshot,
    pub fingerprint: ReminderFingerprint,
    pub seq: u64,
    /// 事实策略随条目流转（入队位置/优先级/去重/compact 处置都在此处）。
    pub policy: ReminderPolicy,
    /// OneShot 事实的回滚标识（未注入时凭此回滚，其余为空）。
    pub rollback_keys: Vec<String>,
}

/// 内容指纹（kind + 快照内容）：dedup 与滞留重试的身份依据。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReminderFingerprint(String);

impl ReminderFingerprint {
    fn of(kind: &ReminderKind, snapshot: &ReminderSnapshot) -> Self {
        // FNV-1a：域内稳定指纹，无密码学需求。
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in kind.as_str().bytes().chain(snapshot.data.bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        Self(format!("{hash:016x}"))
    }
}

/// 一次注入的候选：从队列 drain 出的待注入 entry 视图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectionCandidate {
    pub kind: ReminderKind,
    pub snapshot: ReminderSnapshot,
    pub fingerprint: ReminderFingerprint,
    pub seq: u64,
    pub policy: ReminderPolicy,
}

/// Run 级 reminder 队列：快照替换 / 事件累积 / dedup / compact 处置 / 滞留。
///
/// 生命周期由 application 层句柄管理（Run 启动创建、结束销毁）；
/// 本类型非线程安全，跨线程访问经句柄串行化。
#[derive(Debug, Default)]
pub struct ReminderQueue {
    entries: Vec<ReminderQueueEntry>,
    staging: Vec<ReminderQueueEntry>,
    last_injected: HashMap<ReminderKind, ReminderFingerprint>,
    last_snapshot: HashMap<ReminderKind, ReminderQueueEntry>,
    rebuild_flags: HashSet<ReminderKind>,
    dropped_kinds: HashSet<ReminderKind>,
    next_seq: u64,
}

impl ReminderQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// 快照类入队：同 kind 未消费旧 entry 被最新替换。
    #[cfg(test)]
    pub fn push_snapshot(
        &mut self,
        kind: ReminderKind,
        snapshot: ReminderSnapshot,
        policy: ReminderPolicy,
    ) {
        self.push_snapshot_with_rollback(kind, snapshot, policy, Vec::new());
    }

    /// 带回滚标识的快照入队（`OneShot` 滞留回滚用）。
    pub fn push_snapshot_with_rollback(
        &mut self,
        kind: ReminderKind,
        snapshot: ReminderSnapshot,
        policy: ReminderPolicy,
        rollback_keys: Vec<String>,
    ) {
        if self.dropped_kinds.contains(&kind) {
            return;
        }
        self.entries.retain(|entry| entry.kind != kind);
        self.append_entry(kind, snapshot, policy, rollback_keys);
    }

    /// 事件类入队：同 kind entry 各自累积（各自独立注入块）。
    #[cfg(test)]
    pub fn push_event(
        &mut self,
        kind: ReminderKind,
        snapshot: ReminderSnapshot,
        policy: ReminderPolicy,
    ) {
        self.push_event_with_rollback(kind, snapshot, policy, Vec::new());
    }

    /// 带回滚标识的事件入队（`OneShot` 滞留回滚用）。
    pub fn push_event_with_rollback(
        &mut self,
        kind: ReminderKind,
        snapshot: ReminderSnapshot,
        policy: ReminderPolicy,
        rollback_keys: Vec<String>,
    ) {
        if self.dropped_kinds.contains(&kind) {
            return;
        }
        self.append_entry(kind, snapshot, policy, rollback_keys);
    }

    /// auto-compact `Committed` 后按 per-kind 处置；`Skipped` 不调用本方法。
    ///
    /// compact 将历史替换为 summary 后，模型「已注入过该内容」的前提失效，
    /// 因此 Rebuild / Reinstate 都作废该 kind 的最近注入指纹（dedup 拦截不再成立）。
    pub fn apply_compact_outcome(&mut self, outcomes: &[(ReminderKind, CompactBehavior)]) {
        for (kind, behavior) in outcomes {
            match behavior {
                CompactBehavior::Rebuild => {
                    self.entries.retain(|entry| &entry.kind != kind);
                    self.staging.retain(|entry| &entry.kind != kind);
                    self.last_injected.remove(kind);
                    self.rebuild_flags.insert(kind.clone());
                }
                CompactBehavior::Reinstate => {
                    self.last_injected.remove(kind);
                    if let Some(latest) = self.last_snapshot.get(kind).cloned() {
                        if !self.entries.iter().any(|entry| &entry.kind == kind) {
                            self.entries.push(latest);
                            self.sort_entries();
                        }
                    }
                }
                CompactBehavior::Drop => {
                    self.entries.retain(|entry| &entry.kind != kind);
                    self.staging.retain(|entry| &entry.kind != kind);
                    self.last_snapshot.remove(kind);
                    self.dropped_kinds.insert(kind.clone());
                }
            }
        }
    }

    /// compact `Rebuild` 标记：注入前 MUST 从 source 现场重建（NEVER 注入陈旧快照）。
    pub fn needs_rebuild(&self, kind: &ReminderKind) -> bool {
        self.rebuild_flags.contains(kind)
    }

    /// 消费 `Rebuild` 标记（source 重建完成后调用）。
    pub fn clear_rebuild_flag(&mut self, kind: &ReminderKind) {
        self.rebuild_flags.remove(kind);
    }

    /// 取本轮注入候选：过滤 Drop、SkipIfUnchanged 去重、按 priority 降序；
    /// 候选移入 staging，经 [`Self::confirm_injection`] / [`Self::defer_injection`] 收敛。
    pub fn begin_injection(&mut self) -> Vec<InjectionCandidate> {
        let mut retained = Vec::new();
        for entry in std::mem::take(&mut self.entries) {
            let unchanged = self
                .last_injected
                .get(&entry.kind)
                .is_some_and(|previous| *previous == entry.fingerprint);
            let skip = entry.policy.inject.dedup == ReminderDedup::SkipIfUnchanged && unchanged;
            if skip {
                self.last_snapshot.insert(entry.kind.clone(), entry);
            } else {
                retained.push(entry);
            }
        }
        retained.sort_by(|left, right| {
            right
                .policy
                .inject
                .priority
                .value()
                .cmp(&left.policy.inject.priority.value())
                .then_with(|| left.seq.cmp(&right.seq))
        });
        self.staging = retained;
        self.staging
            .iter()
            .map(|entry| InjectionCandidate {
                kind: entry.kind.clone(),
                snapshot: entry.snapshot.clone(),
                fingerprint: entry.fingerprint.clone(),
                seq: entry.seq,
                policy: entry.policy.clone(),
            })
            .collect()
    }

    /// 确认注入：staging 中对应 seq 的 entry 记为已注入（更新指纹），其余留在 staging 等待 defer。
    pub fn confirm_injection(&mut self, injected_seqs: &[u64]) {
        let injected: HashSet<u64> = injected_seqs.iter().copied().collect();
        self.staging.retain(|entry| {
            if injected.contains(&entry.seq) {
                self.last_injected
                    .insert(entry.kind.clone(), entry.fingerprint.clone());
                self.last_snapshot.insert(entry.kind.clone(), entry.clone());
                false
            } else {
                true
            }
        });
    }

    /// 预算截断滞留：staging 中被截断的 entry 回队（保 fingerprint），下一轮优先。
    pub fn defer_injection(&mut self, deferred_seqs: &[u64]) {
        let deferred: HashSet<u64> = deferred_seqs.iter().copied().collect();
        self.staging.retain(|entry| {
            if deferred.contains(&entry.seq) {
                self.entries.push(entry.clone());
                false
            } else {
                true
            }
        });
        self.sort_entries();
    }

    fn append_entry(
        &mut self,
        kind: ReminderKind,
        snapshot: ReminderSnapshot,
        policy: ReminderPolicy,
        rollback_keys: Vec<String>,
    ) {
        self.next_seq += 1;
        let fingerprint = ReminderFingerprint::of(&kind, &snapshot);
        let entry = ReminderQueueEntry {
            kind: kind.clone(),
            snapshot,
            fingerprint,
            seq: self.next_seq,
            policy,
            rollback_keys,
        };
        self.last_snapshot.insert(kind, entry.clone());
        self.entries.push(entry);
        self.sort_entries();
    }

    /// 显式失效：丢弃该 kind 的全部待注入条目与历史指纹/快照
    /// （数据源已放弃该事实，队列不得继续持有陈旧内容）。
    pub fn discard(&mut self, kind: &ReminderKind) {
        self.entries.retain(|entry| &entry.kind != kind);
        self.staging.retain(|entry| &entry.kind != kind);
        self.last_snapshot.remove(kind);
        self.last_injected.remove(kind);
        self.rebuild_flags.remove(kind);
    }

    /// 待注入条目（entries + staging）只读视图。
    pub fn pending_entries(&self) -> impl Iterator<Item = &ReminderQueueEntry> {
        self.entries.iter().chain(self.staging.iter())
    }

    /// Run 收口回滚：取走所有仍未注入的 OneShot 回滚标识（entries + staging），
    /// 供 Runtime 撤销「已交付」标记，下个 Run 重新补注入。
    pub fn drain_uninjected_oneshot_keys(&mut self) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for entry in self.entries.iter().chain(self.staging.iter()) {
            keys.extend(entry.rollback_keys.iter().cloned());
        }
        keys.sort();
        keys.dedup();
        keys
    }

    fn sort_entries(&mut self) {
        self.entries.sort_by(|left, right| {
            right
                .policy
                .inject
                .priority
                .value()
                .cmp(&left.policy.inject.priority.value())
                .then_with(|| left.seq.cmp(&right.seq))
        });
    }
}

/// 统一 envelope 输入：kind / body / 时间戳 / 序号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderEnvelopeInput {
    pub kind: String,
    pub body: String,
    pub at: String,
    pub seq: u64,
}

/// 渲染统一 envelope：日志关联、TUI 剥离、dedup 与 compact 重建识别都依赖它。
pub fn compose_reminder_envelope(input: &ReminderEnvelopeInput) -> String {
    format!(
        "<system-reminder kind=\"{}\" version=\"{}\" at=\"{}\" seq=\"{}\">\n{}\n</system-reminder>",
        input.kind.replace('_', "-"),
        ENVELOPE_VERSION,
        input.at,
        input.seq,
        input.body
    )
}

/// 多 reminder 拼装：合并为单条尾部 user message（NEVER 相邻 user-user 轮次）。
pub fn compose_tail_user_message(blocks: &[String]) -> String {
    blocks.join("\n")
}

/// reminder 文案的 HTML 转义（subject / model id 等不可信文本）。
pub(crate) fn escape_reminder_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// 既有 4 类 reminder（`InvocationReminderData` 载体）的 body 渲染：
/// zh/en 双语、不含 envelope 包裹（envelope 由
/// [`compose_reminder_envelope`] 统一添加）。
///
/// runtime 侧 source 的 `render` 经 serde 反序列化后委托本函数，
/// 保持文案单一真相在 Context。
pub fn render_invocation_reminder_body(
    data: &crate::domain::InvocationReminderData,
    language: &str,
) -> String {
    match data {
        crate::domain::InvocationReminderData::TaskProgress(progress) => {
            let mut lines = vec![match language {
                "zh" => format!("━━ 任务：{}/{} ━━", progress.completed, progress.total),
                _ => format!("━━ Tasks: {}/{} ━━", progress.completed, progress.total),
            }];
            for item in &progress.items {
                let status = match item.status {
                    crate::domain::TaskProgressStatus::Completed => "✓",
                    crate::domain::TaskProgressStatus::InProgress => "■",
                    crate::domain::TaskProgressStatus::Pending => "□",
                };
                let blocked = if item.blocked_by_sequences.is_empty() {
                    String::new()
                } else {
                    let sequences = item
                        .blocked_by_sequences
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    match language {
                        "zh" => format!("（被 #{sequences} 阻塞）"),
                        _ => format!(" (blocked by #{sequences})"),
                    }
                };
                lines.push(format!(
                    "{status} #{} {}{blocked}",
                    item.sequence,
                    escape_reminder_text(&item.subject)
                ));
            }
            if progress.hidden_count > 0 {
                lines.push(match language {
                    "zh" => format!("另有 {} 个任务未显示", progress.hidden_count),
                    _ => format!("{} additional tasks are omitted", progress.hidden_count),
                });
            }
            match language {
                "zh" => format!("当前任务进度：\n{}", lines.join("\n")),
                _ => format!("Current task progress:\n{}", lines.join("\n")),
            }
        }
        crate::domain::InvocationReminderData::GuidanceSourcesChanged { paths } => {
            let path_list = paths.join("\n");
            match language {
                "zh" if paths.is_empty() => "guidance 来源已变更；当前 Session 的冻结系统提示保持不变。新 Session 或 /clear 才会重新物化这些来源。".to_string(),
                "zh" => format!(
                    "guidance 来源已变更；当前 Session 的冻结系统提示保持不变（其中内容为会话开始或最近一次 /clear 时的版本）。需要最新纪律时用 Read 工具重新读取以下文件，并以文件内容为准，NEVER 凭记忆假设其内容：\n{path_list}"
                ),
                _ if paths.is_empty() => "Guidance sources changed. This Session's frozen system prompt remains unchanged; a new Session or /clear will materialize the updated sources.".to_string(),
                _ => format!(
                    "Guidance sources changed. This Session's frozen system prompt remains unchanged (its content is the version from session start or the latest /clear). Use the Read tool to reload the following files when you need their latest rules, and treat the file content as authoritative instead of assuming from memory:\n{path_list}"
                ),
            }
        }
        crate::domain::InvocationReminderData::ConfigSourcesChanged { changed_keys } => {
            let key_list = changed_keys.join(", ");
            match language {
                "zh" => format!(
                    "aemeath.json 配置已变更（键：{key_list}；含 agent 名册等）。当前会话的冻结配置快照与系统提示保持不变，全文于下次会话生效；本轮起请以本提醒为准——agent 名册若变化，按最新配置理解可用 agent。"
                ),
                _ => format!(
                    "aemeath.json configuration changed (keys: {key_list}; includes the agent roster). This session's frozen config snapshot and system prompt remain unchanged; the full text takes effect next session. From this run on, treat this reminder as current — if the agent roster changed, understand available agents per the latest config."
                ),
            }
        }
        crate::domain::InvocationReminderData::ModelGuidanceMismatch {
            session_model_id,
            run_model_id,
        } => match language {
            "zh" => format!(
                "Session 冻结模型 {} 与当前 Run 模型 {} 不同；继续使用 Session 冻结的系统提示。",
                escape_reminder_text(session_model_id),
                escape_reminder_text(run_model_id)
            ),
            _ => format!(
                "The Session-frozen model {} differs from the current Run model {}; continue using the Session-frozen system prompt.",
                escape_reminder_text(session_model_id),
                escape_reminder_text(run_model_id)
            ),
        },
        crate::domain::InvocationReminderData::MemoryUpdated { changed } => match language {
            "zh" => format!(
                "记忆已更新 {changed} 条；需要最新内容时用 memory tool 的 list / search 查看，不要凭记忆假设。"
            ),
            _ => format!(
                "Memory was updated ({changed} entries). Use the memory tool's list / search actions to read the current content instead of assuming what it says."
            ),
        },
        crate::domain::InvocationReminderData::MemoryRecall { entries } => {
            let mut lines = vec![match language {
                "zh" => "━━ 与当前消息相关的记忆 ━━".to_owned(),
                _ => "━━ Memories related to the current message ━━".to_owned(),
            }];
            for entry in entries {
                lines.push(format!(
                    "- #{} {}",
                    escape_reminder_text(&entry.id),
                    escape_reminder_text(&entry.content_preview)
                ));
            }
            match language {
                "zh" => lines.push("可参考以上记忆；需要全文时用 memory tool 的 search 查看。".to_owned()),
                _ => lines.push(
                    "You may draw on these memories; use the memory tool's search for full text."
                        .to_owned(),
                ),
            }
            lines.join("\n")
        }
        crate::domain::InvocationReminderData::WorkflowState { workflow_id, mode } => {
            let zh = language == "zh";
            match (mode, zh) {
                (crate::domain::WorkflowStateModeData::Executing, true) => format!(
                    "当前 Session 的 Active Workflow {workflow_id} 处于 Executing。先 workflow_query。若图仍是最小 plan→done 且整个用户目标已完成，直接 workflow_update_node(complete, completion_scope=workflow, resolved_revision=query 当前版本) 一次收口。否则 complete 必须声明完整出口：已有路径用 target.action=select，新建路径用 target.action=create 并声明新节点的后续连接；未列出的旧边本次 skipped。plan 禁派业务 Agent；多 Active work 先 serve；Confirm 等待用户；草稿未提交先 complete，重做才 redispatch。目标偏离时用 revise（需用户答复证据）或 cancel/supersede，禁止用 completed 掩盖。摘要不足或冲突时用 workflow_locate_trace / workflow_fetch_trace 回查原文；回查不是 replan。replan 无合法汇入点（WorkflowCannotContinue）时，若目标仍需继续，用 workflow_create(supersedes_workflow_id=<旧图>) 另建关联图并继承当前目标；明确放弃才 workflow_update(fail)。"
                ),
                (crate::domain::WorkflowStateModeData::Replanning, true) => format!(
                    "当前 Session 的 Active Workflow {workflow_id} 处于 Replanning。按 system prompt 中的重规划纪律处理：先 workflow_query，再 workflow_replan 或 workflow_update(fail / cancel / deactivate)。"
                ),
                (crate::domain::WorkflowStateModeData::Executing, false) => format!(
                    "Active workflow {workflow_id} is Executing. Call workflow_query first. If the graph is still the minimal plan→done and the whole user goal is delivered, close it in ONE call with workflow_update_node(complete, completion_scope=workflow, resolved_revision=<current revision from query>). Otherwise complete must declare its complete exit set: use target.action=select for an existing path and target.action=create with the new node's onward connection; unlisted old edges are skipped. Plans never dispatch business Agents; serve selects among multiple Active work; Confirm waits for the user; submit a pending draft before completing and redispatch only to retry. For goal drift use revise with user-answer evidence or cancel/supersede; never disguise it as completed. When a summary is insufficient or contradictory, use workflow_locate_trace / workflow_fetch_trace to read the source; lookup is not a replan. When replan reports WorkflowCannotContinue (no legal rejoin target), continue the goal in a linked graph with workflow_create(supersedes_workflow_id=<old>); use workflow_update(fail) only when abandoning it."
                ),
                (crate::domain::WorkflowStateModeData::Replanning, false) => format!(
                    "Active workflow {workflow_id} in this session is Replanning. Follow the replanning discipline from the system prompt: call workflow_query first, then workflow_replan or workflow_update(fail / cancel / deactivate)."
                ),
            }
        }
        crate::domain::InvocationReminderData::StuckGuard { reason } => {
            let reason = escape_reminder_text(reason);
            match language {
                "zh" => format!(
                    "━━ 检测到重复行为（StuckGuard） ━━\n{reason}\n请立即改变策略：不要用相同参数重复调用同一工具；先总结已有结果，再换一种方法（不同参数/工具/查询），或向用户说明卡点并请求澄清。"
                ),
                _ => format!(
                    "━━ Repeated behaviour detected (StuckGuard) ━━\n{reason}\nChange strategy now: do not repeat the same tool call with identical arguments. Summarize what you already have, try a different approach (different arguments/tool/query), or tell the user what is blocking you and ask for clarification."
                ),
            }
        }
        crate::domain::InvocationReminderData::BackgroundProcessCompleted { items } => {
            let status_text = |status: &crate::domain::BackgroundProcessCompletionStatus| match status {
                crate::domain::BackgroundProcessCompletionStatus::Succeeded => ("成功", "succeeded"),
                crate::domain::BackgroundProcessCompletionStatus::Failed => ("失败", "failed"),
                crate::domain::BackgroundProcessCompletionStatus::TimedOut => ("超时", "timed out"),
                crate::domain::BackgroundProcessCompletionStatus::Cancelled => ("已取消", "cancelled"),
            };
            let mut lines = vec![match language {
                "zh" => "━━ 后台进程已完成 ━━".to_owned(),
                _ => "━━ Background process completed ━━".to_owned(),
            }];
            for item in items {
                let (status_zh, status_en) = status_text(&item.status);
                lines.push(format!(
                    "- {} [{}] {}",
                    escape_reminder_text(&item.task_id),
                    match language {
                        "zh" => status_zh,
                        _ => status_en,
                    },
                    escape_reminder_text(&item.tool_name),
                ));
            }
            match language {
                "zh" => lines.push(
                    "完成详情与日志用 BackgroundProcessStatus / BackgroundProcessLogs 查询。"
                        .to_owned(),
                ),
                _ => lines.push(
                    "Use BackgroundProcessStatus / BackgroundProcessLogs for details and logs."
                        .to_owned(),
                ),
            }
            lines.join("\n")
        }
    }
}
