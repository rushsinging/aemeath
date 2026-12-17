//! ConfigAppService（adapters 层 port 实现）测试。
use super::*;
use crate::adapters::ConfigAppService;
use crate::domain::*;
use crate::ports::{ConfigReader, ConfigWriter, ProjectConfigParticipant};
use share::config::domain::merge::ConfigPatch;

struct FakeEnv(std::collections::HashMap<String, String>);

impl EnvSource for FakeEnv {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

#[tokio::test]
async fn cli_layer_overrides_env() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("config.json");
    let service = ConfigAppService::with_global_path(Some(dir.path()), global).with_env_source(
        std::sync::Arc::new(FakeEnv(std::collections::HashMap::from([(
            "AEMEATH_MODEL".into(),
            "env-model".into(),
        )]))),
    );
    service
        .set_cli_patch(crate::adapters::CliArgsAdapter::read(
            &crate::adapters::CliConfigInputData {
                api_key: Some("cli-key".into()),
                model: Some("cli-model".into()),
                ..Default::default()
            },
        ))
        .await;
    service.load().await.unwrap();
    assert_eq!(service.committed_snapshot().model_name(), "cli-model");
    assert_eq!(service.committed_snapshot().api_key(), Some("cli-key"));
}

#[tokio::test]
async fn update_replaces_committed_snapshot_even_without_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let storage = storage::wire_file_system_blob(dir.path()).unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(storage));
    service
        .update(ConfigUpdateData::SetModel {
            model: "provider/model".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        service.committed_snapshot().models().default,
        "provider/model"
    );
}

#[tokio::test]
async fn memory_update_persists_reflection_request_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(
                storage::wire_file_system_blob(dir.path()).unwrap(),
            ));
    let memory: share::config::MemoryConfig =
        serde_json::from_str(r#"{"reflection":{"reasoning":"high","max_tokens":64000}}"#).unwrap();
    service
        .update(ConfigUpdateData::SetMemoryConfig { config: memory })
        .await
        .unwrap();
    let snapshot = service.committed_snapshot();
    assert_eq!(
        snapshot.memory().reflection.reasoning,
        Some(share::reasoning::ReasoningLevel::High)
    );
    assert_eq!(snapshot.memory().reflection.max_tokens, Some(64_000));

    let rebuilt =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(
                storage::wire_file_system_blob(dir.path()).unwrap(),
            ));
    rebuilt.load().await.unwrap();
    let snapshot = rebuilt.committed_snapshot();
    assert_eq!(
        snapshot.memory().reflection.reasoning,
        Some(share::reasoning::ReasoningLevel::High)
    );
    assert_eq!(snapshot.memory().reflection.max_tokens, Some(64_000));
}

#[tokio::test]
async fn consecutive_updates_preserve_previously_committed_fields() {
    let dir = tempfile::tempdir().unwrap();
    let storage = storage::wire_file_system_blob(dir.path()).unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(storage));

    service
        .update(ConfigUpdateData::SetModel {
            model: "provider/model".into(),
        })
        .await
        .unwrap();
    service
        .update(ConfigUpdateData::SetPermissionMode {
            mode: share::config::PermissionModeConfig::AllowAll,
        })
        .await
        .unwrap();

    let snapshot = service.committed_snapshot();
    assert_eq!(snapshot.models().default, "provider/model");
    assert_eq!(snapshot.model_name(), "provider/model");
    assert_eq!(
        snapshot.permission_mode(),
        share::config::PermissionModeConfig::AllowAll
    );
    let rebuilt =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(
                storage::wire_file_system_blob(dir.path()).unwrap(),
            ));
    rebuilt.load().await.unwrap();
    let snapshot = rebuilt.committed_snapshot();
    assert_eq!(snapshot.models().default, "provider/model");
    assert_eq!(
        snapshot.permission_mode(),
        share::config::PermissionModeConfig::AllowAll
    );
}

#[tokio::test]
async fn concurrent_updates_are_serialized_without_losing_fields() {
    let dir = tempfile::tempdir().unwrap();
    let storage = storage::wire_file_system_blob(dir.path()).unwrap();
    let service = std::sync::Arc::new(
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(storage)),
    );
    let model = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .update(ConfigUpdateData::SetModel {
                    model: "concurrent/model".into(),
                })
                .await
        })
    };
    let permission = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .update(ConfigUpdateData::SetPermissionMode {
                    mode: share::config::PermissionModeConfig::AllowAll,
                })
                .await
        })
    };
    model.await.unwrap().unwrap();
    permission.await.unwrap().unwrap();

    let snapshot = service.committed_snapshot();
    assert_eq!(snapshot.models().default, "concurrent/model");
    assert_eq!(
        snapshot.permission_mode(),
        share::config::PermissionModeConfig::AllowAll
    );
}

#[tokio::test]
async fn runtime_override_is_restored_after_service_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("config.json");
    let storage = storage::wire_file_system_blob(dir.path()).unwrap();
    let store = NativeConfigStore::new(storage);
    let service =
        ConfigAppService::with_global_path(None, global.clone()).with_native_store(store.clone());
    service
        .update(ConfigUpdateData::SetModel {
            model: "runtime/model".into(),
        })
        .await
        .unwrap();
    drop(service);

    let rebuilt = ConfigAppService::with_global_path(None, global).with_native_store(store);
    rebuilt.load().await.unwrap();

    assert_eq!(
        rebuilt.committed_snapshot().models().default,
        "runtime/model"
    );
}

#[tokio::test]
async fn prepare_update_does_not_publish_before_commit() {
    let dir = tempfile::tempdir().unwrap();
    let storage = storage::wire_file_system_blob(dir.path()).unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(storage));
    let before = service.committed_snapshot().models().default.clone();
    let prepared = service
        .prepare_update(ConfigUpdateData::SetModel {
            model: "local/model".into(),
        })
        .await
        .unwrap();
    assert_eq!(service.committed_snapshot().models().default, before);
    let ready = service
        .persist_update(prepared)
        .await
        .unwrap_or_else(|error| panic!("unexpected {error:?}"));
    service.commit_update(*ready);
    assert_eq!(service.committed_snapshot().models().default, "local/model");
}

#[tokio::test]
async fn env_permission_override_remains_above_dynamic_local_update() {
    let dir = tempfile::tempdir().unwrap();
    let storage = storage::wire_file_system_blob(dir.path()).unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(storage))
            .with_env_source(std::sync::Arc::new(FakeEnv(
                std::collections::HashMap::from([(
                    "AEMEATH_PERMISSION_MODE".into(),
                    "allow_all".into(),
                )]),
            )));
    service.load().await.unwrap();

    service
        .update(ConfigUpdateData::SetPermissionMode {
            mode: share::config::PermissionModeConfig::Ask,
        })
        .await
        .unwrap();

    assert_eq!(
        service.committed_snapshot().permission_mode(),
        share::config::PermissionModeConfig::AllowAll
    );
}

#[tokio::test]
async fn cli_permission_override_remains_highest_after_dynamic_update() {
    let dir = tempfile::tempdir().unwrap();
    let storage = storage::wire_file_system_blob(dir.path()).unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(storage));
    service
        .set_cli_patch(crate::adapters::CliArgsAdapter::read(
            &crate::adapters::CliConfigInputData {
                allow_all: true,
                ..Default::default()
            },
        ))
        .await;
    service.load().await.unwrap();

    service
        .update(ConfigUpdateData::SetPermissionMode {
            mode: share::config::PermissionModeConfig::Ask,
        })
        .await
        .unwrap();

    assert_eq!(
        service.committed_snapshot().permission_mode(),
        share::config::PermissionModeConfig::AllowAll
    );
}

#[tokio::test]
async fn task_policy_is_merged_from_files_and_published_on_reload() {
    use share::config::task::TaskMode;
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(&global, r#"{"task":{"mode":"llm","model":"analysis/tiny","allow_cloud":true,"max_input_tokens":64}}"#).unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join(".agents")).unwrap();
    let local = project.join(".agents/aemeath.json");
    std::fs::write(
        &local,
        r#"{"task":{"allow_cloud":false,"max_output_tokens":8}}"#,
    )
    .unwrap();
    let service = ConfigAppService::with_global_path(Some(&project), global)
        .with_env_source(std::sync::Arc::new(FakeEnv(Default::default())));
    service.load().await.unwrap();
    let rx = service.subscribe_committed();
    let initial = rx.borrow().clone();
    assert_eq!(initial.task().mode, TaskMode::Llm);
    assert_eq!(initial.task().model.as_deref(), Some("analysis/tiny"));
    assert!(!initial.task().allow_cloud);
    assert_eq!(
        (
            initial.task().max_input_tokens,
            initial.task().max_output_tokens
        ),
        (64, 8)
    );
    std::fs::write(&local, r#"{"task":{"mode":"off"}}"#).unwrap();
    service.refresh_if_sources_changed().await.unwrap();
    assert_eq!(rx.borrow().task().mode, TaskMode::Off);
    assert!(rx.borrow().revision() > initial.revision());
    let disabled = rx.borrow().task_epoch();
    assert_ne!(disabled, initial.task_epoch());
    for mode in ["llm", "auto"] {
        std::fs::write(&local, format!(r#"{{"task":{{"mode":"{mode}"}}}}"#)).unwrap();
        service.refresh_if_sources_changed().await.unwrap();
        assert_ne!(rx.borrow().task().mode, TaskMode::Off);
        assert_eq!(rx.borrow().task_epoch(), disabled);
    }
}

#[tokio::test]
async fn compact_settings_load_from_files_and_merge_per_field() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(
        &global,
        r#"{"context":{"compact_model":"local/summary","compact_reasoning":"medium","compact_max_output_tokens":2048,"compact_concurrency":4}}"#,
    )
    .unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join(".agents")).unwrap();
    let local = project.join(".agents/aemeath.json");
    std::fs::write(&local, r#"{"context":{"compactConcurrency":2}}"#).unwrap();
    let service = ConfigAppService::with_global_path(Some(&project), global)
        .with_env_source(std::sync::Arc::new(FakeEnv(Default::default())));
    service.load().await.unwrap();
    let snapshot = service.committed_snapshot();
    assert_eq!(snapshot.context_compact_model(), Some("local/summary"));
    assert_eq!(
        snapshot.context_compact_reasoning(),
        share::reasoning::ReasoningLevel::Medium
    );
    assert_eq!(snapshot.context_compact_max_output_tokens(), 2048);
    assert_eq!(snapshot.context_compact_concurrency(), 2);

    std::fs::write(
        local,
        r#"{"context":{"compactReasoning":"high","compactMaxOutputTokens":1024}}"#,
    )
    .unwrap();
    service.load().await.unwrap();
    let reloaded = service.committed_snapshot();
    assert_eq!(
        reloaded.context_compact_reasoning(),
        share::reasoning::ReasoningLevel::High
    );
    assert_eq!(reloaded.context_compact_max_output_tokens(), 1024);
    assert_eq!(reloaded.context_compact_concurrency(), 4);
    assert_eq!(snapshot.context_compact_concurrency(), 2);
}

#[tokio::test]
async fn complete_priority_contract_uses_cli_over_env_over_local_over_global() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(&global, r#"{"model":{"name":"global"}}"#).unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join(".agents")).unwrap();
    std::fs::write(
        project.join(".agents/aemeath.json"),
        r#"{"model":{"name":"project"}}"#,
    )
    .unwrap();
    let storage = storage::wire_file_system_blob(dir.path().join("storage")).unwrap();
    let store = NativeConfigStore::new(storage);
    let runtime = ConfigPatch {
        model: Some(share::config::domain::merge::ModelConfigPatch {
            name: Some("runtime".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    store
        .write_override("global", &encode_native_patch(&runtime).unwrap())
        .await
        .unwrap();
    let service = ConfigAppService::with_global_path(Some(&project), global)
        .with_native_store(store)
        .with_env_source(std::sync::Arc::new(FakeEnv(
            std::collections::HashMap::from([("AEMEATH_MODEL".into(), "env".into())]),
        )));
    service
        .set_cli_patch(crate::adapters::CliArgsAdapter::read(
            &crate::adapters::CliConfigInputData {
                model: Some("cli".into()),
                ..Default::default()
            },
        ))
        .await;

    service.load().await.unwrap();

    assert_eq!(service.committed_snapshot().model_name(), "cli");
}

#[tokio::test]
async fn persist_failure_does_not_publish_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"));
    let before = service.committed_snapshot().models().default.clone();

    let error = service
        .update(ConfigUpdateData::SetModel {
            model: "uncommitted/model".into(),
        })
        .await
        .unwrap_err();

    assert_eq!(
        error,
        share::error::DomainError::from(ConfigPersistError::UnsupportedDurability)
    );
    assert_eq!(
        error.category(),
        share::error::ErrorCategory::Invalid,
        "UnsupportedDurability 折叠为 invalid"
    );
    assert_eq!(service.committed_snapshot().models().default, before);
}

#[tokio::test]
async fn committed_update_notifies_subscription_with_same_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let storage = storage::wire_file_system_blob(dir.path()).unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"))
            .with_native_store(NativeConfigStore::new(storage));
    let mut subscription = ConfigReader::subscribe(&service).await.unwrap();

    service
        .update(ConfigUpdateData::SetModel {
            model: "notified/model".into(),
        })
        .await
        .unwrap();
    subscription.changes.changed().await.unwrap();

    assert_eq!(
        subscription.changes.borrow().models().default,
        "notified/model"
    );
    assert_eq!(
        subscription.changes.borrow().models().default,
        service.committed_snapshot().models().default
    );
}

#[tokio::test]
async fn project_commit_becomes_baseline_for_following_update() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join(".agents")).unwrap();
    std::fs::write(
        project.join(".agents/aemeath.json"),
        r#"{"model":{"name":"project-model"}}"#,
    )
    .unwrap();
    let root = project.canonicalize().unwrap();
    let location =
        ProjectConfigLocationData::try_from_project_identity(root, b"project-a").unwrap();
    let storage = storage::wire_file_system_blob(dir.path().join("storage")).unwrap();
    let service = ConfigAppService::with_global_path(None, dir.path().join("global.json"))
        .with_native_store(NativeConfigStore::new(storage));

    let prepared = service.prepare_for_project(&location).await.unwrap();
    service.commit_project(prepared).await;
    service
        .update(ConfigUpdateData::SetPermissionMode {
            mode: share::config::PermissionModeConfig::AllowAll,
        })
        .await
        .unwrap();

    let snapshot = service.committed_snapshot();
    assert_eq!(snapshot.model_name(), "project-model");
    assert_eq!(
        snapshot.permission_mode(),
        share::config::PermissionModeConfig::AllowAll
    );
}

#[tokio::test]
async fn subscription_initial_matches_committed_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("config.json"));
    let subscription = ConfigReader::subscribe(&service).await.unwrap();
    assert_eq!(
        subscription.initial.model_name(),
        service.committed_snapshot().model_name()
    );
}

// ─────────────────────────────────────────────────────────────────
// Logging contract for the real assembly entry
// `wire_project_config_with_cli`.
//
#[tokio::test]
async fn project_aemeath_overrides_claude_compatibility() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".agents")).unwrap();
    std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
    std::fs::write(
        dir.path().join(".agents/aemeath.json"),
        r#"{"model":{"name":"aemeath"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join(".claude/settings.json"),
        r#"{"model":"claude"}"#,
    )
    .unwrap();
    let service =
        ConfigAppService::with_global_path(Some(dir.path()), dir.path().join("global.json"));
    service.load().await.unwrap();

    assert_eq!(service.committed_snapshot().model_name(), "aemeath");
}

#[tokio::test]
async fn refresh_rejects_invalid_source_and_preserves_committed_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(&global, r#"{"model":{"name":"first"}}"#).unwrap();
    let service = ConfigAppService::with_global_path(None, global.clone());
    service.load().await.unwrap();
    let before = service.committed_snapshot();

    std::fs::write(&global, "not json").unwrap();
    assert!(matches!(
        service.refresh_if_sources_changed().await,
        Err(error)
            if error.category() == share::error::ErrorCategory::Invalid
                && error.message() == "配置源解析失败"
    ));
    assert_eq!(service.committed_snapshot().model_name(), "first");
    assert_eq!(service.committed_snapshot().revision(), before.revision());
}

#[tokio::test]
async fn refresh_does_not_publish_file_change_overridden_by_env() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(&global, r#"{"model":{"name":"first"}}"#).unwrap();
    let service = ConfigAppService::with_global_path(None, global.clone()).with_env_source(
        std::sync::Arc::new(FakeEnv(std::collections::HashMap::from([(
            "AEMEATH_MODEL".into(),
            "env-model".into(),
        )]))),
    );
    service.load().await.unwrap();
    let before = service.committed_snapshot();

    std::fs::write(&global, r#"{"model":{"name":"second"}}"#).unwrap();
    assert!(matches!(
        service.refresh_if_sources_changed().await,
        Ok(ConfigRefreshOutcomeData::Unchanged)
    ));
    assert_eq!(service.committed_snapshot().model_name(), "env-model");
    assert_eq!(service.committed_snapshot().revision(), before.revision());
}

#[tokio::test]
async fn refresh_reports_run_scope_for_allow_all() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(&global, r#"{"permissions":{"mode":"ask"}}"#).unwrap();
    let service = ConfigAppService::with_global_path(None, global.clone());
    service.load().await.unwrap();

    std::fs::write(&global, r#"{"permissions":{"mode":"allow_all"}}"#).unwrap();
    let outcome = service.refresh_if_sources_changed().await;

    assert!(matches!(
        outcome,
        Ok(ConfigRefreshOutcomeData::Reloaded { scopes, .. })
            if scopes == vec![share::config::domain::scope::ConfigApplicationScope::Run]
    ));
}

#[tokio::test]
async fn refresh_reports_session_restart_scope_for_tui_change() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(&global, r#"{"ui":{"tui":true}}"#).unwrap();
    let service = ConfigAppService::with_global_path(None, global.clone());
    service.load().await.unwrap();

    std::fs::write(&global, r#"{"ui":{"tui":false}}"#).unwrap();
    let outcome = service.refresh_if_sources_changed().await;

    assert!(matches!(
        outcome,
        Ok(ConfigRefreshOutcomeData::Reloaded { scopes, .. })
            if scopes == vec![share::config::domain::scope::ConfigApplicationScope::SessionRestartRequired]
    ));
}

#[tokio::test]
async fn refresh_publishes_to_watch_subscribers_once() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(&global, r#"{"model":{"name":"first"}}"#).unwrap();
    let service = ConfigAppService::with_global_path(None, global.clone());
    service.load().await.unwrap();
    let mut changes = service.subscribe_committed();

    std::fs::write(&global, r#"{"model":{"name":"second"}}"#).unwrap();
    assert!(matches!(
        service.refresh_if_sources_changed().await,
        Ok(ConfigRefreshOutcomeData::Reloaded { .. })
    ));
    changes.changed().await.unwrap();
    assert_eq!(changes.borrow().model_name(), "second");
}

// ---- #2023 c6 config 热载：agents 定义 run 边界生效 ----

#[tokio::test]
async fn refresh_reloads_agent_roster_for_next_run() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(
        &global,
        r#"{"agents":{"names":{"coder":{"role":"coder"},"reviewer":{"role":"reviewer"}},"default":"coder"}}"#,
    )
    .unwrap();
    let service = ConfigAppService::with_global_path(None, global.clone());
    service.load().await.unwrap();
    assert!(service
        .committed_snapshot()
        .agents()
        .names
        .contains_key("coder"));
    assert!(service
        .committed_snapshot()
        .agents()
        .names
        .contains_key("reviewer"));

    // 改 config：新增 agent 定义 → refresh → 下一 run 读到新名册
    std::fs::write(
        &global,
        r#"{"agents":{"names":{"coder":{"role":"coder"},"reviewer":{"role":"reviewer"},"tester":{"role":"coder"}},"default":"coder"}}"#,
    )
    .unwrap();
    let outcome = service.refresh_if_sources_changed().await;

    assert!(matches!(
        outcome,
        Ok(ConfigRefreshOutcomeData::Reloaded { .. })
    ));
    assert!(service
        .committed_snapshot()
        .agents()
        .names
        .contains_key("tester"));
}

#[tokio::test]
async fn refresh_agent_role_definitions_updated() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(
        &global,
        r#"{"agents":{"names":{"coder":{"role":"coder"}},"roles":{"coder":{"description":"旧描述"}}}}"#,
    )
    .unwrap();
    let service = ConfigAppService::with_global_path(None, global.clone());
    service.load().await.unwrap();

    std::fs::write(
        &global,
        r#"{"agents":{"names":{"coder":{"role":"coder"}},"roles":{"coder":{"description":"新描述"}}}}"#,
    )
    .unwrap();
    service.refresh_if_sources_changed().await.unwrap();

    let roles = service.committed_snapshot().agents().merged_roles();
    assert_eq!(
        roles.get("coder").map(|role| role.description.as_str()),
        Some("新描述")
    );
}

#[tokio::test]
async fn refresh_exposes_model_added_to_disk_config() {
    // /model 列表的用户可见数据源：committed 快照的 list_models()。
    // 磁盘新增模型后 MUST 在 refresh 后可见（显示时刷新的配置侧保证）。
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.json");
    std::fs::write(
        &global,
        r#"{"models":{"providers":{"acme":{"driver":"openai","baseUrl":"https://example.test","models":[{"id":"a1","name":"A1"}]}}}}"#,
    )
    .unwrap();
    let service = ConfigAppService::with_global_path(None, global.clone());
    service.load().await.unwrap();
    let before = service.committed_snapshot().list_models();
    assert_eq!(before.len(), 1, "初始快照应只有 1 个模型: {before:?}");

    std::fs::write(
        &global,
        r#"{"models":{"providers":{"acme":{"driver":"openai","baseUrl":"https://example.test","models":[{"id":"a1","name":"A1"},{"id":"b2","name":"B2"}]}}}}"#,
    )
    .unwrap();
    assert!(matches!(
        service.refresh_if_sources_changed().await,
        Ok(ConfigRefreshOutcomeData::Reloaded { .. })
    ));

    let after = service.committed_snapshot().list_models();
    assert!(
        after
            .iter()
            .any(|(provider, model)| provider == "acme" && model.id == "b2"),
        "refresh 后 MUST 暴露磁盘新增模型 b2: {after:?}"
    );
}

#[tokio::test]
async fn project_switch_refresh_follows_committed_root() {
    let dir = tempfile::tempdir().unwrap();
    let service = ConfigAppService::with_global_path(None, dir.path().join("global.json"));
    let project = |name: &str| {
        let root = dir.path().join(name);
        std::fs::create_dir_all(root.join(".agents")).unwrap();
        ProjectConfigLocationData::try_from_project_identity(
            root.canonicalize().unwrap(),
            b"linked-worktrees",
        )
        .unwrap()
    };
    let a = project("a");
    let b = project("b");
    let write_model = |target: &ProjectConfigLocationData, name: &str| {
        std::fs::write(
            share::config::paths::project_config_path(target.search_root()),
            format!(r#"{{"model":{{"name":"{name}"}}}}"#),
        )
        .unwrap();
    };
    service.load().await.unwrap();
    write_model(&a, "first");
    service
        .commit_project(service.prepare_for_project(&a).await.unwrap())
        .await;
    write_model(&b, "second");
    let prepared = service.prepare_for_project(&b).await.unwrap();
    write_model(&b, "updated-before-commit");
    service.commit_project(prepared).await;
    service.refresh_if_sources_changed().await.unwrap();
    assert_eq!(
        service.committed_snapshot().model_name(),
        "updated-before-commit"
    );
    write_model(&a, "stale-project");
    assert!(matches!(
        service.refresh_if_sources_changed().await,
        Ok(ConfigRefreshOutcomeData::Unchanged)
    ));
    write_model(&b, "updated-after-commit");
    service.refresh_if_sources_changed().await.unwrap();
    assert_eq!(
        service.committed_snapshot().model_name(),
        "updated-after-commit"
    );
}
