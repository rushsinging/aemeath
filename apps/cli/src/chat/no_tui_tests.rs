use super::*;

#[test]
fn test_input_mode_uses_repl_for_terminal_stdin() {
    assert_eq!(input_mode(true), InputMode::Repl);
}

#[test]
fn test_input_mode_uses_pipe_once_for_non_terminal_stdin() {
    assert_eq!(input_mode(false), InputMode::PipeOnce);
}

#[test]
fn no_tui_uses_injected_router_for_exit_alias_and_reflect_arguments() {
    let wiring = composition::tools::wire_commands().expect("command wiring");
    assert!(matches!(
        resolve_slash_for_delivery(wiring.router().as_ref(), "  /quit  "),
        Ok(sdk::CommandRoute::ApplicationControl { command, .. })
            if command.command.as_str() == "exit"
    ));
    assert!(matches!(
        resolve_slash_for_delivery(wiring.router().as_ref(), "/reflect 3"),
        Ok(sdk::CommandRoute::SnapshotQuery { command, .. })
            if command.arguments.as_slice() == ["3"]
    ));
    assert!(resolve_slash_for_delivery(wiring.router().as_ref(), "/reflect 0").is_err());
}

#[test]
fn test_truncate_tool_output_keeps_short_output() {
    assert_eq!(truncate_tool_output("short"), "short");
}

#[test]
fn test_truncate_tool_output_marks_long_output() {
    let output = "x".repeat(MAX_TOOL_OUTPUT_CHARS + 1);

    assert!(truncate_tool_output(&output).ends_with("... (truncated)"));
}

#[test]
fn existing_resume_failures_keep_existing_label_and_hint() {
    use sdk::SessionResumeFailureKind;

    for (kind, label) in [
        (SessionResumeFailureKind::NotFound, "session 不存在"),
        (SessionResumeFailureKind::Corrupt, "session 文件损坏"),
        (SessionResumeFailureKind::Io, "IO 错误"),
    ] {
        assert_eq!(session_resume_failure_label(&kind), label);
        assert_eq!(
            session_resume_failure_hint(&kind),
            "    用 `/sessions` 查看可用会话，或直接开始新会话。"
        );
    }
}

fn test_sdk_event_context() -> sdk::ChatEventContext {
    sdk::ChatEventContext::new(
        sdk::ids::ChatId::new("no-tui-chat"),
        sdk::ids::ChatRunId::new("no-tui-run"),
    )
}

#[test]
fn turn_receipt_closes_input_for_regular_reply_cancel_and_failure() {
    let context = test_sdk_event_context();
    for event in [
        sdk::ChatEvent::Done {
            context: context.clone(),
        },
        sdk::ChatEvent::DoneWithDurationMs {
            context: context.clone(),
            duration_ms: 12,
        },
        sdk::ChatEvent::Cancelled {
            context,
            duration_ms: 7,
        },
        sdk::ChatEvent::SessionResumeFailed {
            kind: sdk::SessionResumeFailureKind::NotFound,
            id: "session-1".to_string(),
            message: "session not found".to_string(),
        },
    ] {
        assert!(
            turn_receipt_closes_input(&event, false),
            "regular turn receipt should close input: {event:?}"
        );
        assert!(
            turn_receipt_closes_input(&event, true),
            "query turn also closes on run/resume terminal receipt: {event:?}"
        );
    }
}

#[test]
fn turn_receipt_closes_input_for_slash_query_receipts_only_in_query_mode() {
    let query_receipts = [
        sdk::ChatEvent::ReflectionHistory { records: vec![] },
        sdk::ChatEvent::CommandResultText {
            text: "List reflection history failed: denied".to_string(),
            is_error: true,
        },
    ];
    for event in &query_receipts {
        assert!(
            turn_receipt_closes_input(event, true),
            "query receipt should close query input: {event:?}"
        );
        assert!(
            !turn_receipt_closes_input(event, false),
            "query receipt must not close regular turn input: {event:?}"
        );
    }
}

#[test]
fn turn_receipt_does_not_close_input_for_non_terminal_events() {
    let context = test_sdk_event_context();
    for event in [
        sdk::ChatEvent::AssistantTextDelta {
            context: context.clone(),
            delta: "partial".to_string(),
        },
        sdk::ChatEvent::Usage {
            input: 0,
            output: 0,
            last_input: 0,
            elapsed_secs: 0.1,
        },
    ] {
        assert!(
            !turn_receipt_closes_input(&event, false),
            "non-terminal event must keep input open: {event:?}"
        );
        assert!(
            !turn_receipt_closes_input(&event, true),
            "non-terminal event must keep query input open: {event:?}"
        );
    }
}

#[derive(Default)]
struct SingleTurnFakeClient {
    ingress: std::sync::Mutex<Option<std::sync::Arc<dyn sdk::ChatInputEventPort>>>,
    event_tx: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<sdk::ChatEvent>>>,
}

#[async_trait::async_trait]
impl sdk::AgentClient for SingleTurnFakeClient {
    async fn chat(&self, input: sdk::ChatRequest) -> Result<sdk::ChatStream, sdk::SdkError> {
        *self.ingress.lock().unwrap() = Some(input.ingress);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        *self.event_tx.lock().unwrap() = Some(tx);
        Ok(sdk::ChatStream::new(rx))
    }
}

async fn await_fake_ingress(
    client: &SingleTurnFakeClient,
) -> std::sync::Arc<dyn sdk::ChatInputEventPort> {
    for _ in 0..1000 {
        if let Some(ingress) = client.ingress.lock().unwrap().clone() {
            return ingress;
        }
        tokio::task::yield_now().await;
    }
    panic!("fake client.chat 未被调用");
}

#[tokio::test]
async fn single_turn_keeps_input_open_until_final_receipt_then_shuts_down() {
    let client = std::sync::Arc::new(SingleTurnFakeClient::default());
    let wiring = composition::tools::wire_commands().expect("command wiring");
    let mut task = tokio::spawn(run_single_turn(
        client.clone(),
        "hello".to_string(),
        wiring.router(),
    ));

    let ingress = await_fake_ingress(&client).await;
    assert!(matches!(
        ingress.recv_next().await,
        Some(sdk::ChatInputEvent::UserMessage { .. })
    ));
    // 模型尚未产生终态回执：此时不能 EOF，否则驱动会在等待本轮时被关闭。
    let early =
        tokio::time::timeout(std::time::Duration::from_millis(80), ingress.recv_next()).await;
    assert!(early.is_err(), "终态回执前输入通道必须保持打开");

    let event_tx = client
        .event_tx
        .lock()
        .unwrap()
        .take()
        .expect("event sender");
    event_tx
        .send(sdk::ChatEvent::DoneWithDurationMs {
            context: test_sdk_event_context(),
            duration_ms: 5,
        })
        .unwrap();
    drop(event_tx);

    tokio::time::timeout(std::time::Duration::from_secs(2), &mut task)
        .await
        .expect("单轮应在终态回执后收口")
        .expect("join")
        .expect("run_single_turn");

    let after = tokio::time::timeout(std::time::Duration::from_millis(200), ingress.recv_next())
        .await
        .expect("终态回执后输入通道应释放");
    assert!(after.is_none());
}

#[tokio::test]
async fn slash_query_turn_closes_on_query_receipt() {
    let client = std::sync::Arc::new(SingleTurnFakeClient::default());
    let wiring = composition::tools::wire_commands().expect("command wiring");
    let mut task = tokio::spawn(run_single_turn(
        client.clone(),
        "/reflect 3".to_string(),
        wiring.router(),
    ));

    let ingress = await_fake_ingress(&client).await;
    assert!(matches!(
        ingress.recv_next().await,
        Some(sdk::ChatInputEvent::QueryReflectionHistory { limit: 3 })
    ));

    let event_tx = client
        .event_tx
        .lock()
        .unwrap()
        .take()
        .expect("event sender");
    event_tx
        .send(sdk::ChatEvent::CommandResultText {
            text: "List reflection history failed: denied".to_string(),
            is_error: true,
        })
        .unwrap();
    drop(event_tx);

    tokio::time::timeout(std::time::Duration::from_secs(2), &mut task)
        .await
        .expect("查询回执后应结束本轮")
        .expect("join")
        .expect("run_single_turn");

    let after = tokio::time::timeout(std::time::Duration::from_millis(200), ingress.recv_next())
        .await
        .expect("查询回执后输入通道应释放");
    assert!(after.is_none());
}
