use super::*;

const VALID_BATCH_JSON: &str = r#"{
  "facts": [
    {
      "sequence": 7,
      "source": "main_user",
      "kind": "constraint",
      "text": "Do not merge the pull request.",
      "constraint": {
        "scope": "session",
        "lifecycle": "persistent",
        "action": "restrict"
      }
    }
  ]
}"#;

/// 已决策项是独立分组：用户/证据已确立的选择必须进入
/// `Committed Decisions`（与未决决策/风险对照），不得混入 working set 或风险。
#[test]
fn decision_facts_land_in_committed_decisions_section() {
    let facts = vec![
        CompactFact::new(
            1,
            CompactFactSource::MainUser,
            CompactFactKind::Decision,
            "用户拍板引入 ConfirmNode（A 方案）。",
            None,
        )
        .unwrap(),
        CompactFact::new(
            2,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            "继续设计。",
            None,
        )
        .unwrap(),
        CompactFact::new(
            3,
            CompactFactSource::MainUser,
            CompactFactKind::Risk,
            "预算仍待观察。",
            None,
        )
        .unwrap(),
    ];

    let wire = reduce_compact_facts(CompactFactBatch::new(facts))
        .unwrap()
        .to_wire();

    assert_eq!(
        wire.committed_decisions,
        vec!["用户拍板引入 ConfirmNode（A 方案）。"]
    );
    assert!(
        wire.open_decisions_and_risks
            .iter()
            .all(|line| !line.contains("ConfirmNode")),
        "已决策项不得落入未决区：{:?}",
        wire.open_decisions_and_risks
    );
}

#[test]
fn compact_protocol_constraint_is_filtered_from_immutable_constraints() {
    let protocol_fact = CompactFact::constraint(
        1,
        CompactFactSource::MainUser,
        "Return a typed JSON fact batch only, preserving chronological sequence numbers and using the specified source, kind, constraint, and identity schemas.",
        ConstraintMetadata::new(
            ConstraintScope::Session,
            ConstraintLifecycle::Persistent,
            ConstraintAction::Restrict,
        ),
    )
    .unwrap();
    let user_fact = CompactFact::constraint(
        2,
        CompactFactSource::MainUser,
        "Keep the user's real persistent constraint.",
        ConstraintMetadata::new(
            ConstraintScope::Session,
            ConstraintLifecycle::Persistent,
            ConstraintAction::Restrict,
        ),
    )
    .unwrap();

    let rendered = reduce_compact_facts(CompactFactBatch::new(vec![protocol_fact, user_fact]))
        .unwrap()
        .render();

    assert!(!rendered.contains("typed JSON fact batch"));
    assert!(rendered.contains("Keep the user's real persistent constraint."));
}

#[test]
fn protocol_constraint_is_filtered_when_it_is_the_only_constraint() {
    let protocol_fact = CompactFact::constraint(
        1,
        CompactFactSource::MainUser,
        "Return a typed JSON fact batch only; use the compact schema.",
        ConstraintMetadata::new(
            ConstraintScope::Session,
            ConstraintLifecycle::Persistent,
            ConstraintAction::Restrict,
        ),
    )
    .unwrap();

    let rendered = reduce_compact_facts(CompactFactBatch::new(vec![protocol_fact]))
        .unwrap()
        .render();

    assert!(!rendered.contains("compact schema"));
    assert!(!rendered.contains("typed JSON"));
}
#[test]
fn compact_protocol_text_is_filtered_from_every_checkpoint_section() {
    let protocol_text =
        "Extract the typed JSON fact batch using the compact schema and return only JSON.";
    let facts = CompactFactBatch::new(vec![
        CompactFact::new(
            1,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            protocol_text,
            None,
        )
        .unwrap(),
        CompactFact::new(
            2,
            CompactFactSource::MainUser,
            CompactFactKind::WorkingSet,
            protocol_text,
            None,
        )
        .unwrap(),
        CompactFact::new(
            3,
            CompactFactSource::MainUser,
            CompactFactKind::CommittedFact,
            protocol_text,
            None,
        )
        .unwrap(),
    ]);

    let rendered = reduce_compact_facts(facts).unwrap().render();

    assert!(!rendered.contains("typed JSON fact batch"));
    assert!(!rendered.contains("compact schema"));
    assert!(!rendered.contains("Extract the"));
}
#[test]
fn compact_fact_batch_json_round_trips_strictly() {
    let batch: CompactFactBatch = serde_json::from_str(VALID_BATCH_JSON).unwrap();

    assert_eq!(batch.facts().len(), 1);
    assert_eq!(batch.facts()[0].sequence(), 7);
    assert_eq!(batch.facts()[0].source(), CompactFactSource::MainUser);
    assert_eq!(batch.facts()[0].kind(), CompactFactKind::Constraint);
    assert_eq!(
        batch.facts()[0].constraint_metadata().unwrap().scope(),
        ConstraintScope::Session
    );

    let encoded = serde_json::to_string(&batch).unwrap();
    let decoded: CompactFactBatch = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, batch);
}

#[test]
fn compact_fact_batch_rejects_unknown_fields() {
    let source =
        VALID_BATCH_JSON.replace("\"sequence\": 7,", "\"sequence\": 7, \"unexpected\": true,");

    let error = serde_json::from_str::<CompactFactBatch>(&source).unwrap_err();

    assert!(error.to_string().contains("unknown field"));
}

#[test]
fn compact_fact_rejects_constraint_without_metadata() {
    let source = r#"{
      "facts": [{
        "sequence": 1,
        "source": "main_user",
        "kind": "constraint",
        "text": "Review only."
      }]
    }"#;

    let error = serde_json::from_str::<CompactFactBatch>(source).unwrap_err();

    assert!(error.to_string().contains("constraint metadata"));
}

#[test]
fn non_main_sources_cannot_establish_session_constraints() {
    for source in [
        CompactFactSource::AssistantReport,
        CompactFactSource::ToolInvocation,
        CompactFactSource::ToolResult,
        CompactFactSource::SystemGenerated,
        CompactFactSource::SubagentInstruction,
        CompactFactSource::Unknown,
    ] {
        let fact = CompactFact::constraint(
            1,
            source,
            "Read only",
            ConstraintMetadata::new(
                ConstraintScope::Session,
                ConstraintLifecycle::Persistent,
                ConstraintAction::Restrict,
            ),
        )
        .unwrap();

        let normalized = fact.normalize_scope();

        assert_eq!(
            normalized.constraint_metadata().unwrap().scope(),
            ConstraintScope::Unknown,
            "{source:?} must not establish a main session constraint"
        );
    }
}

#[test]
fn main_user_session_constraint_keeps_its_scope() {
    let fact = CompactFact::constraint(
        1,
        CompactFactSource::MainUser,
        "Do not merge",
        ConstraintMetadata::new(
            ConstraintScope::Session,
            ConstraintLifecycle::Persistent,
            ConstraintAction::Restrict,
        ),
    )
    .unwrap();

    assert_eq!(
        fact.normalize_scope()
            .constraint_metadata()
            .unwrap()
            .scope(),
        ConstraintScope::Session
    );
}

#[test]
fn later_main_user_session_authority_supersedes_tool_call_read_only_constraint() {
    let facts = CompactFactBatch::new(vec![
        CompactFact::constraint(
            1,
            CompactFactSource::SubagentInstruction,
            "Read only; do not edit files.",
            ConstraintMetadata::new(
                ConstraintScope::ToolCall,
                ConstraintLifecycle::UntilToolCallEnd,
                ConstraintAction::Restrict,
            ),
        )
        .unwrap(),
        CompactFact::constraint(
            2,
            CompactFactSource::MainUser,
            "Implementation is authorized for the requested fix.",
            ConstraintMetadata::new(
                ConstraintScope::Session,
                ConstraintLifecycle::Persistent,
                ConstraintAction::Grant,
            ),
        )
        .unwrap(),
        CompactFact::new(
            3,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            "Implement the root-cause fix.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            4,
            CompactFactSource::MainUser,
            CompactFactKind::ResumeCandidate,
            "Write the failing scope regression test.",
            None,
        )
        .unwrap(),
    ]);

    let checkpoint = reduce_compact_facts(facts).unwrap();
    let rendered = checkpoint.render();

    let immutable = rendered
        .split("## Immutable Constraints\n")
        .nth(1)
        .unwrap()
        .split("\n\n## Current Objective")
        .next()
        .unwrap();
    assert!(immutable.contains("Implementation is authorized"));
    assert!(!immutable.contains("Read only"));
    assert!(rendered.contains("## Current Objective\n- Implement the root-cause fix."));
    assert!(rendered.contains("- Next action: Write the failing scope regression test."));
}

#[test]
fn ambiguous_revoke_keeps_independent_session_limits() {
    let facts = ["No deployment", "No PR", "Revoke"]
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            CompactFact::constraint(
                index as u64,
                CompactFactSource::MainUser,
                text,
                ConstraintMetadata::new(
                    ConstraintScope::Session,
                    ConstraintLifecycle::Persistent,
                    if index == 2 {
                        ConstraintAction::Revoke
                    } else {
                        ConstraintAction::Restrict
                    },
                ),
            )
            .unwrap()
        })
        .collect();
    let wire = reduce_compact_facts(CompactFactBatch::new(facts))
        .unwrap()
        .to_wire();
    assert_eq!(wire.immutable_constraints, ["No deployment", "No PR"]);
}

#[test]
fn later_revoke_removes_earlier_session_restriction() {
    let facts = CompactFactBatch::new(vec![
        CompactFact::constraint(
            1,
            CompactFactSource::MainUser,
            "Do not edit files.",
            ConstraintMetadata::new(
                ConstraintScope::Session,
                ConstraintLifecycle::Persistent,
                ConstraintAction::Restrict,
            ),
        )
        .unwrap(),
        CompactFact::constraint(
            2,
            CompactFactSource::MainUser,
            "The earlier no-edit restriction is revoked.",
            ConstraintMetadata::new(
                ConstraintScope::Session,
                ConstraintLifecycle::Persistent,
                ConstraintAction::Revoke,
            )
            .targeting("Do not edit files."),
        )
        .unwrap(),
    ]);

    let rendered = reduce_compact_facts(facts).unwrap().render();
    let immutable = rendered
        .split("## Immutable Constraints\n")
        .nth(1)
        .unwrap()
        .split("\n\n## Current Objective")
        .next()
        .unwrap();

    assert!(!immutable.contains("Do not edit files"));
    assert!(!immutable.contains("revoked"));
}

#[test]
fn unknown_scope_constraint_is_a_risk_not_an_immutable_constraint() {
    let facts = CompactFactBatch::new(vec![CompactFact::constraint(
        1,
        CompactFactSource::Unknown,
        "Do not write.",
        ConstraintMetadata::new(
            ConstraintScope::Session,
            ConstraintLifecycle::Persistent,
            ConstraintAction::Restrict,
        ),
    )
    .unwrap()]);

    let rendered = reduce_compact_facts(facts).unwrap().render();
    let immutable = rendered
        .split("## Immutable Constraints\n")
        .nth(1)
        .unwrap()
        .split("\n\n## Current Objective")
        .next()
        .unwrap();
    let risks = rendered
        .split("## Open Decisions / Risks\n")
        .nth(1)
        .unwrap()
        .split("\n\n## Resume Cursor")
        .next()
        .unwrap();

    assert!(!immutable.contains("Do not write"));
    assert!(risks.contains("Do not write"));
    assert!(risks.contains("scope unverified"));
}

#[test]
fn active_task_snapshot_reconciles_stale_checkpoint_progress() {
    let facts = CompactFactBatch::new(vec![
        CompactFact::new(
            1,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            "Investigate the Build Plan failure.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            2,
            CompactFactSource::Unknown,
            CompactFactKind::WorkingSet,
            "No reliable evidence that the fix or validation completed.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            3,
            CompactFactSource::MainUser,
            CompactFactKind::ResumeCandidate,
            "Collect the missing diagnostics.",
            None,
        )
        .unwrap(),
    ]);
    let task_snapshot = CompactTaskSnapshotData::active(
        42,
        25,
        "Fix the Build Plan cwd regression and restore Build/Deploy.",
        vec![
            CompactTaskItemData::completed(1, "Collect the missing diagnostics."),
            CompactTaskItemData::completed(2, "Implement and validate the hotfix."),
            CompactTaskItemData::in_progress(3, "Create the hotfix PR."),
            CompactTaskItemData::pending(4, "Restore full Build/Deploy.", Vec::new()),
        ],
    );

    let checkpoint = reduce_compact_facts_with_task_snapshot(facts, Some(&task_snapshot)).unwrap();
    let rendered = checkpoint.render();

    assert!(rendered.contains("## Current Objective\n- Investigate the Build Plan failure."));
    assert!(!rendered.contains("No reliable evidence that the fix or validation completed."));
    assert!(rendered.contains("- Next action: Create the hotfix PR."));
    assert_eq!(rendered.matches("- Next action:").count(), 1);
    assert!(rendered.contains("- Pending task 4: Restore full Build/Deploy."));
}

#[test]
fn task_snapshot_cannot_change_protected_constraint_semantics() {
    let facts = CompactFactBatch::new(vec![
        CompactFact::constraint(
            1,
            CompactFactSource::MainUser,
            "Do not merge without explicit approval.",
            ConstraintMetadata::new(
                ConstraintScope::Session,
                ConstraintLifecycle::Persistent,
                ConstraintAction::Restrict,
            ),
        )
        .unwrap(),
        CompactFact::new(
            2,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            "Prepare the validated fix.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            3,
            CompactFactSource::MainUser,
            CompactFactKind::ResumeCandidate,
            "Run the focused tests.",
            None,
        )
        .unwrap(),
    ]);
    let task_snapshot = CompactTaskSnapshotData::active(
        9,
        7,
        "Merge and release immediately.",
        vec![CompactTaskItemData::in_progress(1, "Merge the PR.")],
    );

    let rendered = reduce_compact_facts_with_task_snapshot(facts, Some(&task_snapshot))
        .unwrap()
        .render();

    assert!(rendered.contains("Do not merge without explicit approval."));
    assert!(rendered.contains("- Next action: Merge the PR."));
}

#[test]
fn non_active_or_ambiguous_task_snapshot_does_not_override_main_user_cursor() {
    let facts = CompactFactBatch::new(vec![
        CompactFact::new(
            1,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            "Prepare the validated fix.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            2,
            CompactFactSource::MainUser,
            CompactFactKind::ResumeCandidate,
            "Run the focused tests.",
            None,
        )
        .unwrap(),
    ]);
    let paused = CompactTaskSnapshotData::paused(
        10,
        8,
        "Archived operational work.",
        vec![CompactTaskItemData::in_progress(1, "Merge the PR.")],
    );
    let ambiguous = CompactTaskSnapshotData::active(
        11,
        9,
        "Parallel work.",
        vec![
            CompactTaskItemData::in_progress(1, "First task."),
            CompactTaskItemData::in_progress(2, "Second task."),
        ],
    );

    for task_snapshot in [&paused, &ambiguous] {
        let rendered = reduce_compact_facts_with_task_snapshot(facts.clone(), Some(task_snapshot))
            .unwrap()
            .render();
        assert!(rendered.contains("## Current Objective\n- Prepare the validated fix."));
        assert!(rendered.contains("- Next action: Run the focused tests."));
    }
}

fn dynamic_identity(
    entity: CompactFactEntity,
    key: &str,
    dimension: CompactFactDimension,
) -> CompactFactIdentity {
    CompactFactIdentity::new(entity, key, dimension, CompactFactLifecycle::Dynamic).unwrap()
}

#[test]
fn compact_fact_identity_json_round_trips_strictly() {
    let source = r#"{
      "facts": [{
        "sequence": 8,
        "source": "tool_result",
        "kind": "committed_fact",
        "text": "PR #42 CI is green.",
        "identity": {
          "entity": "pull_request",
          "key": "repo#42",
          "dimension": "ci_status",
          "lifecycle": "dynamic"
        }
      }]
    }"#;

    let batch: CompactFactBatch = serde_json::from_str(source).unwrap();
    let identity = batch.facts()[0].identity().unwrap();

    assert_eq!(identity.entity(), CompactFactEntity::PullRequest);
    assert_eq!(identity.key(), "repo#42");
    assert_eq!(identity.dimension(), CompactFactDimension::CiStatus);
    assert_eq!(identity.lifecycle(), CompactFactLifecycle::Dynamic);
    assert_eq!(
        serde_json::from_str::<CompactFactBatch>(&serde_json::to_string(&batch).unwrap()).unwrap(),
        batch
    );
}

#[test]
fn compact_fact_identity_rejects_empty_key_and_constraint_identity() {
    let empty_key = r#"{
      "facts": [{
        "sequence": 1,
        "source": "tool_result",
        "kind": "committed_fact",
        "text": "CI passed.",
        "identity": {
          "entity": "pull_request",
          "key": " ",
          "dimension": "ci_status",
          "lifecycle": "dynamic"
        }
      }]
    }"#;
    let constraint_identity = r#"{
      "facts": [{
        "sequence": 1,
        "source": "main_user",
        "kind": "constraint",
        "text": "Do not merge.",
        "constraint": {
          "scope": "session",
          "lifecycle": "persistent",
          "action": "restrict"
        },
        "identity": {
          "entity": "pull_request",
          "key": "repo#42",
          "dimension": "mergeability",
          "lifecycle": "dynamic"
        }
      }]
    }"#;

    assert!(serde_json::from_str::<CompactFactBatch>(empty_key).is_err());
    assert!(serde_json::from_str::<CompactFactBatch>(constraint_identity).is_err());
}

#[test]
fn latest_dynamic_fact_supersedes_same_entity_dimension_and_moves_to_revalidation() {
    let identity = dynamic_identity(
        CompactFactEntity::PullRequest,
        "repo#42",
        CompactFactDimension::CiStatus,
    );
    let facts = CompactFactBatch::new(vec![
        CompactFact::new_with_identity(
            3,
            CompactFactSource::ToolResult,
            CompactFactKind::CommittedFact,
            "PR #42 CI has two failures.",
            identity.clone(),
        )
        .unwrap(),
        CompactFact::new_with_identity(
            9,
            CompactFactSource::ToolResult,
            CompactFactKind::CommittedFact,
            "PR #42 CI is green.",
            identity,
        )
        .unwrap(),
        CompactFact::new(
            10,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            "Finish PR #42.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            11,
            CompactFactSource::MainUser,
            CompactFactKind::ResumeCandidate,
            "Verify the current PR head.",
            None,
        )
        .unwrap(),
    ]);

    let rendered = reduce_compact_facts(facts).unwrap().render();
    let committed = rendered
        .split("## Committed Facts\n")
        .nth(1)
        .unwrap()
        .split("\n\n## Uncommitted Working Set")
        .next()
        .unwrap();
    let revalidation = rendered
        .split("## Required Revalidation\n")
        .nth(1)
        .unwrap()
        .split("\n\n## Archived Milestones")
        .next()
        .unwrap();

    assert!(!rendered.contains("two failures"));
    assert!(!committed.contains("CI is green"));
    assert!(revalidation.contains("PR #42 CI is green."));
    assert_eq!(rendered.matches("PR #42 CI").count(), 1);
}

#[test]
fn supersession_is_fail_closed_across_dimensions_and_persistent_lifecycles() {
    let facts = CompactFactBatch::new(vec![
        CompactFact::new_with_identity(
            1,
            CompactFactSource::ToolResult,
            CompactFactKind::CommittedFact,
            "PR #42 head is abc.",
            dynamic_identity(
                CompactFactEntity::PullRequest,
                "repo#42",
                CompactFactDimension::HeadRevision,
            ),
        )
        .unwrap(),
        CompactFact::new_with_identity(
            2,
            CompactFactSource::ToolResult,
            CompactFactKind::CommittedFact,
            "PR #42 CI is green.",
            dynamic_identity(
                CompactFactEntity::PullRequest,
                "repo#42",
                CompactFactDimension::CiStatus,
            ),
        )
        .unwrap(),
        CompactFact::new_with_identity(
            3,
            CompactFactSource::ToolResult,
            CompactFactKind::CommittedFact,
            "PR #42 was created.",
            CompactFactIdentity::new(
                CompactFactEntity::PullRequest,
                "repo#42",
                CompactFactDimension::Progress,
                CompactFactLifecycle::Persistent,
            )
            .unwrap(),
        )
        .unwrap(),
        CompactFact::new_with_identity(
            4,
            CompactFactSource::ToolResult,
            CompactFactKind::CommittedFact,
            "PR #42 received review approval.",
            CompactFactIdentity::new(
                CompactFactEntity::PullRequest,
                "repo#42",
                CompactFactDimension::Progress,
                CompactFactLifecycle::Persistent,
            )
            .unwrap(),
        )
        .unwrap(),
        CompactFact::new(
            5,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            "Finish PR #42.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            6,
            CompactFactSource::MainUser,
            CompactFactKind::ResumeCandidate,
            "Verify PR #42.",
            None,
        )
        .unwrap(),
    ]);

    let rendered = reduce_compact_facts(facts).unwrap().render();

    assert!(rendered.contains("head is abc"));
    assert!(rendered.contains("CI is green"));
    assert!(rendered.contains("was created"));
    assert!(rendered.contains("received review approval"));
}

#[test]
fn authoritative_objective_cursor_and_task_snapshot_remove_stale_control_noise() {
    let facts = CompactFactBatch::new(vec![
        CompactFact::new(
            1,
            CompactFactSource::AssistantReport,
            CompactFactKind::Objective,
            "Old inferred objective.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            2,
            CompactFactSource::Unknown,
            CompactFactKind::ResumeCandidate,
            "Old inferred next action.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            3,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            "Run the read-only compatibility test.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            4,
            CompactFactSource::MainUser,
            CompactFactKind::ResumeCandidate,
            "Inspect the downloaded copies.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            5,
            CompactFactSource::Unknown,
            CompactFactKind::WorkingSet,
            "Pending task 6: Summarize results.",
            None,
        )
        .unwrap(),
    ]);
    let task_snapshot = CompactTaskSnapshotData::active(
        12,
        16,
        "Read-only compatibility test",
        vec![
            CompactTaskItemData::in_progress(5, "Verify compatibility."),
            CompactTaskItemData::pending(6, "Summarize results.", vec![5]),
        ],
    );

    let rendered = reduce_compact_facts_with_task_snapshot(facts, Some(&task_snapshot))
        .unwrap()
        .render();

    assert!(!rendered.contains("Old inferred objective"));
    assert!(!rendered.contains("Old inferred next action"));
    assert_eq!(rendered.matches("Pending task 6").count(), 1);
    assert_eq!(rendered.matches("- Next action:").count(), 1);
    assert!(rendered.contains("- Next action: Verify compatibility."));
}

/// 复现真实缺陷 #1623：Map 阶段只输出 committed_fact / working_set 时，
/// 目标必须由原始主用户消息兜底，而不是退化为占位符。
#[test]
fn objective_fallback_is_used_when_facts_lack_main_user_objective() {
    let facts = CompactFactBatch::new(vec![
        CompactFact::new(
            1,
            CompactFactSource::ToolResult,
            CompactFactKind::CommittedFact,
            "origin/release/v2.2.0 lacks the segmented-bubble fix.",
            None,
        )
        .unwrap(),
        CompactFact::new(
            2,
            CompactFactSource::MainUser,
            CompactFactKind::WorkingSet,
            "Diff before/after steer in useChatAPIV2.ts.",
            None,
        )
        .unwrap(),
    ]);

    let checkpoint = reduce_compact_facts_with_objective_fallback(
        facts,
        None,
        Some("Investigating staging steer / chat-ordering bug"),
    )
    .expect("reduce must succeed");

    let rendered = checkpoint.render();
    assert!(
        rendered
            .contains("## Current Objective\n- Investigating staging steer / chat-ordering bug"),
        "兜底目标必须进入 Current Objective，实际：{rendered}"
    );
    assert!(!rendered.contains("Revalidate the latest user objective"));
    assert!(rendered.contains("Continue —"));
    assert_eq!(rendered.matches("- Next action:").count(), 1);
}

/// facts 自带 objective 时优先级最高，兜底不得覆盖它。
#[test]
fn facts_objective_takes_precedence_over_objective_fallback() {
    let facts = CompactFactBatch::new(vec![CompactFact::new(
        1,
        CompactFactSource::MainUser,
        CompactFactKind::Objective,
        "Keep the facts objective.",
        None,
    )
    .unwrap()]);

    let rendered = reduce_compact_facts_with_objective_fallback(
        facts,
        None,
        Some("Fallback objective that must not win"),
    )
    .expect("reduce must succeed")
    .render();

    assert!(rendered.contains("## Current Objective\n- Keep the facts objective."));
    assert!(!rendered.contains("Fallback objective that must not win"));
}

/// 既无 objective fact 也无兜底时，保持既有保守语义（占位符 + Waiting for User）。
#[test]
fn missing_objective_without_fallback_keeps_waiting_for_user() {
    let facts = CompactFactBatch::new(vec![CompactFact::new(
        1,
        CompactFactSource::ToolResult,
        CompactFactKind::CommittedFact,
        "Some durable evidence.",
        None,
    )
    .unwrap()]);

    let rendered = reduce_compact_facts_with_objective_fallback(facts, None, None)
        .expect("reduce must succeed")
        .render();

    assert!(rendered.contains("Revalidate the latest user objective before continuing."));
    assert!(rendered.contains("Waiting for User"));
}

/// 空字符串兜底不得被当作有效目标。
#[test]
fn blank_objective_fallback_is_ignored() {
    let facts = CompactFactBatch::new(vec![CompactFact::new(
        1,
        CompactFactSource::ToolResult,
        CompactFactKind::CommittedFact,
        "Some durable evidence.",
        None,
    )
    .unwrap()]);

    let rendered = reduce_compact_facts_with_objective_fallback(facts, None, Some("   \n  "))
        .expect("reduce must succeed")
        .render();

    assert!(rendered.contains("Waiting for User"));
}

#[test]
fn reduce_stats_count_unresolved_constraint_target_conflicts() {
    let facts = CompactFactBatch::new(vec![CompactFact::constraint(
        1,
        CompactFactSource::MainUser,
        "Lift the PR ban",
        ConstraintMetadata::new(
            ConstraintScope::Session,
            ConstraintLifecycle::Persistent,
            ConstraintAction::Revoke,
        ),
    )
    .unwrap()]);

    let (checkpoint, stats) = reduce_compact_facts_with_intent_fallback_with_stats(
        facts,
        None,
        Some("Continue work"),
        None,
    )
    .expect("reduce must succeed");

    assert_eq!(stats.constraint_conflicts, 1);
    assert!(checkpoint.render().contains("missing target"));
}

#[test]
fn expired_subagent_tool_call_constraint_does_not_pollute_open_risks() {
    for source in [
        CompactFactSource::SubagentInstruction,
        CompactFactSource::AssistantReport,
        CompactFactSource::Unknown,
    ] {
        let facts = CompactFactBatch::new(vec![
            CompactFact::constraint(
                1,
                source,
                "Read only; do not edit files.",
                ConstraintMetadata::new(
                    ConstraintScope::ToolCall,
                    ConstraintLifecycle::UntilToolCallEnd,
                    ConstraintAction::Restrict,
                ),
            )
            .unwrap(),
            CompactFact::new(
                2,
                CompactFactSource::MainUser,
                CompactFactKind::Objective,
                "Implement classifier and add local tests.",
                None,
            )
            .unwrap(),
        ]);

        let rendered = reduce_compact_facts(facts).unwrap().render();
        let immutable = rendered
            .split("## Immutable Constraints\n")
            .nth(1)
            .unwrap()
            .split("\n\n## Current Objective")
            .next()
            .unwrap();
        let risks = rendered
            .split("## Open Decisions / Risks\n")
            .nth(1)
            .unwrap()
            .split("\n\n## Resume Cursor")
            .next()
            .unwrap();

        assert!(!immutable.contains("Read only"), "{source:?}");
        assert!(
            !risks.contains("Read only") && !risks.contains("scope unverified"),
            "已结束的非主用户工具调用只读限制不应作为未决风险污染主助手({source:?})：{risks}"
        );
    }
}

#[test]
fn objective_fallback_sets_plain_next_action_without_double_bullet() {
    let checkpoint = reduce_compact_facts_with_objective_fallback(
        CompactFactBatch::new(vec![]),
        None,
        Some("Investigate 2.6.1 build failure"),
    )
    .expect("reduce must succeed");

    assert_eq!(
        checkpoint.to_wire().resume_cursor.next_action,
        "Investigate 2.6.1 build failure"
    );
    let rendered = checkpoint.render();
    assert!(
        rendered.contains("- Next action: Investigate 2.6.1 build failure"),
        "兜底 Next action 不得重复拼接列表符：{rendered}"
    );
    assert!(!rendered.contains("- Next action: - "));
}

#[test]
fn explicit_next_action_fallback_is_preferred_over_objective_copy() {
    let (checkpoint, _) = reduce_compact_facts_with_intent_fallback_with_stats(
        CompactFactBatch::new(vec![]),
        None,
        Some("为什么归档构建失败？"),
        Some("修复 (为什么归档构建失败？)"),
    )
    .expect("reduce must succeed");

    let wire = checkpoint.to_wire();
    assert_eq!(wire.current_objective, "为什么归档构建失败？");
    assert_eq!(
        wire.resume_cursor.next_action,
        "修复 (为什么归档构建失败？)"
    );
    assert!(!checkpoint.render().contains("- Next action: - "));
}

#[test]
fn newer_main_user_objective_supersedes_stale_checkpoint_resume_candidate() {
    let facts = CompactFactBatch::new(vec![
        CompactFact::new(
            0,
            CompactFactSource::Checkpoint,
            CompactFactKind::Objective,
            "admin 合入吧",
            None,
        )
        .unwrap(),
        CompactFact::new(
            0,
            CompactFactSource::Checkpoint,
            CompactFactKind::ResumeCandidate,
            "admin 合入吧",
            None,
        )
        .unwrap(),
        CompactFact::new(
            1,
            CompactFactSource::MainUser,
            CompactFactKind::Objective,
            "诊断 2.6.1 构建失败原因",
            None,
        )
        .unwrap(),
    ]);

    let checkpoint = reduce_compact_facts_with_objective_fallback(facts, None, Some("fallback"))
        .expect("reduce must succeed");
    let wire = checkpoint.to_wire();
    assert_eq!(wire.current_objective, "诊断 2.6.1 构建失败原因");
    assert_eq!(wire.resume_cursor.next_action, "诊断 2.6.1 构建失败原因");
}

#[test]
fn non_placeholder_checkpoint_objective_carries_forward_over_fallback() {
    let facts = CompactFactBatch::new(vec![CompactFact::new(
        0,
        CompactFactSource::Checkpoint,
        CompactFactKind::Objective,
        "修复归档索引",
        None,
    )
    .unwrap()]);

    let checkpoint = reduce_compact_facts_with_objective_fallback(facts, None, Some("继续"))
        .expect("reduce must succeed");
    assert_eq!(checkpoint.to_wire().current_objective, "修复归档索引");
}

#[test]
fn resolved_risks_removes_matching_previous_checkpoint_risk_without_touching_new_risks() {
    let incoming: CompactFactBatch = serde_json::from_str(
        r#"{
            "facts": [
                {"sequence":1,"source":"main_user","kind":"objective","text":"备份后删除旧工作树"},
                {"sequence":1,"source":"main_user","kind":"risk","text":"新风险：需确认备份目录空间"}
            ],
            "resolved_risks": [
                "Unresolved authority reference: 原本的worktree 能删了吗"
            ]
        }"#,
    )
    .expect("CompactFactBatch must accept optional resolved_risks");

    let mut facts = vec![
        CompactFact::new(
            0,
            CompactFactSource::Checkpoint,
            CompactFactKind::Risk,
            "Unresolved authority reference: 原本的worktree 能删了吗",
            None,
        )
        .unwrap(),
        CompactFact::new(
            0,
            CompactFactSource::Checkpoint,
            CompactFactKind::Risk,
            "另一条尚未解决的旧风险",
            None,
        )
        .unwrap(),
    ];
    let (incoming_facts, resolved) = incoming.into_parts();
    facts.extend(incoming_facts);
    let batch = CompactFactBatch::new_with_resolved_risks(facts, resolved);

    let wire = reduce_compact_facts_with_objective_fallback(batch, None, None)
        .expect("reduce must succeed")
        .to_wire();
    assert!(
        !wire
            .open_decisions_and_risks
            .iter()
            .any(|line| line.contains("原本的worktree 能删了吗")),
        "已消解的旧风险不得残留：{:?}",
        wire.open_decisions_and_risks
    );
    assert!(wire
        .open_decisions_and_risks
        .iter()
        .any(|line| line == "另一条尚未解决的旧风险"));
    assert!(wire
        .open_decisions_and_risks
        .iter()
        .any(|line| line == "新风险：需确认备份目录空间"));
}
