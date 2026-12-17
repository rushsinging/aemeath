//! Responses API streaming 解析（/v1/responses SSE）
//!
//! 关键事件类型：
//! - `response.output_text.delta` — 文本增量
//! - `response.function_call_arguments.delta` — tool call 参数增量
//! - `response.output_item.added` — 新 item（function_call 或 message）
//! - `response.completed` — 含 usage

use super::usage::parse_responses_usage;
use crate::adapters::stream::InvocationSink;
use crate::adapters::wire::{StreamResponse, Usage};
use crate::published_language::StopReason;
use futures_util::StreamExt;
use share::message::{ContentBlock, Message, Role};
use std::io;
use tokio::io::AsyncBufReadExt;
use tokio_util::io::StreamReader;
use tokio_util::sync::CancellationToken;

/// 解析 Responses API SSE 流
pub(crate) async fn parse_responses_stream(
    response: reqwest::Response,
    handler: &mut dyn InvocationSink,
    cancel: &CancellationToken,
) -> Result<StreamResponse, crate::LlmError> {
    let diagnostics_enabled = handler.diagnostics_enabled();
    let mut content_blocks: Vec<ContentBlock> = Vec::new();
    let mut current_text = String::new();
    // (output_index → (call_id, name, arguments))
    let mut function_calls: std::collections::HashMap<usize, (String, String, String)> =
        std::collections::HashMap::new();
    // #1494：已发出 ToolCallCompleted 的 output_index（arguments.done 先发，流结束兜底跳过）。
    let mut completed_tool_indices: std::collections::HashSet<usize> =
        std::collections::HashSet::new();
    let mut usage = Usage {
        input_tokens: 0,
        output_tokens: 0,
        cached_tokens: None,
        cache_creation_tokens: None,
        reasoning_tokens: None,
        total_tokens: None,
    };
    let mut stop_reason = StopReason::EndTurn;
    // 终态：response.completed / response.incomplete（failed 走 ApiError）。
    let mut saw_terminal_event = false;
    // 截断终态的 stop_reason，优先于流内 function_call 推导出的 ToolUse。
    let mut incomplete_stop_reason: Option<StopReason> = None;

    let byte_stream = response.bytes_stream().map(|r| {
        r.map_err(|e| {
            let mut msg = format!("{}", e);
            let mut source = std::error::Error::source(&e);
            let mut depth = 1;
            while let Some(cause) = source {
                msg.push_str(&format!("\n  Cause #{}: {}", depth, cause));
                source = cause.source();
                depth += 1;
            }
            io::Error::other(msg)
        })
    });
    let mut reader = tokio::io::BufReader::new(StreamReader::new(byte_stream));
    let mut buf = String::new();

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(crate::LlmError::Cancelled);
            }
            result = reader.read_line(&mut buf) => {
                match result {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e) => {
                        return Err(crate::adapters::stream::stream_read_error(e));
                    }
                }
            }
        }

        let line = buf.trim().to_string();
        buf.clear();
        handler.on_raw_line(&line);

        let Some(data) = crate::adapters::stream::sse_data(&line) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }

        let event: serde_json::Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(e) => {
                if diagnostics_enabled {
                    log::debug!(target: crate::LOG_TARGET,
                        "[responses-stream] JSON parse error: {} | line: {}",
                        e, &data[..data.floor_char_boundary(200)]
                    );
                }
                continue;
            }
        };

        if let Some(error) = crate::adapters::wire::ApiError::from_openai_event(&event) {
            handler.on_diagnostic(&error.message);
            return Err(crate::LlmError::Api(error));
        }
        let event_type = event.get("type").and_then(|t| t.as_str()).unwrap_or("");

        match event_type {
            "response.output_text.delta" => {
                if let Some(delta) = event.get("delta").and_then(|d| d.as_str()) {
                    handler.emit_text(delta);
                    current_text.push_str(delta);
                }
            }

            "response.output_item.added" => {
                let output_index = event
                    .get("output_index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                if let Some(item) = event.get("item") {
                    let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    if item_type == "function_call" {
                        let call_id = item
                            .get("call_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        // #1581：不同 call_id 复用同一 output_index（SSE 重放 / 网关
                        // 异常）时静默覆盖会丢失前一个 tool_use，而其旁路执行的
                        // tool_result 已发出——孤儿配对会被 Responses API 以 400
                        // 拒绝。fail-fast 为可重试的流中断，让上层重试整次请求。
                        if let Some((existing_call_id, ..)) = function_calls.get(&output_index) {
                            if *existing_call_id != call_id {
                                return Err(crate::LlmError::StreamInterrupted(format!(
                                    "responses stream reused output_index {output_index} \
                                     for a different function_call ('{call_id}' after \
                                     '{existing_call_id}') — suspected SSE replay; \
                                     retry the request"
                                )));
                            }
                        }
                        function_calls
                            .insert(output_index, (call_id.clone(), name.clone(), String::new()));
                        handler.emit_tool_use_start(&name, Some(&call_id), output_index);
                    }
                }
            }

            "response.function_call_arguments.delta" => {
                let output_index = event
                    .get("output_index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                if let Some(delta) = event.get("delta").and_then(|d| d.as_str()) {
                    if let Some(entry) = function_calls.get_mut(&output_index) {
                        entry.2.push_str(delta);
                        let (call_id, name, args) = entry.clone();
                        handler.emit_tool_arguments_delta(
                            output_index,
                            &name,
                            Some(&call_id),
                            &args,
                        );
                    }
                }
            }

            "response.function_call_arguments.done" => {
                let output_index = event
                    .get("output_index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                if let Some(args) = event.get("arguments").and_then(|d| d.as_str()) {
                    if let Some(entry) = function_calls.get_mut(&output_index) {
                        entry.2 = args.to_string();
                        // #1494：Responses 协议级"参数完整"信号——立即解析并发出
                        // ToolCallCompleted，runtime 据此边流边执行。
                        let (call_id, name, full_args) = entry.clone();
                        match serde_json::from_str::<serde_json::Value>(&full_args) {
                            Ok(parsed) => {
                                handler.emit_tool_call_completed(
                                    output_index,
                                    call_id,
                                    name,
                                    parsed,
                                );
                                completed_tool_indices.insert(output_index);
                            }
                            Err(parse_error) => {
                                // #2104：协议已宣告参数完整但仍不可解析——
                                // NEVER 降级 `{}` 发完成帧，改发失败帧短路执行。
                                match crate::adapters::json_recovery::try_complete_truncated_json(
                                    &full_args,
                                ) {
                                    Some(recovered) => {
                                        handler.emit_tool_call_completed(
                                            output_index,
                                            call_id,
                                            name,
                                            recovered,
                                        );
                                        completed_tool_indices.insert(output_index);
                                    }
                                    None => {
                                        if diagnostics_enabled {
                                            log::warn!(target: crate::LOG_TARGET,
                                                "[responses stream] function_call arguments parse failed ({} bytes): {} — emitting unparseable payload",
                                                full_args.len(), parse_error
                                            );
                                        }
                                        handler.emit_tool_call_arguments_unparseable(
                                            output_index,
                                            call_id,
                                            name,
                                            full_args,
                                            parse_error.to_string(),
                                        );
                                        // 失败帧已终态收口该 index，无需 completed 兜底。
                                        completed_tool_indices.insert(output_index);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            "response.completed" | "response.incomplete" => {
                // response.completed 是正常终态；response.incomplete 是合法但截断的
                // 终态（典型原因为 max_output_tokens / content_filter）。两者都必须
                // 保留 usage 与终止原因，不能把 incomplete 静默忽略成 EndTurn 成功。
                saw_terminal_event = true;
                let is_completed_event = event_type == "response.completed";
                let mut has_output_tool_calls = false;
                let mut incomplete_override: Option<StopReason> = if is_completed_event {
                    None
                } else {
                    Some(StopReason::MaxOutputTokens)
                };
                let mut response_status = if is_completed_event {
                    "completed"
                } else {
                    "incomplete"
                };

                if let Some(resp_obj) = event.get("response") {
                    if let Some(u) = resp_obj.get("usage") {
                        usage = parse_responses_usage(u);
                    }

                    response_status = resp_obj
                        .get("status")
                        .and_then(|s| s.as_str())
                        .unwrap_or(response_status);
                    let incomplete_details_reason = resp_obj
                        .get("incomplete_details")
                        .and_then(|d| d.get("reason"))
                        .and_then(|r| r.as_str());
                    if !is_completed_event || response_status == "incomplete" {
                        incomplete_override = Some(match incomplete_details_reason {
                            Some("max_output_tokens") => StopReason::MaxOutputTokens,
                            Some("content_filter") => StopReason::ContentFiltered,
                            Some(other) => StopReason::Other(other.to_string()),
                            None => StopReason::MaxOutputTokens,
                        });
                    }

                    // 检查 output items 判断是否有 tool calls
                    if let Some(output) = resp_obj.get("output").and_then(|o| o.as_array()) {
                        has_output_tool_calls = output.iter().any(|item| {
                            item.get("type").and_then(|t| t.as_str()) == Some("function_call")
                        });
                    }
                }

                if let Some(truncated) = incomplete_override {
                    // 截断原因优先于 ToolUse，避免丢失“为什么停下来”。
                    incomplete_stop_reason = Some(truncated.clone());
                    stop_reason = truncated;
                } else if has_output_tool_calls {
                    stop_reason = StopReason::ToolUse;
                }
            }

            _ => {
                // 忽略其他事件类型（response.created, response.in_progress, 等）
            }
        }
    }

    if !saw_terminal_event {
        return Err(crate::LlmError::StreamInterrupted(
            "responses stream ended before response.completed or response.incomplete — provider closed the stream early"
                .to_string(),
        ));
    }

    // 流中的 function_call 是权威信号：部分 Responses 兼容端点不会在
    // response.completed.response.output 中重复列出它们。
    if !function_calls.is_empty()
        && incomplete_stop_reason.is_none()
        && stop_reason != StopReason::MaxOutputTokens
    {
        stop_reason = StopReason::ToolUse;
    }

    // 组装 content blocks
    if !current_text.is_empty() {
        content_blocks.push(ContentBlock::Text { text: current_text });
    }

    // 按 output_index 排序 function calls
    let mut sorted_indices: Vec<usize> = function_calls.keys().copied().collect();
    sorted_indices.sort();
    for idx in sorted_indices {
        if let Some((id, name, args_str)) = function_calls.remove(&idx) {
            // #2104：done 事件已发过失败帧的（completed_tool_indices 收口）
            // 只补骨架；未收口的（事件缺失 / 解析失败）在此终态判定。
            match serde_json::from_str::<serde_json::Value>(&args_str) {
                Ok(input) => {
                    content_blocks.push(ContentBlock::ToolUse {
                        id: id.clone(),
                        name: name.clone(),
                        input: input.clone(),
                    });
                    // #1494 兜底：arguments.done 未发出（事件缺失）时补发。
                    if !completed_tool_indices.contains(&idx) {
                        handler.emit_tool_call_completed(idx, id, name, input);
                    }
                }
                Err(parse_error) => {
                    // 配对骨架：协议要求 tool_use 存在，但 input 无业务含义。
                    content_blocks.push(ContentBlock::ToolUse {
                        id: id.clone(),
                        name: name.clone(),
                        input: serde_json::Value::Object(serde_json::Map::new()),
                    });
                    if !completed_tool_indices.contains(&idx) {
                        if diagnostics_enabled {
                            log::warn!(target: crate::LOG_TARGET,
                                "[responses stream] function_call arguments parse failed at stream end ({} bytes): {} — emitting unparseable payload",
                                args_str.len(), parse_error
                            );
                        }
                        handler.emit_tool_call_arguments_unparseable(
                            idx,
                            id,
                            name,
                            args_str,
                            parse_error.to_string(),
                        );
                    }
                }
            }
        }
    }

    let assistant_message = Message {
        role: Role::Assistant,
        content: content_blocks,
        metadata: None,
    };

    usage.finalize_total_tokens(0);

    Ok(StreamResponse {
        assistant_message,
        stop_reason,
    })
}
