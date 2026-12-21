//! 真实 HTTP 流测试：各协议的有效终态、截断原因与 usage/tool 保留。

use super::{invocation_stream_from_decoder, InvocationDecoder};
use crate::domain::capability::ReasoningLevel;
use crate::published_language::StopReason;
use crate::{ProviderContentData, ProviderErrorKind, ProviderResponseChunk};
use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

async fn response_from_fixture(
    body: &'static str,
    content_type: &'static str,
) -> reqwest::Response {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stream terminal fixture");
    let address = listener.local_addr().expect("fixture address");
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept fixture request");
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await;
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\r\n",
            body.len(),
        );
        socket
            .write_all(headers.as_bytes())
            .await
            .expect("write fixture headers");
        socket
            .write_all(body.as_bytes())
            .await
            .expect("write fixture body");
    });
    reqwest::get(format!("http://{address}/stream"))
        .await
        .expect("read fixture response")
}

async fn collect_events(
    decoder: InvocationDecoder,
    body: &'static str,
    content_type: &'static str,
) -> Vec<ProviderResponseChunk> {
    let response = response_from_fixture(body, content_type).await;
    invocation_stream_from_decoder(
        response,
        ReasoningLevel::Off,
        CancellationToken::new(),
        decoder,
    )
    .collect()
    .await
}

fn stop_reason(events: &[ProviderResponseChunk]) -> &StopReason {
    match events.last() {
        Some(ProviderResponseChunk::Stop(reason)) => reason,
        other => panic!("expected terminal Stop frame, got {other:?} in {events:?}"),
    }
}

fn usage(events: &[ProviderResponseChunk]) -> crate::TokenUsageData {
    events
        .iter()
        .find_map(|event| match event {
            ProviderResponseChunk::Usage(usage) => Some(usage.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected Usage frame in {events:?}"))
}

fn assert_retryable_truncation(events: &[ProviderResponseChunk]) -> crate::ProviderError {
    let error = events
        .iter()
        .find_map(|event| match event {
            ProviderResponseChunk::Error(error) => Some(error.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected Error terminal in {events:?}"));
    assert_eq!(error.kind, ProviderErrorKind::StreamTruncated);
    assert!(
        error.retryable,
        "truncated stream must be retryable: {error:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderResponseChunk::Stop(_))),
        "aborted stream must not emit a success Stop frame: {events:?}"
    );
    error
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_chat_content_filter_maps_to_content_filtered_and_keeps_usage() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3,\"total_tokens\":15}}\n\n",
        "data: [DONE]\n\n"
    );
    let events = collect_events(InvocationDecoder::OpenAiChat, body, "text/event-stream").await;
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderResponseChunk::Content(ProviderContentData::Text(text)) if text == "partial"
    )));
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(12));
    assert_eq!(reported.output_tokens, Some(3));
    assert_eq!(stop_reason(&events), &StopReason::ContentFiltered);
    assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_chat_unknown_finish_reason_preserves_original_code() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"model_context_window_exceeded\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let events = collect_events(InvocationDecoder::OpenAiChat, body, "text/event-stream").await;
    assert_eq!(
        stop_reason(&events),
        &StopReason::Other("model_context_window_exceeded".to_string())
    );
    assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_chat_eof_without_terminal_fails_and_preserves_usage() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2,\"total_tokens\":9}}\n\n"
    );
    let events = collect_events(InvocationDecoder::OpenAiChat, body, "text/event-stream").await;
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(7));
    assert_eq!(reported.output_tokens, Some(2));
    let error = assert_retryable_truncation(&events);
    assert!(
        error.safe_message.contains("finish_reason") || error.safe_message.contains("[DONE]"),
        "error must explain the missing terminal signal: {}",
        error.safe_message
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_eof_after_text_and_initial_usage_is_not_success() {
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":21,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"complete-looking text\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n"
    );
    let events = collect_events(InvocationDecoder::Anthropic, body, "text/event-stream").await;
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderResponseChunk::Content(ProviderContentData::Text(text))
            if text == "complete-looking text"
    )));
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(21));
    assert_eq!(
        reported.output_tokens, None,
        "message_start initial output_tokens must never be settled as final output"
    );
    let error = assert_retryable_truncation(&events);
    assert!(
        error.safe_message.contains("message_stop") || error.safe_message.contains("stop_reason"),
        "error must explain the missing terminal event: {}",
        error.safe_message
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_message_stop_without_message_delta_is_not_success() {
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":21,\"cache_read_input_tokens\":5,\"cache_creation_input_tokens\":3,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"final looking answer\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let events = collect_events(InvocationDecoder::Anthropic, body, "text/event-stream").await;
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderResponseChunk::Content(ProviderContentData::Text(text))
            if text == "final looking answer"
    )));
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(21));
    assert_eq!(reported.cache_read_tokens, Some(5));
    assert_eq!(reported.cache_write_tokens, Some(3));
    assert_eq!(
        reported.output_tokens, None,
        "message_start initial output_tokens must never be settled as final output"
    );
    let error = assert_retryable_truncation(&events);
    assert!(
        error.safe_message.contains("message_stop") || error.safe_message.contains("stop_reason"),
        "error must explain the missing terminal event: {}",
        error.safe_message
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_message_delta_merges_final_output_with_initial_input_and_cache_usage() {
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":80,\"cache_creation_input_tokens\":30,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let events = collect_events(InvocationDecoder::Anthropic, body, "text/event-stream").await;
    assert_eq!(stop_reason(&events), &StopReason::EndTurn);
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(100));
    assert_eq!(reported.output_tokens, Some(42));
    assert_eq!(reported.cache_read_tokens, Some(80));
    assert_eq!(reported.cache_write_tokens, Some(30));
    assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_message_delta_preserves_max_tokens_and_final_usage() {
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":50,\"output_tokens\":1}}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":64}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let events = collect_events(InvocationDecoder::Anthropic, body, "text/event-stream").await;
    assert_eq!(stop_reason(&events), &StopReason::MaxOutputTokens);
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(50));
    assert_eq!(reported.output_tokens, Some(64));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_message_delta_preserves_unknown_stop_reason_code() {
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":8,\"output_tokens\":1}}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"pause_turn\"},\"usage\":{\"output_tokens\":12}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let events = collect_events(InvocationDecoder::Anthropic, body, "text/event-stream").await;
    assert_eq!(
        stop_reason(&events),
        &StopReason::Other("pause_turn".to_string())
    );
    assert_eq!(usage(&events).output_tokens, Some(12));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_message_delta_without_usage_keeps_initial_output_unsettled() {
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let events = collect_events(InvocationDecoder::Anthropic, body, "text/event-stream").await;
    assert_eq!(stop_reason(&events), &StopReason::EndTurn);
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(7));
    assert_eq!(
        reported.output_tokens, None,
        "missing final message_delta usage must not fall back to the initial value"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_incomplete_keeps_usage_tool_and_truncation_reason() {
    let body = concat!(
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial answer\"}\n\n",
        "event: response.output_item.added\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"Read\"}}\n\n",
        "event: response.function_call_arguments.delta\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"delta\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}\n\n",
        "event: response.function_call_arguments.done\n",
        "data: {\"type\":\"response.function_call_arguments.done\",\"output_index\":0,\"arguments\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}\n\n",
        "event: response.incomplete\n",
        "data: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"output\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":4,\"total_tokens\":14}}}\n\n"
    );
    let events = collect_events(
        InvocationDecoder::OpenAiResponses,
        body,
        "text/event-stream",
    )
    .await;
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderResponseChunk::Content(ProviderContentData::Text(text)) if text == "partial answer"
    )));
    assert!(
        events.iter().any(|event| matches!(
            event,
            ProviderResponseChunk::Content(ProviderContentData::ToolCallCompleted { id, name, arguments, .. })
                if id == "call_1" && name == "Read" && arguments == &serde_json::json!({"path": "a.rs"})
        )),
        "completed tool call must survive an incomplete terminal: {events:?}"
    );
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(10));
    assert_eq!(reported.output_tokens, Some(4));
    assert_eq!(stop_reason(&events), &StopReason::MaxOutputTokens);
    assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_incomplete_content_filter_maps_to_content_filtered() {
    let body = concat!(
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"blocked\"}\n\n",
        "event: response.incomplete\n",
        "data: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"content_filter\"},\"output\":[],\"usage\":{\"input_tokens\":5,\"output_tokens\":5}}}\n\n"
    );
    let events = collect_events(
        InvocationDecoder::OpenAiResponses,
        body,
        "text/event-stream",
    )
    .await;
    assert_eq!(stop_reason(&events), &StopReason::ContentFiltered);
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(5));
    assert_eq!(reported.output_tokens, Some(5));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_eof_without_terminal_event_fails() {
    let body = concat!(
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n"
    );
    let events = collect_events(
        InvocationDecoder::OpenAiResponses,
        body,
        "text/event-stream",
    )
    .await;
    let error = assert_retryable_truncation(&events);
    assert!(
        error.safe_message.contains("response.completed")
            || error.safe_message.contains("response.incomplete"),
        "error must explain the missing terminal event: {}",
        error.safe_message
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_eof_without_done_fails_and_preserves_usage() {
    let body =
        "{\"message\":{\"role\":\"assistant\",\"content\":\"partial\"},\"done\":false,\"prompt_eval_count\":6,\"eval_count\":2}\n";
    let events = collect_events(InvocationDecoder::Ollama, body, "application/x-ndjson").await;
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(6));
    assert_eq!(reported.output_tokens, Some(2));
    let error = assert_retryable_truncation(&events);
    assert!(
        error.safe_message.contains("done=true"),
        "error must explain the missing terminal chunk: {}",
        error.safe_message
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_length_with_tool_call_keeps_truncation_reason() {
    let body =
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"id\":\"call_1\",\"function\":{\"name\":\"Read\",\"arguments\":{\"path\":\"a.rs\"}}}]},\"done\":true,\"done_reason\":\"length\",\"prompt_eval_count\":3,\"eval_count\":7}\n";
    let events = collect_events(InvocationDecoder::Ollama, body, "application/x-ndjson").await;
    assert!(
        events.iter().any(|event| matches!(
            event,
            ProviderResponseChunk::Content(ProviderContentData::ToolCallCompleted { id, name, arguments, .. })
                if id == "call_1" && name == "Read" && arguments == &serde_json::json!({"path": "a.rs"})
        )),
        "tool call must still be emitted: {events:?}"
    );
    let reported = usage(&events);
    assert_eq!(reported.input_tokens, Some(3));
    assert_eq!(reported.output_tokens, Some(7));
    assert_eq!(stop_reason(&events), &StopReason::MaxOutputTokens);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_unknown_done_reason_preserves_original_code() {
    let body = concat!(
        "{\"message\":{\"role\":\"assistant\",\"content\":\"hi\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"repetition_limit\",\"prompt_eval_count\":1,\"eval_count\":1}\n"
    );
    let events = collect_events(InvocationDecoder::Ollama, body, "application/x-ndjson").await;
    assert_eq!(
        stop_reason(&events),
        &StopReason::Other("repetition_limit".to_string())
    );
    assert_eq!(events.iter().filter(|event| event.is_terminal()).count(), 1);
}

async fn raw_http_fixture(body: &'static str) -> String {
    let raw = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    let raw: &'static str = Box::leak(raw.into_boxed_str());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind raw http fixture");
    let address = listener.local_addr().expect("raw fixture address");
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await;
            let _ = socket.write_all(raw.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    format!("http://{address}")
}

fn anthropic_provider_response_fixture(
    base_url: String,
) -> (
    crate::composition::LlmClient,
    crate::ModelInfo,
    crate::ProviderRequestData,
) {
    let client =
        crate::composition::LlmClient::from_config(crate::composition::ProviderClientSpecData {
            driver: crate::ProviderDriverKind::Anthropic.as_str().to_string(),
            source_key: "anthropic".to_string(),
            api_style: None,
            api_key: "test-key".to_string(),
            base_url: Some(base_url),
            model: "test-model".to_string(),
            max_tokens: 64,
            reasoning: false,
            reasoning_config: None,
            timeout_secs: 60,
            user_agent: Some("aemeath-test/1.0".to_string()),
        })
        .expect("valid anthropic client config");
    let model = crate::ModelInfo {
        provider: "anthropic".to_string(),
        model: "test-model".to_string(),
        supports_tools: true,
        supports_parallel_tool_calls: false,
        supports_streaming: true,
        supported_reasoning: vec![ReasoningLevel::Off],
        server_effort_map: Vec::new(),
        context_limit: Some(128_000),
        output_limit: Some(64),
    };
    let request = crate::ProviderRequestData::new(
        "test-model".to_string(),
        vec![share::message::Message::user("hi")],
        64,
        ReasoningLevel::Off,
    );
    (client, model, request)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_provider_response_without_message_delta_fails_and_keeps_initial_output_unset() {
    let body = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":21,\"cache_read_input_tokens\":5,\"cache_creation_input_tokens\":3,\"output_tokens\":1}}}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"final looking answer\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let base_url = raw_http_fixture(body).await;
    let (client, model, request) = anthropic_provider_response_fixture(base_url);
    let response = client
        .invoke(&model, &request)
        .await
        .expect("provider response aggregation completes");

    assert!(!response.ok);
    assert_eq!(
        response.error.as_ref().map(|error| error.kind.clone()),
        Some(ProviderErrorKind::StreamTruncated)
    );
    assert!(response.stop_reason.is_none());
    let reported = response.token_usage.expect("usage must be preserved");
    assert_eq!(reported.input_tokens, Some(21));
    assert_eq!(reported.cache_read_tokens, Some(5));
    assert_eq!(reported.cache_write_tokens, Some(3));
    assert_eq!(
        reported.output_tokens, None,
        "ProviderResponse must not settle message_start initial output_tokens"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_provider_response_merges_delta_terminal_with_initial_cache_usage() {
    let body = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":80,\"cache_creation_input_tokens\":30,\"output_tokens\":1}}}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let base_url = raw_http_fixture(body).await;
    let (client, model, request) = anthropic_provider_response_fixture(base_url);
    let response = client
        .invoke(&model, &request)
        .await
        .expect("provider response aggregation completes");

    assert!(response.ok);
    assert!(response.error.is_none());
    assert_eq!(response.stop_reason, Some(StopReason::EndTurn));
    let reported = response.token_usage.expect("usage must be reported");
    assert_eq!(reported.input_tokens, Some(100));
    assert_eq!(reported.output_tokens, Some(42));
    assert_eq!(reported.cache_read_tokens, Some(80));
    assert_eq!(reported.cache_write_tokens, Some(30));
}
