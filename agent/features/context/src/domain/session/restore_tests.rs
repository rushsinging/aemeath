use super::*;
use crate::domain::session::{
    AcceptedInputRecord, ActiveCompactMarker, CanonicalSession, CommittedRunSlice,
    CommittedRunStep, RunStepCursor, SessionSnapshotState,
};
use share::message::{ContentBlock, Message, Role};
use std::path::Path;

fn unfinished_tool_session(state: crate::domain::ToolCallState) -> CanonicalSession {
    unfinished_tool_session_with_outcome(state, true, "sleep 180")
}

fn unfinished_tool_session_with_outcome(
    state: crate::domain::ToolCallState,
    has_outcome: bool,
    input_preview: &str,
) -> CanonicalSession {
    let identity = crate::domain::ToolCallIdentityData {
        session_id: crate::domain::SessionId::new("session"),
        run_id: sdk::RunId::new("run-1"),
        step_id: sdk::RunStepId::new("step-1"),
        runtime_call_id: "runtime-call-1".to_string(),
        provider_call_id: Some("provider-call-1".to_string()),
        tool_name: "Bash".to_string(),
        call_index: 0,
        agent: false,
    };
    let mut receipt = crate::domain::ToolCallReceiptData::pending(identity.clone(), input_preview);
    if state == crate::domain::ToolCallState::Running {
        receipt = receipt
            .advance(crate::domain::ToolReceiptMutationData::running(
                identity.clone(),
            ))
            .unwrap()
            .receipt;
    }
    if state == crate::domain::ToolCallState::Backgrounded {
        receipt = receipt
            .advance(crate::domain::ToolReceiptMutationData::running(
                identity.clone(),
            ))
            .unwrap()
            .receipt
            .advance(crate::domain::ToolReceiptMutationData::backgrounded(
                identity,
            ))
            .unwrap()
            .receipt;
    }
    CanonicalSession {
        id: "session".to_string(),
        chats: vec![],
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        metadata: Default::default(),
        tasks: SessionSnapshotState::Missing,
        workspace: SessionSnapshotState::Missing,
        revision: 0,
        compact: None,
        cleared_after: None,
        run_slices: vec![CommittedRunSlice::new(
            "run-1",
            vec![CommittedRunStep {
                step_id: "step-1".to_string(),
                accepted_input: None,
                outcome: has_outcome.then(|| crate::domain::session::FinalizedOutcomeRecord {
                    finalize_cause: crate::domain::FinalizeCause::UserCancelledStep,
                    duration_ms: Some(7_325_000),
                    messages: vec![Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::ToolUse {
                            id: "provider-call-1".to_string(),
                            name: "Bash".to_string(),
                            input: serde_json::json!({"command": "sleep 180"}),
                        }],
                        metadata: None,
                    }]
                    .into(),
                    receipts: Vec::new(),
                    api_input_tokens: None,
                    fingerprint: "fp".to_string(),
                    committed_revision: 1,
                }),
                tool_receipts: vec![receipt],
            }],
        )]
        .into(),
        committed_steps: Default::default(),
        skill_load_records: Vec::new(),
        task_progress: Default::default(),
        task_only_revisions: None,
    }
}

#[test]
fn agent_history_uses_the_persisted_child_and_rejects_ambiguous_links() {
    let mut identity = unfinished_tool_session(ToolCallState::Pending)
        .run_slices
        .slices()[0]
        .steps[0]
        .tool_receipts[0]
        .identity
        .clone();
    identity.agent = true;
    identity.tool_name = "Agent".into();
    let pending = ToolCallReceiptData::pending(identity.clone(), "{}");
    let child = pending.sub_session_id.as_ref().unwrap().to_string();
    let running = pending
        .advance(crate::domain::ToolReceiptMutationData::running(identity))
        .unwrap()
        .receipt;
    let agent = Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: "provider-call-1".into(),
            name: "Agent".into(),
            input: serde_json::json!({}),
        }],
        metadata: None,
    };
    let mut step = CommittedRunStep::compatibility_outcome_only("step-1", vec![agent.clone()]);
    step.tool_receipts.push(running.clone());
    let mut duplicate =
        CommittedRunStep::compatibility_outcome_only("step-1", vec![agent.clone(), agent]);
    duplicate.tool_receipts.push(running.clone());
    assert!(duplicate.agent_sub_sessions().is_empty());
    let bytes = serde_json::to_vec(&step).unwrap();
    let mut restored: CommittedRunStep = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(restored.agent_sub_sessions()["provider-call-1"], child);
    restored.tool_receipts.push(running.clone());
    assert!(restored.agent_sub_sessions().is_empty());
    let mut old = serde_json::to_value(running).unwrap();
    old.as_object_mut().unwrap().remove("sub_session_id");
    restored.tool_receipts = vec![serde_json::from_value(old).unwrap()];
    assert!(restored.agent_sub_sessions().is_empty());
}

fn two_step_session() -> CanonicalSession {
    CanonicalSession {
        id: "session".to_string(),
        chats: vec![],
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        metadata: Default::default(),
        tasks: SessionSnapshotState::Missing,
        workspace: SessionSnapshotState::Missing,
        revision: 0,
        compact: None,
        cleared_after: None,
        run_slices: vec![CommittedRunSlice::new(
            "run-1",
            vec![
                CommittedRunStep::accepted_only(
                    "step-1",
                    AcceptedInputRecord::new(vec![Message::user("first")], "fp-1", 0),
                ),
                CommittedRunStep::accepted_only(
                    "step-2",
                    AcceptedInputRecord::new(vec![Message::user("second")], "fp-2", 0),
                ),
            ],
        )]
        .into(),
        committed_steps: Default::default(),
        skill_load_records: Vec::new(),
        task_progress: Default::default(),
        task_only_revisions: None,
    }
}

#[test]
fn restore_preserves_run_step_boundaries_for_display_projection() {
    let restore = SessionRestore::from_canonical(&two_step_session());

    assert_eq!(restore.display_steps.len(), 2);
    assert_eq!(restore.display_steps[0].run_id, "run-1");
    assert_eq!(restore.display_steps[0].step_id, "step-1");
    assert_eq!(
        restore.display_steps[0]
            .messages()
            .next()
            .expect("first message")
            .text_content(),
        "first"
    );
    assert_eq!(restore.display_steps[1].run_id, "run-1");
    assert_eq!(restore.display_steps[1].step_id, "step-2");
    assert_eq!(
        restore.display_steps[1]
            .messages()
            .next()
            .expect("second message")
            .text_content(),
        "second"
    );
}

#[test]
fn restore_projects_unfinished_tool_receipts_as_unconfirmed_results() {
    for state in [
        crate::domain::ToolCallState::Pending,
        crate::domain::ToolCallState::Running,
    ] {
        let restore = SessionRestore::from_canonical(&unfinished_tool_session(state));

        assert_eq!(restore.trimmed, 0);
        assert_eq!(restore.display_steps.len(), 1);
        assert_eq!(
            restore.display_steps[0].finalize_cause,
            Some(crate::domain::FinalizeCause::UserCancelledStep)
        );
        assert_eq!(restore.display_steps[0].duration_ms, Some(7_325_000));
        assert_eq!(restore.display_steps[0].messages().count(), 2);
        let result = restore.display_steps[0]
            .messages()
            .nth(1)
            .expect("tool result");
        assert_eq!(result.role, Role::User);
        let [ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        }] = result.content.as_slice()
        else {
            panic!("未完成 receipt 应恢复为 provider-safe tool_result");
        };
        assert_eq!(tool_use_id, "provider-call-1");
        assert!(*is_error);
        assert!(content.to_string().contains("CancellationUnconfirmed"));
    }
}

#[test]
fn restore_reconstructs_receipt_only_unfinished_tool_as_terminated_message_pair() {
    for state in [
        crate::domain::ToolCallState::Pending,
        crate::domain::ToolCallState::Running,
    ] {
        let session = unfinished_tool_session_with_outcome(
            state,
            false,
            r#"{"command":"sleep 180","timeout":120000}"#,
        );
        let restore = SessionRestore::from_canonical(&session);

        assert_eq!(restore.trimmed, 0);
        assert_eq!(restore.display_steps.len(), 1);
        let step = &restore.display_steps[0];
        assert_eq!(
            step.finalize_cause,
            Some(crate::domain::FinalizeCause::RunTerminated)
        );
        assert_eq!(step.messages().count(), 2);
        let messages = step.messages().collect::<Vec<_>>();
        let [ContentBlock::ToolUse { id, name, input }] = messages[0].content.as_slice() else {
            panic!("receipt-only Step 应重建最小 ToolUse");
        };
        assert_eq!(messages[0].role, Role::Assistant);
        assert_eq!(id, "provider-call-1");
        assert_eq!(name, "Bash");
        assert_eq!(input["command"], "sleep 180");
        let [ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        }] = messages[1].content.as_slice()
        else {
            panic!("receipt-only Step 应补充 CancellationUnconfirmed ToolResult");
        };
        assert_eq!(messages[1].role, Role::User);
        assert_eq!(tool_use_id, "provider-call-1");
        assert!(*is_error);
        assert!(content.to_string().contains("CancellationUnconfirmed"));
    }
}

#[test]
fn restore_uses_safe_empty_input_when_receipt_preview_is_invalid() {
    let session = unfinished_tool_session_with_outcome(
        crate::domain::ToolCallState::Running,
        false,
        "{truncated",
    );

    let first = SessionRestore::from_canonical(&session);
    let second = SessionRestore::from_canonical(&session);

    assert_eq!(first.display_steps.len(), 1);
    assert_eq!(second.display_steps.len(), 1);
    let messages = first.display_steps[0].messages().collect::<Vec<_>>();
    let [ContentBlock::ToolUse { input, .. }] = messages[0].content.as_slice() else {
        panic!("无效 input preview 仍应重建 ToolUse");
    };
    assert_eq!(input, &serde_json::json!({}));
    assert_eq!(
        serde_json::to_value(messages).unwrap(),
        serde_json::to_value(second.display_steps[0].messages().collect::<Vec<_>>()).unwrap()
    );
}

#[test]
fn real_terminated_session_restores_every_unfinished_bash_receipt() {
    let path = Path::new(env!("HOME")).join(".agents/session/019fa7d0-d769-7ad9-b7a2-fbec2113d147");
    if !path.exists() {
        return;
    }
    let bytes = std::fs::read(&path).expect("读取真实回归 Session");
    let decoded = crate::adapters::decode_session(&bytes).expect("解码真实回归 Session");
    let unfinished = decoded
        .session
        .run_slices
        .iter()
        .flat_map(|slice| slice.steps.iter())
        .flat_map(|step| step.tool_receipts.iter())
        .filter(|receipt| receipt.identity.tool_name == "Bash")
        .filter(|receipt| {
            matches!(
                receipt.state,
                crate::domain::ToolCallState::Pending | crate::domain::ToolCallState::Running
            )
        })
        .map(|receipt| provider_call_id(receipt).to_string())
        .collect::<Vec<_>>();
    assert!(
        !unfinished.is_empty(),
        "真实回归 Session 应包含未完成 Bash receipt"
    );

    let restore = SessionRestore::from_canonical(&decoded.session);

    for call_id in unfinished {
        let step = restore
            .display_steps
            .iter()
            .find(|step| {
                step.messages()
                    .any(|message| message.tool_use_ids().contains(&call_id.as_str()))
            })
            .expect("每个未完成 Bash receipt 都应出现在恢复投影");
        assert!(step.messages().any(|message| {
            message
                .tool_result_ids()
                .into_iter()
                .any(|id| id == call_id)
        }));
        assert!(step.finalize_cause.is_some());
    }
}

#[test]
fn restore_reuses_canonical_message_backing_for_clean_steps() {
    let session = two_step_session();
    let canonical_first = session.run_slices[0].steps[0]
        .accepted_input
        .as_ref()
        .expect("first accepted input")
        .messages
        .as_arc();
    let canonical_second = session.run_slices[0].steps[1]
        .accepted_input
        .as_ref()
        .expect("second accepted input")
        .messages
        .as_arc();

    let restore = SessionRestore::from_canonical(&session);

    assert_eq!(restore.display_steps.len(), 2);
    assert_eq!(restore.display_steps[0].message_segments.len(), 1);
    assert_eq!(restore.display_steps[1].message_segments.len(), 1);
    assert!(std::sync::Arc::ptr_eq(
        &canonical_first,
        &restore.display_steps[0].message_segments[0]
    ));
    assert!(std::sync::Arc::ptr_eq(
        &canonical_second,
        &restore.display_steps[1].message_segments[0]
    ));
}

#[test]
fn restore_allocates_repaired_backing_only_for_unfinished_step() {
    let session = unfinished_tool_session(crate::domain::ToolCallState::Running);
    let canonical = session.run_slices[0].steps[0]
        .outcome
        .as_ref()
        .expect("outcome")
        .messages
        .as_arc();

    let restore = SessionRestore::from_canonical(&session);

    assert_eq!(restore.display_steps.len(), 1);
    assert_eq!(restore.display_steps[0].message_segments.len(), 1);
    assert!(!std::sync::Arc::ptr_eq(
        &canonical,
        &restore.display_steps[0].message_segments[0]
    ));
    assert_eq!(restore.display_steps[0].messages().count(), 2);
}

#[test]
fn restore_reads_only_steps_from_active_marker() {
    let session = CanonicalSession {
        id: "session".to_string(),
        chats: vec![],
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        metadata: Default::default(),
        tasks: SessionSnapshotState::Missing,
        workspace: SessionSnapshotState::Missing,
        revision: 0,
        compact: Some(ActiveCompactMarker {
            summary: "summary".to_string(),
            start_at: Some(RunStepCursor {
                run_id: "run-2".to_string(),
                step_id: "step-2".to_string(),
            }),
            source_revision: 0,
        }),
        cleared_after: None,
        run_slices: vec![
            CommittedRunSlice::new(
                "run-1",
                vec![CommittedRunStep::accepted_only(
                    "step-1",
                    AcceptedInputRecord::new(vec![Message::user("hidden")], "fp-1", 0),
                )],
            ),
            CommittedRunSlice::new(
                "run-2",
                vec![CommittedRunStep::accepted_only(
                    "step-2",
                    AcceptedInputRecord::new(vec![Message::user("visible")], "fp-2", 0),
                )],
            ),
        ]
        .into(),
        committed_steps: Default::default(),
        skill_load_records: Vec::new(),
        task_progress: Default::default(),
        task_only_revisions: None,
    };

    let restore = SessionRestore::from_canonical(&session);

    assert_eq!(restore.active_messages.len(), 1);
    assert_eq!(restore.active_messages[0].text_content(), "visible");
    assert!(restore.compacted, "restore 必须暴露已持久化的 compact 事实");
    assert_eq!(restore.display_steps.len(), 2);
    assert_eq!(restore.display_steps[0].run_id, "run-1");
    assert_eq!(restore.display_steps[0].step_id, "step-1");
    assert_eq!(
        restore.display_steps[0]
            .messages()
            .next()
            .expect("first message")
            .text_content(),
        "hidden"
    );
    assert_eq!(restore.display_steps[1].run_id, "run-2");
    assert_eq!(restore.display_steps[1].step_id, "step-2");
    assert_eq!(
        restore.display_steps[1]
            .messages()
            .next()
            .expect("second message")
            .text_content(),
        "visible"
    );
}

#[test]
fn restore_projects_backgrounded_receipt_as_invalidated_not_unconfirmed() {
    // #252：Backgrounded receipt（已转后台）在 resume 时必然失效——
    // 后台执行体随原进程退出消亡，语义是「后台进程失效」而非「取消不确定」。
    let restore = SessionRestore::from_canonical(&unfinished_tool_session(
        crate::domain::ToolCallState::Backgrounded,
    ));

    let result = restore.display_steps[0]
        .messages()
        .nth(1)
        .expect("tool result");
    let [ContentBlock::ToolResult {
        content, is_error, ..
    }] = result.content.as_slice()
    else {
        panic!("Backgrounded receipt 应恢复为失效投影 tool_result");
    };
    assert!(*is_error);
    let content_text = content.to_string();
    assert!(
        content_text.contains("BackgroundProcessInvalidated"),
        "outcome 语义应为后台进程失效：{content_text}"
    );
    assert!(
        !content_text.contains("CancellationUnconfirmed"),
        "Backgrounded 不是取消不确定：{content_text}"
    );
    assert!(content_text.contains("background process was lost with the session process"));
}
