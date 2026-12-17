use super::TaskMode;
use crate::config::{
    domain::{
        merge::{apply_patch, ConfigPatch},
        snapshot::ConfigSnapshot,
    },
    Config,
};

#[test]
fn task_defaults_and_layered_overrides_are_independent() {
    let default = Config::default();
    assert_eq!(default.task.mode, TaskMode::Off);
    assert!(!default.task.allow_cloud && !default.task.allow_llm && !default.task.allow_systemone);
    let global: ConfigPatch = serde_json::from_str(r#"{"task":{"mode":"auto","allow_llm":true,"model":"small/tiny","session_token_budget":50}}"#).unwrap();
    assert!(!global.is_empty());
    let project =
        serde_json::from_str(r#"{"task":{"session_token_budget":0,"allow_llm":false}}"#).unwrap();
    let effective = apply_patch(apply_patch(default, global), project);
    let snapshot = ConfigSnapshot::new(effective.clone());
    assert_eq!(snapshot.task().mode, TaskMode::Auto);
    assert_eq!(snapshot.task().model.as_deref(), Some("small/tiny"));
    assert_eq!(snapshot.task().session_token_budget, 0);
    assert!(!snapshot.task().allow_llm);
    let clear = serde_json::from_str(r#"{"task":{"model":null}}"#).unwrap();
    assert_eq!(apply_patch(effective, clear).task.model, None);
    assert!(serde_json::from_str::<ConfigPatch>(r#"{"task":{"mode":"always"}}"#).is_err());
}
