use super::{invalid_id, parse_id, validate_v2_ids, TaskSnapshotCodecError};

pub(super) fn validate_v3_ids(value: &serde_json::Value) -> Result<(), TaskSnapshotCodecError> {
    validate_v2_ids(value)?;
    let Some(tracking) = value.get("tracking").and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    if let Some(focus) = tracking.get("focus") {
        if !focus.is_null() {
            check_id_value(focus, "tracking.focus", false)?;
        }
    }
    if let Some(last_goal) = tracking.get("last_goal") {
        check_id_value(last_goal, "tracking.last_goal", true)?;
    }
    if let Some(goals) = tracking.get("goals").and_then(serde_json::Value::as_array) {
        for (index, goal) in goals.iter().enumerate() {
            let Some(goal) = goal.as_object() else {
                continue;
            };
            let field = format!("tracking.goals[{index}]");
            check_required_ids(
                goal,
                &field,
                &[
                    ("id", &field, false),
                    ("batch", &field, false),
                    ("requirement", &field, true),
                    ("revision", &field, true),
                ],
            )?;
            if let Some(corrections) = goal
                .get("corrections")
                .and_then(serde_json::Value::as_array)
            {
                for (i, item) in corrections.iter().enumerate() {
                    if let Some(item) = item.as_object() {
                        check_required_ids(
                            item,
                            &format!("{field}.corrections[{i}]"),
                            &[("revision", &format!("{field}.corrections[{i}]"), true)],
                        )?;
                    }
                }
            }
            if let Some(evidence) = goal.get("evidence").and_then(serde_json::Value::as_array) {
                validate_sources_ids(evidence, &format!("{field}.evidence"))?;
            }
            if let Some(proofs) = goal
                .get("eligible_proofs")
                .and_then(serde_json::Value::as_array)
            {
                for (i, item) in proofs.iter().enumerate() {
                    if let Some(item) = item.as_object() {
                        check_required_ids(
                            item,
                            &format!("{field}.eligible_proofs[{i}]"),
                            &[("task_id", &format!("{field}.eligible_proofs[{i}]"), false)],
                        )?;
                    }
                }
            }
        }
    }
    if let Some(tasks) = tracking
        .get("tracked_tasks")
        .and_then(serde_json::Value::as_array)
    {
        for (index, task) in tasks.iter().enumerate() {
            let Some(task) = task.as_object() else {
                continue;
            };
            let field = format!("tracking.tracked_tasks[{index}]");
            check_required_ids(
                task,
                &field,
                &[
                    ("task_id", &field, false),
                    ("goal", &field, false),
                    ("revision", &field, true),
                ],
            )?;
            if let Some(merged) = task.get("merged_into") {
                if !merged.is_null() {
                    check_id_value(merged, &format!("{field}.merged_into"), false)?;
                }
            }
            if let Some(corrections) = task
                .get("corrections")
                .and_then(serde_json::Value::as_array)
            {
                for (i, item) in corrections.iter().enumerate() {
                    if let Some(item) = item.as_object() {
                        check_required_ids(
                            item,
                            &format!("{field}.corrections[{i}]"),
                            &[("revision", &format!("{field}.corrections[{i}]"), true)],
                        )?;
                    }
                }
            }
            if let Some(evidence) = task.get("evidence").and_then(serde_json::Value::as_array) {
                validate_sources_ids(evidence, &format!("{field}.evidence"))?;
            }
        }
    }
    if let Some(applied) = tracking
        .get("applied")
        .and_then(serde_json::Value::as_array)
    {
        for (index, item) in applied.iter().enumerate() {
            let field = format!("tracking.applied[{index}]");
            let Some(item) = item.as_object() else {
                continue;
            };
            if let Some(proposal) = item.get("proposal").and_then(serde_json::Value::as_object) {
                check_required_ids(
                    proposal,
                    &format!("{field}.proposal"),
                    &[("base", &format!("{field}.proposal"), true)],
                )?;
                if let Some(changes) = proposal
                    .get("changes")
                    .and_then(serde_json::Value::as_array)
                {
                    for (i, change) in changes.iter().enumerate() {
                        if let Some(change) =
                            change.get("change").and_then(serde_json::Value::as_object)
                        {
                            validate_change_ids(
                                change,
                                &format!("{field}.proposal.changes[{i}].change"),
                            )?;
                        }
                    }
                }
            }
            if let Some(sources) = item.get("sources").and_then(serde_json::Value::as_array) {
                validate_sources_ids(sources, &format!("{field}.sources"))?;
            }
            if let Some(effects) = item.get("effects").and_then(serde_json::Value::as_array) {
                for (i, effect) in effects.iter().enumerate() {
                    let effect_field = format!("{field}.effects[{i}]");
                    let Some(target) = effect.get("target").and_then(serde_json::Value::as_object)
                    else {
                        continue;
                    };
                    if let Some(id) = target.get("id") {
                        check_id_value(id, &format!("{effect_field}.target.id"), false)?;
                    }
                }
            }
            for name in ["goal_locals", "task_locals"] {
                if let Some(bindings) = item.get(name).and_then(serde_json::Value::as_array) {
                    for (i, binding) in bindings.iter().enumerate() {
                        let binding_field = format!("{field}.{name}[{i}]");
                        if let Some(id) = binding.get("id") {
                            check_id_value(id, &format!("{binding_field}.id"), false)?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn check_required_ids(
    object: &serde_json::Map<String, serde_json::Value>,
    _prefix: &str,
    fields: &[(&str, &str, bool)],
) -> Result<(), TaskSnapshotCodecError> {
    for (name, base, allow_zero) in fields {
        if let Some(value) = object.get(*name) {
            let field = if base.is_empty() {
                (*name).to_owned()
            } else {
                format!("{base}.{name}")
            };
            check_id_value(value, &field, *allow_zero)?;
        }
    }
    Ok(())
}

fn check_id_value(
    value: &serde_json::Value,
    field: &str,
    allow_zero: bool,
) -> Result<(), TaskSnapshotCodecError> {
    let raw = value
        .as_str()
        .ok_or_else(|| invalid_id(field, &value.to_string()))?;
    parse_id(raw, field, allow_zero)?;
    Ok(())
}

fn validate_sources_ids(
    sources: &[serde_json::Value],
    field: &str,
) -> Result<(), TaskSnapshotCodecError> {
    for (index, source) in sources.iter().enumerate() {
        let Some(kind) = source.get("kind").and_then(serde_json::Value::as_object) else {
            continue;
        };
        let path = format!("{field}[{index}].kind");
        let kind_type = kind.get("type").and_then(serde_json::Value::as_str);
        match kind_type {
            Some("execution_started" | "blocker" | "counterexample") => {
                check_required_ids(
                    kind,
                    &path,
                    &[
                        ("goal", &path, false),
                        ("task", &path, false),
                        ("requirement", &path, true),
                    ],
                )?;
            }
            Some("verified") => {
                check_required_ids(
                    kind,
                    &path,
                    &[
                        ("goal", &path, false),
                        ("task", &path, false),
                        ("requirement", &path, true),
                    ],
                )?;
            }
            Some("same_work") => {
                check_required_ids(
                    kind,
                    &path,
                    &[("keep", &path, false), ("remove", &path, false)],
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_change_ids(
    change: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<(), TaskSnapshotCodecError> {
    for name in ["goal", "task", "blocked_by", "keep", "remove"] {
        let Some(reference) = change.get(name).and_then(serde_json::Value::as_object) else {
            continue;
        };
        if reference.get("kind").and_then(serde_json::Value::as_str) == Some("existing") {
            if let Some(id) = reference.get("id") {
                check_id_value(id, &format!("{field}.{name}.existing.id"), false)?;
            }
        }
    }
    Ok(())
}
