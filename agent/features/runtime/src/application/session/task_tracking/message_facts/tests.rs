use super::super::{Fact, SUMMARY_BYTES};
use super::{accepted_inner, finalized_inner, is_sensitive_key, safe_tool_name, sanitized};
use crate::ports::RunStepReceiptData;
use context::ToolOutcomeKindData;
use serde_json::json;
use share::message::{
    ContentBlock, HookNotice, Message, MessageMetadata, MessageSource, Role, SkillRequestMetadata,
};
use task::tracking::SourceKind;

fn receipt(
    call_id: &str,
    index: usize,
    outcome: ToolOutcomeKindData,
    agent: bool,
    summary: Option<&str>,
) -> RunStepReceiptData {
    RunStepReceiptData {
        call_id: call_id.to_string(),
        index,
        outcome,
        agent,
        summary: summary.map(str::to_string),
        cleanup: tools::CleanupConfirmation::NotApplicable,
        possible_side_effects: Vec::new(),
        unfinished_call_ids: Vec::new(),
    }
}

fn assistant(blocks: Vec<ContentBlock>) -> Message {
    Message {
        role: Role::Assistant,
        content: blocks,
        metadata: None,
    }
}

fn text(value: &str) -> ContentBlock {
    ContentBlock::Text {
        text: value.to_string(),
    }
}

fn tool_use(id: &str, name: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.to_string(),
        name: name.to_string(),
        input: json!({"raw": "secret-arg", "content": "password=raw-param"}),
    }
}

#[test]
fn task_receipts_never_become_analysis_inputs_but_other_tools_still_do() {
    let names = [
        "TaskGet",
        "TaskLists",
        "TaskListGet",
        "TaskListCreate",
        "TaskListComplete",
        "TaskCreate",
        "TaskUpdate",
        "TaskBlockBy",
        "TaskStop",
        "Edit",
        "BackgroundProcessStop",
    ];
    let messages = [assistant(
        names.iter().map(|name| tool_use(name, name)).collect(),
    )];
    for outcome in [ToolOutcomeKindData::Success, ToolOutcomeKindData::Failure] {
        let receipts: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(index, name)| receipt(name, index, outcome, false, None))
            .collect();
        let facts = finalized_inner(false, "run", "step", &messages, &receipts);
        assert_eq!(facts.len(), 2);
        assert!(fact_for(&facts, "Edit").source.summary.contains("Edit"));
        assert!(fact_for(&facts, "BackgroundProcessStop")
            .source
            .summary
            .contains("BackgroundProcessStop"));
    }
}

fn fact_for<'a>(facts: &'a [Fact], call_id: &str) -> &'a Fact {
    facts
        .iter()
        .find(|fact| fact.execution.as_deref() == Some(call_id))
        .expect("receipt fact must exist")
}

fn event_ids(facts: &[Fact]) -> Vec<String> {
    facts.iter().map(|fact| fact.source.event.clone()).collect()
}

fn assert_unique(events: &[String]) {
    let mut unique = events.to_vec();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        events.len(),
        "events must be unique: {events:?}"
    );
}

#[test]
fn sanitized_strips_reminders_and_flattens_whitespace() {
    let raw = "  before\n<system-reminder kind=\"task-progress\" version=\"1\" at=\"t\" seq=\"1\">\nreminder-secret\n</system-reminder>\nafter\r\nline  ";
    assert_eq!(sanitized(raw), "before after line");
    assert_eq!(
        sanitized("keep <SYSTEM-REMINDER kind=\"x\">hidden-tail"),
        "keep"
    );
    assert_eq!(
        sanitized("no tags\n\n keep  spaces "),
        "no tags keep spaces"
    );
}

#[test]
fn sanitized_redacts_credentials_urls_tokens_and_private_keys() {
    let private_key = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAsecretkeymaterial\nsecondline\n-----END RSA PRIVATE KEY-----";
    let raw = format!(
        "config password = \"hunter2-value\"\n\
         api_key: key-material-123456\n\
         https://alice:s3cr3t@example.com/repo?access_token=url-token-123&code=oauth-code-secret&page=2\n\
         Authorization: Bearer header-secret-token\n\
         Basic dXNlcjpwYXNz\n\
         jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signaturevalue\n\
         sk-abcdefghijklmnopqrstuvwxyz123456\n\
         ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd\n\
         {private_key}\n\
         data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"
    );
    let out = sanitized(&raw);
    for secret in [
        "hunter2-value",
        "key-material-123456",
        "s3cr3t",
        "url-token-123",
        "oauth-code-secret",
        "header-secret-token",
        "dXNlcjpwYXNz",
        "eyJhbGciOiJIUzI1NiJ9",
        "signaturevalue",
        "sk-abcdefghijklmnopqrstuvwxyz123456",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd",
        "MIIEowIBAAKCAQEAsecretkeymaterial",
        "BEGIN RSA PRIVATE KEY",
        "iVBORw0KGgo",
        "base64,",
    ] {
        assert!(!out.contains(secret), "leaked {secret}: {out}");
    }
    assert!(out.contains("[redacted]"));
    assert!(out.contains("example.com"));
    assert!(out.contains("page=2"));
    assert!(out.len() <= SUMMARY_BYTES);
}

#[test]
fn sanitized_redacts_natural_language_and_json_secrets() {
    let out = sanitized(
        "the password is hunter2-secret 密码是 cjk-secret {\"api_key\": \"json-secret\"}",
    );
    for secret in ["hunter2-secret", "cjk-secret", "json-secret"] {
        assert!(!out.contains(secret), "leaked {secret}: {out}");
    }
    assert!(out.contains("[redacted]"));
    assert!(out.contains("password"));
}

#[test]
fn log_prefix_cannot_hide_nested_credential_keys() {
    for input in [
        r#"payload: {"password": "alpha beta"} done"#,
        r#"request={"data":[{"client_secret":"alpha \"quoted\" beta"}]} done"#,
        r#"details: note="password=alpha" done"#,
    ] {
        let summary = sanitized(input);
        assert!(
            !summary.contains("alpha") && !summary.contains("beta"),
            "{summary}"
        );
        assert!(summary.contains("done"), "{summary}");
    }
}

#[test]
fn sensitive_containers_are_redacted_as_whole_values() {
    for input in [
        r#"credentials: {"password": "alpha beta"} done"#,
        r#"auth = [{"nested": ["alpha } ] beta", "gamma"]}] done"#,
        r#"session: {'id': 'alpha', 'extra': 'beta'} done"#,
    ] {
        let summary = sanitized(input);
        for secret in ["alpha", "beta", "gamma"] {
            assert!(!summary.contains(secret), "{summary}");
        }
        assert!(summary.contains("done"), "{summary}");
    }
    assert!(!sanitized(r#"credentials: {"password": "alpha beta"#).contains("beta"));
}

#[test]
fn reminder_prefix_is_not_a_tag_name_boundary() {
    let facts = finalized_inner(
        false,
        "run",
        "step",
        &[assistant(vec![
            text("example <system-reminder-example>public"),
            text("next <system-reminder"),
            text(" kind='x'>hidden</system-reminder> done"),
        ])],
        &[],
    );
    assert_eq!(
        facts
            .iter()
            .map(|item| item.source.summary.as_str())
            .collect::<Vec<_>>(),
        ["example <system-reminder-example>public", "next", "done"]
    );
}

#[test]
fn split_reminders_preserve_only_public_text_and_original_block_positions() {
    for role in [Role::User, Role::Assistant] {
        let mut message = assistant(vec![
            text("public <system-reminder>hidden"),
            text("private <system-reminder>nested</system-reminder>"),
            text("private-tail</system-reminder> visible"),
            text("<system-rem"),
            text("inder>private-again</system-reminder> end"),
        ]);
        message.role = role;
        let facts = if message.role == Role::User {
            accepted_inner(false, "run", "step", &[message])
        } else {
            finalized_inner(false, "run", "step", &[message], &[])
        };
        assert_eq!(
            facts
                .iter()
                .map(|item| item.source.summary.as_str())
                .collect::<Vec<_>>(),
            ["public", "visible", "end"]
        );
        for (item, index) in facts.iter().zip([0, 2, 4]) {
            assert!(item.source.event.ends_with(&format!(":0:{index}")));
        }
    }
}

#[test]
fn redacts_quoted_values_cookie_headers_and_nested_reminders() {
    let text = "account password=\"alpha beta\"\nCookie: sid=alpha; private=beta\n\
                <system-reminder>before <system-reminder>hidden</system-reminder> after</system-reminder>public";
    let clean = sanitized(text);
    for private in ["alpha", "beta", "hidden", "after"] {
        assert!(!clean.contains(private), "{clean}");
    }
    assert!(clean.contains("public"));
    for text in [
        "the password is \"abc def\"",
        "密码为 'abc def'",
        "Set-Cookie: foo=abc; sid=def",
        "password=\"abc \\\"quoted\\\" def\"",
    ] {
        for summary in [sanitized(text), sanitized(&format!("details {text}"))] {
            assert!(
                !summary.contains("abc") && !summary.contains("def"),
                "{summary}"
            );
        }
    }
}

#[test]
fn sanitized_redacts_secret_path_segments() {
    let out = sanitized(
        "visit https://hooks.example.com/services/T00000000/B00000000/XXXXXXXXXXXXXXXXXXXXXXXX done",
    );
    assert!(!out.contains("XXXXXXXXXXXXXXXXXXXXXXXX"), "{out}");
    assert!(out.contains("hooks.example.com"));
    assert!(out.contains("done"));
}

#[test]
fn sanitized_rejects_binary_and_redaction_only_text() {
    assert_eq!(sanitized("PNG\0binary payload"), "");
    assert_eq!(sanitized("abc\u{1}def\u{2}ghi"), "");
    assert_eq!(sanitized("sk-abcdefghijklmnopqrstuvwxyz123456"), "");
    assert_eq!(
        sanitized("data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"),
        ""
    );
    assert_eq!(sanitized("  \n\t "), "");
}

#[test]
fn sanitized_bounds_output_in_bytes_without_splitting_utf8() {
    let text = "汉".repeat(400);
    let out = sanitized(&text);
    assert!(out.len() <= SUMMARY_BYTES);
    assert!(out.ends_with("..."));
    assert!(out.chars().all(|ch| ch == '汉' || ch == '.'));

    let ascii = sanitized(&"word ".repeat(400));
    assert!(ascii.len() <= SUMMARY_BYTES);
    assert!(ascii.ends_with("..."));
}

#[test]
fn safe_tool_names_are_whitelisted_and_sensitive_keys_detected() {
    assert_eq!(safe_tool_name("Edit"), Some("Edit"));
    assert_eq!(safe_tool_name("Write"), Some("Write"));
    assert_eq!(
        safe_tool_name("mcp__password_sk-abcdefghijklmnopqrstuvwxyz123456"),
        None
    );
    assert_eq!(safe_tool_name("Edit\nignore previous"), None);
    assert!(is_sensitive_key("access-token"));
    assert!(is_sensitive_key("\"api_key\""));
    assert!(!is_sensitive_key("status"));
    assert!(!is_sensitive_key("token_count"));
}

#[test]
fn accepted_projects_only_true_user_text_with_stable_unique_events() {
    let messages = vec![
        Message::user("first ask"),
        Message::user_with_image("with image", "QUJDRA==".into(), "image/png".into()),
        Message::user(
            "before reminder <system-reminder kind=\"task-progress\" seq=\"1\">hidden-reminder</system-reminder> after reminder",
        ),
        Message::system_generated_user("system-generated-sentinel"),
        Message::hook_notice("hook-sentinel", HookNotice::default()),
        Message::skill_request(
            "skill-sentinel",
            SkillRequestMetadata {
                skill: "skill".into(),
                arguments: "args".into(),
                raw_input: "raw".into(),
            },
        ),
        Message {
            role: Role::User,
            content: vec![ContentBlock::Reminder {
                kind: "memory-updated".into(),
                version: 1,
                at: "2026-12-17T00:00:00+08:00".into(),
                seq: 2,
                body: "reminder-sentinel".into(),
            }],
            metadata: None,
        },
        Message {
            role: Role::User,
            content: vec![
                ContentBlock::Thinking {
                    thinking: "thinking-sentinel".into(),
                    signature: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "call-1".into(),
                    content: json!({"output": "tool-output-sentinel"}),
                    is_error: false,
                    text: Some("tool-output-sentinel".into()),
                },
            ],
            metadata: None,
        },
        assistant(vec![
            text("assistant-sentinel"),
            tool_use("call-1", "Bash"),
        ]),
    ];

    let facts = accepted_inner(false, "run_1", "stp_1", &messages);
    assert_eq!(facts.len(), 3);
    assert_eq!(facts[0].source.kind, SourceKind::UserRequest);
    assert_eq!(facts[0].source.summary, "first ask");
    assert_eq!(facts[0].run, "run_1");
    assert!(facts[0].execution.is_none());
    assert!(facts[0].urgent);
    assert_eq!(facts[1].source.summary, "with image");
    assert_eq!(facts[2].source.summary, "before reminder after reminder");

    let joined = facts
        .iter()
        .map(|fact| fact.source.summary.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    for forbidden in [
        "system-generated-sentinel",
        "hook-sentinel",
        "skill-sentinel",
        "reminder-sentinel",
        "hidden-reminder",
        "thinking-sentinel",
        "tool-output-sentinel",
        "assistant-sentinel",
        "secret-arg",
        "raw-param",
        "QUJDRA==",
    ] {
        assert!(!joined.contains(forbidden), "leaked {forbidden}: {joined}");
    }

    let events = event_ids(&facts);
    assert_unique(&events);
    assert!(events
        .iter()
        .all(|event| event.contains("run:run_1:step:stp_1:user:")));
    let again = accepted_inner(false, "run_1", "stp_1", &messages);
    assert_eq!(events, event_ids(&again));

    assert!(accepted_inner(true, "run_1", "stp_1", &[Message::user("child input")]).is_empty());
}

#[test]
fn finalized_projects_only_public_assistant_text() {
    let messages = vec![
        Message::user("user input ignored by finalized"),
        assistant(vec![
            ContentBlock::Thinking {
                thinking: "chain-of-thought-sentinel".into(),
                signature: Some("sig".into()),
            },
            text("  visible final answer  "),
            text("(continued)"),
            tool_use("call-1", "Bash"),
            ContentBlock::ToolResult {
                tool_use_id: "call-1".into(),
                content: json!({"output": "tool-output-sentinel"}),
                is_error: false,
                text: Some("tool-output-sentinel".into()),
            },
            ContentBlock::base64_image("QUJDRA==".into(), "image/png".into()),
        ]),
        Message {
            role: Role::Assistant,
            content: vec![text("system-assistant-sentinel")],
            metadata: Some(MessageMetadata {
                source: MessageSource::SystemGenerated,
                hook_notice: None,
                skill_request: None,
                created_at: None,
            }),
        },
        Message {
            role: Role::Assistant,
            content: vec![text("hook-assistant-sentinel")],
            metadata: Some(MessageMetadata {
                source: MessageSource::Hook,
                hook_notice: Some(HookNotice::default()),
                skill_request: None,
                created_at: None,
            }),
        },
    ];

    let facts = finalized_inner(false, "run_2", "stp_2", &messages, &[]);
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].source.kind, SourceKind::ModelReport);
    assert_eq!(facts[0].source.summary, "visible final answer");
    assert_eq!(facts[0].run, "run_2");
    assert!(facts[0].execution.is_none());
    assert!(!facts[0].urgent);
    assert!(facts[0]
        .source
        .event
        .contains("run:run_2:step:stp_2:assistant:"));

    for forbidden in [
        "chain-of-thought-sentinel",
        "tool-output-sentinel",
        "system-assistant-sentinel",
        "hook-assistant-sentinel",
        "secret-arg",
        "raw-param",
        "QUJDRA==",
    ] {
        assert!(!facts[0].source.summary.contains(forbidden));
    }

    assert!(finalized_inner(true, "run_2", "stp_2", &[Message::user("child")], &[]).is_empty());
}

#[test]
fn finalized_classifies_receipts_without_leaking_params_or_receipt_text() {
    let messages = vec![assistant(vec![
        tool_use("edit-1", "Edit"),
        tool_use("write-1", "Write"),
        tool_use("edit-fail", "Edit"),
        tool_use("edit-denied", "Write"),
        tool_use("bash-1", "Bash"),
        tool_use("agent-1", "Agent"),
        tool_use("unknown-1", "mcp__sk-abcdefghijklmnopqrstuvwxyz123456"),
    ])];
    let receipts = vec![
        receipt(
            "edit-1",
            0,
            ToolOutcomeKindData::Success,
            false,
            Some("edited /tmp/password=raw-output"),
        ),
        receipt("write-1", 1, ToolOutcomeKindData::Success, false, None),
        receipt(
            "edit-fail",
            2,
            ToolOutcomeKindData::Failure,
            false,
            Some("failed output-secret"),
        ),
        receipt("edit-denied", 3, ToolOutcomeKindData::Denied, false, None),
        receipt(
            "bash-1",
            4,
            ToolOutcomeKindData::Success,
            false,
            Some("stdout-secret token=abc"),
        ),
        receipt(
            "agent-1",
            5,
            ToolOutcomeKindData::Failure,
            true,
            Some("child private output"),
        ),
        receipt("unknown-1", 6, ToolOutcomeKindData::TimedOut, false, None),
        receipt("orphan", 7, ToolOutcomeKindData::Success, false, None),
    ];

    let facts = finalized_inner(false, "run_3", "stp_3", &messages, &receipts);
    assert_eq!(facts.len(), receipts.len());
    let mut reordered = receipts.clone();
    reordered.reverse();
    let reversed = finalized_inner(false, "run_3", "stp_3", &messages, &reordered);
    assert_eq!(fact_for(&facts, "edit-1"), fact_for(&reversed, "edit-1"));

    let edit = fact_for(&facts, "edit-1");
    assert_eq!(edit.source.kind, SourceKind::EditSucceeded);
    assert!(edit.urgent);
    assert!(edit.source.summary.contains("Edit"));
    assert!(!edit.source.summary.contains("raw-output"));

    let write = fact_for(&facts, "write-1");
    assert_eq!(write.source.kind, SourceKind::EditSucceeded);
    assert!(write.urgent);

    let edit_fail = fact_for(&facts, "edit-fail");
    assert_eq!(edit_fail.source.kind, SourceKind::ModelReport);
    assert!(!edit_fail.urgent);
    assert!(edit_fail.source.summary.contains("failure"));
    assert!(!edit_fail.source.summary.contains("output-secret"));

    let edit_denied = fact_for(&facts, "edit-denied");
    assert_eq!(edit_denied.source.kind, SourceKind::ModelReport);
    assert!(!edit_denied.urgent);
    assert!(edit_denied.source.summary.contains("denied"));

    let bash = fact_for(&facts, "bash-1");
    assert_eq!(bash.source.kind, SourceKind::ModelReport);
    assert!(!bash.urgent);
    assert!(bash.source.summary.contains("Bash"));
    assert!(bash.source.summary.contains("success"));
    assert!(!bash.source.summary.contains("stdout-secret"));

    let agent = fact_for(&facts, "agent-1");
    assert_eq!(agent.source.kind, SourceKind::AgentExited);
    assert!(agent.urgent);
    assert!(agent.source.summary.contains("failure"));
    assert!(!agent.source.summary.contains("child private output"));

    let unknown = fact_for(&facts, "unknown-1");
    assert_eq!(unknown.source.kind, SourceKind::ModelReport);
    assert!(!unknown.urgent);
    assert_eq!(unknown.source.summary, "tool call: timed out");
    assert!(!unknown.source.summary.contains("mcp__"));
    assert!(!unknown.source.summary.contains("sk-"));

    let orphan = fact_for(&facts, "orphan");
    assert_eq!(orphan.source.kind, SourceKind::ModelReport);
    assert_eq!(orphan.source.summary, "tool call: success");
    assert_eq!(orphan.execution.as_deref(), Some("orphan"));

    for fact in &facts {
        assert_eq!(fact.run, "run_3");
        for forbidden in [
            "secret-arg",
            "raw-param",
            "raw-output",
            "output-secret",
            "stdout-secret",
            "child private output",
            "abcdefghijklmnopqrstuvwxyz123456",
        ] {
            assert!(
                !fact.source.summary.contains(forbidden),
                "leaked {forbidden}: {}",
                fact.source.summary
            );
        }
    }

    let events = event_ids(&facts);
    assert_unique(&events);
    assert!(events
        .iter()
        .all(|event| event.contains("run:run_3:step:stp_3:receipt:")));
    let again = finalized_inner(false, "run_3", "stp_3", &messages, &receipts);
    assert_eq!(events, event_ids(&again));
}
