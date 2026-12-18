use crossterm::event::{KeyCode, KeyModifiers};

use super::super::testing::{input, ExpectedEffect, TuiScenarioHarness};
use crate::tui::adapter::tui_runtime_event::{
    TuiInteractionBody, TuiInteractionRequest, TuiOptionItem, TuiRuntimeEvent, TuiUserQuestion,
};
use crate::tui::effect::effect::Effect;
use crate::tui::model::conversation::{
    ask_user::AskUserSnapshot, block::AskUserPhase, interaction::UiInteractionReply,
};

fn single_request(id: &str, multiple_choices: bool) -> TuiRuntimeEvent {
    let options = if multiple_choices {
        ["A", "B"]
            .map(|title| TuiOptionItem {
                title: title.into(),
                description: None,
            })
            .to_vec()
    } else {
        Vec::new()
    };
    TuiRuntimeEvent::InteractionRequested(TuiInteractionRequest {
        request_id: id.into(),
        run_id: "ask-run".into(),
        tool_call_id: None,
        body: TuiInteractionBody::UserQuestions(vec![TuiUserQuestion {
            prompt: "补充说明".into(),
            options,
            allow_multi: multiple_choices,
            allow_free_input: !multiple_choices,
            default: None,
        }]),
    })
}

fn notifications(harness: &TuiScenarioHarness) -> usize {
    harness
        .effects()
        .iter()
        .filter(|effect| matches!(effect, Effect::SendTerminalNotification { .. }))
        .count()
}

fn submit_answer(harness: &mut TuiScenarioHarness, id: &str, text: &str) {
    harness.expect_effect(ExpectedEffect::ReplyInteraction {
        request_id: Some(id.into()),
        reply: Some(UiInteractionReply::UserAnswers(vec![text.into()])),
        replies: vec![],
    });
    keys(harness, &[KeyCode::Enter]);
}

async fn cancel_first_question(id: &str) -> TuiScenarioHarness {
    let mut harness = TuiScenarioHarness::new(100, 30);
    harness.app.chat.start_processing();
    harness.app.agent_client = Some(std::sync::Arc::new(
        super::interaction::AcceptingInteractionClient,
    ));
    harness.runtime_event(single_request(id, false));
    harness.paste("已放弃的草稿");
    harness.expect_effect(ExpectedEffect::CancelInteraction { replies: vec![] });
    keys(&mut harness, &[KeyCode::Esc]);
    harness.execute_last_effect().await; // allow tea_side_effect: scenario drives the production effect executor
    assert!(harness
        .app
        .model
        .conversation
        .active_interaction()
        .is_none());
    harness
}

#[tokio::test]
async fn ask_user_esc_cannot_send_cancelled_text_with_the_next_batch() {
    let mut harness = cancel_first_question("018f0000-0000-7000-8000-000000000012").await;
    let next = "018f0000-0000-7000-8000-000000000013";
    harness.runtime_event(single_request(next, false));
    harness.paste("仅本次提交");
    submit_answer(&mut harness, next, "仅本次提交");
    harness.execute_last_effect().await; // allow tea_side_effect: scenario drives the production effect executor
    harness.runtime_event(single_request(next, false));
    assert_eq!(notifications(&harness), 2);
    assert!(harness
        .app
        .model
        .conversation
        .active_interaction()
        .is_none());
    harness.assert_idle();
}

#[tokio::test]
async fn ask_user_esc_completed_request_cannot_reopen_or_notify_again() {
    let id = "018f0000-0000-7000-8000-000000000012";
    let mut harness = cancel_first_question(id).await;
    harness.runtime_event(single_request(id, false));
    assert_eq!(notifications(&harness), 1);
    assert!(harness
        .app
        .model
        .conversation
        .active_interaction()
        .is_none());
    assert!(harness.app.model.conversation.ask_user_snapshot().is_none());
    harness.assert_idle();
}

#[tokio::test]
async fn ask_user_esc_rejected_cancel_keeps_all_drafts_without_reopening() {
    use KeyCode::*;
    let mut harness = questionnaire();
    keys(&mut harness, &[Enter, Char(' '), Enter]);
    harness.paste("未提交");
    keys(&mut harness, &[Esc, Esc]);
    harness.expect_effect(ExpectedEffect::CancelInteraction { replies: vec![] });
    keys(&mut harness, &[Esc]);
    harness.execute_last_effect().await; // allow tea_side_effect: scenario drives the production effect executor
    assert_eq!(current(&harness).active_index, 0);
    keys(&mut harness, &[Enter]);
    assert_eq!(current(&harness).selected, [true, false]);
    keys(&mut harness, &[Enter]);
    assert_eq!(
        harness
            .app
            .model
            .conversation
            .ask_user_chat_text()
            .as_deref(),
        Some("未提交")
    );
    assert_eq!(notifications(&harness), 1);
    harness.assert_idle();
}

#[tokio::test]
async fn ask_user_rejected_single_answer_keeps_text_and_cursor_for_retry() {
    let id = "018f0000-0000-7000-8000-000000000014";
    let mut harness = TuiScenarioHarness::new(100, 30);
    harness.app.chat.start_processing();
    harness.runtime_event(single_request(id, false));
    harness.paste("春秋");
    keys(&mut harness, &[KeyCode::Left]);
    submit_answer(&mut harness, id, "春秋");
    harness.execute_last_effect().await; // allow tea_side_effect: missing client rejects this submission
    assert!(current(&harness).chat_input_active);
    assert_eq!(current(&harness).chat_input_cursor, "春".len());
    keys(&mut harness, &[KeyCode::Char('夏')]);
    submit_answer(&mut harness, id, "春夏秋");
    assert_eq!(notifications(&harness), 1);
    harness.assert_idle();
}

#[tokio::test]
async fn ask_user_rejected_single_answer_keeps_checks_for_retry() {
    let id = "018f0000-0000-7000-8000-000000000015";
    let mut harness = TuiScenarioHarness::new(100, 30);
    harness.app.chat.start_processing();
    harness.runtime_event(single_request(id, true));
    keys(&mut harness, &[KeyCode::Char(' '), KeyCode::Down]);
    submit_answer(&mut harness, id, "A");
    harness.execute_last_effect().await; // allow tea_side_effect: missing client rejects this submission
    assert_eq!(current(&harness).selected, [true, false]);
    keys(&mut harness, &[KeyCode::Char(' ')]);
    submit_answer(&mut harness, id, "A, B");
    assert_eq!(notifications(&harness), 1);
    harness.assert_idle();
}

fn questionnaire() -> TuiScenarioHarness {
    let mut harness = TuiScenarioHarness::new(80, 30);
    harness.app.chat.start_processing();
    let question =
        |prompt: &str, options: &[&str], allow_multi, allow_free_input| TuiUserQuestion {
            prompt: prompt.into(),
            options: options
                .iter()
                .map(|title| TuiOptionItem {
                    title: (*title).into(),
                    description: None,
                })
                .collect(),
            allow_multi,
            allow_free_input,
            default: None,
        };
    harness.runtime_event(TuiRuntimeEvent::InteractionRequested(
        TuiInteractionRequest {
            request_id: "018f0000-0000-7000-8000-000000000016".into(),
            run_id: "run".into(),
            tool_call_id: None,
            body: TuiInteractionBody::UserQuestions(vec![
                question("范围", &["A", "B"], false, true),
                question("验证", &["C", "D"], true, false),
                question("说明", &[], false, true),
            ]),
        },
    ));
    harness
}

fn keys(harness: &mut TuiScenarioHarness, codes: &[KeyCode]) {
    for &code in codes {
        harness.key(input::press(code, KeyModifiers::NONE));
    }
    harness.render();
}

fn current(harness: &TuiScenarioHarness) -> AskUserSnapshot {
    harness
        .app
        .model
        .conversation
        .ask_user_snapshot()
        .expect("问卷仍可作答")
}

fn confirming() -> TuiScenarioHarness {
    use KeyCode::*;
    let mut h = questionnaire();
    keys(&mut h, &[Down, Enter, Char(' '), Down, Enter]);
    h.paste("草稿");
    keys(&mut h, &[Enter]);
    assert_eq!(current(&h).phase, AskUserPhase::Confirming);
    h
}

#[test]
fn ask_user_esc_walks_from_confirmation_to_first_question_before_cancel() {
    use KeyCode::*;
    let mut h = confirming();
    keys(&mut h, &[Esc]);
    assert_eq!(current(&h).active_index, 2);
    assert_eq!(current(&h).phase, AskUserPhase::Answering);
    assert_eq!(
        h.app.model.conversation.ask_user_chat_text().as_deref(),
        Some("草稿")
    );
    assert!(h.screen().replace(' ', "").contains("[Esc]上一题"));
    keys(&mut h, &[Esc]);
    assert_eq!(current(&h).active_index, 1);
    assert_eq!(current(&h).selected, [true, false]);
    assert_eq!(current(&h).cursor, 1);
    keys(&mut h, &[Esc]);
    assert_eq!(current(&h).active_index, 0);
    assert_eq!(current(&h).cursor, 1);
    assert!(h.screen().replace(' ', "").contains("[Esc]取消"));
    h.expect_effect(ExpectedEffect::CancelInteraction { replies: vec![] });
    keys(&mut h, &[Esc]);
    assert!(h.app.model.conversation.ask_user_snapshot().is_none());
    assert_eq!(
        h.effects()
            .iter()
            .filter(|e| matches!(e, Effect::CancelInteraction { .. }))
            .count(),
        1
    );
    h.assert_idle();
}

#[test]
fn ask_user_esc_rechecks_each_draft_after_editing_confirmed_answers() {
    use KeyCode::*;
    let mut harness = confirming();
    keys(&mut harness, &[Esc, Left, Esc, Char(' '), Esc, Enter]);
    assert_eq!(current(&harness).active_index, 1);
    assert_eq!(current(&harness).selected, [true, true]);
    keys(&mut harness, &[Enter]);
    assert_eq!(current(&harness).phase, AskUserPhase::Answering);
    assert_eq!(current(&harness).active_index, 2);
    assert_eq!(current(&harness).chat_input_cursor, "草".len());
    keys(&mut harness, &[Enter, Esc, Char('新'), Enter]);
    assert_eq!(current(&harness).phase, AskUserPhase::Confirming);
    assert!(
        harness.screen().replace(' ', "").contains("草新稿"),
        "{}",
        harness.screen()
    );
    harness.expect_effect(ExpectedEffect::ReplyInteraction {
        request_id: Some("018f0000-0000-7000-8000-000000000016".into()),
        reply: Some(UiInteractionReply::UserAnswers(vec![
            "B".into(),
            "C, D".into(),
            "草新稿".into(),
        ])),
        replies: vec![],
    });
    keys(&mut harness, &[Enter]);
    harness.assert_idle();
}

#[test]
fn ask_user_esc_preserves_unconfirmed_checks_and_unicode_cursor_without_resending_notification() {
    use KeyCode::*;
    let mut h = questionnaire();
    keys(&mut h, &[Enter, Down, Char(' '), Esc]);
    assert_eq!(current(&h).active_index, 0);
    keys(&mut h, &[Down, Enter]);
    assert_eq!(current(&h).selected, [false, true]);
    assert_eq!(current(&h).cursor, 1);
    keys(&mut h, &[Enter]);
    h.paste("春秋");
    keys(&mut h, &[Left, Esc, Enter]);
    assert_eq!(current(&h).chat_input_cursor, "春".len());
    keys(&mut h, &[Char('夏'), Enter]);
    assert_eq!(current(&h).phase, AskUserPhase::Confirming);
    assert!(h.screen().replace(' ', "").contains("[Esc]返回最后一题"));
    keys(&mut h, &[Esc, Char('冬'), Esc, Enter]);
    assert_eq!(current(&h).active_index, 2);
    assert_eq!(
        h.app.model.conversation.ask_user_chat_text().as_deref(),
        Some("春夏冬秋")
    );
    keys(&mut h, &[Enter]);
    h.expect_effect(ExpectedEffect::ReplyInteraction {
        request_id: Some("018f0000-0000-7000-8000-000000000016".into()),
        reply: Some(UiInteractionReply::UserAnswers(vec![
            "B".into(),
            "D".into(),
            "春夏冬秋".into(),
        ])),
        replies: vec![],
    });
    keys(&mut h, &[Enter]);
    assert_eq!(notifications(&h), 1);
    h.assert_idle();
}

#[test]
fn ask_user_esc_returns_to_options_before_cancelling_and_keeps_free_input() {
    use KeyCode::*;
    let mut h = questionnaire();
    keys(&mut h, &[Up, Enter]);
    h.paste("中🙂文");
    keys(&mut h, &[Left, Esc]);
    assert!(!current(&h).chat_input_active);
    assert_eq!(current(&h).cursor, 2);
    keys(&mut h, &[Enter]);
    assert_eq!(
        h.app.model.conversation.ask_user_chat_text().as_deref(),
        Some("中🙂文")
    );
    assert_eq!(current(&h).chat_input_cursor, "中🙂".len());
    keys(&mut h, &[Esc]);
    h.expect_effect(ExpectedEffect::CancelInteraction { replies: vec![] });
    keys(&mut h, &[Esc]);
    h.assert_idle();
}

#[test]
fn ask_user_explicit_cancel_and_ctrl_c_still_exit_immediately() {
    for shortcut in [false, true] {
        let mut h = confirming();
        h.expect_effect(ExpectedEffect::CancelInteraction { replies: vec![] });
        if shortcut {
            h.key(input::press(KeyCode::Char('c'), KeyModifiers::CONTROL));
        } else {
            keys(&mut h, &[KeyCode::Down, KeyCode::Enter]);
        }
        assert!(h.app.model.conversation.ask_user_snapshot().is_none());
        h.assert_idle();
    }
}
