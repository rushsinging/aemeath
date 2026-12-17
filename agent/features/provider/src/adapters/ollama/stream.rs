//! 流式响应解析：解析 Ollama 原生 `/api/chat` NDJSON 流。

use crate::adapters::stream::InvocationSink;
use futures_util::StreamExt;
use share::message::{ContentBlock, Message, Role};
use std::io;
use tokio::io::AsyncBufReadExt;
use tokio_util::io::StreamReader;
use tokio_util::sync::CancellationToken;

use super::STREAM_IDLE_TIMEOUT;
use crate::adapters::openai_compatible::reasoning_normalizer::ReasoningDeltaNormalizer;
use crate::adapters::wire::StreamResponse;

/// Parse ollama's native `/api/chat` NDJSON stream.
///
/// Stream format: one JSON object per line, no `data:` prefix, no `[DONE]`.
/// Each chunk: `{message:{role,content,thinking?,tool_calls?}, done, done_reason?, prompt_eval_count?, eval_count?}`.
/// Tool calls typically arrive in the final `done:true` chunk for qwen3-style models.
pub(crate) async fn parse_ollama_stream(
    response: reqwest::Response,
    handler: &mut dyn InvocationSink,
    cancel: &CancellationToken,
) -> Result<StreamResponse, crate::LlmError> {
    let diagnostics_enabled = handler.diagnostics_enabled();
    let mut content_blocks: Vec<ContentBlock> = Vec::new();
    let mut current_text = String::new();
    let mut reasoning_normalizer = ReasoningDeltaNormalizer::new();
    let mut final_tool_calls: Vec<(String, String, serde_json::Value)> = Vec::new();
    // #2104：arguments 字段缺失的 tool call（index、id、name），流结束发失败帧。
    let mut unparseable_tool_calls: Vec<(usize, String, String)> = Vec::new();
    let mut usage = crate::adapters::wire::Usage {
        input_tokens: 0,
        output_tokens: 0,
        cached_tokens: None,
        cache_creation_tokens: None,
        reasoning_tokens: None,
        total_tokens: None,
    };
    let mut stop_reason = crate::published_language::StopReason::EndTurn;
    // Ollama 只在 done=true 帧给出协议终态（usage + done_reason）；裸 EOF 属异常终止。
    let mut saw_done = false;

    let byte_stream = response.bytes_stream().map(|r| r.map_err(io::Error::other));
    let reader = StreamReader::new(byte_stream);
    let mut lines = reader.lines();

    loop {
        let line = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(crate::LlmError::Cancelled);
            }
            _ = tokio::time::sleep(STREAM_IDLE_TIMEOUT) => {
                              handler.on_diagnostic(&format!("Ollama stream idle timeout: no data for {}s", STREAM_IDLE_TIMEOUT.as_secs()));
                              return Err(crate::LlmError::Stream(format!(
                                  "Ollama stream idle timeout: no data for {}s — model may have stalled", STREAM_IDLE_TIMEOUT.as_secs()
                              )));
                          }
            result = lines.next_line() => {
                match result.map_err(crate::adapters::stream::stream_read_error)? {
                    Some(line) => line,
                    None => break,
                }
            }
        };

        if line.trim().is_empty() {
            continue;
        }
        if diagnostics_enabled {
            log::trace!(target: crate::LOG_TARGET, "[ollama stream] <- {}", line);
        }
        handler.on_raw_line(&line);

        // Native NDJSON: parse each non-empty line as a JSON object
        let chunk: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                if diagnostics_enabled {
                    log::debug!(target: crate::LOG_TARGET, "[ollama stream] unparseable line ({}): {}", e, line);
                }
                continue;
            }
        };

        // Stream-level error (ollama surfaces errors with an "error" key)
        if let Some(error) = chunk.get("error").and_then(|e| e.as_str()) {
            handler.on_diagnostic(error);
            return Err(crate::LlmError::Api(crate::adapters::wire::ApiError::new(
                "ollama_error",
                error,
            )));
        }

        if let Some(message) = chunk.get("message") {
            // Thinking delta — 经 normalizer 归一化处理 snapshot/重复
            if let Some(thinking) = message.get("thinking").and_then(|v| v.as_str()) {
                if !thinking.is_empty() {
                    let result = reasoning_normalizer.process(thinking);
                    if !result.delta.is_empty() {
                        handler.emit_thinking(result.delta);
                    }
                    if diagnostics_enabled {
                        log::trace!(target: crate::LOG_TARGET,
                            "[ollama stream] reasoning dedup_action={:?} \
                             raw_chars={} emitted_chars={} acc_chars={}",
                            result.action,
                            thinking.chars().count(),
                            result.delta.chars().count(),
                            reasoning_normalizer.accumulated_char_count(),
                        );
                    }
                }
            }

            // Content delta
            if let Some(content) = message.get("content").and_then(|v| v.as_str()) {
                if !content.is_empty() {
                    handler.emit_text(content);
                    current_text.push_str(content);
                }
            }

            // Tool calls (typically in the final done:true chunk)
            if let Some(tool_calls) = message.get("tool_calls").and_then(|t| t.as_array()) {
                for (idx, tc) in tool_calls.iter().enumerate() {
                    if let Some(function) = tc.get("function") {
                        let id = tc
                            .get("id")
                            .and_then(|i| i.as_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| format!("call_{}", idx));
                        let name = function
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("")
                            .to_string();
                        // #2104：arguments 字段缺失 = 模型只发 name（无参数内容），
                        // NEVER 降级 `{}` 执行——记入失败列表由流结束发失败帧。
                        match function.get("arguments") {
                            Some(input) => {
                                if !name.is_empty() {
                                    final_tool_calls.push((id, name, input.clone()));
                                }
                            }
                            None => {
                                if !name.is_empty() {
                                    if diagnostics_enabled {
                                        log::warn!(target: crate::LOG_TARGET,
                                            "[ollama stream] tool_call '{}' (id={}) has no arguments field — emitting unparseable payload",
                                            name, id
                                        );
                                    }
                                    unparseable_tool_calls.push((idx, id, name));
                                }
                            }
                        }
                    }
                }
            }
        }

        // Final chunk: done=true carries usage + done_reason
        if chunk.get("done").and_then(|v| v.as_bool()).unwrap_or(false) {
            saw_done = true;
            if let Some(reason) = chunk.get("done_reason").and_then(|v| v.as_str()) {
                stop_reason = match reason {
                    "stop" => crate::published_language::StopReason::EndTurn,
                    "length" => crate::published_language::StopReason::MaxOutputTokens,
                    "content_filter" => crate::published_language::StopReason::ContentFiltered,
                    "tool_calls" => crate::published_language::StopReason::ToolUse,
                    // 未知/厂商扩展 done_reason 保留原始码，禁止静默归为 EndTurn。
                    other => crate::published_language::StopReason::Other(other.to_string()),
                };
            }
            if let Some(n) = chunk.get("prompt_eval_count").and_then(|v| v.as_u64()) {
                usage.input_tokens = n as u32;
            }
            if let Some(n) = chunk.get("eval_count").and_then(|v| v.as_u64()) {
                usage.output_tokens = n as u32;
            }
            // Tool calls infer ToolUse only when done_reason did not already carry a
            // more specific terminal reason (length/content_filter/unknown).
            if !final_tool_calls.is_empty()
                && stop_reason == crate::published_language::StopReason::EndTurn
            {
                stop_reason = crate::published_language::StopReason::ToolUse;
            }
            break;
        }
    }

    if !saw_done {
        return Err(crate::LlmError::StreamInterrupted(
            "ollama stream ended before done=true — provider closed the stream early".to_string(),
        ));
    }

    let text_len = current_text.len();
    let tool_count = final_tool_calls.len();

    // Build final content blocks
    // Thinking 块必须在 Text 之前（与 openai_compatible 一致）
    if !reasoning_normalizer.accumulated().is_empty() {
        let stats = &reasoning_normalizer.stats;
        if diagnostics_enabled {
            log::debug!(target: crate::LOG_TARGET,
                "[ollama stream] reasoning summary: thinking_chars={} thinking_bytes={} \
                 dedup={{none:{},snapshot_suffix:{},duplicate_drop:{},overlap_trim:{}}}",
                reasoning_normalizer.accumulated_char_count(),
                reasoning_normalizer.accumulated_byte_count(),
                stats.none, stats.snapshot_suffix, stats.duplicate_drop, stats.overlap_trim,
            );
        }
        content_blocks.push(ContentBlock::Thinking {
            thinking: reasoning_normalizer.accumulated().to_string(),
            signature: None,
        });
    }
    if !current_text.is_empty() {
        handler.on_block_complete(&current_text);
        content_blocks.push(ContentBlock::Text { text: current_text });
    }

    for (idx, (id, name, input)) in final_tool_calls.into_iter().enumerate() {
        handler.emit_tool_use_start(&name, Some(&id), idx);
        // #1494：Ollama 的 tool_calls 只在 done:true chunk 完整给出（无流中增量信号），
        // 只能在此（流结束）发出 ToolCallCompleted——runtime 的旁路执行此时才触发。
        handler.emit_tool_call_completed(idx, id.clone(), name.clone(), input.clone());
        content_blocks.push(ContentBlock::ToolUse { id, name, input });
    }
    for (idx, id, name) in unparseable_tool_calls {
        handler.emit_tool_use_start(&name, Some(&id), idx);
        // #2104：与 openai_compatible 失败帧同构——骨架块 + 失败帧短路执行。
        content_blocks.push(ContentBlock::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: serde_json::Value::Object(serde_json::Map::new()),
        });
        handler.emit_tool_call_arguments_unparseable(
            idx,
            id,
            name,
            String::new(),
            "model emitted tool name only; no arguments were provided".to_string(),
        );
    }

    if diagnostics_enabled {
        log::debug!(target: crate::LOG_TARGET,
            "[ollama stream] done text_bytes={} tool_calls={} stop={:?} in_tok={} out_tok={}",
            text_len,
            tool_count,
            stop_reason,
            usage.input_tokens,
            usage.output_tokens
        );
    }

    Ok(StreamResponse {
        assistant_message: Message {
            role: Role::Assistant,
            content: content_blocks,
            metadata: None,
        },
        stop_reason,
    })
}
