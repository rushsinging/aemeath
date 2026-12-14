use super::DisabledHooks;
use hook::{HookDirectiveData, HookDispatchContextData, HookDispatcher, HookInvocationData::*};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn disabled_hooks_never_execute_or_change_outcomes_for_any_hook_point() {
    let cancel = CancellationToken::new();
    let context = HookDispatchContextData::new(std::env::temp_dir()).with_session_id("sub");
    let invocations = [
        PreToolUse {
            tool_name: "Read".into(),
            tool_input: serde_json::Value::Null,
        },
        UserPromptSubmit {
            prompt: String::new(),
        },
        PreCompact {
            run_steps: 1,
            messages_count: 1,
        },
        PermissionRequest {
            tool_name: "Read".into(),
            permission_rule: String::new(),
        },
        Elicitation {
            server_name: String::new(),
            elicitation_text: String::new(),
        },
        UserPromptExpansion {
            original_input: String::new(),
            expanded_input: String::new(),
        },
        Stop { run_steps: 1 },
        PostToolUse {
            tool_name: "Read".into(),
            tool_input: serde_json::Value::Null,
            tool_output: String::new(),
            is_error: false,
        },
        PostToolUseFailure {
            tool_name: "Read".into(),
            tool_input: serde_json::Value::Null,
            error: String::new(),
        },
        PostCompact {
            run_steps: 1,
            messages_before: 1,
            messages_after: 1,
        },
        PostToolBatch {
            tool_count: 1,
            summary: String::new(),
        },
        ElicitationResult {
            server_name: String::new(),
            user_response: String::new(),
        },
        SessionStart {
            session_id: "sub".into(),
        },
        SessionEnd {
            session_id: "sub".into(),
        },
        SubRunStart {
            prompt: String::new(),
            system: String::new(),
            model_spec: None,
        },
        SubRunStop {
            prompt: String::new(),
            system: String::new(),
            model_spec: None,
            result: String::new(),
            run_steps: 1,
            is_error: false,
        },
        TaskCreated {
            tool_input: serde_json::Value::Null,
            tool_output: String::new(),
        },
        TaskCompleted {
            tool_input: serde_json::Value::Null,
            tool_output: String::new(),
        },
        Notification {
            notification_text: String::new(),
            notification_type: String::new(),
        },
        InstructionsLoaded {
            file_path: String::new(),
            instruction_type: String::new(),
        },
        StopFailure {
            run_steps: 1,
            error: String::new(),
        },
        PermissionDenied {
            tool_name: "Read".into(),
            permission_rule: String::new(),
        },
        ConfigChange {
            config_file: String::new(),
            changed_field: None,
        },
        CwdChanged {
            old_cwd: String::new(),
            new_cwd: String::new(),
        },
        FileChanged {
            file_path: String::new(),
            change_type: String::new(),
        },
        TeammateIdle {
            teammate_name: String::new(),
            idle_reason: None,
        },
    ];
    for invocation in invocations {
        let point = invocation.point();
        for outcome in [
            DisabledHooks.dispatch(invocation.clone(), &cancel).await,
            DisabledHooks
                .dispatch_at(invocation, context.clone(), &cancel)
                .await,
        ] {
            assert!(
                outcome.executions.is_empty(),
                "unexpected execution at {point:?}"
            );
            assert!(matches!(outcome.directive, HookDirectiveData::Continue));
            assert!(outcome.messages.is_empty());
            assert!(outcome.block_detail.is_none());
        }
    }
}
