//! canonical 原文解析测试（#2160 §15.9）：分页 / 单条 / 越界 / 缺失。
//!
//! `SessionManagementPort` 是 sealed trait，无法在本 crate 造 fake，因此对
//! 纯解析函数 `fetch_from_session` 做覆盖；端口层只做一次 load + 委托。

use super::*;

fn message(text: &str) -> Message {
    Message {
        role: share::message::Role::Assistant,
        content: vec![ContentBlock::Text {
            text: text.to_owned(),
        }],
        metadata: None,
    }
}

fn run_key() -> String {
    share::ids::RunId::new("run_1").to_string()
}

fn step_key(name: &str) -> String {
    share::ids::RunStepId::new(name).to_string()
}

fn session_with(messages: Vec<Message>) -> CanonicalSession {
    let step = CommittedRunStep::outcome_only(
        step_key("stp_1"),
        context::FinalizedOutcomeRecord::compatibility(messages),
    );
    let mut session = CanonicalSession::fixture(share::ids::SessionId::new("ses_1").as_ref());
    session.run_slices =
        context::SessionHistory::from_slices(vec![context::CommittedRunSlice::new(
            run_key(),
            vec![step],
        )]);
    session
}

fn locator(step_id: &str) -> workflow::EvidenceLocator {
    workflow::EvidenceLocator {
        session_id: share::ids::SessionId::new("ses_1"),
        run_id: share::ids::RunId::new("run_1"),
        step_id: share::ids::RunStepId::new(step_id),
        message_index: 0,
    }
}

#[test]
fn fetch_returns_single_message_by_index() {
    let session = session_with(vec![message("first"), message("second")]);
    let page = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_1"),
            index: Some(1),
            page: None,
            message_offset: None,
        },
    )
    .expect("fetch");
    assert_eq!(page.total, 2);
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].text, "second");
    assert_eq!(page.messages[0].role, "assistant");
    assert!(!page.truncated);
}

#[test]
fn fetch_pages_and_reports_next_page() {
    let messages: Vec<Message> = (0..25).map(|i| message(&format!("m{i}"))).collect();
    let session = session_with(messages);
    let page0 = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_1"),
            index: None,
            page: Some(0),
            message_offset: None,
        },
    )
    .expect("page 0");
    assert_eq!(page0.messages.len(), 20);
    assert_eq!(page0.next_page, Some(20));
    assert!(page0.truncated);

    let page1 = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_1"),
            index: None,
            page: Some(20),
            message_offset: None,
        },
    )
    .expect("page 1");
    assert_eq!(page1.messages.len(), 5);
    assert_eq!(page1.messages[0].index, 20);
    assert_eq!(page1.next_page, None);
    assert!(!page1.truncated);
}

#[test]
fn missing_step_reports_cleaned() {
    let session = session_with(vec![message("a")]);
    let error = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_missing"),
            index: None,
            page: None,
            message_offset: None,
        },
    )
    .expect_err("missing step");
    assert!(matches!(
        error,
        workflow::TraceContentError::LocatorNotFound(_)
    ));
}

#[test]
fn out_of_range_index_reports_locator_not_found() {
    let session = session_with(vec![message("a")]);
    let error = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_1"),
            index: Some(9),
            page: None,
            message_offset: None,
        },
    )
    .expect_err("out of range");
    assert!(matches!(
        error,
        workflow::TraceContentError::LocatorNotFound(_)
    ));
}

#[test]
fn tool_blocks_are_labelled_in_text() {
    let message = Message {
        role: share::message::Role::Assistant,
        content: vec![
            ContentBlock::Text {
                text: "go".to_owned(),
            },
            ContentBlock::ToolUse {
                id: "t1".to_owned(),
                name: "Bash".to_owned(),
                input: serde_json::json!({ "command": "ls" }),
            },
        ],
        metadata: None,
    };
    let session = session_with(vec![message]);
    let page = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_1"),
            index: Some(0),
            page: None,
            message_offset: None,
        },
    )
    .expect("fetch");
    assert!(page.messages[0].text.contains("[tool_use] Bash"));
}

#[test]
fn image_blocks_are_type_only_without_base64() {
    let message = Message {
        role: share::message::Role::User,
        content: vec![ContentBlock::Image {
            source: share::message::ImageSource::Base64 {
                media_type: "image/png".to_owned(),
                data: "BASE64_SECRET".to_owned(),
            },
            placeholder: None,
        }],
        metadata: None,
    };
    let session = session_with(vec![message]);
    let page = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_1"),
            index: Some(0),
            page: None,
            message_offset: None,
        },
    )
    .expect("fetch");
    assert_eq!(page.messages[0].text, "[image]");
    assert!(!page.messages[0].text.contains("BASE64_SECRET"));
}

#[test]
fn fetch_applies_message_offset_on_utf8_boundary() {
    let session = session_with(vec![message("中文abc")]);
    let page = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_1"),
            index: Some(0),
            page: None,
            message_offset: Some(3),
        },
    )
    .expect("fetch");
    assert_eq!(page.messages[0].text, "文abc");
}

#[test]
fn fetch_rejects_non_boundary_message_offset() {
    let session = session_with(vec![message("中文abc")]);
    let error = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_1"),
            index: Some(0),
            page: None,
            message_offset: Some(1),
        },
    )
    .expect_err("offset inside UTF-8 code point must fail");
    assert!(
        matches!(error, workflow::TraceContentError::LocatorMalformed(_)),
        "{error:?}"
    );
}

#[test]
fn fetch_page_applies_message_offset_to_first_message() {
    let session = session_with(vec![message("first-tail"), message("second")]);
    let page = fetch_from_session(
        &session,
        &workflow::TraceContentQuery {
            locator: locator("stp_1"),
            index: None,
            page: Some(0),
            message_offset: Some(5),
        },
    )
    .expect("fetch");
    assert_eq!(page.messages[0].text, "-tail");
    assert_eq!(page.messages[1].text, "second");
}
