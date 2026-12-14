use crate::decode_session;
use crate::domain::session::SessionSnapshotState;
use crate::domain::session::{CommittedStep, CommittedStepMessages};
use crate::{
    AcceptedInputRecord, CanonicalSession, CommittedRunSlice, CommittedRunStep,
    FinalizedOutcomeRecord, SessionCodec, SessionCodecError, CURRENT_SESSION_SCHEMA_VERSION,
};
use crate::{FinalizeCause, RunStepReceiptData, ToolOutcomeKindData};
use serde_json::json;
use share::message::{ContentBlock, Message, Role};
use share::session_types::{
    PersistedWorkspaceContext, ProjectIdentityData, WorkspaceId, WorktreeKind,
};

use tools::published::skill::{SkillLoadDecision, SkillLoadScope};

#[test]
fn current_envelope_round_trips_skill_load_records() {
    let mut session = CanonicalSession::fixture("skill-state");
    assert_eq!(
        session.compare_and_record_skill(&SkillLoadScope::main(), "review", "r1"),
        SkillLoadDecision::Fresh
    );

    let decoded = decode_session(&SessionCodec::encode(&session).unwrap()).unwrap();

    assert_eq!(
        decoded.session.skill_load_records,
        session.skill_load_records
    );
}

#[test]
fn v5_session_upgrades_with_empty_skill_load_records() {
    let mut value: serde_json::Value = serde_json::from_slice(
        &SessionCodec::encode(&CanonicalSession::fixture("v5-upgrade")).unwrap(),
    )
    .unwrap();
    value["schema_version"] = json!(5);
    value.as_object_mut().unwrap().remove("skill_load_records");

    let decoded = decode_session(&serde_json::to_vec(&value).unwrap()).unwrap();

    assert!(decoded.upgraded_from_legacy);
    assert!(decoded.session.skill_load_records.is_empty());
}

#[test]
fn committed_step_messages_clone_shares_the_same_backing() {
    let messages = CommittedStepMessages::from(vec![Message::user("shared")]);
    let cloned = messages.clone();

    assert!(std::ptr::eq(messages.as_ptr(), cloned.as_ptr()));
    assert_eq!(messages[0].text_content(), "shared");
}

#[test]
fn committed_step_messages_preserve_the_existing_json_array_wire() {
    let messages = CommittedStepMessages::from(vec![Message::user("wire")]);

    assert_eq!(
        serde_json::to_value(&messages).unwrap(),
        json!([Message::user("wire")])
    );
    let decoded: CommittedStepMessages =
        serde_json::from_value(json!([Message::user("wire")])).unwrap();
    assert_eq!(decoded[0].text_content(), "wire");
}

#[test]
fn tool_result_view_round_trips_without_full_payload() {
    let preview = "<persisted-output>bounded preview</persisted-output>";
    let content = json!({
        "text": preview,
        "truncated": true,
        "original_chars": 50_001,
        "original_bytes": 50_001,
        "omitted_chars": 47_501,
        "blob": {
            "status": "persisted",
            "locator": "tool-result://session/tool"
        }
    });
    let tool_result = Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "tool".to_string(),
            content: content.clone(),
            is_error: false,
            text: Some(preview.to_string()),
        }],
        metadata: None,
    };
    let mut session = CanonicalSession::fixture("tool-result-projection");
    session.run_slices = vec![CommittedRunSlice::new(
        "run",
        vec![CommittedRunStep::compatibility_outcome_only(
            "step",
            vec![tool_result],
        )],
    )]
    .into();

    let bytes = SessionCodec::encode(&session).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("FULL_PAYLOAD_SENTINEL"));
    let decoded = decode_session(&bytes).unwrap();
    let block = &decoded.session.run_slices[0].steps[0]
        .outcome
        .as_ref()
        .unwrap()
        .messages[0]
        .content[0];
    let ContentBlock::ToolResult {
        content: decoded_content,
        text,
        ..
    } = block
    else {
        panic!("expected tool result projection");
    };
    assert_eq!(decoded_content, &content);
    assert_eq!(text.as_deref(), Some(preview));
}

#[test]
fn current_envelope_round_trips_canonically() {
    let session = CanonicalSession::fixture("session-1");
    let bytes = SessionCodec::encode(&session).unwrap();
    let decoded = decode_session(&bytes).unwrap();
    assert_eq!(decoded.session, session);
    assert!(!String::from_utf8(bytes).unwrap().contains("\"messages\""));
    assert!(!String::from_utf8(SessionCodec::encode(&session).unwrap())
        .unwrap()
        .contains("\"chats\""));
}

#[test]
fn legacy_messages_upgrade_to_single_normal_chat() {
    let bytes = serde_json::to_vec(&json!({
        "id": "legacy",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "messages": [Message::user("legacy fact")],
        "metadata": {"title": "old"}
    }))
    .unwrap();
    let decoded = decode_session(&bytes).unwrap();
    assert!(decoded.upgraded_from_legacy);
    assert_eq!(decoded.session.chats.len(), 1);
    assert_eq!(
        decoded.session.chats[0].messages[0].text_content(),
        "legacy fact"
    );
    assert_eq!(decoded.session.metadata.title.as_deref(), Some("old"));
    assert!(matches!(
        decoded.session.tasks,
        SessionSnapshotState::Missing
    ));
    assert!(matches!(
        decoded.session.workspace,
        SessionSnapshotState::Missing
    ));
}

#[test]
fn structured_view_flattens_steps_once() {
    let mut session = CanonicalSession::fixture("structured");
    session.run_slices = vec![
        CommittedRunSlice::new(
            "run-a",
            vec![CommittedRunStep::accepted_only(
                "step-a",
                AcceptedInputRecord::new(vec![Message::user("accepted-a")], "fp-a", 1),
            )],
        ),
        CommittedRunSlice::new(
            "run-b",
            vec![CommittedRunStep::compatibility_outcome_only(
                "step-b",
                vec![Message::user("outcome-b")],
            )],
        ),
    ]
    .into();

    let messages = session.structured_messages();
    let texts: Vec<_> = messages
        .iter()
        .map(|message| message.text_content())
        .collect();
    assert_eq!(texts, ["accepted-a", "outcome-b"]);
}

#[test]
fn accepted_only_step_round_trips_without_outcome_or_runtime_state() {
    let mut session = CanonicalSession::fixture("accepted-only");
    session.run_slices = vec![CommittedRunSlice::new(
        "run",
        vec![CommittedRunStep::accepted_only(
            "step",
            AcceptedInputRecord::new(vec![Message::user("durable input")], "fp", 1),
        )],
    )]
    .into();
    session.revision = 1;

    let decoded = decode_session(&SessionCodec::encode(&session).unwrap()).unwrap();
    let step = &decoded.session.run_slices[0].steps[0];
    assert_eq!(
        step.accepted_input.as_ref().unwrap().messages[0].text_content(),
        "durable input"
    );
    assert!(step.outcome.is_none());
    assert_eq!(
        decoded
            .session
            .structured_messages()
            .iter()
            .map(|message| message.text_content())
            .collect::<Vec<_>>(),
        ["durable input"]
    );
}

#[test]
fn finalized_outcome_round_trips_receipts_without_repeating_accepted_input() {
    let mut session = CanonicalSession::fixture("finalized-outcome");
    session.run_slices = vec![CommittedRunSlice::new(
        "run",
        vec![CommittedRunStep {
            step_id: "step".to_string(),
            accepted_input: Some(AcceptedInputRecord::new(
                vec![Message::user("accepted")],
                "input-fingerprint",
                1,
            )),
            outcome: Some(FinalizedOutcomeRecord {
                fingerprint: "codec-test".to_string(),
                finalize_cause: FinalizeCause::UserCancelledStep,
                duration_ms: Some(7_325_000),
                messages: vec![Message::user("partial assistant")].into(),
                receipts: vec![RunStepReceiptData {
                    call_id: "agent-call".to_string(),
                    index: 0,
                    outcome: ToolOutcomeKindData::CancellationUnconfirmed,
                    agent: true,
                    summary: None,
                    cleanup: tools::CleanupConfirmation::NotApplicable,
                    possible_side_effects: Vec::new(),
                    unfinished_call_ids: Vec::new(),
                }],
                api_input_tokens: Some(42),
                trace_tools_available: None,
                committed_revision: 2,
            }),
            tool_receipts: Vec::new(),
        }],
    )]
    .into();
    session.revision = 2;

    let decoded = decode_session(&SessionCodec::encode(&session).unwrap()).unwrap();
    let outcome = decoded.session.run_slices[0].steps[0]
        .outcome
        .as_ref()
        .unwrap();
    assert_eq!(outcome.finalize_cause, FinalizeCause::UserCancelledStep);
    assert_eq!(outcome.duration_ms, Some(7_325_000));
    assert_eq!(outcome.messages[0].text_content(), "partial assistant");
    assert_eq!(
        outcome.receipts[0].outcome,
        ToolOutcomeKindData::CancellationUnconfirmed
    );
    assert_eq!(outcome.api_input_tokens, Some(42));
    assert_eq!(outcome.fingerprint, "codec-test");
    assert_eq!(outcome.committed_revision, 2);
    assert_eq!(
        decoded
            .session
            .structured_messages()
            .iter()
            .map(|message| message.text_content())
            .collect::<Vec<_>>(),
        ["accepted", "partial assistant"]
    );
}

#[test]
fn v2_compatibility_outcome_vector_upgrades_as_single_view() {
    let bytes = serde_json::to_vec(&json!({
        "schema_version": 2,
        "id": "v2-bridge",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
        "tasks": {"state": "missing"},
        "workspace": {"state": "missing"},
        "revision": 1,
        "run_slices": [{
            "run_id": "run",
            "steps": [{
                "step_id": "step",
                "outcome": [Message::user("legacy outcome")]
            }]
        }]
    }))
    .unwrap();

    let decoded = decode_session(&bytes).unwrap();
    let outcome = decoded.session.run_slices[0].steps[0]
        .outcome
        .as_ref()
        .unwrap();
    assert_eq!(outcome.finalize_cause, FinalizeCause::Completed);
    assert_eq!(outcome.messages[0].text_content(), "legacy outcome");
    assert!(outcome.receipts.is_empty());
    assert_eq!(outcome.api_input_tokens, None);
    assert_eq!(outcome.fingerprint, "");
    assert_eq!(outcome.committed_revision, 0);
}

#[test]
fn outcome_field_missing_decodes_as_none() {
    let step: CommittedRunStep = serde_json::from_value(json!({"step_id": "step"})).unwrap();
    assert!(step.outcome.is_none());
}

#[test]
fn v1_normal_segment_upgrades_to_single_synthetic_step() {
    let bytes = serde_json::to_vec(&json!({
        "schema_version": 1,
        "id": "v1",
        "chats": [{
            "id": "normal-1",
            "kind": "normal",
            "messages": [Message::user("first"), Message::user("second")]
        }, {
            "id": "compact-1",
            "kind": "compact",
            "summary": "legacy summary",
            "messages": [Message::user("tail")]
        }],
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "tasks": {"state": "missing"},
        "workspace": {"state": "missing"}
    }))
    .unwrap();

    let decoded = decode_session(&bytes).unwrap();
    assert!(decoded.upgraded_from_legacy);
    assert_eq!(decoded.session.run_slices.len(), 2);
    let slice = &decoded.session.run_slices[0];
    assert_eq!(slice.run_id, "legacy:normal-1");
    assert_eq!(slice.steps.len(), 1);
    assert_eq!(slice.steps[0].step_id, "synthetic:normal-1");
    assert_eq!(
        slice.steps[0]
            .accepted_input
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .map(|message| message.text_content())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert_eq!(decoded.session.chats.len(), 2);
    assert_eq!(decoded.session.active_summary(), Some("legacy summary"));
    assert_eq!(
        decoded
            .session
            .structured_messages()
            .iter()
            .map(|message| message.text_content())
            .collect::<Vec<_>>(),
        ["tail"]
    );
}

#[test]
fn legacy_messages_upgrade_to_single_synthetic_step() {
    let bytes = serde_json::to_vec(&json!({
        "id": "legacy-step",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "messages": [Message::user("legacy fact")]
    }))
    .unwrap();

    let decoded = decode_session(&bytes).unwrap();
    assert_eq!(decoded.session.run_slices.len(), 1);
    assert_eq!(decoded.session.run_slices[0].steps.len(), 1);
    assert_eq!(
        decoded
            .session
            .structured_messages()
            .iter()
            .map(|message| message.text_content())
            .collect::<Vec<_>>(),
        ["legacy fact"]
    );
}

#[test]
fn explicit_empty_snapshot_is_distinct_from_missing() {
    let mut session = CanonicalSession::fixture("empty");
    session.tasks = SessionSnapshotState::CapturedEmpty;
    session.workspace = SessionSnapshotState::CapturedEmpty;
    let decoded = decode_session(&SessionCodec::encode(&session).unwrap()).unwrap();
    assert!(matches!(
        decoded.session.tasks,
        SessionSnapshotState::CapturedEmpty
    ));
    assert!(matches!(
        decoded.session.workspace,
        SessionSnapshotState::CapturedEmpty
    ));
}

#[test]
fn v3_session_upgrades_with_empty_tool_receipt_ledgers() {
    let mut value = serde_json::to_value(
        serde_json::from_slice::<serde_json::Value>(
            &SessionCodec::encode(&CanonicalSession::fixture("v3-upgrade")).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    value["schema_version"] = serde_json::json!(3);
    let bytes = serde_json::to_vec(&value).unwrap();

    let decoded = decode_session(&bytes).unwrap();

    assert!(decoded.upgraded_from_legacy);
    assert!(decoded
        .session
        .run_slices
        .iter()
        .flat_map(|slice| &slice.steps)
        .all(|step| step.tool_receipts.is_empty()));
}

#[test]
fn future_version_is_rejected_without_losing_original_bytes() {
    let bytes = serde_json::to_vec(&json!({
        "schema_version": CURRENT_SESSION_SCHEMA_VERSION + 1,
        "id": "future",
        "unknown": {"must": "survive"}
    }))
    .unwrap();
    assert!(matches!(
        decode_session(&bytes),
        Err(SessionCodecError::UnsupportedFutureVersion { version, original_bytes })
            if version == CURRENT_SESSION_SCHEMA_VERSION + 1 && original_bytes == bytes
    ));
}

#[test]
fn committed_step_ledger_round_trips() {
    let mut session = CanonicalSession::fixture("ledger");
    session.committed_steps =
        session
            .committed_steps
            .append(CommittedStep::fixture("run", "step", "fingerprint", 2));
    let decoded = decode_session(&SessionCodec::encode(&session).unwrap()).unwrap();
    assert_eq!(decoded.session.revision, 2);
    assert_eq!(decoded.session.committed_steps, session.committed_steps);
}

// ---- #894: Session legacy workspace/cwd ACL regression coverage ----

/// 生成一个唯一、真实存在的 NonGit 临时目录，返回其 canonical 路径字符串。
fn unique_non_git_dir(tag: &str) -> (std::path::PathBuf, String) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("aemeath_894_codec_{tag}_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    let canonical = dir.canonicalize().unwrap();
    let text = canonical.to_string_lossy().into_owned();
    (dir, text)
}

/// 初始化一个真实的 primary Git 仓库并返回其 canonical 根路径。
fn init_git_repo(tag: &str) -> (std::path::PathBuf, String) {
    let (dir, _) = unique_non_git_dir(tag);
    let mut command = std::process::Command::new("git");
    utils::configure_std_noninteractive(&mut command).expect("configure noninteractive git");
    let status = command
        .args(["init", "-q"])
        .current_dir(&dir)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .status()
        .expect("spawn git init");
    assert!(status.success(), "git init 应成功");
    let canonical = dir.canonicalize().unwrap();
    let text = canonical.to_string_lossy().into_owned();
    (canonical, text)
}

fn canonical_text(path: &std::path::Path) -> String {
    path.canonicalize().unwrap().to_string_lossy().into_owned()
}

fn captured_workspace(
    state: &SessionSnapshotState<PersistedWorkspaceContext>,
) -> PersistedWorkspaceContext {
    match state {
        SessionSnapshotState::Captured(ctx) => ctx.clone(),
        other => panic!("expected an upgraded Captured workspace, got {other:?}"),
    }
}

/// #894 (1): canonical writer 绝不落盘 top-level `Session.cwd`——
/// cwd 语义只存活于 workspace 的 `project_identity.initial_cwd`。
#[test]
fn canonical_writer_never_emits_top_level_cwd() {
    let mut session = CanonicalSession::fixture("no-cwd");
    session.workspace = SessionSnapshotState::Captured(PersistedWorkspaceContext {
        workspace_id: WorkspaceId::from("ws-cwd-guard"),
        project_identity: ProjectIdentityData {
            initial_cwd: "/tmp/project".to_string(),
            git_common_dir: None,
        },
        path_base: "/tmp/project".to_string(),
        workspace_root: "/tmp/project".to_string(),
        worktree_kind: WorktreeKind::NonGit,
        context_stack: vec![],
    });

    let bytes = SessionCodec::encode(&session).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        value.get("cwd").is_none(),
        "canonical envelope 不得含 top-level cwd 字段: {value}"
    );
    // cwd 仍应作为 workspace identity 的一部分被保留（在嵌套结构中）。
    assert!(
        String::from_utf8(bytes).unwrap().contains("initial_cwd"),
        "workspace identity 应保留 initial_cwd"
    );
}

/// #894 (2): legacy `workspace == None` 且携带 `cwd` 时，必须升级为一份完整的
/// canonical NonGit workspace——identity/root/path 三者一致、栈为空、workspace_id
/// 为确定性派生值。
#[test]
fn legacy_cwd_upgrades_to_full_non_git_workspace() {
    let (dir, cwd) = unique_non_git_dir("upgrade");

    let bytes = serde_json::to_vec(&json!({
        "id": "legacy-cwd",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "cwd": cwd,
        "messages": [Message::user("legacy fact")],
    }))
    .unwrap();

    let decoded = decode_session(&bytes).unwrap();
    assert!(decoded.upgraded_from_legacy);

    let ctx = captured_workspace(&decoded.session.workspace);
    let expected_identity = ProjectIdentityData {
        initial_cwd: cwd.clone(),
        git_common_dir: None,
    };
    assert_eq!(
        ctx.project_identity, expected_identity,
        "NonGit 升级 identity 应来自 cwd 且无 git common dir"
    );
    assert_eq!(ctx.workspace_root, cwd, "workspace_root 应与 cwd 一致");
    assert_eq!(ctx.path_base, cwd, "path_base 应与 cwd 一致");
    assert_eq!(ctx.worktree_kind, WorktreeKind::NonGit);
    assert!(
        ctx.context_stack.is_empty(),
        "NonGit 升级 context_stack 必须为空"
    );
    assert_eq!(
        ctx.workspace_id,
        WorkspaceId::derive(&expected_identity, &cwd),
        "workspace_id 必须是确定性派生值"
    );
    assert!(
        !ctx.workspace_id.as_str().is_empty(),
        "升级后的 workspace_id 不得为空"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// #894 (3): legacy workspace 仅有旧字段（path_base/workspace_root）、缺 identity/id/kind
/// 时，codec 必须补全这些字段，而非留下 serde 默认的空值。
#[test]
fn legacy_workspace_backfills_missing_identity_id_and_kind() {
    let fixture_root = std::env::temp_dir().join("aemeath-894-legacy-root");
    let _ = std::fs::remove_dir_all(&fixture_root);
    std::fs::create_dir_all(fixture_root.join("sub")).unwrap();
    let root = fixture_root
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let base = format!("{root}/sub");

    let bytes = serde_json::to_vec(&json!({
        "id": "legacy-partial-ws",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "cwd": root,
        "workspace": {
            "path_base": base,
            "workspace_root": root,
        },
    }))
    .unwrap();

    let decoded = decode_session(&bytes).unwrap();
    let ctx = captured_workspace(&decoded.session.workspace);

    // 旧字段必须保留。
    assert_eq!(ctx.workspace_root, root);
    assert_eq!(ctx.path_base, base);

    // 缺失的 identity/id/kind 必须被补全，而不是保留空默认值。
    let expected_identity = ProjectIdentityData {
        initial_cwd: root.clone(),
        git_common_dir: None,
    };
    assert_eq!(
        ctx.project_identity, expected_identity,
        "缺失的 project_identity 必须被补全"
    );
    assert_eq!(ctx.worktree_kind, WorktreeKind::NonGit);
    assert!(
        !ctx.workspace_id.as_str().is_empty(),
        "缺失的 workspace_id 必须被派生补全，而非空默认值"
    );
    assert_eq!(
        ctx.workspace_id,
        WorkspaceId::derive(&expected_identity, &root),
        "补全的 workspace_id 必须为确定性派生值"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// #894 (4): legacy `cwd` 与一份已经完整（identity 自洽）的 workspace 的
/// `project_identity` 冲突时，必须返回专用 typed decode error，而不是 `Ok`，
/// 也不是笼统的 `InvalidJson`。
#[test]
fn legacy_cwd_conflicting_with_complete_workspace_identity_is_typed_error() {
    let identity = ProjectIdentityData {
        initial_cwd: "/repo/one".to_string(),
        git_common_dir: None,
    };
    let root = "/repo/one".to_string();
    let complete = PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&identity, &root),
        project_identity: identity,
        path_base: root.clone(),
        workspace_root: root,
        worktree_kind: WorktreeKind::NonGit,
        context_stack: vec![],
    };

    let bytes = serde_json::to_vec(&json!({
        "id": "legacy-conflict",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        // 与 workspace identity.initial_cwd（/repo/one）冲突。
        "cwd": "/repo/two",
        "workspace": serde_json::to_value(&complete).unwrap(),
    }))
    .unwrap();

    match decode_session(&bytes) {
        Ok(_) => panic!(
            "legacy cwd 与已完整 workspace identity 冲突必须返回 typed decode error，而非 Ok"
        ),
        Err(SessionCodecError::InvalidJson(msg)) => {
            panic!("identity 冲突必须以专用 typed error 暴露，而非笼统 InvalidJson: {msg}")
        }
        Err(_) => {}
    }
}

/// #894 (5): 在 legacy 升级路径下（携带被捕获的 workspace/cwd），缺失的 tasks
/// 语义为「已捕获且为空」——必须记为 `CapturedEmpty` 而非 `Missing`。
#[test]
fn legacy_upgrade_records_missing_tasks_as_captured_empty() {
    let (dir, cwd) = unique_non_git_dir("tasks");

    let bytes = serde_json::to_vec(&json!({
        "id": "legacy-tasks",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "cwd": cwd,
        "messages": [Message::user("legacy fact")],
        // 无 "tasks" 字段。
    }))
    .unwrap();

    let decoded = decode_session(&bytes).unwrap();
    assert!(decoded.upgraded_from_legacy);
    assert!(
        matches!(decoded.session.tasks, SessionSnapshotState::CapturedEmpty),
        "升级路径下缺失 tasks 必须记为 CapturedEmpty 而非 Missing"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// #894 (7a): 真实 primary Git 仓库的 legacy 升级——即便旧 `workspace_root` 指向仓库
/// 子目录，也必须归一到 probe 出的实际 top-level，并据此派生 identity/id/kind。
#[test]
fn legacy_git_primary_backfills_and_normalizes_root_to_top_level() {
    let (repo, root) = init_git_repo("git_primary");
    let work = repo.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let work_text = canonical_text(&work);
    let common = canonical_text(&repo.join(".git"));

    // 旧 workspace 只有 path_base/workspace_root，且 workspace_root 指向子目录。
    let bytes = serde_json::to_vec(&json!({
        "id": "legacy-git-primary",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "cwd": work_text,
        "workspace": {
            "path_base": work_text,
            "workspace_root": work_text,
        },
    }))
    .unwrap();

    let decoded = decode_session(&bytes).unwrap();
    let ctx = captured_workspace(&decoded.session.workspace);

    assert_eq!(
        ctx.workspace_root, root,
        "workspace_root 必须归一到 probe 出的 top-level，而非旧的子目录字符串"
    );
    assert_ne!(
        ctx.workspace_root, work_text,
        "归一后不应保留子目录形态的旧 workspace_root"
    );
    assert_eq!(
        ctx.path_base, work_text,
        "path_base 应保留原始 canonical 值"
    );
    assert_eq!(ctx.worktree_kind, WorktreeKind::Primary);

    let expected_identity = ProjectIdentityData {
        initial_cwd: work_text.clone(),
        git_common_dir: Some(common),
    };
    assert_eq!(
        ctx.project_identity, expected_identity,
        "identity 应来自真实 probe（git_common_dir 非空）"
    );
    assert_eq!(
        ctx.workspace_id,
        WorkspaceId::derive(&expected_identity, &root),
        "workspace_id 必须据归一后的 top-level root 确定性派生"
    );
    assert!(ctx.context_stack.is_empty());

    let _ = std::fs::remove_dir_all(&repo);
}

/// #894 (7b): NonGit 非法组合——`cwd`/identity 与 `workspace_root` 指向不同的
/// NonGit 目录（initial_cwd != workspace_root）时，必须返回专用 typed error，
/// 而非静默接受一个不相关的目录。
#[test]
fn legacy_non_git_mismatched_cwd_and_root_is_typed_error() {
    let (root_dir, root) = unique_non_git_dir("nongit_root");
    let (other_dir, other) = unique_non_git_dir("nongit_other");

    let bytes = serde_json::to_vec(&json!({
        "id": "legacy-nongit-illegal",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        // cwd 指向与 workspace_root 无关的另一个 NonGit 目录。
        "cwd": other,
        "workspace": {
            "path_base": root,
            "workspace_root": root,
        },
    }))
    .unwrap();

    match decode_session(&bytes) {
        Err(SessionCodecError::LegacyWorkspaceInvalidNonGitLayout { .. }) => {}
        Ok(_) => panic!("NonGit 下 initial_cwd != workspace_root 必须被拒绝，而非 Ok"),
        Err(other) => panic!("必须是专用 NonGit 布局 typed error，实际: {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&root_dir);
    let _ = std::fs::remove_dir_all(&other_dir);
}

/// #894 (7c): fabricated / 篡改的 workspace_id——一份「完整」DTO 若 id 与其
/// identity+root 的确定性派生值不符，必须以专用 typed error 拒绝。
#[test]
fn legacy_complete_workspace_with_fabricated_id_is_rejected() {
    let (dir, root) = unique_non_git_dir("fabricated_id");

    let identity = ProjectIdentityData {
        initial_cwd: root.clone(),
        git_common_dir: None,
    };
    // 除 workspace_id 外一切自洽，但 id 是伪造的。
    let tampered = PersistedWorkspaceContext {
        workspace_id: WorkspaceId::from("ws-fabricated-deadbeef"),
        project_identity: identity,
        path_base: root.clone(),
        workspace_root: root.clone(),
        worktree_kind: WorktreeKind::NonGit,
        context_stack: vec![],
    };

    let bytes = serde_json::to_vec(&json!({
        "id": "legacy-fabricated",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "cwd": root,
        "workspace": serde_json::to_value(&tampered).unwrap(),
    }))
    .unwrap();

    match decode_session(&bytes) {
        Err(SessionCodecError::LegacyWorkspaceIdMismatch) => {}
        Ok(_) => panic!("伪造的 workspace_id 必须被拒绝，而非 Ok"),
        Err(other) => panic!("必须是 workspace_id 不一致的专用 typed error，实际: {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// #894 (7d): 一份 canonical、id 自洽的完整 NonGit DTO 必须原样接受——
/// 确认收紧后的校验没有误伤合法数据。
#[test]
fn legacy_complete_consistent_workspace_is_accepted() {
    let (dir, root) = unique_non_git_dir("complete_ok");

    let identity = ProjectIdentityData {
        initial_cwd: root.clone(),
        git_common_dir: None,
    };
    let complete = PersistedWorkspaceContext {
        workspace_id: WorkspaceId::derive(&identity, &root),
        project_identity: identity,
        path_base: root.clone(),
        workspace_root: root.clone(),
        worktree_kind: WorktreeKind::NonGit,
        context_stack: vec![],
    };

    let bytes = serde_json::to_vec(&json!({
        "id": "legacy-complete-ok",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "cwd": root,
        "workspace": serde_json::to_value(&complete).unwrap(),
    }))
    .unwrap();

    let decoded = decode_session(&bytes).unwrap();
    let ctx = captured_workspace(&decoded.session.workspace);
    assert_eq!(ctx, complete, "自洽的完整 DTO 必须原样保留");

    let _ = std::fs::remove_dir_all(&dir);
}
