use runtime::composition::AnalysisBatch;
use serde_json::{json, Value};
use task::tracking::SourceKind;

/// Opaque, one-based source numbers are valid only within this frozen batch.
/// Never send run, execution or storage identifiers to the model.
pub(super) fn encode(batch: &AnalysisBatch) -> String {
    let goals: Vec<_> = batch
        .goals
        .iter()
        .map(|g| {
            json!({
                "goal": g.id.0, "text": g.description, "criteria": g.criteria,
                "status": format!("{:?}", g.status), "requirement": g.requirement,
            })
        })
        .collect();
    let tasks: Vec<_> = batch.tasks.iter().map(|t| json!({
        "task": t.id, "goal": t.goal.0, "text": t.subject, "status": format!("{:?}", t.phase),
    })).collect();
    let facts: Vec<_> = batch
        .facts
        .iter()
        .enumerate()
        .map(|(i, fact)| {
            let (mut value, uses) = match &fact.source.kind {
                SourceKind::UserRequest => (
                    json!({"kind":"user", "text":fact.source.summary}),
                    "plan",
                ),
                SourceKind::Verified {
                    goal,
                    task,
                    requirement,
                    ..
                } => (
                    json!({
                        "kind":"verified", "goal":goal.0, "task":task, "requirement":requirement,
                    }),
                    "complete_named",
                ),
                SourceKind::Counterexample {
                    goal,
                    task,
                    requirement,
                } => (
                    json!({
                        "kind":"counterexample", "goal":goal.0, "task":task, "requirement":requirement,
                    }),
                    "reopen_named",
                ),
                SourceKind::ExecutionStarted(t) | SourceKind::Blocker(t) => (
                    json!({
                        "kind": if matches!(&fact.source.kind, SourceKind::Blocker(_)) {"blocker"} else {"started"},
                        "goal":t.goal.0, "task":t.task, "requirement":t.requirement,
                    }),
                    if matches!(&fact.source.kind, SourceKind::Blocker(_)) {
                        "block_named"
                    } else {
                        "start_named"
                    },
                ),
                SourceKind::SameWork { keep, remove } => (
                    json!({"kind":"same_work", "task": keep, "remove": remove}),
                    "merge_named",
                ),
                // No free-form tool, assistant or background result can authorize an operation.
                SourceKind::EditSucceeded | SourceKind::AgentExited | SourceKind::ModelReport => {
                    (json!({"kind":"report"}), "none")
                }
            };
            value["use"] = Value::from(uses);
            if uses != "none" {
                // Opaque, one-based source numbers follow the frozen fact order.
                // Non-authorizing facts deliberately carry no src to copy.
                value["src"] = Value::from(i + 1);
            }
            value
        })
        .collect();
    json!({"base":batch.base, "range":[batch.first,batch.through], "focus":batch.focus.map(|g| g.0),
        "goals":goals, "tasks":tasks, "facts":facts, "later":batch.later_requests,
        "incomplete":batch.later_requests_omitted})
    .to_string()
}
