use crate::domain::compact::{
    CompactFact, CompactFactEntity, CompactFactIdentity, CompactFactKind, CompactFactLifecycle,
    CompactFactSource, ConstraintAction, ConstraintLifecycle, ConstraintMetadata, ConstraintScope,
    ContinuationCheckpoint, ContinuationCheckpointWire, ContinuationStatus, ResumeCursorWire,
};

use super::*;

fn identity(key: &str, lifecycle: CompactFactLifecycle) -> CompactFactIdentity {
    CompactFactIdentity::new(
        CompactFactEntity::PullRequest,
        key,
        crate::domain::compact::CompactFactDimension::Status,
        lifecycle,
    )
    .expect("identity")
}

fn dynamic_fact(sequence: u64, key: &str, text: &str) -> CompactFact {
    CompactFact::new_with_identity(
        sequence,
        CompactFactSource::AssistantReport,
        CompactFactKind::CommittedFact,
        text,
        identity(key, CompactFactLifecycle::Dynamic),
    )
    .expect("dynamic fact")
}

fn plain_fact(sequence: u64, text: &str) -> CompactFact {
    CompactFact::new(
        sequence,
        CompactFactSource::MainUser,
        CompactFactKind::CommittedFact,
        text,
        None,
    )
    .expect("plain fact")
}

fn constraint_fact(sequence: u64, text: &str) -> CompactFact {
    CompactFact::constraint(
        sequence,
        CompactFactSource::MainUser,
        text,
        ConstraintMetadata::new(
            ConstraintScope::Session,
            ConstraintLifecycle::UntilTaskEnd,
            ConstraintAction::Restrict,
        ),
    )
    .expect("constraint fact")
}

fn checkpoint(objective: &str, next_action: &str) -> ContinuationCheckpoint {
    ContinuationCheckpoint::try_from(ContinuationCheckpointWire {
        immutable_constraints: vec![],
        current_objective: objective.to_string(),
        committed_facts: vec![],
        uncommitted_working_set: vec![],
        open_decisions_and_risks: vec![],
        resume_cursor: ResumeCursorWire {
            context: vec![],
            next_action: next_action.to_string(),
            prohibited_actions: vec![],
        },
        required_revalidation: vec![],
        committed_decisions: vec![],
        archived_milestones: vec![],
        continuation_status: ContinuationStatus::Continue,
        continuation_reason: String::new(),
    })
    .expect("checkpoint")
}

#[test]
fn same_identity_keeps_latest_sequence() {
    let facts = vec![
        dynamic_fact(1, "#14285", "PR #14285 is open and unmerged"),
        dynamic_fact(2, "#14285", "PR #14285 was merged"),
    ];
    let (facts, stats) = consolidate_facts(facts);
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].sequence(), 2);
    assert_eq!(facts[0].text(), "PR #14285 was merged");
    assert_eq!(stats.collapsed_by_identity, 1);
    assert_eq!(stats.conflicts, 1);
}

#[test]
fn ephemeral_fact_is_dropped() {
    let fact = CompactFact::new_with_identity(
        1,
        CompactFactSource::ToolResult,
        CompactFactKind::WorkingSet,
        "CI watch bgp_096uJ9exrBw observed 39 checks",
        identity("#14285", CompactFactLifecycle::Ephemeral),
    )
    .expect("ephemeral fact");
    let (facts, stats) = consolidate_facts(vec![fact]);
    assert!(facts.is_empty());
    assert_eq!(stats.dropped_ephemeral, 1);
}

#[test]
fn persistent_fact_is_not_collapsed() {
    let first = CompactFact::new_with_identity(
        1,
        CompactFactSource::MainUser,
        CompactFactKind::Decision,
        "keep imageFrom",
        identity("#2000", CompactFactLifecycle::Persistent),
    )
    .expect("persistent fact");
    let second = CompactFact::new_with_identity(
        2,
        CompactFactSource::MainUser,
        CompactFactKind::Decision,
        "keep imageFrom and sidecars",
        identity("#2000", CompactFactLifecycle::Persistent),
    )
    .expect("persistent fact");
    let (facts, stats) = consolidate_facts(vec![first, second]);
    assert_eq!(facts.len(), 2);
    assert_eq!(stats.collapsed_by_identity, 0);
}

#[test]
fn fact_without_identity_is_preserved() {
    let (facts, stats) = consolidate_facts(vec![plain_fact(1, "note without identity")]);
    assert_eq!(facts.len(), 1);
    assert_eq!(stats.collapsed_by_identity, 0);
}

#[test]
fn task_constraint_cannot_repopulate_empty_session_constraints() {
    let checkpoint = crate::domain::compact::reduce_compact_facts(
        crate::domain::compact::CompactFactBatch::new(vec![constraint_fact(
            1,
            "Do not delete anything related to ECS",
        )]),
    )
    .unwrap();
    let updated = apply_summary_invariants(checkpoint);
    let wire = updated.to_wire();
    assert!(wire.immutable_constraints.is_empty());
}

#[test]
fn resume_cursor_drift_is_overridden() {
    let checkpoint = checkpoint(
        "Implement realtime-edge deployment (#15000)",
        "rewrite #12134 to only core-api scope then close it",
    );
    let updated = apply_summary_invariants(checkpoint);
    let wire = updated.to_wire();
    assert!(
        wire.resume_cursor.next_action.starts_with("Continue:"),
        "存在显式编号冲突的 next action 应被 objective 覆盖：{}",
        wire.resume_cursor.next_action
    );
}

#[test]
fn short_next_action_without_lexical_overlap_is_preserved() {
    let checkpoint = checkpoint(
        "issue 推进方法已更新；若当前只优化双 app，则开 sub issue",
        "先开pr",
    );
    let updated = apply_summary_invariants(checkpoint);
    assert_eq!(updated.to_wire().resume_cursor.next_action, "先开pr");
}

#[test]
fn aligned_resume_cursor_is_kept() {
    let checkpoint = checkpoint(
        "Implement realtime-edge deployment validation",
        "Continue validating realtime-edge deployment",
    );
    let updated = apply_summary_invariants(checkpoint);
    let wire = updated.to_wire();
    assert_eq!(
        wire.resume_cursor.next_action,
        "Continue validating realtime-edge deployment"
    );
}
