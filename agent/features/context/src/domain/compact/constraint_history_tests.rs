use super::*;
use crate::domain::compact::reduce_compact_facts;

fn limit(sequence: u64, text: &str) -> CompactFact {
    CompactFact::constraint(
        sequence,
        CompactFactSource::MainUser,
        text,
        ConstraintMetadata::new(
            ConstraintScope::Session,
            ConstraintLifecycle::Persistent,
            ConstraintAction::Restrict,
        ),
    )
    .unwrap()
}

#[test]
fn fabricated_or_partial_user_evidence_never_becomes_authority() {
    let mut assistant = Message::user("Never open PR");
    assistant.role = Role::Assistant;
    let messages = [
        assistant,
        Message::system_generated_user("Never deploy"),
        Message::user("Do not deploy"),
    ];
    let verified = verify_sources(
        CompactFactBatch::new(vec![
            limit(1, "Never open PR"),
            limit(2, "Never deploy"),
            limit(3, "deploy"),
            limit(4, "out of bounds"),
        ]),
        &messages,
    );
    assert!(reduce_compact_facts(verified)
        .unwrap()
        .to_wire()
        .immutable_constraints
        .is_empty());
}

#[test]
fn assistant_plan_cannot_be_relabelled_as_user_decision() {
    let mut plan = Message::user("Open a PR");
    plan.role = Role::Assistant;
    let messages = [Message::user("Review the diff"), plan];
    let batch: CompactFactBatch = serde_json::from_str(
        r#"{"facts":[
        {"sequence":1,"source":"main_user","kind":"decision","text":"Open a PR"},
        {"sequence":1,"source":"main_user","kind":"decision","text":"Review the diff"}
    ]}"#,
    )
    .unwrap();
    let wire = reduce_compact_facts(verify_sources(batch, &messages))
        .unwrap()
        .to_wire();
    assert_eq!(wire.committed_decisions, ["Review the diff"]);
    assert!(wire
        .open_decisions_and_risks
        .iter()
        .any(|line| line.contains("Open a PR")));
}

#[test]
fn targeted_revocation_survives_ten_compactions() {
    let messages = [
        Message::user("No production changes"),
        Message::user("No PR"),
        Message::user("Lift the PR ban"),
    ];
    let revoke = serde_json::from_str(r#"{"sequence":3,"source":"main_user","kind":"constraint","text":"Lift the PR ban","constraint":{"scope":"session","lifecycle":"persistent","action":"revoke","target":"No PR"}}"#).unwrap();
    let mut facts = verify_sources(
        CompactFactBatch::new(vec![
            limit(1, "No production changes"),
            limit(2, "No PR"),
            revoke,
        ]),
        &messages,
    );
    for _round in 0..10 {
        let checkpoint = reduce_compact_facts(facts).unwrap();
        let wire = checkpoint.to_wire();
        assert_eq!(wire.immutable_constraints.len(), 1);
        let (text, metadata) = restore_constraint(&wire.immutable_constraints[0]).unwrap();
        assert_eq!(text, "No production changes");
        assert_eq!(metadata.evidence(), Some(1));
        assert_eq!(metadata.action(), ConstraintAction::Restrict);
        facts = CompactFactBatch::new(vec![CompactFact::constraint(
            1,
            CompactFactSource::Checkpoint,
            text,
            metadata,
        )
        .unwrap()]);
    }
}
