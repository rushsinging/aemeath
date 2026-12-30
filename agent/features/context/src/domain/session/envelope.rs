use super::constants::CURRENT_SESSION_SCHEMA_VERSION;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use share::message::Message;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;
use task::TaskSnapshotData;

use crate::domain::{
    FinalizeCause, RunStepReceiptData, ToolCallReceiptData, ToolReceiptMutationData,
};

use super::{ChatSegment, PersistedWorkspaceContext, SessionMetadata};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub(crate) enum SessionSnapshotState<T> {
    Missing,
    CapturedEmpty,
    Captured(T),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommittedStep {
    pub run_id: String,
    pub step_id: String,
    pub fingerprint: String,
    pub committed_revision: u64,
}

impl CommittedStep {
    pub fn fixture(run_id: &str, step_id: &str, fingerprint: &str, revision: u64) -> Self {
        Self {
            run_id: run_id.into(),
            step_id: step_id.into(),
            fingerprint: fingerprint.into(),
            committed_revision: revision,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommittedStepLedger {
    entries: Arc<[Arc<CommittedStep>]>,
}

impl CommittedStepLedger {
    pub fn from_steps(steps: Vec<CommittedStep>) -> Self {
        Self {
            entries: steps.into_iter().map(Arc::new).collect(),
        }
    }

    pub fn entries(&self) -> &[Arc<CommittedStep>] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Arc<CommittedStep>> {
        self.entries.iter()
    }

    pub fn find(&self, run_id: &str, step_id: &str) -> Option<&CommittedStep> {
        self.entries
            .iter()
            .find(|entry| entry.run_id == run_id && entry.step_id == step_id)
            .map(Arc::as_ref)
    }

    pub fn append(&self, step: CommittedStep) -> Self {
        let mut entries = self.entries.to_vec();
        entries.push(Arc::new(step));
        Self {
            entries: entries.into(),
        }
    }

    pub fn cleared(&self) -> Self {
        Self::default()
    }
}

impl std::ops::Index<usize> for CommittedStepLedger {
    type Output = CommittedStep;

    fn index(&self, index: usize) -> &Self::Output {
        &self.entries[index]
    }
}

impl Serialize for CommittedStepLedger {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.entries
            .iter()
            .map(Arc::as_ref)
            .collect::<Vec<_>>()
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CommittedStepLedger {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Vec::<CommittedStep>::deserialize(deserializer).map(Self::from_steps)
    }
}

impl From<Vec<CommittedStep>> for CommittedStepLedger {
    fn from(steps: Vec<CommittedStep>) -> Self {
        Self::from_steps(steps)
    }
}

impl FromIterator<CommittedStep> for CommittedStepLedger {
    fn from_iter<I: IntoIterator<Item = CommittedStep>>(steps: I) -> Self {
        Self::from_steps(steps.into_iter().collect())
    }
}

#[derive(Debug, Clone, Default)]
pub struct CommittedStepMessages(Arc<[Message]>);

impl CommittedStepMessages {
    pub fn as_arc(&self) -> Arc<[Message]> {
        Arc::clone(&self.0)
    }

    /// 旧档中的指令只从模型视图移除，展示、回执和持久化仍使用原始消息。
    fn omit_retired_reminders(&mut self) {
        let retired = |block: &share::message::ContentBlock| matches!(block, share::message::ContentBlock::Reminder { kind, .. } if kind == "workflow-state");
        if !self.iter().any(|msg| msg.content.iter().any(retired)) {
            return;
        }
        let mut messages = self.to_vec();
        messages.retain_mut(|message| {
            let was_empty = message.content.is_empty();
            message.content.retain(|block| !retired(block));
            was_empty || !message.content.is_empty()
        });
        *self = messages.into();
    }
}

impl From<Vec<Message>> for CommittedStepMessages {
    fn from(messages: Vec<Message>) -> Self {
        Self(messages.into())
    }
}

impl Deref for CommittedStepMessages {
    type Target = [Message];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Serialize for CommittedStepMessages {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CommittedStepMessages {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Vec::<Message>::deserialize(deserializer).map(Self::from)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptedInputRecord {
    pub messages: CommittedStepMessages,
    pub fingerprint: String,
    pub committed_revision: u64,
}

impl AcceptedInputRecord {
    pub fn new(
        messages: Vec<Message>,
        fingerprint: impl Into<String>,
        committed_revision: u64,
    ) -> Self {
        Self {
            messages: messages.into(),
            fingerprint: fingerprint.into(),
            committed_revision,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStepCursor {
    pub run_id: String,
    pub step_id: String,
}

impl RunStepCursor {
    pub(crate) fn positions(
        self,
        session_id: &str,
        len: usize,
    ) -> impl Iterator<Item = share::message::MessagePosition> + '_ {
        (0..len).map(move |index| share::message::MessagePosition {
            session_id: session_id.to_owned(),
            run_id: self.run_id.clone(),
            step_id: self.step_id.clone(),
            index,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredCompactMarker")]
pub struct ActiveCompactMarker {
    pub summary: String,
    /// First visible complete Step; `None` means compacted history has no visible tail yet.
    pub start_at: Option<RunStepCursor>,
    pub source_revision: u64,
    #[serde(skip_serializing_if = "crate::domain::compact::ToolHistory::is_empty")]
    pub(crate) tool_history: crate::domain::compact::ToolHistory,
}

// 只有归并器能写入独立的回执字段。读取旧档时不把模型写在摘要中的同名文字当作证据。
#[derive(Deserialize)]
struct StoredCompactMarker {
    summary: String,
    start_at: Option<RunStepCursor>,
    source_revision: u64,
    #[serde(default)]
    tool_history: crate::domain::compact::ToolHistory,
}

impl From<StoredCompactMarker> for ActiveCompactMarker {
    fn from(stored: StoredCompactMarker) -> Self {
        let mut summary = stored.summary;
        let tool_history = stored
            .tool_history
            .verify(&mut summary, stored.source_revision);
        Self {
            summary,
            start_at: stored.start_at,
            source_revision: stored.source_revision,
            tool_history,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalizedOutcomeRecord {
    pub finalize_cause: FinalizeCause,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    pub messages: CommittedStepMessages,
    pub receipts: Vec<RunStepReceiptData>,
    pub api_input_tokens: Option<u64>,
    pub fingerprint: String,
    pub committed_revision: u64,
}

impl FinalizedOutcomeRecord {
    pub fn compatibility(messages: Vec<Message>) -> Self {
        Self {
            finalize_cause: FinalizeCause::Completed,
            duration_ms: None,
            messages: messages.into(),
            receipts: Vec::new(),
            api_input_tokens: None,
            fingerprint: String::new(),
            committed_revision: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommittedRunStep {
    pub step_id: String,
    #[serde(default)]
    pub accepted_input: Option<AcceptedInputRecord>,
    #[serde(default)]
    pub outcome: Option<FinalizedOutcomeRecord>,
    #[serde(default)]
    pub tool_receipts: Vec<ToolCallReceiptData>,
}

impl CommittedRunStep {
    /// 历史分页和启动恢复共用此投影。调用 ID 只在当前步骤内有意义。
    pub fn agent_sub_sessions(&self) -> std::collections::BTreeMap<String, String> {
        let messages = self
            .accepted_input
            .iter()
            .flat_map(|input| input.messages.iter())
            .chain(
                self.outcome
                    .iter()
                    .flat_map(|outcome| outcome.messages.iter()),
            );
        super::restore::agent_sub_sessions(&self.tool_receipts, messages)
    }

    pub fn accepted_only(step_id: impl Into<String>, accepted_input: AcceptedInputRecord) -> Self {
        Self {
            step_id: step_id.into(),
            accepted_input: Some(accepted_input),
            outcome: None,
            tool_receipts: Vec::new(),
        }
    }

    pub fn outcome_only(step_id: impl Into<String>, outcome: FinalizedOutcomeRecord) -> Self {
        Self {
            step_id: step_id.into(),
            accepted_input: None,
            outcome: Some(outcome),
            tool_receipts: Vec::new(),
        }
    }

    pub fn compatibility_outcome_only(step_id: impl Into<String>, messages: Vec<Message>) -> Self {
        Self::outcome_only(step_id, FinalizedOutcomeRecord::compatibility(messages))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommittedRunSlice {
    pub run_id: String,
    #[serde(default)]
    pub steps: Vec<CommittedRunStep>,
}

impl CommittedRunSlice {
    pub fn new(run_id: impl Into<String>, steps: Vec<CommittedRunStep>) -> Self {
        Self {
            run_id: run_id.into(),
            steps,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RestoreStepSource {
    pub cursor: RunStepCursor,
    pub message_segments: Vec<Arc<[Message]>>,
    pub tool_receipts: Vec<ToolCallReceiptData>,
    pub finalize_cause: Option<FinalizeCause>,
    pub duration_ms: Option<u64>,
}

fn step_message_segments(step: &CommittedRunStep) -> Vec<Arc<[Message]>> {
    step.accepted_input
        .iter()
        .map(|input| input.messages.as_arc())
        .chain(step.outcome.iter().map(|outcome| outcome.messages.as_arc()))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillLoadRecord {
    pub scope: tools::published::skill::SkillLoadScope,
    pub skill_name: String,
    pub revision: String,
}

impl std::ops::Index<usize> for SessionHistory {
    type Output = CommittedRunSlice;

    fn index(&self, index: usize) -> &Self::Output {
        &self.slices[index]
    }
}

impl Serialize for SessionHistory {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.slices
            .iter()
            .map(Arc::as_ref)
            .collect::<Vec<_>>()
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SessionHistory {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Vec::<CommittedRunSlice>::deserialize(deserializer).map(Self::from_slices)
    }
}

impl From<Vec<CommittedRunSlice>> for SessionHistory {
    fn from(slices: Vec<CommittedRunSlice>) -> Self {
        Self::from_slices(slices)
    }
}

impl FromIterator<CommittedRunSlice> for SessionHistory {
    fn from_iter<I: IntoIterator<Item = CommittedRunSlice>>(slices: I) -> Self {
        Self::from_slices(slices.into_iter().collect())
    }
}

impl<'history> IntoIterator for &'history SessionHistory {
    type Item = &'history Arc<CommittedRunSlice>;
    type IntoIter = std::slice::Iter<'history, Arc<CommittedRunSlice>>;

    fn into_iter(self) -> Self::IntoIter {
        self.slices.iter()
    }
}

#[cfg(test)]
#[path = "envelope_tests.rs"]
mod tests;

#[derive(Clone, Debug, Default)]
pub struct SessionHistory {
    slices: Arc<[Arc<CommittedRunSlice>]>,
}

impl SessionHistory {
    pub fn from_slices(slices: Vec<CommittedRunSlice>) -> Self {
        Self {
            slices: slices.into_iter().map(Arc::new).collect(),
        }
    }

    pub fn slices(&self) -> &[Arc<CommittedRunSlice>] {
        &self.slices
    }

    pub fn len(&self) -> usize {
        self.slices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slices.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Arc<CommittedRunSlice>> {
        self.slices.iter()
    }

    pub fn append_accepted_input(
        &self,
        run_id: &str,
        step_id: &str,
        accepted_input: AcceptedInputRecord,
    ) -> Self {
        self.replace_or_append_step(run_id, step_id, |step| {
            step.accepted_input = Some(accepted_input);
        })
    }

    pub fn append_finalized_outcome(
        &self,
        run_id: &str,
        step_id: &str,
        outcome: FinalizedOutcomeRecord,
    ) -> Self {
        self.replace_or_append_step(run_id, step_id, |step| {
            step.outcome = Some(outcome);
        })
    }

    pub fn accepted_input(&self, run_id: &str, step_id: &str) -> Option<&AcceptedInputRecord> {
        self.step(run_id, step_id)?.accepted_input.as_ref()
    }

    pub fn tool_receipt(&self, mutation: &ToolReceiptMutationData) -> Option<&ToolCallReceiptData> {
        self.step(
            mutation.identity.run_id.as_ref(),
            mutation.identity.step_id.as_str(),
        )?
        .tool_receipts
        .iter()
        .find(|receipt| receipt.identity == mutation.identity)
    }

    pub fn step_receipts(&self, run_id: &str, step_id: &str) -> Vec<RunStepReceiptData> {
        let Some(step) = self.step(run_id, step_id) else {
            return Vec::new();
        };
        match &step.outcome {
            // B1：finalize 后只读冻结快照——后台调用迟到推进不再改写已收口视图。
            Some(outcome) => outcome.receipts.clone(),
            None => {
                let mut receipts: Vec<_> = step
                    .tool_receipts
                    .iter()
                    .filter_map(ToolCallReceiptData::to_step_receipt)
                    .collect();
                receipts.sort_by_key(|r| r.index);
                receipts
            }
        }
    }

    pub fn advance_tool_receipt(
        &self,
        mutation: ToolReceiptMutationData,
    ) -> Result<
        (Self, crate::domain::ToolReceiptMutationReceiptData),
        crate::domain::ToolReceiptMutationError,
    > {
        if let Some(receipt) = self.tool_receipt(&mutation) {
            let advanced = receipt.clone().advance(mutation.clone())?;
            if !advanced.changed {
                return Ok((self.clone(), advanced));
            }
            let updated_receipt = advanced.receipt.clone();
            let updated = self.replace_or_append_step(
                mutation.identity.run_id.as_ref(),
                mutation.identity.step_id.as_str(),
                |step| {
                    let receipt_index = step
                        .tool_receipts
                        .iter()
                        .position(|receipt| receipt.identity == mutation.identity)
                        .expect("existing receipt must remain in the same step");
                    step.tool_receipts[receipt_index] = updated_receipt;
                },
            );
            return Ok((updated, advanced));
        }

        let input_preview = mutation.input_preview.clone().unwrap_or_default();
        let mut receipt = ToolCallReceiptData::pending(mutation.identity.clone(), input_preview);
        if mutation.next != crate::domain::ToolCallState::Pending {
            receipt = receipt.advance(mutation.clone())?.receipt;
        }
        let advanced = crate::domain::ToolReceiptMutationReceiptData {
            receipt: receipt.clone(),
            changed: true,
        };
        let updated = self.replace_or_append_step(
            mutation.identity.run_id.as_ref(),
            mutation.identity.step_id.as_str(),
            |step| step.tool_receipts.push(receipt),
        );
        Ok((updated, advanced))
    }

    pub fn cleared(&self) -> Self {
        Self::default()
    }

    pub(crate) fn step(&self, run_id: &str, step_id: &str) -> Option<&CommittedRunStep> {
        let (slice, step) = self.step_location(run_id, step_id)?;
        Some(&self.slices[slice].steps[step])
    }

    // 清单按首次写入排序，交错运行时同一个 Run 可以有多个不连续的片段。
    fn step_location(&self, run_id: &str, step_id: &str) -> Option<(usize, usize)> {
        self.slices
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, slice)| slice.run_id == run_id)
            .find_map(|(index, slice)| {
                slice
                    .steps
                    .iter()
                    .rposition(|step| step.step_id == step_id)
                    .map(|step| (index, step))
            })
    }

    pub(crate) fn with_persisted_step(&self, run_id: &str, step: CommittedRunStep) -> Self {
        let step_id = step.step_id.clone();
        self.replace_or_append_step(run_id, &step_id, |target| *target = step)
    }

    fn replace_or_append_step(
        &self,
        run_id: &str,
        step_id: &str,
        update: impl FnOnce(&mut CommittedRunStep),
    ) -> Self {
        let mut slices = self.slices.to_vec();
        if let Some((slice, step)) = self.step_location(run_id, step_id) {
            update(&mut Arc::make_mut(&mut slices[slice]).steps[step]);
        } else {
            let mut step = CommittedRunStep {
                step_id: step_id.to_string(),
                accepted_input: None,
                outcome: None,
                tool_receipts: Vec::new(),
            };
            update(&mut step);
            if let Some(last) = slices.last_mut().filter(|slice| slice.run_id == run_id) {
                Arc::make_mut(last).steps.push(step);
            } else {
                slices.push(Arc::new(CommittedRunSlice::new(run_id, vec![step])));
            }
        }
        Self {
            slices: slices.into(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CanonicalSession {
    pub id: String,
    /// v1 / legacy read compatibility only. v2 writer never emits this field.
    #[serde(default, skip_serializing)]
    pub chats: Vec<ChatSegment>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub metadata: SessionMetadata,
    /// Canonical typed task image owned by the TaskData BC. The TaskData snapshot uses
    /// its own versioned `encode`/`decode` wire rather than serde on the runtime
    /// entities, so the [`SessionSnapshotState`] slot is bridged through
    /// [`task_snapshot_state`] instead of a plain derive.
    #[serde(with = "task_snapshot_state")]
    pub(crate) tasks: SessionSnapshotState<TaskSnapshotData>,
    pub(crate) workspace: SessionSnapshotState<PersistedWorkspaceContext>,
    pub revision: u64,
    #[serde(default)]
    pub compact: Option<ActiveCompactMarker>,
    /// `/clear` 逻辑断点：clear 时刻磁盘 generation 中最后一个被清除的
    /// step。clear 前的 step 成员仍在磁盘上无限保留（排查用），但 resume
    /// 的 active 加载与 display history 都从该边界之后开始。`None` 表示
    /// 该 session 从未 clear。
    #[serde(default)]
    pub cleared_after: Option<RunStepCursor>,
    #[serde(default)]
    pub run_slices: SessionHistory,
    #[serde(default)]
    pub committed_steps: CommittedStepLedger,
    #[serde(default)]
    pub skill_load_records: Vec<SkillLoadRecord>,
}

impl std::fmt::Debug for CanonicalSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanonicalSession")
            .field("id", &self.id)
            .field("chats", &self.chats.len())
            .field("revision", &self.revision)
            .finish()
    }
}

impl PartialEq for CanonicalSession {
    fn eq(&self, other: &Self) -> bool {
        serde_json::to_value(self).ok() == serde_json::to_value(other).ok()
    }
}
impl Eq for CanonicalSession {}

impl CanonicalSession {
    pub fn loaded_skill_revision(
        &self,
        scope: &tools::published::skill::SkillLoadScope,
        skill_name: &str,
    ) -> Option<&str> {
        self.skill_load_records
            .iter()
            .find(|record| &record.scope == scope && record.skill_name == skill_name)
            .map(|record| record.revision.as_str())
    }

    pub fn compare_and_record_skill(
        &mut self,
        scope: &tools::published::skill::SkillLoadScope,
        skill_name: &str,
        revision: &str,
    ) -> tools::published::skill::SkillLoadDecision {
        if let Some(record) = self
            .skill_load_records
            .iter_mut()
            .find(|record| &record.scope == scope && record.skill_name == skill_name)
        {
            if record.revision == revision {
                return tools::published::skill::SkillLoadDecision::AlreadyLoaded;
            }
            record.revision = revision.to_string();
            return tools::published::skill::SkillLoadDecision::Updated;
        }
        self.skill_load_records.push(SkillLoadRecord {
            scope: scope.clone(),
            skill_name: skill_name.to_string(),
            revision: revision.to_string(),
        });
        self.skill_load_records.sort_by(|left, right| {
            (&left.scope, &left.skill_name).cmp(&(&right.scope, &right.skill_name))
        });
        tools::published::skill::SkillLoadDecision::Fresh
    }

    pub fn step_receipts(&self, run_id: &str, step_id: &str) -> Vec<RunStepReceiptData> {
        self.run_slices.step_receipts(run_id, step_id)
    }

    pub fn tool_receipt(&self, mutation: &ToolReceiptMutationData) -> Option<&ToolCallReceiptData> {
        self.run_slices.tool_receipt(mutation)
    }

    pub fn advance_tool_receipt(
        &mut self,
        mutation: ToolReceiptMutationData,
    ) -> Result<bool, crate::domain::ToolReceiptMutationError> {
        self.advance_loaded_receipt(mutation, false)
    }

    pub(crate) fn advance_loaded_receipt(
        &mut self,
        mutation: ToolReceiptMutationData,
        disk_only: bool,
    ) -> Result<bool, crate::domain::ToolReceiptMutationError> {
        // 最近四条只控制展示。冷恢复临时补载的历史步骤不在原活动窗口中，
        // 不能用它补载后的内存位置推断切点，也不能按交错运行的收口修订排序。
        if let Some(marker) = &self.compact {
            let id = &mutation.identity;
            if self.tool_receipt(&mutation).is_none() {
                let mut prefix = self
                    .run_slices
                    .iter()
                    .flat_map(|run| {
                        run.steps
                            .iter()
                            .map(|step| (run.run_id.as_str(), step.step_id.as_str()))
                    })
                    .take_while(|&(run, step)| {
                        marker
                            .start_at
                            .as_ref()
                            .is_none_or(|c| c.run_id != run || c.step_id != step)
                    });
                if disk_only
                    || prefix
                        .any(|(run, step)| run == id.run_id.as_ref() && step == id.step_id.as_str())
                {
                    return Err(crate::domain::ToolReceiptMutationError::InvalidTransition);
                }
            }
        }
        let (history, advanced) = self.run_slices.advance_tool_receipt(mutation)?;
        if advanced.changed {
            self.run_slices = history;
        }
        Ok(advanced.changed)
    }

    pub fn append_accepted_input(
        &mut self,
        run_id: &str,
        step_id: &str,
        accepted_input: AcceptedInputRecord,
    ) {
        let cursor = RunStepCursor {
            run_id: run_id.to_string(),
            step_id: step_id.to_string(),
        };
        self.run_slices = self
            .run_slices
            .append_accepted_input(run_id, step_id, accepted_input);
        if self
            .compact
            .as_ref()
            .is_some_and(|marker| marker.start_at.is_none())
        {
            self.compact.as_mut().expect("checked above").start_at = Some(cursor);
        }
    }

    pub fn accepted_input(&self, run_id: &str, step_id: &str) -> Option<&AcceptedInputRecord> {
        self.run_slices.accepted_input(run_id, step_id)
    }

    pub fn append_finalized_outcome(
        &mut self,
        run_id: &str,
        step_id: &str,
        outcome: FinalizedOutcomeRecord,
    ) {
        let cursor = RunStepCursor {
            run_id: run_id.to_string(),
            step_id: step_id.to_string(),
        };
        self.run_slices = self
            .run_slices
            .append_finalized_outcome(run_id, step_id, outcome);
        if self
            .compact
            .as_ref()
            .is_some_and(|marker| marker.start_at.is_none())
        {
            self.compact.as_mut().expect("checked above").start_at = Some(cursor);
        }
    }

    pub(crate) fn all_restore_steps(&self) -> Vec<RestoreStepSource> {
        Self::restore_steps(&self.run_slices)
    }

    fn restore_steps(history: &SessionHistory) -> Vec<RestoreStepSource> {
        history
            .iter()
            .flat_map(|slice| {
                slice.steps.iter().map(|step| RestoreStepSource {
                    cursor: RunStepCursor {
                        run_id: slice.run_id.clone(),
                        step_id: step.step_id.clone(),
                    },
                    message_segments: step_message_segments(step),
                    tool_receipts: step.tool_receipts.clone(),
                    finalize_cause: step.outcome.as_ref().map(|outcome| outcome.finalize_cause),
                    duration_ms: step
                        .outcome
                        .as_ref()
                        .and_then(|outcome| outcome.duration_ms),
                })
            })
            .collect()
    }

    pub(crate) fn restore_steps_from_marker(&self) -> Vec<RestoreStepSource> {
        Self::restore_steps(&self.visible_history())
    }

    pub fn all_persisted_steps(&self) -> Vec<(RunStepCursor, Vec<Message>)> {
        self.all_restore_steps()
            .into_iter()
            .map(|step| {
                (
                    step.cursor,
                    step.message_segments
                        .iter()
                        .flat_map(|segment| segment.iter().cloned())
                        .collect(),
                )
            })
            .collect()
    }

    pub fn flattened_steps_from_marker(&self) -> Vec<(RunStepCursor, Vec<Message>)> {
        self.restore_steps_from_marker()
            .into_iter()
            .map(|step| {
                (
                    step.cursor,
                    step.message_segments
                        .iter()
                        .flat_map(|segment| segment.iter().cloned())
                        .collect(),
                )
            })
            .collect()
    }

    pub fn visible_history(&self) -> SessionHistory {
        let start_at = self
            .compact
            .as_ref()
            .and_then(|marker| marker.start_at.as_ref());
        let mut visible = self.compact.is_none();
        let mut slices = Vec::new();
        for slice in &self.run_slices {
            let mut visible_steps = Vec::new();
            for step in &slice.steps {
                if !visible
                    && start_at.is_some_and(|cursor| {
                        cursor.run_id == slice.run_id && cursor.step_id == step.step_id
                    })
                {
                    visible = true;
                }
                if visible {
                    let mut projected = step.clone();
                    if let Some(outcome) = &mut projected.outcome {
                        outcome.messages.omit_retired_reminders();
                    }
                    visible_steps.push(projected);
                }
            }
            if !visible_steps.is_empty() {
                slices.push(CommittedRunSlice::new(slice.run_id.clone(), visible_steps));
            }
        }
        SessionHistory::from_slices(slices)
    }

    pub fn visible_message_steps(&self) -> Vec<CommittedStepMessages> {
        self.visible_history()
            .iter()
            .flat_map(|slice| slice.steps.iter())
            .flat_map(|step| {
                step.accepted_input
                    .iter()
                    .map(|input| input.messages.clone())
                    .chain(step.outcome.iter().map(|outcome| outcome.messages.clone()))
            })
            .collect()
    }

    /// 与 structured_messages 顺序一致。空 Step 不占消息位置，压缩和重启不会重编号。
    pub fn message_positions(&self) -> Vec<share::message::MessagePosition> {
        self.restore_steps_from_marker()
            .into_iter()
            .flat_map(|step| {
                let len = step.message_segments.iter().map(|part| part.len()).sum();
                step.cursor.positions(&self.id, len)
            })
            .collect()
    }

    pub fn structured_messages(&self) -> Vec<Message> {
        self.visible_message_steps()
            .into_iter()
            .flat_map(|messages| messages.iter().cloned().collect::<Vec<_>>())
            .collect()
    }

    pub fn active_summary(&self) -> Option<&str> {
        self.compact.as_ref().map(|marker| marker.summary.as_str())
    }

    /// 空 session 两步构造（配合 `capture_workspace` / `capture_tasks`）。
    pub fn empty(id: impl Into<String>) -> Self {
        let now = share::time::now_iso();
        Self {
            id: id.into(),
            chats: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
            metadata: SessionMetadata::default(),
            tasks: SessionSnapshotState::Missing,
            workspace: SessionSnapshotState::Missing,
            revision: 0,
            compact: None,
            cleared_after: None,
            run_slices: Default::default(),
            committed_steps: Default::default(),
            skill_load_records: Vec::new(),
        }
    }

    /// resume 提取 workspace 快照：Missing / CapturedEmpty → None
    ///（协议上层按语义拒绝）；Captured → 完整快照引用。
    pub fn workspace_snapshot(&self) -> Option<&PersistedWorkspaceContext> {
        match &self.workspace {
            SessionSnapshotState::Captured(context) => Some(context),
            _ => None,
        }
    }

    /// resume 提取 task 快照：None = 清空语义（Missing / CapturedEmpty）。
    pub fn task_snapshot(&self) -> Option<&TaskSnapshotData> {
        match &self.tasks {
            SessionSnapshotState::Captured(snapshot) => Some(snapshot),
            _ => None,
        }
    }

    /// 写侧：捕获 workspace 快照（bootstrap 组装 initial session 用）。
    pub fn capture_workspace(&mut self, workspace: PersistedWorkspaceContext) {
        self.workspace = SessionSnapshotState::Captured(workspace);
    }

    /// 写侧：捕获 task 快照。
    pub fn capture_tasks(&mut self, tasks: TaskSnapshotData) {
        self.tasks = SessionSnapshotState::Captured(tasks);
    }

    pub fn fixture(id: &str) -> Self {
        Self {
            id: id.into(),
            chats: Vec::new(),
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            metadata: SessionMetadata::default(),
            tasks: SessionSnapshotState::Missing,
            workspace: SessionSnapshotState::Missing,
            revision: 0,
            compact: None,
            cleared_after: None,
            run_slices: Default::default(),
            committed_steps: Default::default(),
            skill_load_records: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct VersionedEnvelope {
    schema_version: u32,
    #[serde(flatten)]
    session: CanonicalSession,
}

#[derive(Debug, Deserialize)]
struct V2VersionedEnvelope {
    /// 旧盘兼容读取：schema 分派已在 `decode_with_workspace_upgrade` 按原始
    /// JSON 完成，此字段仅承接旧盘 JSON 键，无需再读。
    #[allow(dead_code)]
    schema_version: u32,
    #[serde(flatten)]
    session: V2CanonicalSession,
}

#[derive(Debug, Deserialize)]
struct V2CanonicalSession {
    id: String,
    #[serde(default)]
    chats: Vec<ChatSegment>,
    created_at: String,
    updated_at: String,
    #[serde(default)]
    metadata: SessionMetadata,
    #[serde(with = "task_snapshot_state")]
    tasks: SessionSnapshotState<TaskSnapshotData>,
    workspace: SessionSnapshotState<PersistedWorkspaceContext>,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    compact: Option<ActiveCompactMarker>,
    #[serde(default)]
    run_slices: Vec<V2CommittedRunSlice>,
    #[serde(default)]
    committed_steps: Vec<CommittedStep>,
}

#[derive(Debug, Deserialize)]
struct V2CommittedRunSlice {
    run_id: String,
    #[serde(default)]
    steps: Vec<V2CommittedRunStep>,
}

#[derive(Debug, Deserialize)]
struct V2CommittedRunStep {
    step_id: String,
    #[serde(default)]
    accepted_input: Option<AcceptedInputRecord>,
    #[serde(default)]
    outcome: Option<Vec<Message>>,
}

impl From<V2CanonicalSession> for CanonicalSession {
    fn from(session: V2CanonicalSession) -> Self {
        Self {
            id: session.id,
            chats: session.chats,
            created_at: session.created_at,
            updated_at: session.updated_at,
            metadata: session.metadata,
            tasks: session.tasks,
            workspace: session.workspace,
            revision: session.revision,
            compact: session.compact,
            cleared_after: None,
            run_slices: session
                .run_slices
                .into_iter()
                .map(|slice| {
                    CommittedRunSlice::new(
                        slice.run_id,
                        slice
                            .steps
                            .into_iter()
                            .map(|step| CommittedRunStep {
                                step_id: step.step_id,
                                accepted_input: step.accepted_input,
                                outcome: step.outcome.map(FinalizedOutcomeRecord::compatibility),
                                tool_receipts: Vec::new(),
                            })
                            .collect(),
                    )
                })
                .collect(),
            committed_steps: session.committed_steps.into(),
            skill_load_records: Vec::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct V1VersionedEnvelope {
    /// 旧盘兼容读取：schema 分派已在 `decode_with_workspace_upgrade` 按原始
    /// JSON 完成，此字段仅承接旧盘 JSON 键，无需再读。
    #[allow(dead_code)]
    schema_version: u32,
    id: String,
    #[serde(default)]
    chats: Vec<ChatSegment>,
    created_at: String,
    updated_at: String,
    #[serde(default)]
    metadata: SessionMetadata,
    #[serde(with = "task_snapshot_state")]
    tasks: SessionSnapshotState<TaskSnapshotData>,
    workspace: SessionSnapshotState<PersistedWorkspaceContext>,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    committed_steps: Vec<CommittedStep>,
}

#[derive(Deserialize)]
struct LegacySession {
    id: String,
    #[serde(default)]
    messages: Vec<Message>,
    #[serde(default)]
    chats: Vec<ChatSegment>,
    created_at: String,
    updated_at: String,
    #[serde(default)]
    metadata: SessionMetadata,
    /// The pre-#890 on-disk task image remains opaque JSON here. It is upgraded
    /// through the TaskData BC's versioned decoder and is never interpreted by
    /// Context or Storage.
    #[serde(default)]
    tasks: Option<Value>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    workspace: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSession {
    pub session: CanonicalSession,
    pub upgraded_from_legacy: bool,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionCodecError {
    #[error("Session schema version {version} is newer than supported")]
    UnsupportedFutureVersion {
        version: u32,
        original_bytes: Vec<u8>,
    },
    #[error("Session JSON decode failed: {0}")]
    InvalidJson(String),
    #[error("Legacy Session cwd {cwd} conflicts with workspace identity cwd {identity_cwd}")]
    LegacyCwdIdentityConflict { cwd: String, identity_cwd: String },
    #[error("Legacy workspace path does not exist: {path}")]
    LegacyWorkspacePathNotFound { path: PathBuf },
    #[error("Legacy workspace path is not accessible: {path}")]
    LegacyWorkspacePermissionDenied { path: PathBuf },
    #[error("Legacy workspace path cannot be canonicalized: {path}")]
    LegacyWorkspaceCanonicalizeFailed { path: PathBuf },
    #[error("Git is unavailable while probing a legacy workspace")]
    LegacyWorkspaceGitUnavailable,
    #[error("Git probe failed for legacy workspace path {path} (exit code {exit_code:?})")]
    LegacyWorkspaceGitProbeFailed {
        path: PathBuf,
        exit_code: Option<i32>,
    },
    #[error("Git returned invalid output while probing legacy workspace path {path}")]
    LegacyWorkspaceInvalidGitOutput { path: PathBuf },
    #[error("Legacy workspace path belongs to a different repository: {path}")]
    LegacyWorkspaceRepositoryMismatch { path: PathBuf },
    #[error("Legacy workspace path is not stored in canonical form: {path}")]
    LegacyWorkspacePathNotCanonical { path: PathBuf },
    #[error("Legacy non-git workspace layout is invalid: {path}")]
    LegacyWorkspaceInvalidNonGitLayout { path: PathBuf },
    #[error("Legacy workspace id does not match its derived identity")]
    LegacyWorkspaceIdMismatch,
    #[error("Session JSON encode failed: {0}")]
    Encode(String),
}

/// Upgrades a pre-#890 storage task snapshot to the canonical [`TaskSnapshotData`].
///
/// The two representations are *not* assumed identical: the legacy DTO is
/// re-serialized to its wire bytes and decoded through the TaskData BC's own
/// versioned V1 decode path, which is the single authority for interpreting
/// legacy task wire data. Any incompatibility surfaces as a typed decode error
/// rather than a silent, lossy field-by-field copy.
fn upgrade_legacy_task_snapshot(legacy: Value) -> Result<TaskSnapshotData, SessionCodecError> {
    let bytes = serde_json::to_vec(&legacy)
        .map_err(|error| SessionCodecError::InvalidJson(error.to_string()))?;
    TaskSnapshotData::decode(&bytes)
        .map_err(|error| SessionCodecError::InvalidJson(error.to_string()))
}

/// serde bridge for `SessionSnapshotState<TaskSnapshotData>`.
///
/// [`TaskSnapshotData`] intentionally does not implement serde on its runtime
/// entities; its canonical wire form is produced by `encode`/`decode`. This
/// module reuses the derived [`SessionSnapshotState`] tagging by routing the captured
/// payload through a `serde_json::Value` produced by that canonical codec, so
/// the envelope stays a plain typed field while the TaskData BC keeps sole ownership
/// of its wire format.
pub(super) mod task_snapshot_state {
    use super::{SessionSnapshotState, TaskSnapshotData, Value};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(in crate::domain::session) fn serialize<S>(
        state: &SessionSnapshotState<TaskSnapshotData>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let wire = match state {
            SessionSnapshotState::Missing => SessionSnapshotState::Missing,
            SessionSnapshotState::CapturedEmpty => SessionSnapshotState::CapturedEmpty,
            SessionSnapshotState::Captured(snapshot) => {
                let bytes = snapshot.encode().map_err(serde::ser::Error::custom)?;
                let value: Value =
                    serde_json::from_slice(&bytes).map_err(serde::ser::Error::custom)?;
                SessionSnapshotState::Captured(value)
            }
        };
        wire.serialize(serializer)
    }

    pub(in crate::domain::session) fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<SessionSnapshotState<TaskSnapshotData>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(
            match SessionSnapshotState::<Value>::deserialize(deserializer)? {
                SessionSnapshotState::Missing => SessionSnapshotState::Missing,
                SessionSnapshotState::CapturedEmpty => SessionSnapshotState::CapturedEmpty,
                SessionSnapshotState::Captured(value) => {
                    let bytes = serde_json::to_vec(&value).map_err(serde::de::Error::custom)?;
                    let snapshot =
                        TaskSnapshotData::decode(&bytes).map_err(serde::de::Error::custom)?;
                    SessionSnapshotState::Captured(snapshot)
                }
            },
        )
    }
}

pub(crate) struct SessionCodec;

impl SessionCodec {
    pub fn encode(session: &CanonicalSession) -> Result<Vec<u8>, SessionCodecError> {
        let mut canonical = session.clone();
        canonical.revision = canonical
            .committed_steps
            .iter()
            .map(|step| step.committed_revision)
            .max()
            .unwrap_or(canonical.revision)
            .max(canonical.revision);
        serde_json::to_vec_pretty(&VersionedEnvelope {
            schema_version: CURRENT_SESSION_SCHEMA_VERSION,
            session: canonical,
        })
        .map_err(|error| SessionCodecError::Encode(error.to_string()))
    }

    pub(crate) fn decode_with_workspace_upgrade<F>(
        bytes: &[u8],
        upgrade_workspace: F,
    ) -> Result<DecodedSession, SessionCodecError>
    where
        F: FnOnce(
            Option<String>,
            Option<Value>,
        ) -> Result<(Option<PersistedWorkspaceContext>, bool), SessionCodecError>,
    {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| SessionCodecError::InvalidJson(error.to_string()))?;
        match value.get("schema_version").and_then(Value::as_u64) {
            Some(version) if version > u64::from(CURRENT_SESSION_SCHEMA_VERSION) => {
                Err(SessionCodecError::UnsupportedFutureVersion {
                    version: version as u32,
                    original_bytes: bytes.to_vec(),
                })
            }
            Some(version) if version == u64::from(CURRENT_SESSION_SCHEMA_VERSION) => {
                let envelope: VersionedEnvelope = serde_json::from_value(value)
                    .map_err(|error| SessionCodecError::InvalidJson(error.to_string()))?;
                Ok(DecodedSession {
                    session: envelope.session,
                    upgraded_from_legacy: false,
                })
            }
            Some(5) | Some(4) | Some(3) => {
                let envelope: VersionedEnvelope = serde_json::from_value(value)
                    .map_err(|error| SessionCodecError::InvalidJson(error.to_string()))?;
                Ok(DecodedSession {
                    session: envelope.session,
                    upgraded_from_legacy: true,
                })
            }
            Some(2) => {
                let envelope: V2VersionedEnvelope = serde_json::from_value(value)
                    .map_err(|error| SessionCodecError::InvalidJson(error.to_string()))?;
                Ok(DecodedSession {
                    session: envelope.session.into(),
                    upgraded_from_legacy: true,
                })
            }
            Some(1) => {
                let legacy: V1VersionedEnvelope = serde_json::from_value(value)
                    .map_err(|error| SessionCodecError::InvalidJson(error.to_string()))?;
                let run_slices = Self::synthetic_run_slices(&legacy.chats);
                let compact = Self::marker_from_chats(&legacy.chats, &run_slices, legacy.revision);
                Ok(DecodedSession {
                    session: CanonicalSession {
                        id: legacy.id,
                        chats: legacy.chats,
                        created_at: legacy.created_at,
                        updated_at: legacy.updated_at,
                        metadata: legacy.metadata,
                        tasks: legacy.tasks,
                        workspace: legacy.workspace,
                        revision: legacy.revision,
                        compact,
                        cleared_after: None,
                        run_slices: run_slices.into(),
                        committed_steps: legacy.committed_steps.into(),
                        skill_load_records: Vec::new(),
                    },
                    upgraded_from_legacy: true,
                })
            }
            Some(version) => Err(SessionCodecError::InvalidJson(format!(
                "unsupported historical schema version {version}"
            ))),
            None => Self::decode_legacy(value, upgrade_workspace),
        }
    }

    fn synthetic_run_slices(chats: &[ChatSegment]) -> Vec<CommittedRunSlice> {
        chats
            .iter()
            .map(|segment| {
                let run_id = format!("legacy:{}", segment.id);
                let step_id = format!("synthetic:{}", segment.id);
                let step = match segment.kind {
                    super::SegmentKind::Normal => CommittedRunStep::accepted_only(
                        step_id,
                        AcceptedInputRecord::new(segment.messages.clone(), run_id.clone(), 0),
                    ),
                    super::SegmentKind::Compact => CommittedRunStep::compatibility_outcome_only(
                        step_id,
                        segment.messages.clone(),
                    ),
                };
                CommittedRunSlice::new(run_id, vec![step])
            })
            .collect()
    }

    fn marker_from_chats(
        chats: &[ChatSegment],
        run_slices: &[CommittedRunSlice],
        source_revision: u64,
    ) -> Option<ActiveCompactMarker> {
        let compact = chats
            .iter()
            .rfind(|segment| segment.kind == super::SegmentKind::Compact)?;
        let start_at = run_slices
            .iter()
            .find(|slice| slice.run_id == format!("legacy:{}", compact.id))
            .and_then(|slice| slice.steps.first())
            .map(|step| RunStepCursor {
                run_id: format!("legacy:{}", compact.id),
                step_id: step.step_id.clone(),
            });
        Some(
            StoredCompactMarker {
                summary: compact.summary.clone().unwrap_or_default(),
                start_at,
                source_revision,
                tool_history: Default::default(),
            }
            .into(),
        )
    }

    fn decode_legacy<F>(
        value: Value,
        upgrade_workspace: F,
    ) -> Result<DecodedSession, SessionCodecError>
    where
        F: FnOnce(
            Option<String>,
            Option<Value>,
        ) -> Result<(Option<PersistedWorkspaceContext>, bool), SessionCodecError>,
    {
        let mut legacy: LegacySession = serde_json::from_value(value)
            .map_err(|error| SessionCodecError::InvalidJson(error.to_string()))?;
        if legacy.chats.is_empty() && !legacy.messages.is_empty() {
            let mut segment = ChatSegment::normal(None);
            segment.messages = std::mem::take(&mut legacy.messages);
            legacy.chats.push(segment);
        }
        let (workspace, captured_workspace) = upgrade_workspace(legacy.cwd, legacy.workspace)?;
        let tasks = match legacy.tasks {
            Some(legacy_tasks) => {
                SessionSnapshotState::Captured(upgrade_legacy_task_snapshot(legacy_tasks)?)
            }
            None if captured_workspace => SessionSnapshotState::CapturedEmpty,
            None => SessionSnapshotState::Missing,
        };
        let run_slices = Self::synthetic_run_slices(&legacy.chats);
        let compact = Self::marker_from_chats(&legacy.chats, &run_slices, 0);
        Ok(DecodedSession {
            session: CanonicalSession {
                id: legacy.id,
                chats: legacy.chats,
                created_at: legacy.created_at,
                updated_at: legacy.updated_at,
                metadata: legacy.metadata,
                tasks,
                workspace: workspace.map_or(
                    SessionSnapshotState::Missing,
                    SessionSnapshotState::Captured,
                ),
                revision: 0,
                compact,
                cleared_after: None,
                run_slices: run_slices.into(),
                committed_steps: Default::default(),
                skill_load_records: Vec::new(),
            },
            upgraded_from_legacy: true,
        })
    }
}
