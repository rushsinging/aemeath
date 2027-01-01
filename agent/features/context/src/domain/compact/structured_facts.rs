use super::{
    is_compact_protocol_text, CheckpointError, CheckpointSections, ContinuationCheckpoint,
    ContinuationStatus,
};
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use task::{
    CompactTaskBatchStatusData, CompactTaskItemData, CompactTaskSnapshotData, CompactTaskStatusData,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactFactSource {
    MainUser,
    AssistantReport,
    ToolInvocation,
    ToolResult,
    SystemGenerated,
    SubagentInstruction,
    /// 上一份 checkpoint 的确定性回填（compact 级联通道）。
    ///
    /// 内部来源，不进入 LLM prompt 的 source 清单；其原始权威性已在更早一轮
    /// 归并时确认，级联时必须按对应 kind 的权威来源等价保留，否则每轮 compact
    /// 都会把已确立事实逐级降级（约束落进 scope unverified，已提交事实被标
    /// unverified，objective / resume cursor 被静默丢弃）。
    #[serde(skip_deserializing)]
    Checkpoint,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintScope {
    Session,
    TaskData,
    Phase,
    ToolCall,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintLifecycle {
    Persistent,
    UntilTaskEnd,
    UntilPhaseEnd,
    UntilToolCallEnd,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintAction {
    Grant,
    Restrict,
    Revoke,
    Supersede,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactFactKind {
    Constraint,
    Objective,
    CommittedFact,
    /// 已决策项：用户已拍板或由持久证据确立的选择，条目必须自包含
    /// （短指代需补足其指代的方案/上下文）。
    Decision,
    WorkingSet,
    Risk,
    /// 仅待核对一条用户原文的确认或约束更新。与其他风险分开归并。
    AuthorityReview,
    ResumeCandidate,
    Revalidation,
    Milestone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConstraintMetadata {
    scope: ConstraintScope,
    lifecycle: ConstraintLifecycle,
    action: ConstraintAction,
    /// 撤销或替换时引用被更新的原始约束全文，缺失或有歧义时不扩大权限。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(skip)]
    evidence: Option<u64>,
}

impl ConstraintMetadata {
    #[cfg(test)]
    pub const fn new(
        scope: ConstraintScope,
        lifecycle: ConstraintLifecycle,
        action: ConstraintAction,
    ) -> Self {
        Self {
            scope,
            lifecycle,
            action,
            target: None,
            evidence: None,
        }
    }

    pub(super) fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    #[cfg(test)]
    fn targeting(mut self, target: &str) -> Self {
        self.target = Some(target.to_owned());
        self
    }

    pub(super) fn verified(mut self, sequence: u64) -> Self {
        self.evidence = Some(sequence);
        self
    }

    pub(super) fn evidence(&self) -> Option<u64> {
        self.evidence
    }

    pub const fn scope(&self) -> ConstraintScope {
        self.scope
    }

    pub const fn lifecycle(&self) -> ConstraintLifecycle {
        self.lifecycle
    }

    pub const fn action(&self) -> ConstraintAction {
        self.action
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactFactEntity {
    PullRequest,
    CiRun,
    Branch,
    Worktree,
    TaskData,
    TestSuite,
    Deployment,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactFactDimension {
    Status,
    HeadRevision,
    CiStatus,
    Mergeability,
    Cleanliness,
    Progress,
    TestResult,
    DeploymentState,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactFactLifecycle {
    Persistent,
    Dynamic,
    TaskData,
    Phase,
    Ephemeral,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactFactIdentity {
    entity: CompactFactEntity,
    key: String,
    dimension: CompactFactDimension,
    lifecycle: CompactFactLifecycle,
}

impl CompactFactIdentity {
    /// 仅测试构造器（生产经 serde 反序列化路径构造）。
    #[cfg(test)]
    pub fn new(
        entity: CompactFactEntity,
        key: impl Into<String>,
        dimension: CompactFactDimension,
        lifecycle: CompactFactLifecycle,
    ) -> Result<Self, CompactFactError> {
        let key = key.into();
        if key.trim().is_empty() {
            return Err(CompactFactError::EmptyIdentityKey);
        }
        Ok(Self {
            entity,
            key,
            dimension,
            lifecycle,
        })
    }

    /// 仅测试访问器。
    #[cfg(test)]
    pub const fn entity(&self) -> CompactFactEntity {
        self.entity
    }

    /// 仅测试访问器。
    #[cfg(test)]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// 仅测试访问器。
    #[cfg(test)]
    pub const fn dimension(&self) -> CompactFactDimension {
        self.dimension
    }

    pub const fn lifecycle(&self) -> CompactFactLifecycle {
        self.lifecycle
    }

    /// #2213：收敛分组键（entity + key + dimension）；lifecycle 不参与分组。
    pub(crate) fn group_key(&self) -> (CompactFactEntity, &str, CompactFactDimension) {
        (self.entity, &self.key, self.dimension)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompactFact {
    sequence: u64,
    source: CompactFactSource,
    kind: CompactFactKind,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    constraint: Option<ConstraintMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<CompactFactIdentity>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompactFactWire {
    sequence: u64,
    source: CompactFactSource,
    kind: CompactFactKind,
    text: String,
    constraint: Option<ConstraintMetadata>,
    identity: Option<CompactFactIdentity>,
}

impl<'de> Deserialize<'de> for CompactFact {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: Deserializer<'de>,
    {
        use serde::de::Error;

        let wire = CompactFactWire::deserialize(deserializer)?;
        Self::new_with_metadata(
            wire.sequence,
            wire.source,
            wire.kind,
            wire.text,
            wire.constraint,
            wire.identity,
        )
        .map_err(DeserializerType::Error::custom)
    }
}

impl CompactFact {
    pub fn new(
        sequence: u64,
        source: CompactFactSource,
        kind: CompactFactKind,
        text: impl Into<String>,
        constraint: Option<ConstraintMetadata>,
    ) -> Result<Self, CompactFactError> {
        Self::new_with_metadata(sequence, source, kind, text, constraint, None)
    }

    fn new_with_metadata(
        sequence: u64,
        source: CompactFactSource,
        kind: CompactFactKind,
        text: impl Into<String>,
        constraint: Option<ConstraintMetadata>,
        identity: Option<CompactFactIdentity>,
    ) -> Result<Self, CompactFactError> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(CompactFactError::EmptyText);
        }
        match (kind, constraint.is_some(), identity.is_some()) {
            (CompactFactKind::Constraint, false, _) => {
                return Err(CompactFactError::MissingConstraintMetadata)
            }
            (CompactFactKind::Constraint, true, true) => {
                return Err(CompactFactError::UnexpectedFactIdentity)
            }
            (CompactFactKind::Constraint, true, false) | (_, false, _) => {}
            (_, true, _) => return Err(CompactFactError::UnexpectedConstraintMetadata),
        }
        if identity
            .as_ref()
            .is_some_and(|metadata| metadata.key.trim().is_empty())
        {
            return Err(CompactFactError::EmptyIdentityKey);
        }
        Ok(Self {
            sequence,
            source,
            kind,
            text,
            constraint,
            identity,
        })
    }

    /// 构造带 identity 的 fact（生产经 serde 反序列化路径；此构造器供测试与显式构造）。
    #[cfg(test)]
    pub fn new_with_identity(
        sequence: u64,
        source: CompactFactSource,
        kind: CompactFactKind,
        text: impl Into<String>,
        identity: CompactFactIdentity,
    ) -> Result<Self, CompactFactError> {
        Self::new_with_metadata(sequence, source, kind, text, None, Some(identity))
    }

    /// 仅测试构造器（生产经 serde 反序列化路径构造）；保留错误分支覆盖。
    #[cfg(test)]
    pub fn constraint(
        sequence: u64,
        source: CompactFactSource,
        text: impl Into<String>,
        constraint: ConstraintMetadata,
    ) -> Result<Self, CompactFactError> {
        Self::new(
            sequence,
            source,
            CompactFactKind::Constraint,
            text,
            Some(constraint),
        )
    }

    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    pub const fn source(&self) -> CompactFactSource {
        self.source
    }

    pub const fn kind(&self) -> CompactFactKind {
        self.kind
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// 按给定序号重建（不动其他字段）。
    ///
    /// map-reduce 的每个 chunk 独立编号，跨 chunk 的 sequence 不可比；归并前
    /// 由调用方按 chunk 顺序统一重编号，避免不同 chunk 的相同序号交错后让
    /// 较早的事实覆盖较新的事实。
    pub fn with_sequence(mut self, sequence: u64) -> Self {
        self.sequence = sequence;
        self
    }

    pub const fn constraint_metadata(&self) -> Option<&ConstraintMetadata> {
        self.constraint.as_ref()
    }

    pub const fn identity(&self) -> Option<&CompactFactIdentity> {
        self.identity.as_ref()
    }

    pub(super) fn with_evidence(mut self, verified: bool) -> Self {
        if !verified {
            self.source = CompactFactSource::Unknown;
        } else if let Some(metadata) = self.constraint.take() {
            self.constraint = Some(metadata.verified(self.sequence));
        }
        self
    }

    pub fn normalize_scope(mut self) -> Self {
        if !matches!(
            self.source,
            CompactFactSource::MainUser | CompactFactSource::Checkpoint
        ) {
            if let Some(constraint) = &mut self.constraint {
                if constraint.scope == ConstraintScope::Session {
                    constraint.scope = ConstraintScope::Unknown;
                    constraint.lifecycle = ConstraintLifecycle::Unknown;
                }
            }
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactFactBatch {
    facts: Vec<CompactFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    resolved_risks: Vec<String>,
}

impl CompactFactBatch {
    pub fn new(facts: Vec<CompactFact>) -> Self {
        Self {
            facts,
            resolved_risks: Vec::new(),
        }
    }

    pub fn new_with_resolved_risks(facts: Vec<CompactFact>, resolved_risks: Vec<String>) -> Self {
        Self {
            facts,
            resolved_risks,
        }
    }

    pub fn facts(&self) -> &[CompactFact] {
        &self.facts
    }

    pub fn into_facts(self) -> Vec<CompactFact> {
        self.facts
    }

    pub fn into_parts(self) -> (Vec<CompactFact>, Vec<String>) {
        (self.facts, self.resolved_risks)
    }
}

pub fn reconcile_checkpoint_with_task_snapshot(
    checkpoint: ContinuationCheckpoint,
    task_snapshot: Option<&CompactTaskSnapshotData>,
) -> Result<ContinuationCheckpoint, CheckpointError> {
    let Some(task_snapshot) =
        task_snapshot.filter(|snapshot| task_snapshot_is_authoritative(snapshot))
    else {
        return Ok(checkpoint);
    };
    let mut wire = checkpoint.to_wire();
    let in_progress = task_snapshot
        .items
        .iter()
        .find(|item| item.status == CompactTaskStatusData::InProgress)
        .expect("authoritative task snapshot requires exactly one in-progress item");
    let completed_subjects = task_snapshot
        .items
        .iter()
        .filter(|item| item.status == CompactTaskStatusData::Completed)
        .map(|item| normalize_for_comparison(item.subject()))
        .collect::<Vec<_>>();

    wire.resume_cursor.next_action = in_progress.subject().to_string();
    wire.uncommitted_working_set
        .retain(|line| !contradicts_completed_work(line, &completed_subjects));
    wire.open_decisions_and_risks
        .retain(|line| !contradicts_completed_work(line, &completed_subjects));
    wire.required_revalidation
        .retain(|line| !contradicts_completed_work(line, &completed_subjects));
    for item in task_snapshot
        .items
        .iter()
        .filter(|item| item.status == CompactTaskStatusData::Pending)
    {
        let dependency = if item.blocked_by_sequences().is_empty() {
            String::new()
        } else {
            format!(
                " (blocked by {})",
                item.blocked_by_sequences()
                    .iter()
                    .map(|sequence| format!("task {sequence}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        wire.uncommitted_working_set
            .retain(|line| !same_task_working_item(line, item));
        wire.uncommitted_working_set.push(format!(
            "Pending task {}: {}{dependency}",
            item.sequence(),
            item.subject()
        ));
    }
    ContinuationCheckpoint::try_from(wire)
}

fn task_snapshot_is_authoritative(snapshot: &CompactTaskSnapshotData) -> bool {
    snapshot.batch_status == CompactTaskBatchStatusData::Active
        && !snapshot.batch_summary.trim().is_empty()
        && snapshot
            .items
            .iter()
            .filter(|item| item.status == CompactTaskStatusData::InProgress)
            .count()
            == 1
}

/// 归并便捷入口（仅测试；生产经完整 fallback 链入口）。
#[cfg(test)]
pub fn reduce_compact_facts(
    batch: CompactFactBatch,
) -> Result<ContinuationCheckpoint, CheckpointError> {
    reduce_compact_facts_with_objective_fallback(batch, None, None)
}

/// 归并便捷入口（仅测试；生产经完整 fallback 链入口）。
#[cfg(test)]
pub fn reduce_compact_facts_with_task_snapshot(
    batch: CompactFactBatch,
    task_snapshot: Option<&CompactTaskSnapshotData>,
) -> Result<ContinuationCheckpoint, CheckpointError> {
    reduce_compact_facts_with_objective_fallback(batch, task_snapshot, None)
}

/// 只记录冲突计数、已成功更新的来源序号及是否触发目标兜底，不携带事实正文。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CompactReduceStats {
    pub constraint_conflicts: usize,
    pub objective_used_fallback: bool,
    pub(super) applied_updates: Vec<u64>,
}

impl CompactReduceStats {
    pub(super) fn record(
        &mut self,
        fact: &CompactFact,
        result: super::constraint_history::ConstraintApplyStats,
    ) {
        self.constraint_conflicts += result.conflicts;
        if result.conflicts == 0
            && fact.source() == CompactFactSource::MainUser
            && fact.constraint_metadata().is_some_and(|meta| {
                meta.evidence().is_some()
                    && matches!(
                        meta.action(),
                        ConstraintAction::Revoke | ConstraintAction::Supersede
                    )
            })
        {
            self.applied_updates.push(fact.sequence());
        }
    }
}

/// 将 typed facts 归并为 canonical checkpoint。
///
/// `objective_fallback` 是 facts 中不存在 main-user objective 时的确定性兜底目标，
/// 由调用方从**原始主用户消息**派生（LLM 分类可能缺失或降级，见 #1623）。
/// 空白值视为缺失，此时保持既有保守语义（占位符 + `Waiting for User`）。
#[cfg(test)]
pub fn reduce_compact_facts_with_objective_fallback(
    batch: CompactFactBatch,
    task_snapshot: Option<&CompactTaskSnapshotData>,
    objective_fallback: Option<&str>,
) -> Result<ContinuationCheckpoint, CheckpointError> {
    reduce_compact_facts_with_intent_fallback_with_stats(
        batch,
        task_snapshot,
        objective_fallback,
        None,
    )
    .map(|(checkpoint, _)| checkpoint)
}

pub(crate) fn reduce_compact_facts_with_intent_fallback_with_stats(
    batch: CompactFactBatch,
    task_snapshot: Option<&CompactTaskSnapshotData>,
    objective_fallback: Option<&str>,
    next_action_fallback: Option<&str>,
) -> Result<(ContinuationCheckpoint, CompactReduceStats), CheckpointError> {
    let (raw_facts, resolved_risks) = batch.into_parts();
    let resolved_risk_set: std::collections::HashSet<String> = resolved_risks
        .into_iter()
        .map(|entry| {
            entry
                .trim()
                .strip_prefix("- ")
                .unwrap_or(entry.trim())
                .trim()
                .to_owned()
        })
        .filter(|entry| !entry.is_empty())
        .collect();
    let mut indexed_facts = raw_facts.into_iter().enumerate().collect::<Vec<_>>();
    indexed_facts.sort_by_key(|(original_index, fact)| (fact.sequence(), *original_index));
    let superseded_dynamic_facts = indexed_facts
        .iter()
        .filter_map(|(original_index, fact)| {
            fact.identity()
                .filter(|identity| identity.lifecycle() == CompactFactLifecycle::Dynamic)
                .map(|identity| (identity.clone(), *original_index))
        })
        .fold(
            std::collections::HashMap::new(),
            |mut latest_by_identity, (identity, original_index)| {
                latest_by_identity.insert(identity, original_index);
                latest_by_identity
            },
        );

    let mut immutable_constraints = Vec::new();
    let mut current_objective = None;
    let mut latest_objective_sequence: Option<u64> = None;
    let mut committed_facts = Vec::new();
    let mut committed_decisions = Vec::new();
    let mut working_set = Vec::new();
    let mut risks = Vec::new();
    let mut next_action = None;
    let mut latest_resume_sequence: Option<u64> = None;
    let mut revalidation = Vec::new();
    let mut milestones = Vec::new();
    let mut reduce_stats = CompactReduceStats::default();
    let mut authority_reviews = Vec::new();

    for (original_index, fact) in indexed_facts {
        let fact = fact.normalize_scope();
        if is_compact_protocol_text(fact.text()) {
            continue;
        }
        if fact.identity().is_some_and(|identity| {
            identity.lifecycle() == CompactFactLifecycle::Dynamic
                && superseded_dynamic_facts.get(identity) != Some(&original_index)
        }) {
            continue;
        }
        let dynamic_fact = fact
            .identity()
            .is_some_and(|identity| identity.lifecycle() == CompactFactLifecycle::Dynamic);
        match fact.kind() {
            CompactFactKind::Constraint => {
                let metadata = fact
                    .constraint_metadata()
                    .expect("validated constraint fact must have metadata");
                if matches!(
                    fact.source(),
                    CompactFactSource::MainUser | CompactFactSource::Checkpoint
                ) && metadata.scope() == ConstraintScope::Session
                    && metadata.lifecycle() == ConstraintLifecycle::Persistent
                {
                    let application = super::constraint_history::apply_constraint(
                        &mut immutable_constraints,
                        &mut risks,
                        &fact,
                        metadata,
                    );
                    reduce_stats.record(&fact, application);
                } else if !matches!(
                    fact.source(),
                    CompactFactSource::MainUser | CompactFactSource::Checkpoint
                ) && metadata.scope() == ConstraintScope::ToolCall
                    && metadata.lifecycle() == ConstraintLifecycle::UntilToolCallEnd
                {
                    // 已随工具调用或子代理结束而失效的非主用户局部约束，不污染主助手的未决风险区。
                } else {
                    risks.push(format!(
                        "- scope unverified ({:?}/{:?}): {}",
                        metadata.scope(),
                        metadata.lifecycle(),
                        fact.text()
                    ));
                }
            }
            CompactFactKind::Objective
                if fact.source() == CompactFactSource::Checkpoint
                    && fact.text().trim() == super::constants::REVALIDATE_OBJECTIVE => {}
            CompactFactKind::Objective
                if matches!(
                    fact.source(),
                    CompactFactSource::MainUser | CompactFactSource::Checkpoint
                ) =>
            {
                current_objective = Some(as_fact_bullet(fact.text()));
                latest_objective_sequence = Some(fact.sequence());
            }
            CompactFactKind::Objective => {}
            CompactFactKind::CommittedFact
                if matches!(
                    fact.source(),
                    CompactFactSource::ToolResult | CompactFactSource::Checkpoint
                ) && dynamic_fact =>
            {
                revalidation.push(as_fact_bullet(fact.text()));
            }
            CompactFactKind::CommittedFact
                if matches!(
                    fact.source(),
                    CompactFactSource::ToolResult | CompactFactSource::Checkpoint
                ) =>
            {
                committed_facts.push(as_fact_bullet(fact.text()));
            }
            CompactFactKind::CommittedFact => {
                risks.push(format!("- unverified fact: {}", fact.text()));
            }
            CompactFactKind::Decision
                if matches!(
                    fact.source(),
                    CompactFactSource::MainUser
                        | CompactFactSource::ToolResult
                        | CompactFactSource::Checkpoint
                ) =>
            {
                committed_decisions.push(as_fact_bullet(fact.text()));
            }
            CompactFactKind::Decision => {
                risks.push(format!("- unverified decision: {}", fact.text()));
            }
            CompactFactKind::WorkingSet => working_set.push(as_fact_bullet(fact.text())),
            CompactFactKind::Risk => {
                let normalized_risk = fact
                    .text()
                    .trim()
                    .strip_prefix("- ")
                    .unwrap_or(fact.text().trim())
                    .trim();
                if fact.source() == CompactFactSource::Checkpoint
                    && resolved_risk_set.contains(normalized_risk)
                {
                    continue;
                }
                risks.push(as_fact_bullet(fact.text()));
            }
            CompactFactKind::AuthorityReview => authority_reviews.push(fact),
            CompactFactKind::ResumeCandidate
                if matches!(
                    fact.source(),
                    CompactFactSource::MainUser | CompactFactSource::Checkpoint
                ) =>
            {
                next_action = Some(fact.text().to_string());
                latest_resume_sequence = Some(fact.sequence());
            }
            CompactFactKind::ResumeCandidate => {}
            CompactFactKind::Revalidation => revalidation.push(as_fact_bullet(fact.text())),
            CompactFactKind::Milestone => milestones.push(as_fact_bullet(fact.text())),
        }
    }

    // 新一轮用户目标已覆盖旧快照目标时，禁止旧快照的 ResumeCandidate 复活为下一步。
    if let (Some(resume_seq), Some(objective_seq)) =
        (latest_resume_sequence, latest_objective_sequence)
    {
        if resume_seq < objective_seq {
            next_action = None;
        }
    }

    // 分块提取时看不到全部更新结果；只有同序号已核验指令完成更新时才消解复核。
    for review in authority_reviews {
        if review.source() == CompactFactSource::MainUser
            && reduce_stats.applied_updates.contains(&review.sequence())
        {
            continue;
        }
        risks.push(format!(
            "- Unresolved authority reference: {}",
            review.text()
        ));
    }

    if let Some(task_snapshot) =
        task_snapshot.filter(|snapshot| task_snapshot_is_authoritative(snapshot))
    {
        let in_progress = task_snapshot
            .items
            .iter()
            .find(|item| item.status == CompactTaskStatusData::InProgress)
            .expect("active task reconciliation requires exactly one in-progress item");
        next_action = Some(in_progress.subject().to_string());

        let completed_subjects = task_snapshot
            .items
            .iter()
            .filter(|item| item.status == CompactTaskStatusData::Completed)
            .map(|item| normalize_for_comparison(item.subject()))
            .collect::<Vec<_>>();
        working_set.retain(|line| !contradicts_completed_work(line, &completed_subjects));
        risks.retain(|line| !contradicts_completed_work(line, &completed_subjects));
        revalidation.retain(|line| !contradicts_completed_work(line, &completed_subjects));

        for item in task_snapshot
            .items
            .iter()
            .filter(|item| item.status == CompactTaskStatusData::Pending)
        {
            let dependency = if item.blocked_by_sequences().is_empty() {
                String::new()
            } else {
                format!(
                    " (blocked by {})",
                    item.blocked_by_sequences()
                        .iter()
                        .map(|sequence| format!("task {sequence}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            working_set.retain(|line| !same_task_working_item(line, item));
            working_set.push(format!(
                "- Pending task {}: {}{dependency}",
                item.sequence(),
                item.subject()
            ));
        }
    }

    // facts 未提供 main-user objective 时，用原始主用户消息派生的目标兜底；
    // 只有 facts 与兜底都拿不到目标时，才允许退化为占位符与 Waiting for User。
    let recovered_objective_text = if current_objective.is_none() {
        objective_fallback
            .map(str::trim)
            .filter(|objective| !objective.is_empty())
    } else {
        None
    };
    let objective_recovered_from_messages = recovered_objective_text.is_some();
    reduce_stats.objective_used_fallback = objective_recovered_from_messages;
    if let Some(recovered) = recovered_objective_text {
        current_objective = Some(as_fact_bullet(recovered));
    }
    let objective_missing = current_objective.is_none();
    let current_objective = current_objective
        .unwrap_or_else(|| "- Revalidate the latest user objective before continuing.".to_string());
    let plain_objective = current_objective
        .strip_prefix("- ")
        .unwrap_or(&current_objective)
        .trim();
    let fallback_next_action = next_action_fallback
        .map(str::trim)
        .map(|line| line.strip_prefix("- ").unwrap_or(line).trim())
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            (!objective_missing && !plain_objective.is_empty()).then(|| plain_objective.to_owned())
        });
    let next_action = next_action.or(fallback_next_action);
    let next_action =
        next_action.unwrap_or_else(|| super::constants::REVALIDATE_OBJECTIVE.to_string());
    let status = if objective_missing {
        ContinuationStatus::WaitingForUser
    } else {
        ContinuationStatus::Continue
    };

    let checkpoint = ContinuationCheckpoint::from_sections(CheckpointSections {
        immutable_constraints,
        current_objective: vec![current_objective],
        committed_facts,
        uncommitted_working_set: working_set,
        open_decisions_and_risks: risks,
        resume_cursor_lines: Vec::new(),
        next_action,
        required_revalidation: revalidation,
        committed_decisions,
        archived_milestones: milestones,
        status,
        status_reason: Some(match status {
            ContinuationStatus::Continue => "a main-user objective remains active.".to_string(),
            ContinuationStatus::WaitingForUser => {
                "no active main-user objective could be established.".to_string()
            }
            ContinuationStatus::Completed => unreachable!("fact reducer never infers completion"),
        }),
    });
    checkpoint.map(|checkpoint| (checkpoint, reduce_stats))
}

fn same_task_working_item(line: &str, item: &CompactTaskItemData) -> bool {
    let normalized_line = normalize_for_comparison(line);
    let normalized_subject = normalize_for_comparison(item.subject());
    normalized_line.contains(&format!("pending task {}", item.sequence()))
        || (!normalized_subject.is_empty() && normalized_line.contains(&normalized_subject))
}

fn contradicts_completed_work(line: &str, completed_subjects: &[String]) -> bool {
    let normalized_line = normalize_for_comparison(line);
    let reports_missing_evidence = [
        "no reliable evidence",
        "no evidence",
        "not completed",
        "未完成",
        "无可靠证据",
        "没有可靠证据",
        "尚无证据",
    ]
    .iter()
    .any(|marker| normalized_line.contains(marker));
    reports_missing_evidence
        && (!completed_subjects.is_empty()
            && (normalized_line.contains("completed")
                || normalized_line.contains("完成")
                || completed_subjects.iter().any(|subject| {
                    subject
                        .split_whitespace()
                        .filter(|word| word.len() >= 4)
                        .any(|word| normalized_line.contains(word))
                })))
}

fn normalize_for_comparison(source: &str) -> String {
    source
        .trim_start_matches("- ")
        .to_lowercase()
        .replace(['`', '.', ',', ':', ';', '(', ')'], " ")
}

fn as_fact_bullet(source: &str) -> String {
    if source.trim_start().starts_with("- ") {
        source.trim().to_string()
    } else {
        format!("- {}", source.trim())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactFactError {
    EmptyText,
    EmptyIdentityKey,
    MissingConstraintMetadata,
    UnexpectedConstraintMetadata,
    UnexpectedFactIdentity,
}

impl fmt::Display for CompactFactError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyText => write!(formatter, "compact fact text must not be empty"),
            Self::EmptyIdentityKey => {
                write!(formatter, "compact fact identity key must not be empty")
            }
            Self::MissingConstraintMetadata => {
                write!(
                    formatter,
                    "constraint metadata is required for constraint facts"
                )
            }
            Self::UnexpectedConstraintMetadata => write!(
                formatter,
                "constraint metadata is only allowed for constraint facts"
            ),
            Self::UnexpectedFactIdentity => {
                write!(
                    formatter,
                    "fact identity is not allowed for constraint facts"
                )
            }
        }
    }
}

#[cfg(test)]
#[path = "structured_facts_tests.rs"]
mod tests;
