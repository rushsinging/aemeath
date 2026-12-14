use share::ids::SessionId;
use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::domain::session::{AcceptedInputRecord, FinalizedOutcomeRecord, SessionHistory};
use crate::domain::{
    AcceptedInputAppendData, AcceptedInputError, CompactOutcome, CompactRequestData,
    CompactSkipReason, ContextAppendData, ContextAppendError, ContextMessage, ContextPortError,
    SessionAppendReceiptData, SessionRevision, ToolCallReceiptData, ToolReceiptMutationData,
    ToolReceiptMutationError, ToolReceiptMutationReceiptData,
};
use crate::ports::{SessionItem, SessionRepository};

#[derive(Default)]
struct SessionState {
    revision: u64,
    messages: Vec<ContextMessage>,
    history: SessionHistory,
    active_summary: Option<String>,
    accepted_steps: HashMap<(String, String), AcceptedInputRecord>,
    committed_steps: HashMap<(String, String), FinalizedOutcomeRecord>,
    tool_receipts: HashMap<String, ToolCallReceiptData>,
    skill_load_records: HashMap<(tools::published::skill::SkillLoadScope, String), String>,
}

/// #870 的确定性内存 backing；durable Envelope/AtomicBlob 由 #869/#880 替换。
#[derive(Default)]
pub(crate) struct InMemorySessionRepository {
    sessions: Mutex<HashMap<String, SessionState>>,
}

impl InMemorySessionRepository {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn seed(
        &self,
        session_id: &SessionId,
        revision: SessionRevision,
        messages: Vec<ContextMessage>,
        active_summary: Option<String>,
    ) {
        self.sessions
            .lock()
            .expect("session mutex poisoned")
            .insert(
                session_id.as_str().to_string(),
                SessionState {
                    revision: revision.get(),
                    messages,
                    history: SessionHistory::default(),
                    active_summary,
                    accepted_steps: HashMap::new(),
                    committed_steps: HashMap::new(),
                    tool_receipts: HashMap::new(),
                    skill_load_records: HashMap::new(),
                },
            );
    }

    fn receipt(
        append: &ContextAppendData,
        committed_revision: SessionRevision,
    ) -> Result<SessionAppendReceiptData, ContextAppendError> {
        Ok(SessionAppendReceiptData {
            run_id: append.run_id.clone(),
            step_id: append.step_id.clone(),
            committed_revision,
        })
    }

    fn accepted_receipt(
        append: &AcceptedInputAppendData,
        committed_revision: SessionRevision,
    ) -> Result<SessionAppendReceiptData, AcceptedInputError> {
        Ok(SessionAppendReceiptData {
            run_id: append.run_id.clone(),
            step_id: append.step_id.clone(),
            committed_revision,
        })
    }
}

#[async_trait]
impl SessionRepository for InMemorySessionRepository {
    async fn snapshot(&self, session_id: &SessionId) -> Result<SessionItem, String> {
        let sessions = self.sessions.lock().map_err(|error| error.to_string())?;
        let state = sessions
            .get(session_id.as_str())
            .ok_or_else(|| format!("Session 不存在：{session_id}"))?;
        Ok(SessionItem {
            revision: SessionRevision::new(state.revision),
            messages: state.messages.clone().into(),
            structured_history: Some(state.history.clone()),
            active_summary: state.active_summary.clone(),
            active_summary_step_ids: Vec::new(),
        })
    }

    async fn current_revision(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionRevision>, String> {
        let sessions = self.sessions.lock().map_err(|error| error.to_string())?;
        Ok(sessions
            .get(session_id.as_str())
            .map(|state| SessionRevision::new(state.revision)))
    }

    async fn append_accepted_input(
        &self,
        append: &AcceptedInputAppendData,
    ) -> Result<SessionAppendReceiptData, AcceptedInputError> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|error| AcceptedInputError::Storage(error.to_string()))?;
        let state = sessions
            .get_mut(append.session_id.as_str())
            .ok_or_else(|| AcceptedInputError::SessionNotFound(append.session_id.clone()))?;
        let key = (
            append.run_id.to_string(),
            append.step_id.as_str().to_string(),
        );
        if let Some(input) = state.accepted_steps.get(&key) {
            if input.fingerprint == append.fingerprint()?.as_str() {
                return Self::accepted_receipt(
                    append,
                    SessionRevision::new(input.committed_revision),
                );
            }
            return Err(AcceptedInputError::ContentConflict {
                run_id: append.run_id.clone(),
                step_id: append.step_id.clone(),
            });
        }
        let accepted_input = AcceptedInputRecord::new(
            append.messages.clone(),
            append.fingerprint()?.as_str(),
            state.revision + 1,
        );
        state.messages.extend(append.messages.clone());
        state.history = state.history.append_accepted_input(
            append.run_id.as_ref(),
            append.step_id.as_str(),
            accepted_input.clone(),
        );
        state.revision += 1;
        let committed_revision = SessionRevision::new(state.revision);
        state.accepted_steps.insert(key, accepted_input);
        Self::accepted_receipt(append, committed_revision)
    }

    async fn advance_tool_receipt(
        &self,
        mutation: ToolReceiptMutationData,
    ) -> Result<ToolReceiptMutationReceiptData, ToolReceiptMutationError> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|error| ToolReceiptMutationError::Storage(error.to_string()))?;
        let state = sessions
            .get_mut(mutation.identity.session_id.as_str())
            .ok_or_else(|| {
                ToolReceiptMutationError::SessionNotFound(mutation.identity.session_id.clone())
            })?;
        let key = mutation.identity.runtime_call_id.clone();
        let advanced = if let Some(receipt) = state.tool_receipts.get(&key) {
            receipt.clone().advance(mutation.clone())?
        } else {
            let preview = mutation.input_preview.clone().unwrap_or_default();
            let receipt = ToolCallReceiptData::pending(mutation.identity.clone(), preview);
            if mutation.next == crate::domain::ToolCallState::Pending {
                ToolReceiptMutationReceiptData {
                    receipt,
                    changed: true,
                }
            } else {
                receipt.advance(mutation.clone())?
            }
        };
        if advanced.changed {
            state.revision += 1;
            state.history = state
                .history
                .advance_tool_receipt(mutation)
                .map_err(|error| ToolReceiptMutationError::Storage(error.to_string()))?
                .0;
            state.tool_receipts.insert(key, advanced.receipt.clone());
        }
        Ok(advanced)
    }

    async fn step_receipts(
        &self,
        session_id: &SessionId,
        run_id: &sdk::RunId,
        step_id: &sdk::RunStepId,
    ) -> Result<Vec<crate::domain::RunStepReceiptData>, ToolReceiptMutationError> {
        let sessions = self
            .sessions
            .lock()
            .map_err(|error| ToolReceiptMutationError::Storage(error.to_string()))?;
        let state = sessions
            .get(session_id.as_str())
            .ok_or_else(|| ToolReceiptMutationError::SessionNotFound(session_id.clone()))?;
        let mut receipts = state
            .tool_receipts
            .values()
            .filter(|receipt| {
                receipt.identity.run_id == *run_id && receipt.identity.step_id == *step_id
            })
            .filter_map(ToolCallReceiptData::to_step_receipt)
            .collect::<Vec<_>>();
        receipts.sort_by_key(|r| r.index);
        Ok(receipts)
    }

    async fn compare_and_record_skill_load(
        &self,
        mutation: tools::published::skill::SkillLoadMutation,
    ) -> Result<
        tools::published::skill::SkillLoadDecision,
        tools::published::skill::SkillLoadStateError,
    > {
        let mut sessions = self.sessions.lock().map_err(|error| {
            tools::published::skill::SkillLoadStateError::Storage(error.to_string())
        })?;
        let state = sessions.get_mut(mutation.session_id()).ok_or_else(|| {
            tools::published::skill::SkillLoadStateError::SessionNotFound(
                mutation.session_id().to_string(),
            )
        })?;
        let key = (mutation.scope().clone(), mutation.skill_name().to_string());
        match state.skill_load_records.get_mut(&key) {
            Some(revision) if revision == mutation.revision() => {
                Ok(tools::published::skill::SkillLoadDecision::AlreadyLoaded)
            }
            Some(revision) => {
                *revision = mutation.revision().to_string();
                state.revision += 1;
                Ok(tools::published::skill::SkillLoadDecision::Updated)
            }
            None => {
                state
                    .skill_load_records
                    .insert(key, mutation.revision().to_string());
                state.revision += 1;
                Ok(tools::published::skill::SkillLoadDecision::Fresh)
            }
        }
    }

    async fn append_finalized(
        &self,
        append: &ContextAppendData,
    ) -> Result<SessionAppendReceiptData, ContextAppendError> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|error| ContextAppendError::Storage(error.to_string()))?;
        let state = sessions
            .get_mut(append.session_id.as_str())
            .ok_or_else(|| ContextAppendError::SessionNotFound(append.session_id.clone()))?;
        let key = (
            append.run_id.to_string(),
            append.step_id.as_str().to_string(),
        );
        if let Some(outcome) = state.committed_steps.get(&key) {
            if outcome.fingerprint == append.fingerprint()?.as_str() {
                return Self::receipt(append, SessionRevision::new(outcome.committed_revision));
            }
            return Err(ContextAppendError::ContentConflict {
                run_id: append.run_id.clone(),
                step_id: append.step_id.clone(),
            });
        }
        let actual = SessionRevision::new(state.revision);
        if actual != append.expected_revision {
            let receipt_only_advances = state.accepted_steps.contains_key(&key)
                || state.tool_receipts.values().any(|receipt| {
                    receipt.identity.run_id == append.run_id
                        && receipt.identity.step_id == append.step_id
                });
            if !receipt_only_advances {
                return Err(ContextAppendError::RevisionConflict {
                    expected: append.expected_revision,
                    actual,
                });
            }
        }
        state.messages.extend(append.messages.clone());
        state.revision += 1;
        let committed_revision = SessionRevision::new(state.revision);
        let fingerprint = append.fingerprint()?;
        let outcome = FinalizedOutcomeRecord {
            finalize_cause: append.finalize_cause,
            duration_ms: append.duration_ms,
            messages: append.messages.clone().into(),
            receipts: append.receipts.clone(),
            api_input_tokens: append.api_input_tokens,
            trace_tools_available: append.trace_tools_available,
            committed_revision: committed_revision.get(),
            fingerprint: fingerprint.as_str().to_string(),
        };
        state.history = state.history.append_finalized_outcome(
            append.run_id.as_ref(),
            append.step_id.as_str(),
            outcome.clone(),
        );
        state.committed_steps.insert(key, outcome);
        Self::receipt(append, committed_revision)
    }

    async fn commit_compaction(
        &self,
        _request: &CompactRequestData,
    ) -> Result<CompactOutcome, ContextPortError> {
        Ok(CompactOutcome::Skipped(CompactSkipReason::ResumeProtection))
    }

    async fn clear(&self, session_id: &SessionId) -> Result<(), ContextPortError> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|error| ContextPortError::SessionRepository(error.to_string()))?;
        let state = sessions
            .get_mut(session_id.as_str())
            .ok_or_else(|| ContextPortError::SessionNotFound(session_id.clone()))?;
        state.messages.clear();
        state.history = state.history.cleared();
        state.active_summary = None;
        state.accepted_steps.clear();
        state.committed_steps.clear();
        state.tool_receipts.clear();
        state.skill_load_records.clear();
        state.revision += 1;
        Ok(())
    }
}
