use super::{
    invocation_stream_from_decoder, response_from_fixture, InvocationDecoder, ReasoningLevel,
};
use crate::{ProviderError, ProviderErrorKind, ProviderResponseChunk};
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

async fn stream_error(decoder: InvocationDecoder, body: &'static str) -> ProviderError {
    let response = response_from_fixture(body, "text/event-stream").await;
    let events: Vec<_> = invocation_stream_from_decoder(
        response,
        ReasoningLevel::Off,
        CancellationToken::new(),
        decoder,
    )
    .collect()
    .await;
    let [ProviderResponseChunk::Error(error)] = events.as_slice() else {
        panic!("expected only a failed terminal for {body:?}, got {events:?}");
    };
    error.clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_eof_in_successful_http_stream_retries_as_502() {
    let body = "data: {\"error\":{\"type\":\"api_error\",\"message\":\"ChatGPT: Post \\\"https://chatgpt.com/backend-api/codex/responses\\\": EOF (502: you can retry your request)\"}}\n\n";
    for decoder in [
        InvocationDecoder::OpenAiChat,
        InvocationDecoder::OpenAiResponses,
    ] {
        let error = stream_error(decoder, body).await;
        assert!(error.retryable, "{error:?}");
        assert_eq!(error.kind, ProviderErrorKind::UpstreamUnavailable);
        assert_eq!(error.provider_code.as_deref(), Some("502"));
        assert!(error
            .safe_message
            .contains("EOF (502: you can retry your request)"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_mid_reply_disconnect_retries_without_inventing_http_status() {
    for (decoder, body, reason) in [
        (
            InvocationDecoder::OpenAiChat,
            "data: {\"error\":{\"type\":\"api_error\",\"message\":\"ChatGPT: connection lost mid-reply (unexpected EOF)\"}}\n\n",
            "ChatGPT: connection lost mid-reply (unexpected EOF)",
        ),
        (
            InvocationDecoder::OpenAiResponses,
            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"Volcengine Ark: connection lost mid-reply (http2: client connection lost)\"}}}\n\n",
            "Volcengine Ark: connection lost mid-reply (http2: client connection lost)",
        ),
        (
            InvocationDecoder::Anthropic,
            "data: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"Connection lost mid-reply\"}}\n\n",
            "Connection lost mid-reply",
        ),
    ] {
        let error = stream_error(decoder, body).await;
        assert!(error.retryable, "{error:?}");
        assert_eq!(error.kind, ProviderErrorKind::UpstreamUnavailable);
        assert_eq!(error.provider_code, None);
        assert!(error.safe_message.contains(reason), "{error:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_status_and_error_type_survive_decoding() {
    for (decoder, body) in [
        (InvocationDecoder::OpenAiChat, "data: {\"error\":{\"status\":500,\"message\":\"failed\"}}\n\n"),
        (InvocationDecoder::OpenAiChat, "data: {\"error\":{\"code\":\"502\",\"message\":\"failed\"}}\n\n"),
        (InvocationDecoder::OpenAiChat, "data: {\"error\":{\"type\":\"server_error\",\"message\":\"failed\"}}\n\n"),
        (InvocationDecoder::OpenAiResponses, "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"failed\"}}}\n\n"),
        (InvocationDecoder::OpenAiResponses, "data: {\"type\":\"error\",\"code\":\"503\",\"message\":\"failed\"}\n\n"),
        (InvocationDecoder::OpenAiResponses, "data:{\"type\":\"error\",\"code\":\"502\",\"message\":\"failed\"}\n\n"),
        (InvocationDecoder::Anthropic, "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"busy\"}}\n\n"),
        (InvocationDecoder::Anthropic, "data: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"status_code\":504,\"message\":\"failed\"}}\n\n"),
    ] {
        let error = stream_error(decoder, body).await;
        assert!(error.retryable, "{body}: {error:?}");
        assert_eq!(error.kind, ProviderErrorKind::UpstreamUnavailable);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_text_fallback_recognizes_transient_errors_only() {
    for body in [
        "data: {\"error\":{\"message\":\"HTTP 503: unavailable\"}}\n\n",
        "data: {\"error\":{\"message\":\"upstream (504)\"}}\n\n",
        "data: {\"error\":{\"message\":\"Post: EOF\"}}\n\n",
        "data: {\"error\":{\"message\":\"read: connection reset by peer\"}}\n\n",
        "data: {\"error\":{\"message\":\"upstream request timeout\"}}\n\n",
        "data: {\"error\":{\"message\":\"You can retry your request.\"}}\n\n",
    ] {
        let error = stream_error(InvocationDecoder::OpenAiChat, body).await;
        assert!(error.retryable, "{body}: {error:?}");
    }
    for body in [
        "data: {\"error\":{\"message\":\"expected 502 tokens, got 5000\"}}\n\n",
        "data: {\"error\":{\"message\":\"invalid value (502 tokens)\"}}\n\n",
        "data: {\"error\":{\"message\":\"invalid API key. You can retry your request with another key\"}}\n\n",
        "data: {\"error\":{\"message\":\"invalid request: unexpected EOF\"}}\n\n",
        "data: {\"error\":{\"message\":\"unexpected EOF while parsing JSON\"}}\n\n",
        "data: {\"error\":{\"message\":\"invalid request: connection lost mid-reply (unexpected EOF)\"}}\n\n",
        "data: {\"error\":{\"status\":401,\"message\":\"connection lost mid-reply (unexpected EOF)\"}}\n\n",
        "data: {\"error\":{\"type\":\"invalid_request_error\",\"message\":\"connection lost mid-reply\"}}\n\n",
        "data: {\"error\":{\"message\":\"unknown upstream error\"}}\n\n",
        "data: {\"error\":{\"type\":\"invalid_request_error\",\"message\":\"unexpected EOF\"}}\n\n",
        "data: {\"error\":{\"code\":\"invalid_api_key\",\"message\":\"you can retry your request\"}}\n\n",
        "data: {\"error\":{\"status\":401,\"message\":\"HTTP 502: you can retry your request\"}}\n\n",
        "data: {\"error\":{\"message\":\"EOF (403: you can retry your request)\"}}\n\n",
    ] {
        let error = stream_error(InvocationDecoder::OpenAiChat, body).await;
        assert!(!error.retryable, "{body}: {error:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn structured_context_and_rate_limit_keep_their_runtime_paths() {
    let context = stream_error(InvocationDecoder::OpenAiChat, "data: {\"error\":{\"code\":\"context_length_exceeded\",\"type\":\"invalid_request_error\",\"message\":\"you can retry your request\"}}\n\n").await;
    assert_eq!(context.kind, ProviderErrorKind::ContextTooLong);
    assert!(!context.retryable);
    let limited = stream_error(
        InvocationDecoder::OpenAiResponses,
        "data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\",\"message\":\"busy\"}\n\n",
    )
    .await;
    assert_eq!(limited.kind, ProviderErrorKind::RateLimited);
    assert!(limited.retryable);
}
