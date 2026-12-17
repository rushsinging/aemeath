//! Responses API 请求构造（/v1/responses）
//!
//! 与 Chat Completions 的关键差异：
//! - `input` 替代 `messages`
//! - `max_output_tokens` 替代 `max_tokens`
//! - `reasoning: { effort }` 对象替代 `reasoning_effort` 字符串
//! - tools 扁平格式 `{ type:"function", name, description, parameters }`

use super::OpenAICompatibleProvider;
use crate::adapters::constants::RESPONSES_MIN_MAX_OUTPUT_TOKENS;
use crate::adapters::endpoint::{self, ProviderEndpoint};
use crate::domain::capability::ReasoningLevel;
use share::message::Message;

impl OpenAICompatibleProvider {
    /// Responses API 的输出 token 下限校验：预算低于下限时拒绝请求，
    /// 禁止静默抬高到下限（会超出调用方配置的输出预算）。
    pub(crate) fn validate_responses_output_budget(
        resolved: &crate::ports::ResolvedInvocation,
    ) -> Result<(), crate::ProviderError> {
        if resolved.max_tokens < RESPONSES_MIN_MAX_OUTPUT_TOKENS {
            return Err(crate::ProviderError::fatal(
                crate::ProviderErrorKind::InvalidRequest,
                format!(
                    "responses max_output_tokens must be at least {RESPONSES_MIN_MAX_OUTPUT_TOKENS}, got {}",
                    resolved.max_tokens
                ),
            ));
        }
        Ok(())
    }

    /// 构造 Responses API 请求 body
    pub(crate) fn build_responses_request_body(
        &self,
        resolved: &crate::ports::ResolvedInvocation,
        system: &str,
        messages: &[Message],
        tool_schemas: &[serde_json::Value],
        stream: bool,
    ) -> serde_json::Value {
        // 整段 system prompt 即 instructions（#1861 v4：上游已拼接）。
        let instructions = system.to_string();

        // 将 messages 转换为 input 格式
        let input = messages_to_responses_input(messages);

        let max_tokens = resolved.max_tokens;

        let mut body = serde_json::json!({
            "model": resolved.model.as_str(),
            "input": input,
            "max_output_tokens": max_tokens,
            "stream": stream,
        });

        if !instructions.is_empty() {
            body["instructions"] = serde_json::Value::String(instructions);
        }

        // reasoning effort is resolved per invocation scope via the driver's shared
        // capability→wire mapping (resolve_effort), not a duplicated special case.
        if !matches!(resolved.effective_reasoning, ReasoningLevel::Off) {
            body["reasoning"] = serde_json::json!({
                "effort": self.driver.resolve_effort(&resolved.model, resolved.effective_reasoning)
            });
        }

        // tools（Responses API 扁平格式：{type:"function", name, description, parameters}）
        // ToolRegistry::schemas_for 产出 Anthropic 扁平格式 {name, description, input_schema}，
        // 这里直接取字段构建 Responses 格式（不要假设嵌套的 function 包装）。
        if !tool_schemas.is_empty() {
            let tools: Vec<serde_json::Value> = tool_schemas
                .iter()
                .filter_map(|schema| {
                    let name = schema.get("name")?.as_str()?;
                    let description = schema
                        .get("description")
                        .and_then(|d| d.as_str())
                        .unwrap_or("");
                    let parameters = schema
                        .get("input_schema")
                        .cloned()
                        .unwrap_or(serde_json::json!({}));
                    Some(serde_json::json!({
                        "type": "function",
                        "name": name,
                        "description": description,
                        "parameters": parameters,
                    }))
                })
                .collect();
            if !tools.is_empty() {
                body["tools"] = serde_json::Value::Array(tools);
                body["parallel_tool_calls"] = serde_json::Value::Bool(true);
            }
        }

        if stream {
            body["stream_options"] = serde_json::json!({});
        }

        body
    }

    /// Responses API URL：`finalUrl` 原样直连；base URL 按 OpenAI 约定拼接，
    /// 已有 `/responses`（主链 finalUrl 合并到 base_url）或 `/v1` 时不重复拼接。
    pub(crate) fn responses_url(&self) -> String {
        match &self.endpoint {
            ProviderEndpoint::FinalUrl(url) => url.clone(),
            ProviderEndpoint::BaseUrl(base_url) => {
                if endpoint::path_ends_with(base_url, "/responses") {
                    endpoint::trim_path_trailing_slashes(base_url)
                } else if endpoint::path_ends_with(base_url, "/v1") {
                    endpoint::join_url(base_url, "responses")
                } else {
                    endpoint::join_url(base_url, "v1/responses")
                }
            }
        }
    }
}

fn push_responses_message(
    input: &mut Vec<serde_json::Value>,
    role: &str,
    content: &mut Vec<serde_json::Value>,
) {
    if content.is_empty() {
        return;
    }
    input.push(serde_json::json!({
        "type": "message",
        "role": role,
        "content": std::mem::take(content),
    }));
}

fn user_content_to_responses_input(
    content_blocks: &[share::message::ContentBlock],
    pending_tool_images: &mut Vec<(String, String)>,
) -> Vec<serde_json::Value> {
    let mut input = Vec::new();
    let mut message_content = Vec::new();

    for block in content_blocks {
        match block {
            share::message::ContentBlock::Text { text } => {
                message_content.push(serde_json::json!({
                    "type": "input_text",
                    "text": text,
                }));
            }
            share::message::ContentBlock::Image { source, .. } => match source {
                share::message::ImageSource::Base64 { media_type, data } => {
                    message_content.push(serde_json::json!({
                        "type": "input_image",
                        "image_url": format!("data:{media_type};base64,{data}"),
                    }));
                }
            },
            share::message::ContentBlock::ToolResult {
                tool_use_id,
                content,
                text,
                ..
            } => {
                push_responses_message(&mut input, "user", &mut message_content);
                // #1992：function_call_output 不承载图片，图块摘出由后续 user 消息承接。
                pending_tool_images.extend(
                    crate::adapters::tool_result_images::extract_tool_result_images(content),
                );
                let output = text.clone().unwrap_or_else(|| match content {
                    serde_json::Value::String(output) => output.clone(),
                    _ => content.to_string(),
                });
                input.push(serde_json::json!({
                    "type": "function_call_output",
                    "call_id": tool_use_id,
                    "output": output,
                }));
            }
            share::message::ContentBlock::Reminder {
                kind,
                version,
                at,
                seq,
                body,
            } => {
                // 与 Text 同路径：渲染为 <system-reminder> XML envelope。
                message_content.push(serde_json::json!({
                    "type": "input_text",
                    "text": share::message::ContentBlock::reminder_to_llm_envelope(
                        kind, *version, at, *seq, body,
                    ),
                }));
            }
            share::message::ContentBlock::ToolUse { .. }
            | share::message::ContentBlock::Thinking { .. } => {
                // User-role ToolUse/Thinking 不属于合法 canonical 用户输入；保持既有忽略语义，
                // 但显式列出变体，避免新增内容类型被通配分支静默吞掉。
            }
        }
    }

    push_responses_message(&mut input, "user", &mut message_content);
    input
}

/// 将内部 Message 列表转为 Responses API input 格式。
///
/// Responses API 的 input 是一个 flat 数组，每个 item 有 `role` + `content`。
/// tool results 用 `{ type: "function_call_output", call_id, output }` 表示。
fn messages_to_responses_input(messages: &[Message]) -> Vec<serde_json::Value> {
    let mut input = Vec::new();
    // #1992：tool_result 图块累积；在下一批非 tool-only 消息（或末尾）前投递。
    let mut pending_tool_images: Vec<(String, String)> = Vec::new();

    for msg in messages {
        let is_tool_result_only = !msg.content.is_empty()
            && msg
                .content
                .iter()
                .all(|b| matches!(b, share::message::ContentBlock::ToolResult { .. }));
        if !is_tool_result_only {
            flush_responses_tool_images(&mut input, &mut pending_tool_images);
        }
        match msg.role {
            share::message::Role::User => {
                input.extend(user_content_to_responses_input(
                    &msg.content,
                    &mut pending_tool_images,
                ));
            }
            share::message::Role::Assistant => {
                // 提取 text
                let text: String = msg
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        share::message::ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                if !text.is_empty() {
                    input.push(serde_json::json!({
                        "type": "message",
                        "role": "assistant",
                        "content": text,
                    }));
                }
                // 提取 tool_use → function_call
                for block in &msg.content {
                    if let share::message::ContentBlock::ToolUse {
                        id,
                        name,
                        input: args,
                        ..
                    } = block
                    {
                        let args_str =
                            serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
                        input.push(serde_json::json!({
                            "type": "function_call",
                            "call_id": id,
                            "name": name,
                            "arguments": args_str,
                        }));
                    }
                }
            }
        }
    }

    // #1992：末尾残余（图来自最后一批 tool 消息）同样需要投递。
    flush_responses_tool_images(&mut input, &mut pending_tool_images);

    input
}

/// #1992：把累积的 tool_result 图块投递为一条 user 消息（input_image 数组 + 说明文本）。
///
/// 在下一个非 tool-only 消息之前、或遍历结束后调用；空列表为 no-op。
fn flush_responses_tool_images(
    input: &mut Vec<serde_json::Value>,
    pending_tool_images: &mut Vec<(String, String)>,
) {
    if pending_tool_images.is_empty() {
        return;
    }
    let mut content: Vec<serde_json::Value> = pending_tool_images
        .drain(..)
        .map(|(media_type, base64)| {
            serde_json::json!({
                "type": "input_image",
                "image_url": format!("data:{media_type};base64,{base64}"),
            })
        })
        .collect();
    content.push(serde_json::json!({
        "type": "input_text",
        "text": "Images from the tool results above."
    }));
    input.push(serde_json::json!({
        "type": "message",
        "role": "user",
        "content": serde_json::Value::Array(content)
    }));
}

#[cfg(test)]
#[path = "responses_tests.rs"]
mod tests;
