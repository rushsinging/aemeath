use super::constants::{
    CURRENT_SESSION_GENERATION_SCHEMA_VERSION, MANIFEST_MEMBER_NAME, SESSION_METADATA_MEMBER_NAME,
    SESSION_RECEIPT_MEMBER_NAME, SESSION_SKILL_MEMBER_NAME, SESSION_STATE_MEMBER_NAME,
    SESSION_TASK_MEMBER_NAME, SESSION_WORKSPACE_MEMBER_NAME,
};
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::constants::CURRENT_SESSION_SCHEMA_VERSION;
use super::{
    envelope::task_snapshot_state, ActiveCompactMarker, CanonicalSession, ChatSegment,
    CommittedRunStep, CommittedStepLedger, PersistedWorkspaceContext, RunStepCursor,
    SessionHistory, SessionMetadata, SessionSnapshotState, SkillLoadRecord,
};
use task::TaskSnapshotData;

#[derive(Debug, Clone)]
pub struct DisplayHistoryStepWindowData {
    session_id: String,
    generation_revision: u64,
    steps: Vec<SessionStepMember>,
}

impl DisplayHistoryStepWindowData {
    pub fn new(
        session_id: impl Into<String>,
        generation_revision: u64,
        steps: Vec<SessionStepMember>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            generation_revision,
            steps,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn generation_revision(&self) -> u64 {
        self.generation_revision
    }

    pub fn steps(&self) -> &[SessionStepMember] {
        &self.steps
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayHistoryStepReference {
    run_id: String,
    step_id: String,
    member_name: String,
    estimated_lines: usize,
    user_input_history: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_agent: Option<AgentCallReference>,
    finalize_cause: Option<crate::domain::FinalizeCause>,
    duration_ms: Option<u64>,
}

impl DisplayHistoryStepReference {
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn step_id(&self) -> &str {
        &self.step_id
    }

    pub fn member_name(&self) -> &str {
        &self.member_name
    }

    pub fn has_agent_call(&self) -> bool {
        self.last_agent.is_some()
    }

    pub fn last_agent_sub_session_id(&self) -> Option<&str> {
        self.last_agent.as_ref()?.sub_session_id.as_deref()
    }

    pub fn estimated_lines(&self) -> usize {
        self.estimated_lines
    }

    pub fn user_input_history(&self) -> &[String] {
        &self.user_input_history
    }

    pub fn finalize_cause(&self) -> Option<crate::domain::FinalizeCause> {
        self.finalize_cause
    }

    pub fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayHistoryStepIndexData {
    session_id: String,
    generation_revision: u64,
    steps: Vec<DisplayHistoryStepReference>,
}

impl DisplayHistoryStepIndexData {
    #[cfg(any(test, feature = "dev"))]
    pub fn fixture(
        session_id: impl Into<String>,
        generation_revision: u64,
        steps: Vec<(&str, &str, &str, usize)>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            generation_revision,
            steps: steps
                .into_iter()
                .map(|(run_id, step_id, member_name, estimated_lines)| {
                    DisplayHistoryStepReference {
                        run_id: run_id.to_string(),
                        step_id: step_id.to_string(),
                        member_name: member_name.to_string(),
                        estimated_lines,
                        user_input_history: Vec::new(),
                        last_agent: None,
                        finalize_cause: None,
                        duration_ms: None,
                    }
                })
                .collect(),
        }
    }

    pub fn from_session_and_manifest(
        session: &CanonicalSession,
        manifest: &SessionGenerationManifest,
    ) -> Self {
        let steps_by_identity = session
            .run_slices
            .iter()
            .flat_map(|slice| {
                slice
                    .steps
                    .iter()
                    .map(|step| ((slice.run_id.as_str(), step.step_id.as_str()), step))
            })
            .collect::<HashMap<_, _>>();
        Self {
            session_id: manifest.session_id.clone(),
            generation_revision: manifest.revision,
            steps: manifest
                .steps
                .iter()
                .map(|reference| {
                    let step = steps_by_identity
                        .get(&(
                            reference.cursor.run_id.as_str(),
                            reference.cursor.step_id.as_str(),
                        ))
                        .copied();
                    DisplayHistoryStepReference {
                        run_id: reference.cursor.run_id.clone(),
                        step_id: reference.cursor.step_id.clone(),
                        member_name: reference.member_name.clone(),
                        estimated_lines: step.map(estimated_step_lines).unwrap_or(1),
                        user_input_history: step.map(step_user_input_history).unwrap_or_default(),
                        last_agent: step
                            .map_or_else(|| reference.last_agent.clone(), step_last_agent),
                        finalize_cause: step
                            .and_then(|step| step.outcome.as_ref())
                            .map(|outcome| outcome.finalize_cause),
                        duration_ms: step
                            .and_then(|step| step.outcome.as_ref())
                            .and_then(|outcome| outcome.duration_ms),
                    }
                })
                .collect(),
        }
    }

    pub fn from_manifest(manifest: &SessionGenerationManifest) -> Self {
        Self {
            session_id: manifest.session_id.clone(),
            generation_revision: manifest.revision,
            steps: manifest
                .steps
                .iter()
                .map(|reference| DisplayHistoryStepReference {
                    run_id: reference.cursor.run_id.clone(),
                    step_id: reference.cursor.step_id.clone(),
                    member_name: reference.member_name.clone(),
                    estimated_lines: reference.estimated_lines,
                    user_input_history: reference.user_input_history.clone(),
                    last_agent: reference.last_agent.clone(),
                    finalize_cause: reference.finalize_cause,
                    duration_ms: reference.duration_ms,
                })
                .collect(),
        }
    }

    /// 按 `/clear` 逻辑断点截断的 display history：边界（含）之前的 step
    /// 不进入 TUI 回看索引；磁盘上的成员与 manifest 引用不受影响。
    pub fn from_manifest_after_clear(
        manifest: &SessionGenerationManifest,
        cleared_after: Option<&RunStepCursor>,
    ) -> Self {
        let mut index = Self::from_manifest(manifest);
        if let Some(cleared) = cleared_after {
            if let Some(position) = index.steps.iter().position(|step| {
                step.run_id() == cleared.run_id && step.step_id() == cleared.step_id
            }) {
                index.steps.drain(..=position);
            }
        }
        index
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn generation_revision(&self) -> u64 {
        self.generation_revision
    }

    /// 同一会话仅提交元数据时，历史成员不变，展示窗口应读取新版本。
    pub fn after_metadata_commit(mut self, session: &CanonicalSession) -> Self {
        debug_assert_eq!(self.session_id, session.id);
        self.generation_revision = session.revision;
        self
    }

    pub fn steps(&self) -> &[DisplayHistoryStepReference] {
        &self.steps
    }
}

fn default_estimated_lines() -> usize {
    1
}

fn step_user_input_history(step: &CommittedRunStep) -> Vec<String> {
    step.accepted_input
        .iter()
        .flat_map(|input| input.messages.iter())
        .filter(|message| {
            message.role == share::message::Role::User
                && message.source() == share::message::MessageSource::User
                && !message.has_tool_results()
        })
        .map(|message| message.text_content())
        .filter(|text| !text.trim().is_empty())
        .collect()
}

fn estimated_step_lines(step: &CommittedRunStep) -> usize {
    step.accepted_input
        .iter()
        .flat_map(|input| input.messages.iter())
        .chain(
            step.outcome
                .iter()
                .flat_map(|outcome| outcome.messages.iter()),
        )
        .map(|message| message.text_content().lines().count().max(1))
        .fold(0usize, |total, lines| total.saturating_add(lines))
        .max(1)
}

/// 只保存最后一张 Agent 卡片的定位，未取得有效回执时仍需保留卡片存在的事实。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AgentCallReference {
    sub_session_id: Option<String>,
}

fn step_last_agent(step: &CommittedRunStep) -> Option<AgentCallReference> {
    use share::message::{ContentBlock, Role};
    let id = step
        .accepted_input
        .iter()
        .flat_map(|input| input.messages.iter())
        .chain(
            step.outcome
                .iter()
                .flat_map(|outcome| outcome.messages.iter()),
        )
        .rev()
        .filter(|message| message.role == Role::Assistant)
        .flat_map(|message| message.content.iter().rev())
        .find_map(|block| match block {
            ContentBlock::ToolUse { name, id, .. } if name == "Agent" => Some(id),
            _ => None,
        })?;
    Some(AgentCallReference {
        sub_session_id: step.agent_sub_sessions().remove(id.as_str()),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStepReference {
    cursor: RunStepCursor,
    member_name: String,
    #[serde(default = "default_estimated_lines")]
    estimated_lines: usize,
    #[serde(default)]
    user_input_history: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_agent: Option<AgentCallReference>,
    #[serde(default)]
    finalize_cause: Option<crate::domain::FinalizeCause>,
    #[serde(default)]
    duration_ms: Option<u64>,
}

impl SessionStepReference {
    fn from_step_member(member: &SessionStepMember) -> Self {
        let cursor = member.cursor().clone();
        let mut reference = Self {
            member_name: SessionGenerationManifest::step_member_name(&cursor),
            cursor,
            estimated_lines: default_estimated_lines(),
            user_input_history: Vec::new(),
            last_agent: None,
            finalize_cause: None,
            duration_ms: None,
        };
        reference.refresh_step_metadata(member.step());
        reference
    }

    fn refresh_step_metadata(&mut self, step: &CommittedRunStep) {
        self.estimated_lines = estimated_step_lines(step);
        self.user_input_history = step_user_input_history(step);
        self.last_agent = step_last_agent(step);
        self.finalize_cause = step.outcome.as_ref().map(|outcome| outcome.finalize_cause);
        self.duration_ms = step
            .outcome
            .as_ref()
            .and_then(|outcome| outcome.duration_ms);
    }

    pub fn cursor(&self) -> &RunStepCursor {
        &self.cursor
    }

    pub fn member_name(&self) -> &str {
        &self.member_name
    }

    pub fn estimated_lines(&self) -> usize {
        self.estimated_lines
    }

    pub fn user_input_history(&self) -> &[String] {
        &self.user_input_history
    }

    pub fn finalize_cause(&self) -> Option<crate::domain::FinalizeCause> {
        self.finalize_cause
    }

    pub fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGenerationManifest {
    generation_schema_version: u32,
    session_schema_version: u32,
    session_id: String,
    revision: u64,
    state_member_name: String,
    metadata_member_name: String,
    steps: Vec<SessionStepReference>,
}

impl SessionGenerationManifest {
    pub fn new(
        session_id: impl Into<String>,
        revision: u64,
        step_cursors: Vec<RunStepCursor>,
    ) -> Result<Self, SessionGenerationWireError> {
        let mut identities = HashSet::with_capacity(step_cursors.len());
        let mut steps = Vec::with_capacity(step_cursors.len());
        for cursor in step_cursors {
            if !identities.insert((cursor.run_id.clone(), cursor.step_id.clone())) {
                return Err(SessionGenerationWireError::DuplicateStepIdentity {
                    run_id: cursor.run_id,
                    step_id: cursor.step_id,
                });
            }
            steps.push(SessionStepReference {
                member_name: Self::step_member_name(&cursor),
                cursor,
                estimated_lines: default_estimated_lines(),
                user_input_history: Vec::new(),
                last_agent: None,
                finalize_cause: None,
                duration_ms: None,
            });
        }
        Ok(Self {
            generation_schema_version: CURRENT_SESSION_GENERATION_SCHEMA_VERSION,
            session_schema_version: CURRENT_SESSION_SCHEMA_VERSION,
            session_id: session_id.into(),
            revision,
            state_member_name: SESSION_STATE_MEMBER_NAME.to_string(),
            metadata_member_name: SESSION_METADATA_MEMBER_NAME.to_string(),
            steps,
        })
    }

    pub fn with_step_metadata(
        mut self,
        steps: &[SessionStepMember],
    ) -> Result<Self, SessionGenerationWireError> {
        let steps_by_identity = steps
            .iter()
            .map(|member| {
                (
                    (
                        member.cursor.run_id.as_str(),
                        member.cursor.step_id.as_str(),
                    ),
                    &member.step,
                )
            })
            .collect::<HashMap<_, _>>();
        for reference in &mut self.steps {
            let step = steps_by_identity
                .get(&(
                    reference.cursor.run_id.as_str(),
                    reference.cursor.step_id.as_str(),
                ))
                .copied()
                .ok_or_else(|| {
                    SessionGenerationWireError::InvalidManifest(
                        "Session generation 缺少 Step metadata 来源".to_string(),
                    )
                })?;
            reference.refresh_step_metadata(step);
        }
        Ok(self)
    }

    pub fn generation_schema_version(&self) -> u32 {
        self.generation_schema_version
    }

    pub fn session_schema_version(&self) -> u32 {
        self.session_schema_version
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn state_member_name(&self) -> &str {
        &self.state_member_name
    }

    pub fn metadata_member_name(&self) -> &str {
        &self.metadata_member_name
    }

    pub fn task_member_name() -> &'static str {
        SESSION_TASK_MEMBER_NAME
    }

    pub fn workspace_member_name() -> &'static str {
        SESSION_WORKSPACE_MEMBER_NAME
    }

    pub fn receipt_member_name() -> &'static str {
        SESSION_RECEIPT_MEMBER_NAME
    }

    pub fn skill_member_name() -> &'static str {
        SESSION_SKILL_MEMBER_NAME
    }

    pub fn steps(&self) -> &[SessionStepReference] {
        &self.steps
    }

    pub fn manifest_member_name() -> &'static str {
        MANIFEST_MEMBER_NAME
    }

    pub fn step_member_name(cursor: &RunStepCursor) -> String {
        format!(
            "step-{}-{}.json",
            encode_identity_component(&cursor.run_id),
            encode_identity_component(&cursor.step_id)
        )
    }

    fn validate(&self) -> Result<(), SessionGenerationWireError> {
        let expected = Self::new(
            self.session_id.clone(),
            self.revision,
            self.steps
                .iter()
                .map(|reference| reference.cursor.clone())
                .collect(),
        )?;
        if self.generation_schema_version != CURRENT_SESSION_GENERATION_SCHEMA_VERSION
            || self.session_schema_version != CURRENT_SESSION_SCHEMA_VERSION
            || self.state_member_name != SESSION_STATE_MEMBER_NAME
            || self.metadata_member_name != SESSION_METADATA_MEMBER_NAME
            || self.steps.len() != expected.steps.len()
            || self
                .steps
                .iter()
                .zip(&expected.steps)
                .any(|(actual, expected)| {
                    actual.cursor != expected.cursor || actual.member_name != expected.member_name
                })
        {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session generation manifest 引用不一致".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetadataMember {
    id: String,
    created_at: String,
    updated_at: String,
    metadata: SessionMetadata,
    revision: u64,
}

impl SessionMetadataMember {
    fn from_session(session: &CanonicalSession) -> Self {
        Self {
            id: session.id.clone(),
            created_at: session.created_at.clone(),
            updated_at: session.updated_at.clone(),
            metadata: session.metadata.clone(),
            revision: session.revision,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.id
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStateMember {
    id: String,
    #[serde(default)]
    chats: Vec<ChatSegment>,
    #[serde(with = "task_snapshot_state")]
    tasks: SessionSnapshotState<TaskSnapshotData>,
    workspace: SessionSnapshotState<PersistedWorkspaceContext>,
    #[serde(default)]
    compact: Option<ActiveCompactMarker>,
    /// `/clear` 逻辑断点：最后被清除的 step cursor；旧代 state 无此字段。
    #[serde(default)]
    cleared_after: Option<RunStepCursor>,
    #[serde(default)]
    committed_steps: CommittedStepLedger,
    #[serde(default)]
    skill_load_records: Vec<SkillLoadRecord>,
}

impl SessionStateMember {
    pub fn from_session(session: &CanonicalSession) -> Self {
        Self {
            id: session.id.clone(),
            chats: session.chats.clone(),
            tasks: session.tasks.clone(),
            workspace: session.workspace.clone(),
            compact: session.compact.clone(),
            cleared_after: session.cleared_after.clone(),
            committed_steps: session.committed_steps.clone(),
            skill_load_records: session.skill_load_records.clone(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.id
    }

    pub fn compact_start_at(&self) -> Option<&RunStepCursor> {
        self.compact
            .as_ref()
            .and_then(|marker| marker.start_at.as_ref())
    }

    /// 用收口账本反查回执原文，按清单顺序定点读取。清空前和尾部步骤均不能作为证据。
    pub(crate) fn compact_sources<'a>(
        &self,
        manifest: &'a SessionGenerationManifest,
    ) -> Vec<&'a SessionStepReference> {
        let Some(marker) = self
            .compact
            .as_ref()
            .filter(|marker| !marker.tool_history.is_empty())
        else {
            return Vec::new();
        };
        let steps = manifest.steps();
        let begin = self
            .cleared_after
            .as_ref()
            .and_then(|cut| steps.iter().position(|step| step.cursor() == cut))
            .map_or(0, |index| index + 1);
        let end = match marker.start_at.as_ref() {
            Some(cut) => steps
                .iter()
                .position(|step| step.cursor() == cut)
                .unwrap_or(0),
            None => steps.len(),
        };
        let mut revisions = std::collections::HashSet::new();
        let mut keys = std::collections::HashSet::new();
        for entry in self
            .committed_steps
            .iter()
            .filter(|entry| marker.tool_history.contains_step(entry.committed_revision))
        {
            let key = (entry.run_id.as_str(), entry.step_id.as_str());
            if !revisions.insert(entry.committed_revision) || !keys.insert(key) {
                return Vec::new();
            }
        }
        // 从首条保留回执所在步骤一直核对到切点。仅回查自报坐标会漏掉被整步移除的后续调用。
        let mut replay_receipts = false;
        steps
            .get(begin..end)
            .unwrap_or_default()
            .iter()
            .filter(|step| {
                let cursor = step.cursor();
                replay_receipts |=
                    keys.contains(&(cursor.run_id.as_str(), cursor.step_id.as_str()));
                replay_receipts
            })
            .collect()
    }

    /// compact 摘要读访问器（仅测试断言使用；生产经 marker 序列化读）。
    #[cfg(test)]
    pub fn compact_summary(&self) -> Option<&str> {
        self.compact.as_ref().map(|marker| marker.summary.as_str())
    }

    /// `/clear` 逻辑断点：最后被清除的 step；`None` 表示从未 clear。
    pub fn cleared_after(&self) -> Option<&RunStepCursor> {
        self.cleared_after.as_ref()
    }

    /// 归一已被裁剪出 generation manifest 的 `/clear` 边界。
    pub fn reset_cleared_after(&mut self) {
        self.cleared_after = None;
    }

    pub fn into_session(
        self,
        metadata: SessionMetadataMember,
        run_slices: SessionHistory,
    ) -> CanonicalSession {
        CanonicalSession {
            id: self.id,
            chats: self.chats,
            created_at: metadata.created_at,
            updated_at: metadata.updated_at,
            metadata: metadata.metadata,
            tasks: self.tasks,
            workspace: self.workspace,
            revision: metadata.revision,
            compact: self.compact,
            cleared_after: self.cleared_after,
            run_slices,
            committed_steps: self.committed_steps,
            skill_load_records: self.skill_load_records,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMemberBytes {
    name: String,
    bytes: Vec<u8>,
}

impl SessionMemberBytes {
    fn new(name: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self {
            name: name.into(),
            bytes,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCommitPlan {
    changed_members: Vec<SessionMemberBytes>,
    reused_members: Vec<String>,
    removed_members: Vec<String>,
    reuse_fallbacks: Vec<SessionMemberBytes>,
    preserves_unloaded_steps: bool,
    project_dir: Option<storage::SafePathSegmentData>,
    /// Session 来源（#2160 P2）：`SubRun` 时落盘到 `subruns/` 子空间。
    origin: Option<super::SessionOrigin>,
    /// sub run 的父 session id（`origin = SubRun` 时有值）：进入 dataset key，
    /// 使父 session 清理可按前缀级联删除。
    subrun_parent_session_id: Option<String>,
}

impl SessionCommitPlan {
    pub fn initial(session: &CanonicalSession) -> Result<Self, SessionGenerationWireError> {
        let empty = CanonicalSession {
            id: session.id.clone(),
            chats: Vec::new(),
            created_at: session.created_at.clone(),
            updated_at: session.created_at.clone(),
            metadata: SessionMetadata::default(),
            tasks: SessionSnapshotState::Missing,
            workspace: SessionSnapshotState::Missing,
            revision: 0,
            compact: None,
            cleared_after: None,
            run_slices: Default::default(),
            committed_steps: Default::default(),
            skill_load_records: Vec::new(),
        };
        let mut changes = Self::between(&empty, session)?;
        for (name, bytes) in [
            (
                SESSION_METADATA_MEMBER_NAME,
                SessionGenerationCodec::encode_metadata(&SessionMetadataMember::from_session(
                    session,
                ))?,
            ),
            (
                SESSION_STATE_MEMBER_NAME,
                SessionGenerationCodec::encode_state(&SessionStateMember::from_session(session))?,
            ),
        ] {
            if !changes
                .changed_members
                .iter()
                .any(|member| member.name == name)
            {
                changes
                    .changed_members
                    .push(SessionMemberBytes::new(name, bytes));
            }
        }
        changes
            .changed_members
            .sort_by(|left, right| left.name.cmp(&right.name));
        Ok(changes)
    }

    pub fn between_preserving_unloaded_steps(
        before: &CanonicalSession,
        after: &CanonicalSession,
        persisted_manifest: &SessionGenerationManifest,
    ) -> Result<Self, SessionGenerationWireError> {
        if before.id != persisted_manifest.session_id
            || before.revision != persisted_manifest.revision
        {
            return Err(SessionGenerationWireError::StaleSessionGeneration {
                expected_revision: before.revision,
                actual_revision: persisted_manifest.revision,
            });
        }
        let mut changes = Self::between(before, after)?;
        let after_steps = collect_steps(after)?;
        let after_by_identity = after_steps
            .iter()
            .map(|member| {
                (
                    (
                        member.cursor.run_id.as_str(),
                        member.cursor.step_id.as_str(),
                    ),
                    member,
                )
            })
            .collect::<HashMap<_, _>>();
        let mut merged_references = persisted_manifest.steps.clone();
        for reference in &mut merged_references {
            if let Some(step) = after_by_identity.get(&(
                reference.cursor.run_id.as_str(),
                reference.cursor.step_id.as_str(),
            )) {
                reference.refresh_step_metadata(step.step());
            }
        }
        let persisted_identities = merged_references
            .iter()
            .map(|reference| {
                (
                    reference.cursor.run_id.clone(),
                    reference.cursor.step_id.clone(),
                )
            })
            .collect::<HashSet<_>>();
        for step in &after_steps {
            if persisted_identities
                .contains(&(step.cursor.run_id.clone(), step.cursor.step_id.clone()))
            {
                continue;
            }
            merged_references.push(SessionStepReference::from_step_member(step));
        }
        let merged_manifest = SessionGenerationManifest {
            generation_schema_version: CURRENT_SESSION_GENERATION_SCHEMA_VERSION,
            session_schema_version: CURRENT_SESSION_SCHEMA_VERSION,
            session_id: after.id.clone(),
            revision: after.revision,
            state_member_name: SESSION_STATE_MEMBER_NAME.to_string(),
            metadata_member_name: SESSION_METADATA_MEMBER_NAME.to_string(),
            steps: merged_references,
        };
        let encoded_manifest = SessionGenerationCodec::encode_manifest(&merged_manifest)?;
        let manifest_member = changes
            .changed_members
            .iter_mut()
            .find(|member| member.name == MANIFEST_MEMBER_NAME)
            .ok_or_else(|| {
                SessionGenerationWireError::InvalidManifest(
                    "Session change set 缺少 generation manifest".to_string(),
                )
            })?;
        manifest_member.bytes = encoded_manifest;

        changes.preserves_unloaded_steps = true;
        changes.removed_members.clear();
        let changed_names = changes
            .changed_members
            .iter()
            .map(|member| member.name.as_str())
            .collect::<HashSet<_>>();
        // 已持久化的旧会话也可能是 revision 0。清单中的未变成员仍须显式复用。
        let mut reused_names = changes
            .reused_members
            .iter()
            .cloned()
            .collect::<HashSet<_>>();
        for name in [
            &persisted_manifest.state_member_name,
            &persisted_manifest.metadata_member_name,
        ] {
            if !changed_names.contains(name.as_str()) && reused_names.insert(name.clone()) {
                changes.reused_members.push(name.clone());
            }
        }
        for reference in persisted_manifest.steps() {
            if !changed_names.contains(reference.member_name())
                && reused_names.insert(reference.member_name.clone())
            {
                changes.reused_members.push(reference.member_name.clone());
            }
        }
        let after_steps_by_name = after_steps
            .iter()
            .map(|step| {
                (
                    SessionGenerationManifest::step_member_name(step.cursor()),
                    step,
                )
            })
            .collect::<HashMap<_, _>>();
        changes.reuse_fallbacks = changes
            .reused_members
            .iter()
            .filter_map(|name| {
                after_steps_by_name.get(name).map(|step| {
                    SessionGenerationCodec::encode_step(step)
                        .map(|bytes| SessionMemberBytes::new(name.clone(), bytes))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let persisted_step_names = persisted_manifest
            .steps()
            .iter()
            .map(|reference| reference.member_name.as_str())
            .collect::<HashSet<_>>();
        let missing_reused_step_names = changes
            .reused_members
            .iter()
            .filter(|name| {
                after_steps_by_name.contains_key(name.as_str())
                    && !persisted_step_names.contains(name.as_str())
            })
            .cloned()
            .collect::<HashSet<_>>();
        changes
            .reused_members
            .retain(|name| !missing_reused_step_names.contains(name));
        for name in missing_reused_step_names {
            let step = after_steps_by_name.get(&name).ok_or_else(|| {
                SessionGenerationWireError::InvalidManifest(format!(
                    "Session 待写入 Step member 不存在：{name}"
                ))
            })?;
            changes.changed_members.push(SessionMemberBytes::new(
                name,
                SessionGenerationCodec::encode_step(step)?,
            ));
        }
        changes
            .changed_members
            .sort_by(|left, right| left.name.cmp(&right.name));
        changes.reused_members.sort();
        changes.reused_members.dedup();
        Ok(changes)
    }

    /// 以内存已装载的 step 生成 preserving 提交计划；磁盘上未加载的成员由
    /// 持久化 writer 依据 manifest 对齐保留。
    pub fn between_loaded_steps(
        before: &CanonicalSession,
        after: &CanonicalSession,
    ) -> Result<Self, SessionGenerationWireError> {
        let loaded_manifest = SessionGenerationManifest::new(
            before.id.clone(),
            before.revision,
            before
                .run_slices
                .iter()
                .flat_map(|slice| {
                    slice.steps.iter().map(move |step| RunStepCursor {
                        run_id: slice.run_id.clone(),
                        step_id: step.step_id.clone(),
                    })
                })
                .collect(),
        )?;
        Self::between_preserving_unloaded_steps(before, after, &loaded_manifest)
    }

    /// 高频 step 推进（工具回执等）的增量提交计划：以磁盘已持久化 generation
    /// manifest 为基线，保留全部已持久化 step 引用与成员（未加载历史不重写），
    /// 仅编码 `advanced_steps` 指向的 step、内存中尚未落盘的新 step，以及
    /// state / metadata / generation manifest。
    ///
    /// `has_persisted_member_evidence` 由持久化层提供：当已持久化引用缺失成员
    /// 证据且该 step 仍在内存中时，按当前内容补齐成员并刷新对应引用（旧档缺
    /// 成员补齐）。清单顺序保持磁盘既有顺序，未落盘的新 step 按内存顺序追加。
    pub fn advancing_persisted_steps(
        before: &CanonicalSession,
        after: &CanonicalSession,
        persisted_manifest: SessionGenerationManifest,
        advanced_steps: &[RunStepCursor],
        has_persisted_member_evidence: impl Fn(&str) -> bool,
    ) -> Result<(Vec<SessionMemberBytes>, SessionGenerationManifest), SessionGenerationWireError>
    {
        if before.id != after.id {
            return Err(SessionGenerationWireError::SessionIdentityMismatch {
                before: before.id.clone(),
                after: after.id.clone(),
            });
        }
        if persisted_manifest.session_id() != after.id {
            return Err(SessionGenerationWireError::SessionIdentityMismatch {
                before: after.id.clone(),
                after: persisted_manifest.session_id().to_string(),
            });
        }
        if before.revision != persisted_manifest.revision() {
            return Err(SessionGenerationWireError::StaleSessionGeneration {
                expected_revision: before.revision,
                actual_revision: persisted_manifest.revision(),
            });
        }
        let target_revision = before.revision.checked_add(1).ok_or_else(|| {
            SessionGenerationWireError::InvalidManifest(
                "Session commit expected revision 已溢出".to_string(),
            )
        })?;
        if after.revision != target_revision {
            return Err(SessionGenerationWireError::InvalidManifest(format!(
                "Session commit target revision 必须递增一次: expected={target_revision}, actual={}",
                after.revision
            )));
        }

        let mut updated = Vec::with_capacity(advanced_steps.len());
        let mut appended = Vec::new();
        let reference_index_by_identity = persisted_manifest
            .steps()
            .iter()
            .enumerate()
            .map(|(index, reference)| {
                (
                    (
                        reference.cursor().run_id.as_str(),
                        reference.cursor().step_id.as_str(),
                    ),
                    index,
                )
            })
            .collect::<HashMap<_, _>>();
        let advanced_identities = advanced_steps
            .iter()
            .map(|cursor| (cursor.run_id.as_str(), cursor.step_id.as_str()))
            .collect::<HashSet<_>>();
        let mut seen_after_identities: HashSet<(&str, &str)> = HashSet::new();
        let mut advanced_identities_seen: HashSet<(&str, &str)> = HashSet::new();
        let mut changed_members: Vec<SessionMemberBytes> = Vec::new();
        for slice in after.run_slices.iter() {
            for step in &slice.steps {
                let identity = (slice.run_id.as_str(), step.step_id.as_str());
                if !seen_after_identities.insert(identity) {
                    return Err(SessionGenerationWireError::DuplicateStepIdentity {
                        run_id: slice.run_id.clone(),
                        step_id: step.step_id.clone(),
                    });
                }
                let cursor = RunStepCursor {
                    run_id: slice.run_id.clone(),
                    step_id: step.step_id.clone(),
                };
                let advanced = advanced_identities.contains(&identity);
                if advanced {
                    advanced_identities_seen.insert(identity);
                }
                if let Some(&reference_index) = reference_index_by_identity.get(&identity) {
                    let reference = &persisted_manifest.steps()[reference_index];
                    if advanced || !has_persisted_member_evidence(reference.member_name()) {
                        let member = SessionStepMember::new(cursor, step.clone())?;
                        updated.push((reference_index, step));
                        changed_members.push(SessionMemberBytes::new(
                            reference.member_name().to_string(),
                            SessionGenerationCodec::encode_step(&member)?,
                        ));
                    }
                } else {
                    let member = SessionStepMember::new(cursor, step.clone())?;
                    let reference = SessionStepReference::from_step_member(&member);
                    let member_name = reference.member_name().to_string();
                    changed_members.push(SessionMemberBytes::new(
                        member_name,
                        SessionGenerationCodec::encode_step(&member)?,
                    ));
                    appended.push(reference);
                }
            }
        }
        if advanced_steps.iter().any(|cursor| {
            !advanced_identities_seen.contains(&(cursor.run_id.as_str(), cursor.step_id.as_str()))
        }) {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session commit 待推进 Step 不在目标会话内".to_string(),
            ));
        }

        let before_state = SessionStateMember::from_session(before);
        let mut after_state = SessionStateMember::from_session(after);
        let state_changed = before_state != after_state;
        if state_changed {
            let cleared_present = after_state.cleared_after().is_none_or(|cleared| {
                let identity = (cleared.run_id.as_str(), cleared.step_id.as_str());
                reference_index_by_identity.contains_key(&identity)
                    || seen_after_identities.contains(&identity)
            });
            if !cleared_present {
                after_state.reset_cleared_after();
            }
        }
        let before_metadata = SessionMetadataMember::from_session(before);
        let after_metadata = SessionMetadataMember::from_session(after);
        let metadata_changed = before_metadata != after_metadata;

        let mut merged_manifest = persisted_manifest;
        merged_manifest.revision = after.revision;
        for (position, step) in updated {
            merged_manifest.steps[position].refresh_step_metadata(step);
        }
        merged_manifest.steps.extend(appended);
        changed_members.push(SessionMemberBytes::new(
            SessionGenerationManifest::manifest_member_name(),
            // 现存条目由 decode_manifest 核过身份。新增条目只从唯一游标构造，
            // 刷新元数据不会改变身份，避免重复生成历史文件名。
            SessionGenerationCodec::encode_validated_manifest(&merged_manifest)?,
        ));
        if state_changed {
            changed_members.push(SessionMemberBytes::new(
                SESSION_STATE_MEMBER_NAME,
                SessionGenerationCodec::encode_state(&after_state)?,
            ));
        }
        if metadata_changed {
            changed_members.push(SessionMemberBytes::new(
                SESSION_METADATA_MEMBER_NAME,
                SessionGenerationCodec::encode_metadata(&after_metadata)?,
            ));
        }
        Ok((changed_members, merged_manifest))
    }

    pub fn between(
        before: &CanonicalSession,
        after: &CanonicalSession,
    ) -> Result<Self, SessionGenerationWireError> {
        if before.id != after.id {
            return Err(SessionGenerationWireError::SessionIdentityMismatch {
                before: before.id.clone(),
                after: after.id.clone(),
            });
        }

        let before_steps = collect_steps(before)?;
        let after_steps = collect_steps(after)?;
        let after_manifest = SessionGenerationManifest::new(
            after.id.clone(),
            after.revision,
            after_steps
                .iter()
                .map(|step| step.cursor().clone())
                .collect(),
        )?
        .with_step_metadata(&after_steps)?;
        let before_metadata = SessionMetadataMember::from_session(before);
        let after_metadata = SessionMetadataMember::from_session(after);
        let before_state = SessionStateMember::from_session(before);
        let after_state = SessionStateMember::from_session(after);
        let mut changed_members = vec![SessionMemberBytes::new(
            SessionGenerationManifest::manifest_member_name(),
            SessionGenerationCodec::encode_manifest(&after_manifest)?,
        )];
        let mut reused_members = Vec::new();

        let before_state_bytes = SessionGenerationCodec::encode_state(&before_state)?;
        let after_state_bytes = SessionGenerationCodec::encode_state(&after_state)?;
        if before_state_bytes == after_state_bytes {
            if before.revision != 0 {
                reused_members.push(SESSION_STATE_MEMBER_NAME.to_string());
            }
        } else {
            changed_members.push(SessionMemberBytes::new(
                SESSION_STATE_MEMBER_NAME,
                after_state_bytes,
            ));
        }

        let before_metadata_bytes = SessionGenerationCodec::encode_metadata(&before_metadata)?;
        let after_metadata_bytes = SessionGenerationCodec::encode_metadata(&after_metadata)?;
        if before_metadata_bytes == after_metadata_bytes {
            if before.revision != 0 {
                reused_members.push(SESSION_METADATA_MEMBER_NAME.to_string());
            }
        } else {
            changed_members.push(SessionMemberBytes::new(
                SESSION_METADATA_MEMBER_NAME,
                after_metadata_bytes,
            ));
        }

        let before_by_name = before_steps
            .iter()
            .map(|step| {
                (
                    SessionGenerationManifest::step_member_name(step.cursor()),
                    step,
                )
            })
            .collect::<HashMap<_, _>>();
        for after_step in &after_steps {
            let member_name = SessionGenerationManifest::step_member_name(after_step.cursor());
            if before_by_name
                .get(&member_name)
                .is_some_and(|before_step| step_wire_equal(before_step, after_step))
            {
                reused_members.push(member_name);
            } else {
                changed_members.push(SessionMemberBytes::new(
                    member_name,
                    SessionGenerationCodec::encode_step(after_step)?,
                ));
            }
        }

        let after_names = after_steps
            .iter()
            .map(|step| SessionGenerationManifest::step_member_name(step.cursor()))
            .collect::<HashSet<_>>();
        let mut removed_members = before_steps
            .iter()
            .map(|step| SessionGenerationManifest::step_member_name(step.cursor()))
            .filter(|name| !after_names.contains(name))
            .collect::<Vec<_>>();

        changed_members.sort_by(|left, right| left.name.cmp(&right.name));
        reused_members.sort();
        removed_members.sort();
        Ok(Self {
            changed_members,
            reused_members,
            removed_members,
            reuse_fallbacks: Vec::new(),
            preserves_unloaded_steps: false,
            project_dir: super::project_layout::session_project_dir(after),
            origin: after.metadata.origin,
            subrun_parent_session_id: after.metadata.parent_session_id.clone(),
        })
    }

    /// 本提交的 project 目录段（按 project 分目录布局落盘）。
    /// session workspace 缺失（无 Captured 快照）时为 `None`，写路径退回平铺 key。
    pub fn project_dir(&self) -> Option<&storage::SafePathSegmentData> {
        self.project_dir.as_ref()
    }

    /// Session 来源：`Some(SubRun)` 表示该提交属于 sub run 存档。
    pub fn origin(&self) -> Option<super::SessionOrigin> {
        self.origin
    }

    /// sub run 的父 session id（仅 `origin = SubRun` 时有值）。
    pub fn subrun_parent_session_id(&self) -> Option<&str> {
        self.subrun_parent_session_id.as_deref()
    }

    pub fn changed_members(&self) -> &[SessionMemberBytes] {
        &self.changed_members
    }

    pub fn reused_members(&self) -> &[String] {
        &self.reused_members
    }

    pub fn removed_members(&self) -> &[String] {
        &self.removed_members
    }

    pub fn validate_initial_commit_boundary(
        &self,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<(), SessionGenerationWireError> {
        if expected_revision != 0 {
            return Err(SessionGenerationWireError::StaleSessionGeneration {
                expected_revision,
                actual_revision: 0,
            });
        }
        self.validate_target_manifest(session_id, expected_revision)
    }

    /// 数据集被外部清空后的全量重建计划：以内存完整状态生成
    /// target revision = session.revision 的全量成员（reused 为空）。
    ///
    /// 与 [`Self::initial`] 共享生成逻辑，但配套的
    /// [`Self::validate_rebuild_boundary`] 不要求 `expected_revision == 0`，
    /// 允许内存修订号 N > 0 的长驻进程在空数据集上重建。
    pub fn complete_snapshot(
        session: &CanonicalSession,
    ) -> Result<Self, SessionGenerationWireError> {
        Self::initial(session)
    }

    /// 全量重建提交边界：不要求 `expected_revision == 0`（内存修订号可为任意
    /// N > 0），但仍要求 target manifest 恰好递增一次，维持修订号单调不变量，
    /// 重建后磁盘修订号与内存自然对齐。
    pub fn validate_rebuild_boundary(
        &self,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<(), SessionGenerationWireError> {
        self.validate_target_manifest(session_id, expected_revision)
    }

    pub fn validate_commit_boundary(
        &self,
        session_id: &str,
        expected_revision: u64,
        persisted_manifest: &SessionGenerationManifest,
    ) -> Result<(), SessionGenerationWireError> {
        if persisted_manifest.session_id() != session_id {
            return Err(SessionGenerationWireError::SessionIdentityMismatch {
                before: session_id.to_string(),
                after: persisted_manifest.session_id().to_string(),
            });
        }
        if persisted_manifest.revision() != expected_revision {
            return Err(SessionGenerationWireError::StaleSessionGeneration {
                expected_revision,
                actual_revision: persisted_manifest.revision(),
            });
        }
        self.validate_target_manifest(session_id, expected_revision)
    }

    fn validate_target_manifest(
        &self,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<(), SessionGenerationWireError> {
        let manifest_member = self
            .changed_members
            .iter()
            .find(|member| member.name() == MANIFEST_MEMBER_NAME)
            .ok_or_else(|| {
                SessionGenerationWireError::InvalidManifest(
                    "Session commit plan 缺少 generation manifest".to_string(),
                )
            })?;
        let target_manifest = SessionGenerationCodec::decode_manifest(manifest_member.bytes())?;
        if target_manifest.session_id() != session_id {
            return Err(SessionGenerationWireError::SessionIdentityMismatch {
                before: session_id.to_string(),
                after: target_manifest.session_id().to_string(),
            });
        }
        let target_revision = expected_revision.checked_add(1).ok_or_else(|| {
            SessionGenerationWireError::InvalidManifest(
                "Session commit expected revision 已溢出".to_string(),
            )
        })?;
        if target_manifest.revision() != target_revision {
            return Err(SessionGenerationWireError::InvalidManifest(format!(
                "Session commit target revision 必须递增一次: expected={target_revision}, actual={}",
                target_manifest.revision()
            )));
        }
        Ok(())
    }

    pub fn reconcile_persisted_steps(
        &mut self,
        persisted_manifest: &SessionGenerationManifest,
    ) -> Result<(), SessionGenerationWireError> {
        if !self.preserves_unloaded_steps {
            return Ok(());
        }
        let manifest_member = self
            .changed_members
            .iter_mut()
            .find(|member| member.name() == MANIFEST_MEMBER_NAME)
            .ok_or_else(|| {
                SessionGenerationWireError::InvalidManifest(
                    "Session commit plan 缺少 generation manifest".to_string(),
                )
            })?;
        let target_manifest = SessionGenerationCodec::decode_manifest(manifest_member.bytes())?;
        let target_by_identity = target_manifest
            .steps
            .iter()
            .map(|reference| {
                (
                    (
                        reference.cursor.run_id.as_str(),
                        reference.cursor.step_id.as_str(),
                    ),
                    reference,
                )
            })
            .collect::<HashMap<_, _>>();
        let mut merged_steps = persisted_manifest.steps.clone();
        for reference in &mut merged_steps {
            if let Some(target) = target_by_identity.get(&(
                reference.cursor.run_id.as_str(),
                reference.cursor.step_id.as_str(),
            )) {
                *reference = (*target).clone();
            }
        }
        let persisted_identities = merged_steps
            .iter()
            .map(|reference| {
                (
                    reference.cursor.run_id.clone(),
                    reference.cursor.step_id.clone(),
                )
            })
            .collect::<HashSet<_>>();
        for reference in &target_manifest.steps {
            if !persisted_identities.contains(&(
                reference.cursor.run_id.clone(),
                reference.cursor.step_id.clone(),
            )) {
                merged_steps.push(reference.clone());
            }
        }
        let merged_manifest = SessionGenerationManifest {
            steps: merged_steps,
            ..target_manifest
        };
        manifest_member.bytes = SessionGenerationCodec::encode_manifest(&merged_manifest)?;

        let changed_names = self
            .changed_members
            .iter()
            .map(|member| member.name())
            .collect::<HashSet<_>>();
        let mut reused_names = self.reused_members.iter().cloned().collect::<HashSet<_>>();
        for reference in persisted_manifest.steps() {
            if !changed_names.contains(reference.member_name())
                && reused_names.insert(reference.member_name.clone())
            {
                self.reused_members.push(reference.member_name.clone());
            }
        }
        self.reused_members.sort();
        self.reused_members.dedup();
        Ok(())
    }

    /// 对齐 state 的 `/clear` 边界与本次提交写入的 generation manifest：
    /// 边界不在新 manifest steps 中（compact 裁剪或全量重写后已不可见）时清空，
    /// 保证磁盘 state 与 manifest 永不自相矛盾。返回是否发生了对齐。
    pub fn reconcile_cleared_after_with_manifest(
        &mut self,
    ) -> Result<bool, SessionGenerationWireError> {
        let Some(state_index) = self
            .changed_members
            .iter()
            .position(|member| member.name() == SESSION_STATE_MEMBER_NAME)
        else {
            return Ok(false);
        };
        let mut state =
            SessionGenerationCodec::decode_state(self.changed_members[state_index].bytes())?;
        let Some(cleared_after) = state.cleared_after().cloned() else {
            return Ok(false);
        };
        let Some(manifest_member) = self
            .changed_members
            .iter()
            .find(|member| member.name() == MANIFEST_MEMBER_NAME)
        else {
            return Ok(false);
        };
        let target_manifest = SessionGenerationCodec::decode_manifest(manifest_member.bytes())?;
        if target_manifest
            .steps()
            .iter()
            .any(|reference| reference.cursor() == &cleared_after)
        {
            return Ok(false);
        }
        state.reset_cleared_after();
        self.changed_members[state_index].bytes = SessionGenerationCodec::encode_state(&state)?;
        Ok(true)
    }

    pub fn promote_reuse_fallbacks<F>(&mut self, mut has_evidence: F)
    where
        F: FnMut(&str) -> bool,
    {
        let missing_names = self
            .reused_members
            .iter()
            .filter(|name| !has_evidence(name))
            .cloned()
            .collect::<HashSet<_>>();
        // 仅有可写回正文的成员才能退出复用列表。其余缺失项留给调用方拒绝提交。
        let available = self
            .reuse_fallbacks
            .iter()
            .map(|member| member.name())
            .collect::<HashSet<_>>();
        self.reused_members
            .retain(|name| !missing_names.contains(name) || !available.contains(name.as_str()));
        let changed_names = self
            .changed_members
            .iter()
            .map(|member| member.name().to_string())
            .collect::<HashSet<_>>();
        for fallback in &self.reuse_fallbacks {
            if missing_names.contains(fallback.name()) && !changed_names.contains(fallback.name()) {
                self.changed_members.push(fallback.clone());
            }
        }
        self.changed_members
            .sort_by(|left, right| left.name.cmp(&right.name));
    }

    pub fn reuse_fallbacks(&self) -> &[SessionMemberBytes] {
        &self.reuse_fallbacks
    }

    pub fn preserves_unloaded_steps(&self) -> bool {
        self.preserves_unloaded_steps
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStepMember {
    cursor: RunStepCursor,
    step: CommittedRunStep,
}

impl SessionStepMember {
    pub fn new(
        cursor: RunStepCursor,
        step: CommittedRunStep,
    ) -> Result<Self, SessionGenerationWireError> {
        if cursor.step_id != step.step_id {
            return Err(SessionGenerationWireError::StepIdentityMismatch {
                cursor_step_id: cursor.step_id,
                member_step_id: step.step_id,
            });
        }
        Ok(Self { cursor, step })
    }

    pub fn cursor(&self) -> &RunStepCursor {
        &self.cursor
    }

    pub fn step(&self) -> &CommittedRunStep {
        &self.step
    }

    fn validate(&self) -> Result<(), SessionGenerationWireError> {
        if self.cursor.step_id != self.step.step_id {
            return Err(SessionGenerationWireError::StepIdentityMismatch {
                cursor_step_id: self.cursor.step_id.clone(),
                member_step_id: self.step.step_id.clone(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionGenerationWireError {
    /// 数据集与 legacy blob 两处都没有该会话：语义是「不存在」，
    /// 与「已存在但解码失败」的损坏严格区分，供上层映射为 `NotFound`。
    #[error("Session 不存在")]
    NotFound,
    #[error("Session generation schema version {version} is newer than supported")]
    UnsupportedFutureVersion {
        version: u32,
        original_bytes: Vec<u8>,
    },
    #[error("Session generation manifest 包含重复 Step identity: {run_id}/{step_id}")]
    DuplicateStepIdentity { run_id: String, step_id: String },
    #[error(
        "Session step member identity 不一致: cursor={cursor_step_id}, member={member_step_id}"
    )]
    StepIdentityMismatch {
        cursor_step_id: String,
        member_step_id: String,
    },
    #[error("Session identity 不一致: before={before}, after={after}")]
    SessionIdentityMismatch { before: String, after: String },
    #[error("Session 数据集修订号已变更: expected={expected_revision}, actual={actual_revision}")]
    StaleSessionGeneration {
        expected_revision: u64,
        actual_revision: u64,
    },
    #[error("Session generation 已变更: expected={expected_revision}, actual={actual_revision}")]
    StaleDisplayHistory {
        expected_revision: u64,
        actual_revision: u64,
    },
    #[error("{0}")]
    Unavailable(String),
    #[error("Session generation manifest 无效: {0}")]
    InvalidManifest(String),
    #[error("Session generation JSON 解码失败: {0}")]
    InvalidJson(String),
    #[error("Session generation JSON 编码失败: {0}")]
    Encode(String),
}

pub(crate) struct SessionGenerationCodec;

impl SessionGenerationCodec {
    pub fn encode_manifest(
        manifest: &SessionGenerationManifest,
    ) -> Result<Vec<u8>, SessionGenerationWireError> {
        manifest.validate()?;
        Self::encode_validated_manifest(manifest)
    }

    fn encode_validated_manifest(
        manifest: &SessionGenerationManifest,
    ) -> Result<Vec<u8>, SessionGenerationWireError> {
        #[cfg(test)]
        wire_encoding_observation::record_manifest();
        serde_json::to_vec(manifest)
            .map_err(|error| SessionGenerationWireError::Encode(error.to_string()))
    }

    pub fn decode_manifest(
        bytes: &[u8],
    ) -> Result<SessionGenerationManifest, SessionGenerationWireError> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| SessionGenerationWireError::InvalidJson(error.to_string()))?;
        if let Some(version) = value
            .get("generation_schema_version")
            .and_then(Value::as_u64)
        {
            if version > u64::from(CURRENT_SESSION_GENERATION_SCHEMA_VERSION) {
                return Err(SessionGenerationWireError::UnsupportedFutureVersion {
                    version: version as u32,
                    original_bytes: bytes.to_vec(),
                });
            }
            if version != u64::from(CURRENT_SESSION_GENERATION_SCHEMA_VERSION) {
                return Err(SessionGenerationWireError::InvalidManifest(format!(
                    "不支持历史 generation schema version {version}"
                )));
            }
        }
        let manifest: SessionGenerationManifest = serde_json::from_value(value)
            .map_err(|error| SessionGenerationWireError::InvalidJson(error.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn encode_metadata(
        metadata: &SessionMetadataMember,
    ) -> Result<Vec<u8>, SessionGenerationWireError> {
        serde_json::to_vec(metadata)
            .map_err(|error| SessionGenerationWireError::Encode(error.to_string()))
    }

    pub fn decode_metadata(
        bytes: &[u8],
    ) -> Result<SessionMetadataMember, SessionGenerationWireError> {
        serde_json::from_slice(bytes)
            .map_err(|error| SessionGenerationWireError::InvalidJson(error.to_string()))
    }

    pub fn encode_state(state: &SessionStateMember) -> Result<Vec<u8>, SessionGenerationWireError> {
        serde_json::to_vec_pretty(state)
            .map_err(|error| SessionGenerationWireError::Encode(error.to_string()))
    }

    pub fn decode_state(bytes: &[u8]) -> Result<SessionStateMember, SessionGenerationWireError> {
        serde_json::from_slice(bytes)
            .map_err(|error| SessionGenerationWireError::InvalidJson(error.to_string()))
    }

    pub fn encode_step(member: &SessionStepMember) -> Result<Vec<u8>, SessionGenerationWireError> {
        #[cfg(test)]
        wire_encoding_observation::record_step();
        member.validate()?;
        serde_json::to_vec(member)
            .map_err(|error| SessionGenerationWireError::Encode(error.to_string()))
    }

    pub fn decode_step(bytes: &[u8]) -> Result<SessionStepMember, SessionGenerationWireError> {
        let member: SessionStepMember = serde_json::from_slice(bytes)
            .map_err(|error| SessionGenerationWireError::InvalidJson(error.to_string()))?;
        member.validate()?;
        Ok(member)
    }
}

fn collect_steps(
    session: &CanonicalSession,
) -> Result<Vec<SessionStepMember>, SessionGenerationWireError> {
    session
        .run_slices
        .iter()
        .flat_map(|slice| {
            slice.steps.iter().cloned().map(|step| {
                SessionStepMember::new(
                    RunStepCursor {
                        run_id: slice.run_id.clone(),
                        step_id: step.step_id.clone(),
                    },
                    step,
                )
            })
        })
        .collect()
}

fn step_wire_equal(left: &SessionStepMember, right: &SessionStepMember) -> bool {
    left.cursor == right.cursor
        && serde_json::to_vec(&left.step).ok() == serde_json::to_vec(&right.step).ok()
}

fn encode_identity_component(identity: &str) -> String {
    let mut encoded = String::with_capacity(identity.len() * 2);
    for byte in identity.as_bytes() {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

#[cfg(test)]
mod wire_encoding_observation {
    use std::cell::Cell;

    thread_local! {
        static ENCODED_STEPS: Cell<usize> = const { Cell::new(0) };
        static ENCODED_MANIFESTS: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn record_step() {
        ENCODED_STEPS.with(|calls| calls.set(calls.get() + 1));
    }

    pub(crate) fn record_manifest() {
        ENCODED_MANIFESTS.with(|calls| calls.set(calls.get() + 1));
    }

    pub(crate) fn reset() {
        ENCODED_STEPS.with(|calls| calls.set(0));
        ENCODED_MANIFESTS.with(|calls| calls.set(0));
    }

    pub(crate) fn encoded_steps() -> usize {
        ENCODED_STEPS.with(Cell::get)
    }

    pub(crate) fn encoded_manifests() -> usize {
        ENCODED_MANIFESTS.with(Cell::get)
    }
}

#[cfg(test)]
pub(crate) fn reset_wire_encoding_observation() {
    wire_encoding_observation::reset();
}

#[cfg(test)]
pub(crate) fn observed_encoded_steps() -> usize {
    wire_encoding_observation::encoded_steps()
}

#[cfg(test)]
pub(crate) fn observed_encoded_manifests() -> usize {
    wire_encoding_observation::encoded_manifests()
}

#[cfg(test)]
#[path = "generation_tests.rs"]
mod tests;
