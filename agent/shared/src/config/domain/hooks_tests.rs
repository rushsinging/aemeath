use super::*;
use crate::config::Config;

#[test]
fn test_hooks_config_deserialize() {
    let json = r#"{
            "PreToolUse": [
                { "matcher": "Bash", "command": "echo bash-hook" }
            ],
            "PostToolUse": [
                { "matcher": "", "command": "notify-send done" }
            ],
            "Stop": [],
            "UserPromptSubmit": []
        }"#;
    let config: HooksConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.events.len(), 4);
    let pre = config.events.get(&HookEvent::PreToolUse).unwrap();
    assert_eq!(pre.len(), 1);
    assert_eq!(pre[0].matcher, "Bash");
    assert_eq!(pre[0].command, "echo bash-hook");
    assert_eq!(pre[0].timeout, 60);
}

#[test]
fn test_hooks_config_default() {
    let config = HooksConfig::default();
    assert!(config.events.is_empty());
}

#[test]
fn hooks_runtime_limits_have_stable_defaults_and_accept_explicit_values() {
    let defaults = crate::config::domain::snapshot::ConfigSnapshot::new(Config::default());
    assert_eq!(defaults.hook_execution_policy().max_attempts(), 3);
    assert_eq!(defaults.stop_hook_policy().max_blocks(), 15);

    let config = Config {
        hooks: serde_json::from_str(
            r#"{
                "max_attempts": 2,
                "max_stop_hook_blocks": 4,
                "PreToolUse": []
            }"#,
        )
        .unwrap(),
        ..Config::default()
    };
    let snapshot = crate::config::domain::snapshot::ConfigSnapshot::new(config);

    assert_eq!(snapshot.hook_execution_policy().max_attempts(), 2);
    assert_eq!(snapshot.stop_hook_policy().max_blocks(), 4);
    assert!(snapshot.hooks().events.contains_key(&HookEvent::PreToolUse));
}

#[test]
fn hook_runtime_limits_reject_zero_values() {
    let config: HooksConfig = serde_json::from_str(
        r#"{
            "max_attempts": 0,
            "max_stop_hook_blocks": 0
        }"#,
    )
    .unwrap();
    let snapshot = crate::config::domain::snapshot::ConfigSnapshot::new(Config {
        hooks: config,
        ..Config::default()
    });

    assert_eq!(snapshot.hook_execution_policy().max_attempts(), 3);
    assert_eq!(snapshot.stop_hook_policy().max_blocks(), 15);
}

#[test]
fn test_hooks_config_custom_timeout() {
    let json = r#"{
            "PreToolUse": [
                { "matcher": "", "command": "sleep 1", "timeout": 60 }
            ]
        }"#;
    let config: HooksConfig = serde_json::from_str(json).unwrap();
    let pre = config.events.get(&HookEvent::PreToolUse).unwrap();
    assert_eq!(pre[0].timeout, 60);
}

fn all_hook_events() -> Vec<(HookEvent, &'static str)> {
    vec![
        (HookEvent::PreToolUse, "PreToolUse"),
        (HookEvent::PostToolUse, "PostToolUse"),
        (HookEvent::PostToolUseFailure, "PostToolUseFailure"),
        (HookEvent::UserPromptSubmit, "UserPromptSubmit"),
        (HookEvent::Stop, "Stop"),
        (HookEvent::StopFailure, "StopFailure"),
        (HookEvent::SessionStart, "SessionStart"),
        (HookEvent::SessionEnd, "SessionEnd"),
        (HookEvent::PreCompact, "PreCompact"),
        (HookEvent::PostCompact, "PostCompact"),
        (HookEvent::PostToolBatch, "PostToolBatch"),
        (HookEvent::SubagentStart, "SubagentStart"),
        (HookEvent::SubagentStop, "SubagentStop"),
        (HookEvent::TaskCreated, "TaskCreated"),
        (HookEvent::TaskCompleted, "TaskCompleted"),
        (HookEvent::PermissionRequest, "PermissionRequest"),
        (HookEvent::PermissionDenied, "PermissionDenied"),
        (HookEvent::Notification, "Notification"),
        (HookEvent::InstructionsLoaded, "InstructionsLoaded"),
        (HookEvent::ConfigChange, "ConfigChange"),
        (HookEvent::Elicitation, "Elicitation"),
        (HookEvent::ElicitationResult, "ElicitationResult"),
        (HookEvent::UserPromptExpansion, "UserPromptExpansion"),
        (HookEvent::CwdChanged, "CwdChanged"),
        (HookEvent::FileChanged, "FileChanged"),
        (HookEvent::TeammateIdle, "TeammateIdle"),
    ]
}

#[test]
fn test_hook_event_serde_roundtrip_all_events() {
    for (event, expected_name) in all_hook_events() {
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(json, format!("\"{expected_name}\""));
        let back: HookEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
    }
}

#[test]
fn test_hook_event_deserialize_all_config_keys() {
    let mut entries = Vec::new();
    for (_, name) in all_hook_events() {
        entries.push(format!(
            r#""{name}": [{{ "matcher": "", "command": "echo {name}" }}]"#
        ));
    }
    let json = format!("{{{}}}", entries.join(","));

    let config: HooksConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(config.events.len(), all_hook_events().len());
    for (event, name) in all_hook_events() {
        let hooks = config.events.get(&event).unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].command, format!("echo {name}"));
    }
}

#[test]
fn test_hook_event_deserialize_rejects_unknown_event() {
    let err = serde_json::from_str::<HooksConfig>(
        r#"{
                "UnknownHookEvent": [
                    { "matcher": "", "command": "echo unknown" }
                ]
            }"#,
    )
    .unwrap_err();
    assert!(err.to_string().contains("unknown variant"));
}

#[test]
fn test_hook_event_deserialize_rejects_wrong_case() {
    let err = serde_json::from_str::<HooksConfig>(
        r#"{
                "preToolUse": [
                    { "matcher": "", "command": "echo wrong-case" }
                ]
            }"#,
    )
    .unwrap_err();
    assert!(err.to_string().contains("unknown variant"));
}

#[test]
fn test_hook_event_deserialize_user_prompt_submit() {
    let json = r#"{
            "UserPromptSubmit": [
                { "matcher": "", "command": "echo validate" }
            ]
        }"#;
    let config: HooksConfig = serde_json::from_str(json).unwrap();
    assert!(config.events.contains_key(&HookEvent::UserPromptSubmit));
}

#[test]
fn test_hook_event_deserialize_post_tool_use_failure() {
    let json = r#"{
            "PostToolUseFailure": [
                { "matcher": "Bash", "command": "echo failed" }
            ]
        }"#;
    let config: HooksConfig = serde_json::from_str(json).unwrap();
    assert!(config.events.contains_key(&HookEvent::PostToolUseFailure));
}

#[test]
fn test_hooks_env_passthrough_defaults_empty_and_accepts_snake_and_camel() {
    // 默认空：未配置时行为与既有白名单模型完全一致
    let default_config: HooksConfig = serde_json::from_str("{}").unwrap();
    assert!(default_config.env_passthrough.is_empty());

    // snake_case（aemeath 配置惯例）
    let snake_config: HooksConfig =
        serde_json::from_str(r#"{ "env_passthrough": ["CMUX_*", "SSH_AUTH_SOCK"] }"#).unwrap();
    assert_eq!(
        snake_config.env_passthrough,
        vec!["CMUX_*".to_string(), "SSH_AUTH_SOCK".to_string()]
    );

    // camelCase alias（Claude 兼容配置惯例）
    let camel_config: HooksConfig =
        serde_json::from_str(r#"{ "envPassthrough": ["CMUX_*"] }"#).unwrap();
    assert_eq!(camel_config.env_passthrough, vec!["CMUX_*".to_string()]);
}

#[test]
fn hooks_replace_events_is_not_parsed_as_event_and_survives_roundtrip() {
    let config: HooksConfig = serde_json::from_str(
        r#"{
            "replace_events": ["Stop"],
            "Stop": [{ "matcher": "", "command": "project-stop" }]
        }"#,
    )
    .unwrap();

    // replace_events 不能被 flatten 的 events map 当成事件键吞掉
    assert_eq!(config.replace_events, vec![HookEvent::Stop]);
    assert_eq!(config.events.len(), 1);
    assert!(config.events.contains_key(&HookEvent::Stop));

    // 空 replace_events 不参与序列化，避免配置回写产生噪音
    let serialized = serde_json::to_string(&HooksConfig::default()).unwrap();
    assert!(!serialized.contains("replace_events"), "{serialized}");
}
