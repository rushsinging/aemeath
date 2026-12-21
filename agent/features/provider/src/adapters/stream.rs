//! Stream parsing utilities for Anthropic API format.
//!
//! Internal decoders emit `ProviderContentData` events through the crate-private
//! [`InvocationSink`] trait; the [`InvocationEventHandler`] converts those
//! deltas into a pull-based `ProviderResponseStream` of `ProviderResponseChunk`s. The
//! decoder-side helper methods (`on_text`, `on_tool_use_start`, …) keep the
//! per-driver call sites unchanged while routing every emission through the
//! unified [`InvocationSink::on_delta`] entry point.

use super::constants::{
    ANTHROPIC_STREAM_IDLE_TIMEOUT, INVOCATION_STREAM_CAPACITY, STALL_THRESHOLD,
};
use crate::adapters::wire::*;
use crate::domain::capability::ReasoningLevel;
use crate::{
    ProviderContentData, ProviderError, ProviderErrorKind, ProviderResponseChunk,
    ProviderResponseStream, ResponseStopReason, TokenUsageData,
};
use futures_util::StreamExt;
use reqwest::Response;
use share::message::{ContentBlock, Message, Role};
use std::io;
use tokio::io::AsyncBufReadExt;
use tokio_util::io::StreamReader;
use tokio_util::sync::CancellationToken;

/// Provider 内部 decoder 用来发射流式 delta 的内部接收器。
///
/// 此 trait **不**对外暴露——它只在 Provider crate 内部被 SSE/NDJSON decoder
/// 与 `ProviderResponseStream` 构造器共享。Runtime/Context 与测试替身不得依赖。
/// 旧 sink 迁移桥已物理清零（#907）；本 trait 是 decoder 与
/// pull-based `ProviderResponseStream` 之间的唯一内部契约。
pub(crate) trait InvocationSink: Send {
    /// 隔离 transport 为 false：跳过包含请求/响应内容或诊断 payload 的日志。
    fn diagnostics_enabled(&self) -> bool {
        true
    }

    /// 推入一个流式增量；Runtime 通过 `ProviderResponseStream` 收到同样的事件。
    fn on_delta(&mut self, delta: ProviderContentData);

    /// 推入原始 SSE/NDJSON 行——仅供内部 usage 提取使用，不出现在
    /// `ProviderResponseStream` 上。
    fn on_raw_line(&mut self, _line: &str) {}

    /// 流式中途诊断消息（idle timeout、retry/retry-able 等）；记录到 provider
    /// 日志，不作为 Runtime 事件。
    fn on_diagnostic(&mut self, message: &str) {
        if self.diagnostics_enabled() {
            log::warn!(target: crate::LOG_TARGET, "[provider stream] {}", message);
        }
    }

    /// 流式 block 完成诊断；记录到 provider 调试日志。
    fn on_block_complete(&mut self, full_text: &str) {
        if self.diagnostics_enabled() {
            log::debug!(
                target: crate::LOG_TARGET,
                "[provider stream] block complete ({}B)",
                full_text.len()
            );
        }
    }

    fn emit_text(&mut self, text: &str) {
        self.on_delta(ProviderContentData::Text(text.to_string()));
    }

    fn emit_thinking(&mut self, text: &str) {
        self.on_delta(ProviderContentData::Thinking {
            thinking: text.to_string(),
            signature: None,
        });
    }

    fn emit_tool_use_start(&mut self, name: &str, provider_id: Option<&str>, index: usize) {
        self.on_delta(ProviderContentData::ToolCallStarted {
            index,
            provider_id: provider_id.map(|id| id.to_string()),
            name: name.to_string(),
        });
    }

    fn emit_tool_arguments_delta(
        &mut self,
        index: usize,
        _name: &str,
        provider_id: Option<&str>,
        partial_args: &str,
    ) {
        self.on_delta(ProviderContentData::ToolArgumentsDelta {
            index,
            provider_id: provider_id.map(|id| id.to_string()),
            partial_json: partial_args.to_string(),
        });
    }

    /// #1494：tool call 参数完整（已验证 JSON）→ 立即发出，runtime 据此边流边执行。
    fn emit_tool_call_completed(
        &mut self,
        index: usize,
        id: String,
        name: String,
        arguments: serde_json::Value,
    ) {
        self.on_delta(ProviderContentData::ToolCallCompleted {
            index,
            id,
            name,
            arguments,
        });
    }

    /// #2104：流结束但 arguments 仍无法解析为可执行输入 → 发失败帧。
    /// runtime 据此短路执行并合成 `is_error` ToolResult 回给 LLM。
    fn emit_tool_call_arguments_unparseable(
        &mut self,
        index: usize,
        id: String,
        name: String,
        raw_arguments: String,
        diagnostic: String,
    ) {
        self.on_delta(ProviderContentData::ToolCallArgumentsUnparseable {
            index,
            id,
            name,
            raw_arguments,
            diagnostic,
        });
    }
}

#[derive(Clone, Copy)]
pub(crate) enum InvocationDecoder {
    Anthropic,
    OpenAiChat,
    OpenAiResponses,
    Ollama,
}

impl InvocationDecoder {
    fn raw_usage_from_line(self, line: &str) -> Option<TokenUsageData> {
        match self {
            Self::Anthropic => anthropic_raw_usage_from_line(line),
            Self::OpenAiChat => openai_chat_raw_usage_from_line(line),
            Self::OpenAiResponses => openai_responses_raw_usage_from_line(line),
            Self::Ollama => ollama_raw_usage_from_line(line),
        }
    }
}

pub(super) fn sse_data(line: &str) -> Option<&str> {
    line.strip_prefix("data: ")
        .or_else(|| line.strip_prefix("data:"))
}

fn json_payload(line: &str) -> Option<&str> {
    sse_data(line)
        .or(Some(line))
        .filter(|payload| !payload.is_empty() && *payload != "[DONE]")
}

fn anthropic_raw_usage_from_line(line: &str) -> Option<TokenUsageData> {
    let value: serde_json::Value = serde_json::from_str(json_payload(line)?).ok()?;
    let (usage, is_message_start) = match value.get("type").and_then(|kind| kind.as_str()) {
        Some("message_start") => (value.get("message")?.get("usage")?, true),
        Some("message_delta") => (value.get("usage")?, false),
        _ => return None,
    };
    Some(TokenUsageData {
        input_tokens: optional_u32(usage, "input_tokens"),
        // Anthropic message_start 的 output_tokens 是起始占位（常为 1），
        // 不是最终输出；只有 message_delta 的 usage.output_tokens 才是终值。
        output_tokens: if is_message_start {
            None
        } else {
            optional_u32(usage, "output_tokens")
        },
        cache_read_tokens: optional_u32(usage, "cache_read_input_tokens"),
        cache_write_tokens: optional_u32(usage, "cache_creation_input_tokens"),
        reasoning_tokens: optional_u32(usage, "reasoning_tokens"),
    })
}

fn openai_chat_raw_usage_from_line(line: &str) -> Option<TokenUsageData> {
    let value: serde_json::Value = serde_json::from_str(json_payload(line)?).ok()?;
    value
        .get("usage")
        .filter(|usage| !usage.is_null())
        .map(crate::adapters::openai_compatible::parse_chat_raw_usage)
}

fn openai_responses_raw_usage_from_line(line: &str) -> Option<TokenUsageData> {
    let value: serde_json::Value = serde_json::from_str(json_payload(line)?).ok()?;
    matches!(
        value.get("type").and_then(|kind| kind.as_str()),
        Some("response.completed" | "response.incomplete" | "response.failed")
    )
    .then(|| value.get("response")?.get("usage"))
    .flatten()
    .map(crate::adapters::openai_compatible::parse_responses_raw_usage)
}

fn ollama_raw_usage_from_line(line: &str) -> Option<TokenUsageData> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    Some(TokenUsageData {
        input_tokens: optional_u32(&value, "prompt_eval_count"),
        output_tokens: optional_u32(&value, "eval_count"),
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
    })
    .filter(TokenUsageData::was_reported)
}

fn optional_u32(value: &serde_json::Value, field: &str) -> Option<u32> {
    value
        .get(field)
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
}

pub(crate) fn parse_invocation_stream(
    response: Response,
    effective_reasoning: ReasoningLevel,
    cancel: CancellationToken,
    diagnostics_enabled: bool,
) -> ProviderResponseStream {
    invocation_stream_from_decoder_with_diagnostics(
        response,
        effective_reasoning,
        cancel,
        InvocationDecoder::Anthropic,
        diagnostics_enabled,
    )
}

#[cfg(test)]
fn observe_bridge_context(stage: &'static str) {
    bridge_context_observations()
        .lock()
        .expect("bridge context observations lock poisoned")
        .push((stage, logging::capture()));
}

#[cfg(test)]
fn bridge_context_observations(
) -> &'static std::sync::Mutex<Vec<(&'static str, logging::LogContext)>> {
    static OBSERVATIONS: std::sync::OnceLock<
        std::sync::Mutex<Vec<(&'static str, logging::LogContext)>>,
    > = std::sync::OnceLock::new();
    OBSERVATIONS.get_or_init(Default::default)
}

#[cfg(not(test))]
fn observe_bridge_context(_stage: &'static str) {}

#[cfg(test)]
pub(crate) fn invocation_stream_from_decoder(
    response: Response,
    effective_reasoning: ReasoningLevel,
    cancel: CancellationToken,
    decoder: InvocationDecoder,
) -> ProviderResponseStream {
    invocation_stream_from_decoder_with_diagnostics(
        response,
        effective_reasoning,
        cancel,
        decoder,
        true,
    )
}

pub(crate) fn invocation_stream_from_decoder_with_diagnostics(
    response: Response,
    effective_reasoning: ReasoningLevel,
    cancel: CancellationToken,
    decoder: InvocationDecoder,
    diagnostics_enabled: bool,
) -> ProviderResponseStream {
    let (sender, receiver) = std::sync::mpsc::sync_channel(INVOCATION_STREAM_CAPACITY);
    let runtime = tokio::runtime::Handle::current();
    let bridge_context = logging::capture();
    let producer_context = bridge_context.clone();
    let producer_runtime = runtime.clone();
    let producer_cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        producer_runtime.block_on(logging::instrument(producer_context, async move {
            observe_bridge_context("producer");
            let usage = std::sync::Arc::new(std::sync::Mutex::new(TokenUsageData::default()));
            let mut handler = InvocationEventHandler::new(
                sender.clone(),
                producer_cancel.clone(),
                decoder,
                usage.clone(),
                diagnostics_enabled,
            );
            let result = match decoder {
                InvocationDecoder::Anthropic => {
                    parse_stream(response, &mut handler, &producer_cancel).await
                }
                InvocationDecoder::OpenAiChat => {
                    crate::adapters::openai_compatible::parse_openai_stream(
                        response,
                        &mut handler,
                        &producer_cancel,
                    )
                    .await
                }
                InvocationDecoder::OpenAiResponses => {
                    crate::adapters::openai_compatible::parse_responses_stream(
                        response,
                        &mut handler,
                        &producer_cancel,
                    )
                    .await
                }
                InvocationDecoder::Ollama => {
                    crate::adapters::ollama::stream::parse_ollama_stream(
                        response,
                        &mut handler,
                        &producer_cancel,
                    )
                    .await
                }
            };
            let terminal = match result {
                Ok(response) => {
                    // #1880 v3 拆帧：原 `Completed` 终态事件拆为 `Usage`（若上报）+
                    // `Stop` 两帧。Text/ToolCall 依赖流增量（增量即完整），尾帧不
                    // 重发；但 **Thinking 完整块补发**——signature 仅存在于终态
                    // 块（delta 不携带），anthropic 多轮 thinking 回传依赖它，
                    // 聚合端以后到的完整 Thinking 帧覆盖先前累计。
                    if diagnostics_enabled {
                        log::debug!(
                            target: crate::LOG_TARGET,
                            "[provider stream] completed: blocks={} stop={:?} effective_reasoning={:?}",
                            response.assistant_message.content.len(),
                            response.stop_reason,
                            effective_reasoning,
                        );
                    }
                    for block in &response.assistant_message.content {
                        if let share::message::ContentBlock::Thinking {
                            thinking,
                            signature,
                        } = block
                        {
                            let _ = sender.send(ProviderResponseChunk::Content(
                                crate::ProviderContentData::Thinking {
                                    thinking: thinking.clone(),
                                    signature: signature.clone(),
                                },
                            ));
                        }
                    }
                    if let Some(usage) = usage
                        .lock()
                        .expect("usage lock poisoned")
                        .clone()
                        .into_reported()
                    {
                        let _ = sender.send(ProviderResponseChunk::Usage(usage));
                    }
                    ProviderResponseChunk::Stop(response.stop_reason)
                }
                Err(error) => {
                    // 即使流异常终止，已经解析到的 usage 也必须随失败终态保留，
                    // 供调用方计量与诊断；否则重试路径会丢失真实消耗。
                    if let Some(usage) = usage
                        .lock()
                        .expect("usage lock poisoned")
                        .clone()
                        .into_reported()
                    {
                        let _ = sender.send(ProviderResponseChunk::Usage(usage));
                    }
                    ProviderResponseChunk::Error(provider_error_from_legacy(error))
                }
            };
            let _ = sender.send(terminal);
        }));
    });
    Box::pin(
        futures_util::stream::unfold(
            (receiver, runtime, bridge_context),
            |(receiver, runtime, bridge_context)| async move {
                let blocking_runtime = runtime.clone();
                let blocking_context = bridge_context.clone();
                tokio::task::spawn_blocking(move || {
                    blocking_runtime.block_on(logging::instrument(blocking_context, async move {
                        observe_bridge_context("consumer");
                        receiver.recv().ok().map(|event| (event, receiver))
                    }))
                })
                .await
                .ok()
                .flatten()
                .map(|(event, receiver)| (event, (receiver, runtime, bridge_context)))
            },
        )
        .fuse(),
    )
}

struct InvocationEventHandler {
    sender: std::sync::mpsc::SyncSender<ProviderResponseChunk>,
    cancel: CancellationToken,
    decoder: InvocationDecoder,
    usage: std::sync::Arc<std::sync::Mutex<TokenUsageData>>,
    diagnostics_enabled: bool,
}

impl InvocationEventHandler {
    fn new(
        sender: std::sync::mpsc::SyncSender<ProviderResponseChunk>,
        cancel: CancellationToken,
        decoder: InvocationDecoder,
        usage: std::sync::Arc<std::sync::Mutex<TokenUsageData>>,
        diagnostics_enabled: bool,
    ) -> Self {
        Self {
            sender,
            cancel,
            decoder,
            usage,
            diagnostics_enabled,
        }
    }

    fn send_delta(&self, delta: ProviderContentData) {
        observe_bridge_context("event");
        if self
            .sender
            .send(ProviderResponseChunk::Content(delta))
            .is_err()
        {
            self.cancel.cancel();
        }
    }
}

impl InvocationSink for InvocationEventHandler {
    fn diagnostics_enabled(&self) -> bool {
        self.diagnostics_enabled
    }

    fn on_delta(&mut self, delta: ProviderContentData) {
        self.send_delta(delta);
    }

    fn on_raw_line(&mut self, line: &str) {
        if let Some(latest) = self.decoder.raw_usage_from_line(line) {
            self.usage
                .lock()
                .expect("usage lock poisoned")
                .merge_reported(latest);
        }
    }
}

pub(crate) fn stream_read_error(error: io::Error) -> crate::LlmError {
    if error.kind() == io::ErrorKind::Other {
        crate::LlmError::StreamInterrupted(error.to_string())
    } else {
        crate::LlmError::Stream(error.to_string())
    }
}

/// Parse Anthropic-style SSE stream
pub async fn parse_stream(
    response: Response,
    handler: &mut dyn InvocationSink,
    cancel: &CancellationToken,
) -> Result<StreamResponse, crate::LlmError> {
    let mut content_blocks: Vec<ContentBlock> = Vec::new();
    let mut current_text = String::new();
    let mut current_thinking = String::new();
    let mut current_tool_id = String::new();
    let mut current_tool_name = String::new();
    let mut current_tool_json = String::new();
    let mut usage = Usage::default();
    let mut stop_reason = ResponseStopReason::EndTurn;
    // 有效终态必须由 message_delta 的 stop_reason 确认；仅有文本/初始 usage
    // 后 EOF，或没有 message_delta 就收到 message_stop 的流都不得当作成功提案。
    let mut saw_stop_reason = false;

    let mut last_event_time: Option<std::time::Instant> = None;
    let mut tool_index: usize = 0;
    let mut current_signature: String = String::new();

    let byte_stream = response.bytes_stream().map(|r| r.map_err(io::Error::other));
    let reader = StreamReader::new(byte_stream);
    let mut lines = reader.lines();

    loop {
        // Calculate remaining idle timeout based on time since last event
        let idle_deadline = match last_event_time {
            Some(last) => last + ANTHROPIC_STREAM_IDLE_TIMEOUT,
            None => std::time::Instant::now() + ANTHROPIC_STREAM_IDLE_TIMEOUT,
        };
        let remaining = idle_deadline.saturating_duration_since(std::time::Instant::now());

        let line = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(crate::LlmError::Cancelled);
            }
            _ = tokio::time::sleep(remaining) => {
                handler.on_diagnostic(&format!("Stream idle timeout: no data for {}s", ANTHROPIC_STREAM_IDLE_TIMEOUT.as_secs()));
                return Err(crate::LlmError::Stream(format!(
                    "Stream idle timeout: no data received for {}s", ANTHROPIC_STREAM_IDLE_TIMEOUT.as_secs()
                )));
            }
            result = lines.next_line() => {
                match result.map_err(crate::adapters::stream::stream_read_error)? {
                    Some(line) => line,
                    None => break,
                }
            }
        };

        // Stall detection
        let now = std::time::Instant::now();
        if let Some(last) = last_event_time {
            let gap = now.duration_since(last);
            if gap > STALL_THRESHOLD {
                // Stream stall detected — silently ignored
            }
        }
        last_event_time = Some(now);

        handler.on_raw_line(&line);

        let Some(data) = sse_data(&line) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }

        let event: StreamEvent = match serde_json::from_str(data) {
            Ok(e) => e,
            Err(_) => continue,
        };

        match event {
            StreamEvent::MessageStart { message: msg } => {
                // message_start 的 output_tokens 只是起始占位，不能带入最终
                // 输出；最终 output_tokens 只取 message_delta 的 usage。
                usage = Usage {
                    input_tokens: msg.usage.input_tokens,
                    output_tokens: 0,
                    cached_tokens: msg.usage.cached_tokens,
                    cache_creation_tokens: msg.usage.cache_creation_tokens,
                    reasoning_tokens: msg.usage.reasoning_tokens,
                    total_tokens: None,
                };
            }
            StreamEvent::ContentBlockStart { content_block, .. } => {
                match content_block {
                    ContentBlockPayload::Text { text } => {
                        current_text = text;
                    }
                    ContentBlockPayload::ToolUse { id, name } => {
                        current_tool_id = id;
                        current_tool_name = name.clone();
                        current_tool_json.clear();
                        handler.emit_tool_use_start(&name, Some(&current_tool_id), tool_index);
                        tool_index += 1;
                    }
                    ContentBlockPayload::Thinking { thinking } => {
                        current_thinking = thinking.clone();
                        current_signature.clear();
                        if !thinking.is_empty() {
                            handler.emit_thinking(&thinking);
                        }
                    }
                    ContentBlockPayload::Unknown => {
                        // ignore unknown block types
                    }
                }
            }
            StreamEvent::ContentBlockDelta { delta, .. } => {
                match delta {
                    DeltaPayload::TextDelta { text } => {
                        handler.emit_text(&text);
                        current_text.push_str(&text);
                    }
                    DeltaPayload::InputJsonDelta { partial_json } => {
                        current_tool_json.push_str(&partial_json);
                        if !current_tool_name.is_empty() {
                            handler.emit_tool_arguments_delta(
                                tool_index.saturating_sub(1),
                                &current_tool_name,
                                Some(&current_tool_id),
                                &current_tool_json,
                            );
                        }
                    }
                    DeltaPayload::ThinkingDelta { thinking } => {
                        current_thinking.push_str(&thinking);
                        handler.emit_thinking(&thinking);
                    }
                    DeltaPayload::SignatureDelta { signature } => {
                        current_signature.push_str(&signature);
                    }
                    DeltaPayload::Unknown => {
                        // ignored
                    }
                }
            }
            StreamEvent::ContentBlockStop { .. } => {
                if !current_tool_id.is_empty() {
                    // 无参数工具（如 TaskListComplete、TaskList）不会产生
                    // InputJsonDelta，current_tool_json 为空字符串。此时应
                    // 视为空对象 {}，而非流截断错误。
                    let input: serde_json::Value = if current_tool_json.is_empty() {
                        serde_json::Value::Object(serde_json::Map::new())
                    } else {
                        match serde_json::from_str(&current_tool_json) {
                            Ok(v) => v,
                            Err(_) => {
                                // 截断恢复：尝试补全被切在字符串字面量中间的 arguments JSON。
                                if let Some(recovered) =
                                    crate::adapters::json_recovery::try_complete_truncated_json(
                                        &current_tool_json,
                                    )
                                {
                                    if handler.diagnostics_enabled() {
                                        log::warn!(
                                            target: crate::LOG_TARGET,
                                            "Anthropic 流式 tool_call JSON 解析失败但启发式恢复成功（{} bytes → {} bytes）",
                                            current_tool_json.len(),
                                            serde_json::to_string(&recovered).map(|s| s.len()).unwrap_or(0),
                                        );
                                    }
                                    recovered
                                } else {
                                    let head_preview: String =
                                        current_tool_json.chars().take(200).collect();
                                    let tail_preview: String = current_tool_json
                                        .chars()
                                        .rev()
                                        .take(200)
                                        .collect::<String>()
                                        .chars()
                                        .rev()
                                        .collect();
                                    return Err(crate::LlmError::StreamTruncated {
                                        tool_call_id: current_tool_id.clone(),
                                        tool_call_name: current_tool_name.clone(),
                                        accumulated_bytes: current_tool_json.len(),
                                        delta_count: 0,
                                        head_preview,
                                        tail_preview,
                                    });
                                }
                            }
                        }
                    };
                    // #1494：ContentBlockStop = Anthropic 协议级"参数完整"信号——
                    // 解析成功后立即发出 ToolCallCompleted，runtime 据此边流边执行。
                    handler.emit_tool_call_completed(
                        tool_index.saturating_sub(1),
                        current_tool_id.clone(),
                        current_tool_name.clone(),
                        input.clone(),
                    );
                    content_blocks.push(ContentBlock::ToolUse {
                        id: std::mem::take(&mut current_tool_id),
                        name: std::mem::take(&mut current_tool_name),
                        input,
                    });
                    current_tool_json.clear();
                } else if !current_thinking.is_empty() {
                    let signature = if current_signature.is_empty() {
                        None
                    } else {
                        Some(std::mem::take(&mut current_signature))
                    };
                    content_blocks.push(ContentBlock::Thinking {
                        thinking: std::mem::take(&mut current_thinking),
                        signature,
                    });
                } else if !current_text.is_empty() {
                    handler.on_block_complete(&current_text);
                    content_blocks.push(ContentBlock::Text {
                        text: std::mem::take(&mut current_text),
                    });
                }
            }
            StreamEvent::MessageDelta {
                delta,
                usage: delta_usage,
            } => {
                if let Some(reason) = delta.stop_reason {
                    saw_stop_reason = true;
                    stop_reason = match reason.as_str() {
                        "end_turn" => ResponseStopReason::EndTurn,
                        "tool_use" => ResponseStopReason::ToolUse,
                        "max_tokens" => ResponseStopReason::MaxOutputTokens,
                        "stop_sequence" => ResponseStopReason::StopSequence,
                        other => ResponseStopReason::Other(other.to_string()),
                    };
                }
                if let Some(du) = delta_usage {
                    usage.output_tokens = du.output_tokens;
                }
            }
            StreamEvent::Error { error } => {
                handler.on_diagnostic(&error.message);
                return Err(crate::LlmError::Api(error));
            }
            StreamEvent::MessageStop => {}
            StreamEvent::Ping => {}
        }
    }

    if !saw_stop_reason {
        let open_tool = if current_tool_name.is_empty() {
            String::new()
        } else {
            format!(" while tool call '{current_tool_name}' was still open")
        };
        return Err(crate::LlmError::StreamInterrupted(format!(
            "anthropic stream ended before a terminal message_stop/stop_reason{open_tool} \
             — provider closed the stream early"
        )));
    }

    usage.finalize_anthropic_total_tokens();

    Ok(StreamResponse {
        assistant_message: Message {
            role: Role::Assistant,
            content: content_blocks,
            metadata: None,
        },
        stop_reason,
    })
}

#[cfg(test)]
#[path = "stream_usage_tests.rs"]
mod stream_usage_tests;

#[cfg(test)]
#[path = "stream_contract_tests.rs"]
mod contract_tests;

#[cfg(test)]
#[path = "stream_terminal_tests.rs"]
mod terminal_tests;

/// 只有流内 API 错误和中断需要补充构造期映射所没有的重试提示。
fn provider_error_from_legacy(error: crate::LlmError) -> ProviderError {
    match error {
        crate::LlmError::Api(api_error) => api_error.into_stream_error(),
        crate::LlmError::StreamInterrupted(_) | crate::LlmError::StreamTruncated { .. } => {
            ProviderError::retryable(ProviderErrorKind::StreamTruncated, error.to_string())
        }
        other => other.into(),
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
