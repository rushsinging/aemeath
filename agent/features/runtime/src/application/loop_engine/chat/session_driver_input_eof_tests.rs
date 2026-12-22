// 输入源在模型调用期间关闭（EOF）时的会话驱动回归测试。
//
// 语义边界：
// - EOF 只代表输入源不再投递事件，NEVER 一律视为取消：no_tui 等一次性输入源
//   在模型调用期间关闭后，已发起的模型调用仍须正常完成并持久化。
// - EOF 后不得继续轮询已关闭的输入源（`pump_while_invoking` 热循环空转）。
// - TUI 退出经现有 `cancel_current_run` 取消机制显式停止模型，而不是依赖 EOF。

use std::sync::atomic::{AtomicBool, Ordering};

/// EOF 后仍能完成的慢模型：调用开始后延迟固定时间再返回文本流。
#[derive(Clone)]
struct SlowThenCompleteProvider {
    started: Arc<AtomicBool>,
    delay: std::time::Duration,
}

#[async_trait]
impl ScriptedLlmProvider for SlowThenCompleteProvider {
    async fn scripted_invocation_stream(
        &self,
        _request: &crate::ports::provider_port::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        self.started.store(true, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        Ok(text_completion_stream(
            "completed after eof".to_string(),
            1,
            1,
        ))
    }

    fn model_name(&self) -> &str {
        "test-model"
    }

    fn provider_name(&self) -> &str {
        "test-provider"
    }
}

/// 阻塞直到取消令牌触发，模拟进行中的模型调用被显式取消。
#[derive(Clone)]
struct CancellableInFlightProvider {
    started: Arc<AtomicBool>,
}

#[async_trait]
impl ScriptedLlmProvider for CancellableInFlightProvider {
    async fn scripted_invocation_stream(
        &self,
        request: &crate::ports::provider_port::ProviderRequestData,
    ) -> Result<ProviderResponseStream, ProviderError> {
        self.started.store(true, Ordering::SeqCst);
        request.cancellation.cancelled().await;
        Err(ProviderError::cancelled())
    }

    fn model_name(&self) -> &str {
        "test-model"
    }

    fn provider_name(&self) -> &str {
        "test-provider"
    }
}

fn main_driver_with_provider<I>(
    provider: Arc<dyn ScriptedLlmProvider>,
    sink: RecordingSink,
    input_events: I,
    session_id: &str,
) -> SessionCommandDriverInput<RecordingSink, I>
where
    I: crate::application::loop_engine::input_strategy::SessionInputPort,
{
    let shell = test_shell();
    shell
        .model_state
        .update_binding(crate::application::model::fakes::binding_from_llm_provider(
            provider,
        ));
    shell.set_test_session_id(session_id);
    test_session_driver_input(sink, input_events, shell)
}

async fn wait_until_started(started: &AtomicBool, description: &str) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !started.load(Ordering::SeqCst) {
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for {description}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_eof_during_model_invocation_completes_model_without_spinning() {
    let sink = RecordingSink::default();
    let (input_tx, input_events) = ChannelInputEvents::new();
    let started = Arc::new(AtomicBool::new(false));
    let provider = Arc::new(SlowThenCompleteProvider {
        started: started.clone(),
        delay: std::time::Duration::from_millis(50),
    });
    input_tx
        .send(sdk::ChatInputEvent::user_message("hello", Vec::new()))
        .unwrap();

    let ctx = main_driver_with_provider(
        provider,
        sink.clone(),
        input_events.clone(),
        "test-input-eof-during-model",
    );
    let driver = tokio::spawn(run_session_command_driver(ctx));
    wait_until_started(&started, "model invocation start").await;

    // 模型调用进行中关闭输入源（一次性输入源 EOF / TUI 退出）。
    drop(input_tx);

    tokio::time::timeout(std::time::Duration::from_secs(5), driver)
        .await
        .expect("EOF 后模型调用必须完成，不得在已关闭的输入源上持续空转")
        .unwrap();

    let events = sink.events();
    assert!(
        events
            .iter()
            .any(|event| event == "Text:completed after eof"),
        "一次性输入源关闭后已发起的模型调用仍须完成: {events:?}"
    );
    assert!(
        events.iter().any(|event| event == "DoneWithDuration"),
        "模型完成须发布终态回执: {events:?}"
    );
    assert!(
        !events.iter().any(|event| event == "Cancelled"),
        "EOF 不得被一律当作取消: {events:?}"
    );
    assert!(
        input_events.recv_next_input_call_count() <= 3,
        "EOF 后不得继续轮询已关闭输入源，实际调用次数={}",
        input_events.recv_next_input_call_count()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_after_input_eof_stops_inflight_model_and_completes_shutdown() {
    let sink = RecordingSink::default();
    let (input_tx, input_events) = ChannelInputEvents::new();
    let started = Arc::new(AtomicBool::new(false));
    let provider = Arc::new(CancellableInFlightProvider {
        started: started.clone(),
    });
    input_tx
        .send(sdk::ChatInputEvent::user_message("hello", Vec::new()))
        .unwrap();

    let active_run = Arc::new(crate::application::run::active_registry::wire_active_run_registry());
    let mut shell = test_shell();
    shell.active_run = active_run.clone();
    shell
        .model_state
        .update_binding(crate::application::model::fakes::binding_from_llm_provider(
            provider,
        ));
    shell.set_test_session_id("test-cancel-after-input-eof");
    let ctx = test_session_driver_input(sink.clone(), input_events, shell);
    let driver = tokio::spawn(run_session_command_driver(ctx));

    wait_until_started(&started, "cancelable model invocation start").await;
    loop {
        if active_run.active_id().is_some() {
            break;
        }
        tokio::task::yield_now().await;
    }

    // TUI 退出顺序：输入源先 EOF，随后经现有取消机制发出 session shutdown。
    drop(input_tx);
    assert_eq!(
        active_run.cancel_current_main(sdk::ControlDeadline::from_unix_millis(1)),
        sdk::CancelCurrentRunOutcome::Accepted,
        "进行中的模型调用应被现有 cancel_current_run 机制受理"
    );

    tokio::time::timeout(std::time::Duration::from_secs(5), driver)
        .await
        .expect("显式取消后驱动必须在 EOF 上完成 shutdown，不得空转或 hang")
        .unwrap();
    assert!(
        active_run.active_id().is_none(),
        "取消收口后活跃 Run 必须被清理: still_active={:?}",
        active_run.active_id()
    );

    let events = sink.events();
    assert!(
        events.iter().any(|event| event == "Cancelled"),
        "显式取消须停止进行中的模型调用并发布 Cancelled: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|event| !event.starts_with("Text:completed after eof")),
        "取消后不得再输出被取消模型的结果: {events:?}"
    );
}
