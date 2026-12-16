use super::constants::MAX_TOOL_OUTPUT_CHARS;
use std::io::IsTerminal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputMode {
    PipeOnce,
    Repl,
}

pub(crate) fn input_mode(stdin_is_terminal: bool) -> InputMode {
    if stdin_is_terminal {
        InputMode::Repl
    } else {
        InputMode::PipeOnce
    }
}

pub(crate) fn resolve_slash_for_delivery(
    router: &dyn sdk::CommandRouterPort,
    input: &str,
) -> Result<sdk::CommandRoute, sdk::CommandParseError> {
    router.resolve(sdk::SlashInput::new(input))
}

pub(crate) async fn run_no_tui_chat(
    client: std::sync::Arc<dyn sdk::AgentClient>,
    session_id: String,
    command_router: std::sync::Arc<dyn sdk::CommandRouterPort>,
) -> Result<(), sdk::SdkError> {
    match input_mode(std::io::stdin().is_terminal()) {
        InputMode::PipeOnce => run_pipe_once(client, command_router).await?,
        InputMode::Repl => run_repl_loop(client, command_router).await?,
    }
    println!("aemeath --resume {session_id}");
    Ok(())
}

async fn run_pipe_once(
    client: std::sync::Arc<dyn sdk::AgentClient>,
    command_router: std::sync::Arc<dyn sdk::CommandRouterPort>,
) -> Result<(), sdk::SdkError> {
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)
        .map_err(|e| sdk::SdkError::Internal(format!("读取 stdin 失败: {e}")))?;
    if input.trim().is_empty() {
        return Ok(());
    }
    run_single_turn(client, input, command_router).await
}

async fn run_repl_loop(
    client: std::sync::Arc<dyn sdk::AgentClient>,
    command_router: std::sync::Arc<dyn sdk::CommandRouterPort>,
) -> Result<(), sdk::SdkError> {
    let mut line = String::new();
    loop {
        eprint!("> ");
        std::io::Write::flush(&mut std::io::stderr())
            .map_err(|e| sdk::SdkError::Internal(format!("刷新 stderr 失败: {e}")))?;
        line.clear();
        let bytes = std::io::stdin()
            .read_line(&mut line)
            .map_err(|e| sdk::SdkError::Internal(format!("读取 stdin 失败: {e}")))?;
        if bytes == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        if line.trim_start().starts_with('/') {
            match resolve_slash_for_delivery(command_router.as_ref(), &line) {
                Ok(sdk::CommandRoute::ApplicationControl { command, .. })
                    if command.command.as_str() == "exit" =>
                {
                    break;
                }
                Err(error) => {
                    eprintln!("{error}");
                    continue;
                }
                _ => {}
            }
        }
        run_single_turn(
            client.clone(),
            line.trim_end().to_string(),
            command_router.clone(),
        )
        .await?;
        println!();
    }
    Ok(())
}

async fn run_single_turn(
    client: std::sync::Arc<dyn sdk::AgentClient>,
    text: String,
    command_router: std::sync::Arc<dyn sdk::CommandRouterPort>,
) -> Result<(), sdk::SdkError> {
    let reflection_limit = if text.trim_start().starts_with('/') {
        match resolve_slash_for_delivery(command_router.as_ref(), &text) {
            Ok(sdk::CommandRoute::SnapshotQuery { command, .. })
                if command.command.as_str() == "reflect" =>
            {
                command
                    .arguments
                    .as_slice()
                    .first()
                    .and_then(|value| value.parse::<usize>().ok())
            }
            Ok(sdk::CommandRoute::SkillRequest(_)) => None,
            Ok(_) => {
                eprintln!("该命令暂不支持 no-TUI 执行。");
                return Ok(());
            }
            Err(error) => {
                eprintln!("{error}");
                return Ok(());
            }
        }
    } else {
        None
    };
    let skill_request = if text.trim_start().starts_with('/') {
        match resolve_slash_for_delivery(command_router.as_ref(), &text) {
            Ok(sdk::CommandRoute::SkillRequest(command)) => Some(sdk::SkillRequest {
                input_id: sdk::InputId::new_v7(),
                skill: command.skill,
                arguments: command.arguments.join(),
                raw_input: text.clone(),
            }),
            _ => None,
        }
    } else {
        None
    };
    let (input_tx, input_port) =
        crate::tui::effect::session::processing::TuiInputEventPort::channel();
    let input_is_query = reflection_limit.is_some();
    let event = if let Some(limit) = reflection_limit {
        sdk::ChatInputEvent::QueryReflectionHistory { limit }
    } else if let Some(request) = skill_request {
        sdk::ChatInputEvent::SkillRequest(request)
    } else {
        sdk::ChatInputEvent::user_message(text, Vec::new())
    };
    input_tx
        .send(event)
        .map_err(|_| sdk::SdkError::Internal("单轮输入通道已关闭".into()))?;
    // 单轮输入通道必须活到本轮回执落地：驱动在调用模型期间会并行监听该端口
    // （pump_while_invoking），过早 EOF 会被当成反复就绪的空闲输入并卡住本轮。
    // 收到本轮终态回执后再释放 sender，让 runtime 经空闲 EOF 走正常 Shutdown 收口；
    // 输出端继续排空到 stream 关闭，不跳过最终事件与持久化。
    let mut turn_input_tx = Some(input_tx);
    let mut stream = client
        .chat(sdk::ChatRequest {
            ingress: std::sync::Arc::new(input_port),
        })
        .await?;
    // #636 D1: SIGTERM/SIGHUP 时让 stream 自然结束（runtime 端会 graceful + auto-save）。
    let mut sig_term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let mut sig_hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
    loop {
        let event = tokio::select! {
            biased;
            ev = stream.recv() => match ev { Some(e) => e, None => break, },
            _ = async { match &mut sig_term { Some(s) => s.recv().await, None => std::future::pending().await } } => {
                log::info!(target: crate::LOG_TARGET, "no_tui: received SIGTERM, draining stream");
                continue;
            }
            _ = async { match &mut sig_hup { Some(s) => s.recv().await, None => std::future::pending().await } } => {
                log::info!(target: crate::LOG_TARGET, "no_tui: received SIGHUP, draining stream");
                continue;
            }
        };
        let closes_input = turn_receipt_closes_input(&event, input_is_query);
        crate::tui::effect::session::processing::log_sdk_event(&event, "no_tui.recv");
        render_event(event)?;
        if closes_input {
            drop(turn_input_tx.take());
        }
    }
    Ok(())
}

/// 判断事件是否为本轮输入对应的最终回执。
///
/// 单轮/REPL 每轮只有一个 ingress channel：必须在回执落地后关闭它，
/// runtime 才会在空闲接收处观察到 EOF 并走 `IdleResult::Shutdown` 正常收口。
/// 常规消息/技能请求以 Run 终态（Done/DoneWithDuration/Cancelled）收口；
/// Slash 即时查询（当前为 `/reflect`）以对应查询回执收口，其失败回执为
/// `CommandResultText`。恢复失败是会话恢复命令的回执，同样结束本轮等待。
fn turn_receipt_closes_input(event: &sdk::ChatEvent, input_is_query: bool) -> bool {
    match event {
        sdk::ChatEvent::Done { .. }
        | sdk::ChatEvent::DoneWithDurationMs { .. }
        | sdk::ChatEvent::Cancelled { .. }
        | sdk::ChatEvent::SessionResumeFailed { .. } => true,
        sdk::ChatEvent::ReflectionHistory { .. } | sdk::ChatEvent::CommandResultText { .. }
            if input_is_query =>
        {
            true
        }
        _ => false,
    }
}

fn session_resume_failure_label(kind: &sdk::SessionResumeFailureKind) -> &'static str {
    use sdk::SessionResumeFailureKind;

    match kind {
        SessionResumeFailureKind::NotFound => "session 不存在",
        SessionResumeFailureKind::Corrupt => "session 文件损坏",
        SessionResumeFailureKind::Io => "IO 错误",
    }
}

fn session_resume_failure_hint(kind: &sdk::SessionResumeFailureKind) -> &'static str {
    use sdk::SessionResumeFailureKind;

    match kind {
        SessionResumeFailureKind::NotFound
        | SessionResumeFailureKind::Corrupt
        | SessionResumeFailureKind::Io => "    用 `/sessions` 查看可用会话，或直接开始新会话。",
    }
}

fn render_event(event: sdk::ChatEvent) -> Result<(), sdk::SdkError> {
    match event {
        sdk::ChatEvent::AssistantTextDelta { delta, .. } => print_stdout(&delta)?,
        sdk::ChatEvent::Token { text, .. } => print_stdout(&text)?,
        sdk::ChatEvent::BlockComplete { .. } => {}
        sdk::ChatEvent::SkillsUpdated { .. }
        | sdk::ChatEvent::ThinkingDelta { .. }
        | sdk::ChatEvent::Thinking { .. }
        | sdk::ChatEvent::ModelInvocationRetrying { .. }
        | sdk::ChatEvent::TurnStarted { .. }
        | sdk::ChatEvent::MicrocompactCompleted { .. }
        | sdk::ChatEvent::MicrocompactDone { .. }
        | sdk::ChatEvent::SessionMessageStateChanged { .. }
        | sdk::ChatEvent::HookNotice { .. }
        | sdk::ChatEvent::CompactOperationRolledBack { .. }
        | sdk::ChatEvent::CompactOperationCompleted { .. }
        | sdk::ChatEvent::CompactRollback { .. }
        | sdk::ChatEvent::CompactFinished { .. }
        | sdk::ChatEvent::UserMessagesAdopted { .. }
        | sdk::ChatEvent::UserMessagesQueued { .. }
        | sdk::ChatEvent::RunStarted { .. }
        | sdk::ChatEvent::RunStepStarted { .. }
        | sdk::ChatEvent::RunStepCompleted { .. }
        | sdk::ChatEvent::RunStepCancellationRequested { .. }
        | sdk::ChatEvent::RunStepFinalizationStarted { .. }
        | sdk::ChatEvent::RunStepCancelled { .. }
        | sdk::ChatEvent::RunDrainingInput { .. }
        | sdk::ChatEvent::RunTerminationRequested { .. }
        | sdk::ChatEvent::RunTerminated { .. }
        | sdk::ChatEvent::RunCompleted { .. }
        | sdk::ChatEvent::RunFailed { .. }
        | sdk::ChatEvent::RunStuckDetected { .. }
        | sdk::ChatEvent::RunTransitioned { .. }
        | sdk::ChatEvent::RunAwaitingUser { .. }
        | sdk::ChatEvent::RunResumed { .. }
        | sdk::ChatEvent::InteractionRequested { .. }
        | sdk::ChatEvent::Usage { .. }
        | sdk::ChatEvent::LiveTps(_)
        | sdk::ChatEvent::RunChanged(_)
        | sdk::ChatEvent::CurrentRunChanged(_)
        | sdk::ChatEvent::WorkingDirectoryChanged { .. }
        | sdk::ChatEvent::ConfigChanged { .. }
        | sdk::ChatEvent::ConfigReloaded { .. }
        | sdk::ChatEvent::SessionReset
        | sdk::ChatEvent::UserMessagesWithdrawn { .. }
        | sdk::ChatEvent::ReflectionHistory { .. } => {}
        sdk::ChatEvent::ApiError { error, .. } => {
            eprintln!("\n  ✗ API 错误: {error}");
        }
        sdk::ChatEvent::ToolResult {
            tool_name,
            output,
            is_error,
            ..
        } => {
            let output = truncate_tool_output(&output);
            if is_error {
                eprintln!("[tool:{tool_name}:error] {output}");
            } else {
                eprintln!("[tool:{tool_name}] {output}");
            }
        }
        sdk::ChatEvent::SystemMessage(message) => {
            eprintln!("{message}");
        }
        sdk::ChatEvent::CommandResultText { text, is_error } => {
            if is_error {
                eprintln!("{text}");
            } else {
                print_stdout(&text)?;
            }
        }
        sdk::ChatEvent::Result(result) => {
            print_stdout(&result.text)?;
        }
        sdk::ChatEvent::Done { .. }
        | sdk::ChatEvent::DoneWithDurationMs { .. }
        | sdk::ChatEvent::Cancelled { .. } => {}
        sdk::ChatEvent::ToolCallStarted { name, .. }
        | sdk::ChatEvent::ToolCallStart { name, .. } => {
            eprintln!("[tool:start] {name}");
        }
        sdk::ChatEvent::AgentProgress { event, .. } => {
            eprintln!("[agent] {event}");
        }
        sdk::ChatEvent::ToolOutputDelta { delta, .. } => {
            eprintln!("[tool] {delta}");
        }
        sdk::ChatEvent::ToolProgress { event, .. } => {
            eprintln!("[tool] {}", event.text);
        }
        sdk::ChatEvent::SessionResumeFailed { kind, id, message } => {
            let label = session_resume_failure_label(&kind);
            eprintln!("⚠️  恢复失败 [{label}] id={id}: {message}");
            eprintln!("{}", session_resume_failure_hint(&kind));
        }
        _ => {}
    }
    Ok(())
}

fn print_stdout(text: &str) -> Result<(), sdk::SdkError> {
    print!("{text}");
    std::io::Write::flush(&mut std::io::stdout())
        .map_err(|e| sdk::SdkError::Internal(format!("刷新 stdout 失败: {e}")))
}

fn truncate_tool_output(output: &str) -> String {
    let mut truncated: String = output.chars().take(MAX_TOOL_OUTPUT_CHARS).collect();
    if truncated.len() < output.len() {
        truncated.push_str("... (truncated)");
    }
    truncated
}

#[cfg(test)]
#[path = "no_tui_tests.rs"]
mod tests;
