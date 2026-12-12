use std::sync::Arc;

use crate::{
    AcceptedInputRecord, CanonicalSession, CommittedRunSlice, CommittedRunStep,
    SessionGenerationCodec, SessionGenerationManifest,
};
use crate::{DatasetCanonicalSessionWriter, DatasetSessionReader};
use share::message::Message;
use storage::{
    DatasetKeyData, DatasetMemberData, DatasetReadOutcomeData, DurabilityData, SafePathSegmentData,
    StorageNamespaceData, WriteOptionsData,
};

fn session_with_step(id: &str, revision: u64, text: &str) -> CanonicalSession {
    let mut session = CanonicalSession::fixture(id);
    session.revision = revision;
    session.run_slices = vec![CommittedRunSlice::new(
        "run",
        vec![CommittedRunStep::accepted_only(
            "step",
            AcceptedInputRecord::new(vec![Message::user(text)], text, revision),
        )],
    )]
    .into();
    session
}

fn dataset_key(session_id: &str) -> DatasetKeyData {
    DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec![format!("{session_id}.dataset")
            .parse::<SafePathSegmentData>()
            .expect("safe session dataset id")],
    )
    .expect("dataset key")
}

fn scoped_dataset_key(project_dir: &SafePathSegmentData, session_id: &str) -> DatasetKeyData {
    DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec![
            project_dir.clone(),
            format!("{session_id}.dataset")
                .parse::<SafePathSegmentData>()
                .expect("safe session dataset id"),
        ],
    )
    .expect("scoped dataset key")
}

#[tokio::test]
async fn dataset_reader_migrates_legacy_blob_once_when_dataset_is_absent() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let blob: Arc<dyn storage::AtomicBlobPort> =
        storage::wire_file_system_blob(root.path()).expect("blob adapter");
    let expected = session_with_step("legacy", 4, "legacy history");
    let legacy_management = crate::adapters::AtomicBlobSessionManagement::new(blob.clone());
    let project = share::session_types::ProjectIdentityData {
        initial_cwd: "/legacy".to_string(),
        git_common_dir: None,
    };
    let mut expected = expected;
    expected.workspace = crate::domain::session::SessionSnapshotState::Captured(
        share::session_types::PersistedWorkspaceContext {
            workspace_id: share::session_types::WorkspaceId::derive(&project, "/legacy"),
            project_identity: project.clone(),
            path_base: "/legacy".to_string(),
            workspace_root: "/legacy".to_string(),
            worktree_kind: share::session_types::WorktreeKind::Primary,
            context_stack: Vec::new(),
        },
    );
    crate::SessionManagementPort::import_for_project(
        &legacy_management,
        &crate::SessionCodec::encode(&expected).expect("encode legacy"),
        &project,
    )
    .await
    .expect("save legacy blob");

    let reader = DatasetSessionReader::new(dataset.clone(), Some(blob));
    // import 落新布局（scoped key）：load 必须带同一 project 目录段探测。
    let project_dir = crate::project_dir_segment(&project);
    let loaded = reader
        .load(Some(&project_dir), "legacy")
        .await
        .expect("load and migrate legacy");

    assert_eq!(loaded, expected);
    assert!(!dataset
        .read_manifest(&scoped_dataset_key(&project_dir, "legacy"))
        .await
        .expect("migrated dataset manifest")
        .members()
        .is_empty());
}

#[tokio::test]
async fn dataset_reader_restores_primary_generation_without_legacy_blob() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let expected = session_with_step("primary", 3, "primary history");
    writer
        .save_initial(&expected)
        .await
        .expect("save generation");

    let reader = DatasetSessionReader::new(dataset, None);
    let loaded = reader
        .load(None, "primary")
        .await
        .expect("load primary generation");

    assert_eq!(loaded, expected);
}

#[tokio::test]
async fn dataset_reader_falls_back_to_previous_when_primary_domain_manifest_is_invalid() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let previous = session_with_step("recover", 1, "previous history");
    writer
        .save_initial(&previous)
        .await
        .expect("save previous generation");

    let current = session_with_step("recover", 2, "current history");
    writer
        .save_incremental(&previous, &current)
        .await
        .expect("save current generation");

    let manifest_name = SessionGenerationManifest::manifest_member_name()
        .parse::<SafePathSegmentData>()
        .expect("manifest name");
    let corrupt_members = vec![DatasetMemberData::new(manifest_name, b"not-json".to_vec())];
    let storage_manifest = dataset
        .read_manifest(&dataset_key("recover"))
        .await
        .expect("current storage manifest");
    dataset
        .commit_atomic(
            &dataset_key("recover"),
            storage_manifest.revision(),
            &corrupt_members,
            WriteOptionsData::new(DurabilityData::ProcessCrashSafe),
        )
        .await
        .expect("publish invalid domain generation");

    let reader = DatasetSessionReader::new(dataset, None);
    let loaded = reader
        .load(None, "recover")
        .await
        .expect("recover previous generation");

    assert_eq!(loaded, current);
    assert_eq!(
        loaded.structured_messages()[0].text_content(),
        "current history"
    );
}

#[tokio::test]
async fn dataset_reader_reports_future_manifest_and_preserves_original_bytes() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let future_bytes = br#"{"generation_schema_version":999,"opaque":"keep-me"}"#.to_vec();
    let manifest_name = SessionGenerationManifest::manifest_member_name()
        .parse::<SafePathSegmentData>()
        .expect("manifest name");
    let empty = dataset
        .read_manifest(&dataset_key("future"))
        .await
        .expect("empty manifest");
    dataset
        .commit_atomic(
            &dataset_key("future"),
            empty.revision(),
            &[DatasetMemberData::new(manifest_name, future_bytes.clone())],
            WriteOptionsData::new(DurabilityData::ProcessCrashSafe),
        )
        .await
        .expect("publish future manifest");

    let reader = DatasetSessionReader::new(dataset, None);
    let error = reader
        .load(None, "future")
        .await
        .expect_err("future schema fails closed");

    assert!(matches!(
        error,
        crate::SessionGenerationWireError::UnsupportedFutureVersion {
            version: 999,
            original_bytes,
        } if original_bytes == future_bytes
    ));
}

#[tokio::test]
async fn dataset_reader_resumes_with_empty_active_history_after_clear_boundary() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let mut session = session_with_step("cleared", 7, "history before clear");
    session.run_slices = vec![
        CommittedRunSlice::new(
            "run-1",
            vec![CommittedRunStep::accepted_only(
                "step-1",
                AcceptedInputRecord::new(vec![Message::user("hidden")], "fp-1", 1),
            )],
        ),
        CommittedRunSlice::new(
            "run-2",
            vec![CommittedRunStep::accepted_only(
                "step-2",
                AcceptedInputRecord::new(vec![Message::user("also hidden")], "fp-2", 7),
            )],
        ),
    ]
    .into();
    // /clear 写入逻辑断点：最后被清除的 step 是 step-2。
    session.cleared_after = Some(crate::RunStepCursor {
        run_id: "run-2".to_string(),
        step_id: "step-2".to_string(),
    });
    writer
        .save_initial(&session)
        .await
        .expect("save generation");

    let reader = DatasetSessionReader::new(dataset, None);
    let prepared = reader
        .load_for_resume(None, "cleared")
        .await
        .expect("load cleared generation");
    let loaded = prepared.active_session;

    // active 历史为空；clear 边界随 state 恢复。
    assert!(loaded.run_slices.is_empty());
    assert_eq!(
        loaded
            .cleared_after
            .as_ref()
            .map(|cursor| cursor.step_id.as_str()),
        Some("step-2")
    );
    // display history 不回看 clear 前消息。
    assert!(prepared.display_history.steps().is_empty());
}

#[tokio::test]
async fn dataset_reader_shows_only_post_clear_steps_after_clear_then_append() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let mut session = session_with_step("cleared-then-append", 7, "history before clear");
    session.run_slices = vec![CommittedRunSlice::new(
        "run-1",
        vec![CommittedRunStep::accepted_only(
            "step-1",
            AcceptedInputRecord::new(vec![Message::user("hidden")], "fp-1", 1),
        )],
    )]
    .into();
    session.cleared_after = Some(crate::RunStepCursor {
        run_id: "run-1".to_string(),
        step_id: "step-1".to_string(),
    });
    writer
        .save_initial(&session)
        .await
        .expect("save cleared generation");
    // clear 之后产生新 step。
    let mut after = session.clone();
    after.revision = 8;
    after.cleared_after = session.cleared_after.clone();
    after.run_slices = after.run_slices.append_accepted_input(
        "run-2",
        "step-2",
        AcceptedInputRecord::new(vec![Message::user("fresh")], "fp-2", 8),
    );
    writer
        .save_incremental(&session, &after)
        .await
        .expect("append after clear must commit");

    let reader = DatasetSessionReader::new(dataset, None);
    let prepared = reader
        .load_for_resume(None, "cleared-then-append")
        .await
        .expect("load cleared-then-appended generation");
    let loaded = prepared.active_session;

    // active 历史只含 clear 后的新 step；display index 同样截断。
    assert_eq!(loaded.run_slices.len(), 1);
    assert_eq!(loaded.run_slices[0].steps.len(), 1);
    assert_eq!(loaded.run_slices[0].steps[0].step_id, "step-2");
    assert_eq!(
        prepared
            .display_history
            .steps()
            .iter()
            .map(|step| step.step_id())
            .collect::<Vec<_>>(),
        ["step-2"]
    );
}

#[tokio::test]
async fn dataset_reader_loads_when_clear_boundary_precedes_manifest_head() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let mut session = session_with_step("trimmed-boundary", 9, "active after trim");
    session.run_slices = vec![CommittedRunSlice::new(
        "run-1",
        vec![CommittedRunStep::accepted_only(
            "step-1",
            AcceptedInputRecord::new(vec![Message::user("active after trim")], "fp-1", 9),
        )],
    )]
    .into();
    // 全量重写时 manifest steps 只含活动窗口：clear 边界指向更早、
    // 已被裁剪出 steps 的 step —— 必须按「边界之前已不可见」语义加载。
    session.cleared_after = Some(crate::RunStepCursor {
        run_id: "run-0".to_string(),
        step_id: "step-0".to_string(),
    });
    writer
        .save_initial(&session)
        .await
        .expect("save generation");

    let reader = DatasetSessionReader::new(dataset, None);
    let prepared = reader
        .load_for_resume(None, "trimmed-boundary")
        .await
        .expect("已裁剪的 clear 边界必须按无边界语义加载");
    let loaded = prepared.active_session;

    assert!(
        loaded.cleared_after.is_none(),
        "被裁剪的 clear 边界对活动会话不可表达，必须归一为无边界"
    );
    assert_eq!(loaded.run_slices.len(), 1);
    assert_eq!(loaded.run_slices[0].steps[0].step_id, "step-1");
    assert_eq!(
        prepared
            .display_history
            .steps()
            .iter()
            .map(|step| step.step_id())
            .collect::<Vec<_>>(),
        ["step-1"]
    );
}

#[tokio::test]
async fn dataset_reader_rejects_clear_boundary_missing_inside_manifest_steps() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let mut session = session_with_step("torn-manifest", 9, "head");
    session.run_slices = vec![
        CommittedRunSlice::new(
            "run-1",
            vec![CommittedRunStep::accepted_only(
                "step-1",
                AcceptedInputRecord::new(vec![Message::user("head")], "fp-1", 1),
            )],
        ),
        CommittedRunSlice::new(
            "run-3",
            vec![CommittedRunStep::accepted_only(
                "step-3",
                AcceptedInputRecord::new(vec![Message::user("tail")], "fp-3", 9),
            )],
        ),
    ]
    .into();
    writer
        .save_initial(&session)
        .await
        .expect("save generation");

    // 边界落在 manifest steps 区间内部却缺失：写入侧对齐后磁盘不再产生这种
    // 状态，这里绕过 writer 改写 state 成员，模拟历史遗留的撕裂数据。
    let mut torn = session.clone();
    torn.cleared_after = Some(crate::RunStepCursor {
        run_id: "run-2".to_string(),
        step_id: "step-2".to_string(),
    });
    let torn_state = crate::SessionGenerationCodec::encode_state(
        &crate::domain::session::SessionStateMember::from_session(&torn),
    )
    .expect("encode torn state");
    let committed = dataset
        .read_manifest(&dataset_key("torn-manifest"))
        .await
        .expect("committed manifest");
    let member_names = committed.members().to_vec();
    let current = dataset
        .read_consistent(&dataset_key("torn-manifest"), &member_names)
        .await
        .expect("read committed members");
    let DatasetReadOutcomeData::Found(current) = current else {
        panic!("committed generation members must exist");
    };
    // commit_atomic 以传入成员集为新全集：未改动的成员必须原样带上。
    let members = current
        .members()
        .iter()
        .map(|member| {
            if member.name().as_str() == "session-state.json" {
                DatasetMemberData::new(
                    "session-state.json"
                        .parse::<SafePathSegmentData>()
                        .expect("safe state member name"),
                    torn_state.clone(),
                )
            } else {
                member.clone()
            }
        })
        .collect::<Vec<_>>();
    dataset
        .commit_atomic(
            &dataset_key("torn-manifest"),
            committed.revision(),
            &members,
            WriteOptionsData::new(DurabilityData::ProcessCrashSafe),
        )
        .await
        .expect("publish torn state member");
    // 本用例只验证 primary 的 fail-closed 语义：令 previous generation 不可回退。
    let previous_dir = root
        .path()
        .join("session")
        .join("torn-manifest.dataset")
        .join("previous");
    if previous_dir.exists() {
        std::fs::remove_dir_all(&previous_dir).expect("drop previous generation");
    }

    let reader = DatasetSessionReader::new(dataset, None);
    let result = reader.load_for_resume(None, "torn-manifest").await;

    match result {
        Ok(_) => panic!("区间内部缺失的 clear 边界必须判为损坏"),
        Err(crate::SessionGenerationWireError::InvalidManifest(message)) => {
            assert_eq!(message, "Session clear 边界不在此 generation manifest 中");
        }
        Err(other) => panic!("期望 InvalidManifest，实际 {other:?}"),
    }
}

#[tokio::test]
async fn dataset_reader_loads_only_steps_after_compact_marker_for_runtime_resume() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let mut session = session_with_step("compacted", 7, "hidden before compact");
    session.run_slices = vec![
        CommittedRunSlice::new(
            "run-1",
            vec![CommittedRunStep::accepted_only(
                "step-1",
                AcceptedInputRecord::new(vec![Message::user("hidden before compact")], "fp-1", 1),
            )],
        ),
        CommittedRunSlice::new(
            "run-2",
            vec![CommittedRunStep::accepted_only(
                "step-2",
                AcceptedInputRecord::new(vec![Message::user("visible after compact")], "fp-2", 7),
            )],
        ),
    ]
    .into();
    let checkpoint = "## Immutable Constraints\n- review only\n\n## Current Objective\n- inspect resume\n\n## Committed Facts\n- persisted\n\n## Uncommitted Working Set\n- none\n\n## Open Decisions / Risks\n- dynamic state\n\n## Resume Cursor\n- Next action: revalidate once\n\n## Required Revalidation\n- revalidate git\n\n## Archived Milestones\n- baseline\n\n## Continuation Status\nContinue\n\n## Current TaskData State\n■ current task";
    session.compact = Some(crate::ActiveCompactMarker {
        summary: checkpoint.to_string(),
        start_at: Some(crate::RunStepCursor {
            run_id: "run-2".to_string(),
            step_id: "step-2".to_string(),
        }),
        source_revision: 6,
        compacted_step_ids: Vec::new(),
    });
    writer
        .save_initial(&session)
        .await
        .expect("save generation");

    let reader = DatasetSessionReader::new(dataset, None);
    let prepared = reader
        .load_for_resume(None, "compacted")
        .await
        .expect("load compacted generation");
    let loaded = prepared.active_session;

    assert_eq!(
        loaded
            .compact
            .as_ref()
            .map(|marker| marker.summary.as_str()),
        Some(checkpoint)
    );
    assert_eq!(
        loaded.compact.as_ref().map(|marker| marker.source_revision),
        Some(6)
    );
    assert_eq!(
        loaded
            .compact
            .as_ref()
            .and_then(|marker| marker.start_at.as_ref())
            .map(|cursor| cursor.step_id.as_str()),
        Some("step-2")
    );
    assert_eq!(loaded.run_slices.len(), 1);
    assert_eq!(loaded.run_slices[0].steps.len(), 1);
    assert_eq!(loaded.run_slices[0].steps[0].step_id, "step-2");
    assert_eq!(
        loaded.structured_messages()[0].text_content(),
        "visible after compact"
    );
    assert_eq!(prepared.display_history.steps().len(), 2);
    assert_eq!(prepared.display_history.steps()[0].run_id(), "run-1");
    assert_eq!(prepared.display_history.steps()[0].step_id(), "step-1");
    assert_eq!(prepared.display_history.steps()[1].run_id(), "run-2");
    assert_eq!(prepared.display_history.steps()[1].step_id(), "step-2");
}

#[tokio::test]
async fn dataset_reader_loads_requested_display_history_steps_from_same_generation() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let mut session = session_with_step("windowed", 9, "first");
    session.run_slices = vec![
        CommittedRunSlice::new(
            "run-1",
            vec![CommittedRunStep::accepted_only(
                "step-1",
                AcceptedInputRecord::new(vec![Message::user("first body")], "fp-1", 1),
            )],
        ),
        CommittedRunSlice::new(
            "run-2",
            vec![CommittedRunStep::accepted_only(
                "step-2",
                AcceptedInputRecord::new(vec![Message::user("second body")], "fp-2", 9),
            )],
        ),
    ]
    .into();
    writer
        .save_initial(&session)
        .await
        .expect("save generation");

    let reader = DatasetSessionReader::new(dataset, None);
    let prepared = reader
        .load_for_resume(None, "windowed")
        .await
        .expect("prepare resume");
    let window = reader
        .load_display_history_steps(
            None,
            "windowed",
            prepared.display_history.generation_revision(),
            &[prepared.display_history.steps()[0]
                .member_name()
                .to_string()],
        )
        .await
        .expect("load requested history window");

    assert_eq!(window.session_id(), "windowed");
    assert_eq!(window.generation_revision(), 9);
    assert_eq!(window.steps().len(), 1);
    assert_eq!(window.steps()[0].cursor().run_id, "run-1");
    assert_eq!(window.steps()[0].cursor().step_id, "step-1");
    assert_eq!(
        window.steps()[0]
            .step()
            .accepted_input
            .as_ref()
            .expect("accepted input")
            .messages[0]
            .text_content(),
        "first body"
    );
}

#[tokio::test]
async fn dataset_reader_follows_newer_generation_when_display_history_revision_stale() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let mut session = session_with_step("stale-window", 9, "kept body");
    session.run_slices = vec![CommittedRunSlice::new(
        "run-1",
        vec![CommittedRunStep::accepted_only(
            "step-1",
            AcceptedInputRecord::new(vec![Message::user("kept body")], "fp-1", 1),
        )],
    )]
    .into();
    writer
        .save_initial(&session)
        .await
        .expect("save generation");

    let mut bumped = session.clone();
    bumped.metadata.model = Some("OmniRoute/cursor-auto".to_string());
    bumped.revision = 10;
    writer
        .save_incremental(&session, &bumped)
        .await
        .expect("metadata-only bump");

    let reader = DatasetSessionReader::new(dataset, None);
    let prepared = reader
        .load_for_resume(None, "stale-window")
        .await
        .expect("prepare resume at latest");
    let member_name = prepared.display_history.steps()[0]
        .member_name()
        .to_string();

    let window = reader
        .load_display_history_steps(None, "stale-window", 9, &[member_name])
        .await
        .expect("stale revision should follow latest generation");

    assert_eq!(window.session_id(), "stale-window");
    assert_eq!(window.generation_revision(), 10);
    assert_eq!(window.steps().len(), 1);
    assert_eq!(
        window.steps()[0]
            .step()
            .accepted_input
            .as_ref()
            .expect("accepted input")
            .messages[0]
            .text_content(),
        "kept body"
    );
}

#[test]
fn manifest_codec_fixture_remains_current_for_reader_contract() {
    let manifest = SessionGenerationManifest::new("fixture", 0, vec![]).expect("manifest");
    let encoded = SessionGenerationCodec::encode_manifest(&manifest).expect("encode manifest");
    assert_eq!(
        SessionGenerationCodec::decode_manifest(&encoded)
            .expect("decode manifest")
            .session_id(),
        "fixture"
    );
}

#[tokio::test]
async fn continuation_checkpoint_control_lines_survive_dataset_resume() {
    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let writer = DatasetCanonicalSessionWriter::new(dataset.clone());
    let mut session = session_with_step("control-lines", 3, "visible");
    let checkpoint =
        crate::compact::ContinuationCheckpoint::from_sections(crate::compact::CheckpointSections {
            immutable_constraints: vec!["- review only".to_string()],
            current_objective: vec!["- inspect\n## 来源与身份".to_string()],
            committed_facts: vec!["- persisted".to_string()],
            uncommitted_working_set: vec!["- none".to_string()],
            open_decisions_and_risks: vec!["- none".to_string()],
            resume_cursor_lines: vec!["- Prohibited: do not edit".to_string()],
            next_action: "revalidate once".to_string(),
            required_revalidation: vec!["- revalidate git".to_string()],
            committed_decisions: Vec::new(),
            archived_milestones: vec!["- baseline `abc`".to_string()],
            status: crate::compact::ContinuationStatus::Continue,
            status_reason: Some("work remains".to_string()),
        })
        .unwrap()
        .render();
    session.compact = Some(crate::ActiveCompactMarker {
        summary: checkpoint.clone(),
        start_at: None,
        source_revision: 2,
        compacted_step_ids: Vec::new(),
    });
    writer.save_initial(&session).await.unwrap();

    let prepared = DatasetSessionReader::new(dataset, None)
        .load_for_resume(None, "control-lines")
        .await
        .unwrap();
    let restored = prepared.active_session.compact.unwrap().summary;

    assert_eq!(restored, checkpoint);
    assert!(crate::compact::ContinuationCheckpoint::parse(&restored).is_ok());
}

/// 数据集与 legacy blob 两处都没有该会话时，语义是「不存在」。
///
/// 契约：`NotFound` 与「已存在但解码失败」的 `InvalidManifest`（上层
/// `Corrupt`）严格区分，NEVER 把从未落盘的会话 id 报成数据损坏。
#[tokio::test]
async fn dataset_reader_reports_not_found_when_dataset_and_legacy_are_absent() {
    let root = tempfile::tempdir().expect("temporary root");

    // 有 legacy 存储，但两处都没有目标会话。
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let blob: Arc<dyn storage::AtomicBlobPort> =
        storage::wire_file_system_blob(root.path()).expect("blob adapter");
    let error = DatasetSessionReader::new(dataset.clone(), Some(blob))
        .load_for_resume(None, "never-persisted")
        .await
        .err()
        .expect("missing session must be rejected");
    assert!(
        matches!(error, crate::SessionGenerationWireError::NotFound),
        "两处都缺 → 期望 NotFound，实际 {error:?}"
    );

    // 完全没有 legacy 存储可回退：同样是不存在。
    let error = DatasetSessionReader::new(dataset, None)
        .load_for_resume(None, "never-persisted")
        .await
        .err()
        .expect("missing session must be rejected");
    assert!(
        matches!(error, crate::SessionGenerationWireError::NotFound),
        "无 legacy 存储 → 期望 NotFound，实际 {error:?}"
    );
}

/// 会话管理门面：resume 一个从未落盘的会话必须报 `NotFound`。
#[tokio::test]
async fn dataset_session_management_maps_missing_session_to_not_found() {
    use crate::SessionManagementPort as _;

    let root = tempfile::tempdir().expect("temporary root");
    let dataset = storage::wire_file_system_dataset(root.path()).expect("dataset adapter");
    let blob: Arc<dyn storage::AtomicBlobPort> =
        storage::wire_file_system_blob(root.path()).expect("blob adapter");
    let management = crate::DatasetSessionManagement::new(dataset, blob);
    let project = share::session_types::ProjectIdentityData {
        initial_cwd: "/tmp/never-persisted-project".to_string(),
        git_common_dir: None,
    };

    match management
        .load_for_resume("never-persisted", &project)
        .await
    {
        Err(crate::SessionManagementError::NotFound(id)) => assert_eq!(id, "never-persisted"),
        other => panic!("期望 NotFound，实际 {other:?}"),
    }
}
