//! Loopback tests for transport endpoint resolution and output budgets.
//!
//! - A configured final URL must be used verbatim; `base_url` must keep the
//!   legacy suffix-join behavior for the main chain.
//! - The isolated entry point must accept an exact final URL regardless of
//!   whether its path looks like a known provider suffix.
//! - Responses API `max_output_tokens` has a hard minimum of 16: lower budgets
//!   must be rejected before any request is sent, never silently raised.
//! - Other protocol families keep the configured budget verbatim.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::composition::{
    wire_isolated_provider_client, wire_provider_client, wire_test_provider_client, LlmClient,
    ProviderClientSpecData, TransportPool,
};
use crate::domain::capability::ReasoningLevel;
use crate::published_language::{ModelInfo, ProviderRequestData};
use crate::ProviderErrorKind;
use share::message::Message;

const DRIVER_CASES: [(&str, &str, Option<&str>, &str); 4] = [
    ("anthropic", "anthropic", None, "/v1/messages"),
    ("ollama", "ollama", None, "/api/chat"),
    ("openai-chat", "openai", None, "/v1/chat/completions"),
    (
        "openai-responses",
        "openai",
        Some("responses"),
        "/v1/responses",
    ),
];

#[derive(Debug, Clone)]
struct CapturedRequest {
    path: String,
    body: Vec<u8>,
}

impl CapturedRequest {
    fn json_body(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("captured request body must be JSON")
    }
}

/// Spawn a loopback HTTP server that records every request (first line path and
/// JSON body) before answering with 400 so the driver returns promptly.
async fn spawn_capture_server() -> (String, Arc<Mutex<Vec<CapturedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(_) => break,
            };
            let captured = Arc::clone(&captured);
            tokio::spawn(async move {
                if let Ok(request) = read_http_request(&mut socket).await {
                    if let Ok(mut requests) = captured.lock() {
                        requests.push(request);
                    }
                }
                let response = "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}";
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), requests)
}

async fn read_http_request(socket: &mut TcpStream) -> std::io::Result<CapturedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let n = socket.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed before request headers completed",
            ));
        }
        buffer.extend_from_slice(&chunk[..n]);
        if let Some(offset) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break offset + 4;
        }
    };

    let header_text = String::from_utf8_lossy(&buffer[..header_end - 4]);
    let first_line = header_text.lines().next().unwrap_or_default();
    let path = first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let content_length = header_text
        .lines()
        .skip(1)
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);

    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let n = socket.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);
    Ok(CapturedRequest { path, body })
}

fn client_spec(
    driver: &str,
    api_style: Option<&str>,
    base_url: Option<&str>,
    model: &str,
    max_tokens: u32,
) -> ProviderClientSpecData {
    ProviderClientSpecData {
        driver: driver.to_string(),
        source_key: format!("test-{driver}"),
        api_style: api_style.map(str::to_string),
        api_key: "test-api-key".to_string(),
        base_url: base_url.map(str::to_string),
        model: model.to_string(),
        max_tokens,
        reasoning: false,
        reasoning_config: None,
        timeout_secs: 10,
        user_agent: Some("aemeath-test/1.0".to_string()),
    }
}

fn model_info(model: &str, max_tokens: u32) -> ModelInfo {
    ModelInfo {
        provider: "test-provider".to_string(),
        model: model.to_string(),
        supports_tools: true,
        supports_parallel_tool_calls: false,
        supports_streaming: true,
        supported_reasoning: vec![ReasoningLevel::Off],
        server_effort_map: Vec::new(),
        context_limit: Some(128_000),
        output_limit: Some(max_tokens as usize),
    }
}

fn task_request(model: &str, max_tokens: u32) -> ProviderRequestData {
    let mut request = ProviderRequestData::new(
        model.to_string(),
        vec![Message::user("task input")],
        max_tokens,
        ReasoningLevel::Off,
    );
    request.system = "task instructions".to_string();
    request
}

async fn invoke_once(client: &LlmClient, model: &ModelInfo, request: &ProviderRequestData) {
    let _ = tokio::time::timeout(Duration::from_secs(5), client.invoke(model, request))
        .await
        .expect("provider invoke must not hang");
}

fn captured_requests(requests: &Arc<Mutex<Vec<CapturedRequest>>>) -> Vec<CapturedRequest> {
    requests.lock().expect("capture lock").clone()
}

#[tokio::test]
async fn configured_final_url_and_base_url_resolve_to_one_request_path() {
    for (label, driver, api_style, suffix) in DRIVER_CASES {
        for base_input in ["base", "final"] {
            let (server, captured) = spawn_capture_server().await;
            let base_url = match base_input {
                "base" => server,
                _ => format!("{server}{suffix}"),
            };
            let model = format!("{label}-{base_input}-model");
            let (client, info) = wire_provider_client(
                client_spec(driver, api_style, Some(&base_url), &model, 64),
                model_info(&model, 64),
                &TransportPool::new(),
            )
            .unwrap_or_else(|error| panic!("{label}/{base_input} must wire: {error}"));

            invoke_once(&client, &info, &task_request(&model, 64)).await;

            let requests = captured_requests(&captured);
            assert_eq!(
                requests.len(),
                1,
                "{label}/{base_input}: expected exactly one request"
            );
            assert_eq!(
                requests[0].path, suffix,
                "{label}/{base_input}: complete endpoint must not be duplicated"
            );
        }
    }
}

#[tokio::test]
async fn isolated_wire_client_uses_exact_final_url_without_suffix_guessing() {
    for (label, driver, api_style, _) in DRIVER_CASES {
        for (tail_label, tail) in [("plain", ""), ("query", "?api-version=1")] {
            let (server, captured) = spawn_capture_server().await;
            let model = format!("{label}-exact-{tail_label}-model");
            let exact_path = format!("/gateway/{label}/custom-endpoint{tail}");
            let final_url = format!("{server}{exact_path}");
            let pool = TransportPool::isolated();
            let (client, info) = wire_isolated_provider_client(
                client_spec(driver, api_style, None, &model, 64),
                model_info(&model, 64),
                &pool,
                &final_url,
            )
            .unwrap_or_else(|error| panic!("{label} isolated wire must succeed: {error}"));

            invoke_once(&client, &info, &task_request(&model, 64)).await;

            let requests = captured_requests(&captured);
            assert_eq!(requests.len(), 1, "{label}: expected exactly one request");
            assert_eq!(
                requests[0].path, exact_path,
                "{label}/{tail_label}: exact finalUrl must be used verbatim"
            );
        }
    }
}

#[tokio::test]
async fn isolated_entry_rejects_non_isolated_pool_and_empty_final_url() {
    let model = "isolated-reject-model";
    let error = match wire_isolated_provider_client(
        client_spec(
            "openai",
            Some("responses"),
            Some("http://127.0.0.1:9"),
            model,
            64,
        ),
        model_info(model, 64),
        &TransportPool::new(),
        "http://127.0.0.1:9/v1/responses",
    ) {
        Ok(_) => panic!("non-isolated pool must be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.kind, ProviderErrorKind::Configuration);

    let error = match wire_isolated_provider_client(
        client_spec("openai", Some("responses"), None, model, 64),
        model_info(model, 64),
        &TransportPool::isolated(),
        "   ",
    ) {
        Ok(_) => panic!("empty finalUrl must be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.kind, ProviderErrorKind::Configuration);
}

#[tokio::test]
async fn responses_output_budget_below_minimum_is_rejected_without_sending() {
    // Isolated exact-finalUrl entry.
    let (server, captured) = spawn_capture_server().await;
    let model = "responses-budget-isolated-model";
    let (client, info) = wire_isolated_provider_client(
        client_spec(
            "openai",
            Some("responses"),
            Some("http://unused.invalid"),
            model,
            8,
        ),
        model_info(model, 8),
        &TransportPool::isolated(),
        &format!("{server}/v1/responses"),
    )
    .expect("isolated client must wire");
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        client.invoke(&info, &task_request(model, 8)),
    )
    .await
    .expect("invoke must not hang");
    match result {
        Err(error) => assert_eq!(error.kind, ProviderErrorKind::InvalidRequest),
        Ok(_) => panic!("responses budget below minimum must be rejected"),
    }
    assert!(
        captured_requests(&captured).is_empty(),
        "rejected budget must never reach the endpoint"
    );

    // Main-chain base_url path with merged finalUrl.
    let (server, captured) = spawn_capture_server().await;
    let model = "responses-budget-main-model";
    let (client, info) = wire_provider_client(
        client_spec(
            "openai",
            Some("responses"),
            Some(&format!("{server}/v1/responses")),
            model,
            8,
        ),
        model_info(model, 8),
        &TransportPool::new(),
    )
    .expect("main-chain client must wire");
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        client.invoke(&info, &task_request(model, 8)),
    )
    .await
    .expect("invoke must not hang");
    match result {
        Err(error) => assert_eq!(error.kind, ProviderErrorKind::InvalidRequest),
        Ok(_) => panic!("responses budget below minimum must be rejected"),
    }
    assert!(
        captured_requests(&captured).is_empty(),
        "rejected budget must never reach the endpoint"
    );
}

#[tokio::test]
async fn output_budget_is_sent_verbatim_for_responses_and_other_drivers() {
    // Responses at the minimum (16) and above it stay exact.
    for budget in [16_u32, 24] {
        let (server, captured) = spawn_capture_server().await;
        let model = format!("responses-budget-{budget}");
        let (client, info) = wire_provider_client(
            client_spec(
                "openai",
                Some("responses"),
                Some(&format!("{server}/v1/responses")),
                &model,
                budget,
            ),
            model_info(&model, budget),
            &TransportPool::new(),
        )
        .expect("responses client must wire");
        invoke_once(&client, &info, &task_request(&model, budget)).await;
        let requests = captured_requests(&captured);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/v1/responses");
        assert_eq!(
            requests[0].json_body()["max_output_tokens"],
            serde_json::json!(budget),
            "configured responses budget must not be raised or lowered"
        );
    }

    // Other protocol families send the configured budget verbatim (including 8).
    for (label, driver, api_style, path, body_pointer) in [
        (
            "anthropic",
            "anthropic",
            None,
            "/v1/messages",
            "/max_tokens",
        ),
        (
            "ollama",
            "ollama",
            None,
            "/api/chat",
            "/options/num_predict",
        ),
        (
            "openai-chat",
            "openai",
            None,
            "/v1/chat/completions",
            "/max_tokens",
        ),
    ] {
        let (server, captured) = spawn_capture_server().await;
        let model = format!("{label}-budget-model");
        let (client, info) = wire_provider_client(
            client_spec(driver, api_style, Some(&server), &model, 8),
            model_info(&model, 8),
            &TransportPool::new(),
        )
        .unwrap_or_else(|error| panic!("{label} must wire: {error}"));
        invoke_once(&client, &info, &task_request(&model, 8)).await;
        let requests = captured_requests(&captured);
        assert_eq!(requests.len(), 1, "{label}: expected one request");
        assert_eq!(requests[0].path, path);
        assert_eq!(
            requests[0].json_body().pointer(body_pointer),
            Some(&serde_json::json!(8)),
            "{label}: configured budget must be sent unchanged"
        );
    }
}

#[tokio::test]
async fn base_url_query_is_preserved_when_protocol_path_is_appended() {
    for (label, driver, api_style, suffix) in DRIVER_CASES {
        for (input_label, base_tail) in [
            ("root-with-query", "?api-version=1"),
            ("v1-with-query", "/v1?api-version=1"),
            ("suffix-with-query", &format!("{suffix}?api-version=1")),
        ] {
            let (server, captured) = spawn_capture_server().await;
            let base_url = format!("{server}{base_tail}");
            let model = format!("{label}-{input_label}-model");
            let (client, info) = wire_provider_client(
                client_spec(driver, api_style, Some(&base_url), &model, 64),
                model_info(&model, 64),
                &TransportPool::new(),
            )
            .unwrap_or_else(|error| panic!("{label}/{input_label} must wire: {error}"));

            invoke_once(&client, &info, &task_request(&model, 64)).await;

            let requests = captured_requests(&captured);
            assert_eq!(
                requests.len(),
                1,
                "{label}/{input_label}: expected exactly one request"
            );
            assert_eq!(
                requests[0].path,
                format!("{suffix}?api-version=1"),
                "{label}/{input_label}: query must stay after the protocol path"
            );
        }
    }
}

#[tokio::test]
async fn connectivity_probe_uses_protocol_minimum_budget() {
    // Responses rejects budgets below 16, so the probe must send 16 instead of 1.
    let (server, captured) = spawn_capture_server().await;
    let spec = client_spec(
        "openai",
        Some("responses"),
        Some(&server),
        "probe-responses-model",
        1,
    );
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        wire_test_provider_client(spec, Duration::from_secs(5)),
    )
    .await
    .expect("responses probe must not hang");
    let requests = captured_requests(&captured);
    assert_eq!(
        requests.len(),
        1,
        "responses probe must reach the endpoint instead of failing budget validation"
    );
    assert_eq!(requests[0].path, "/v1/responses");
    assert_eq!(
        requests[0].json_body()["max_output_tokens"],
        serde_json::json!(16),
        "responses probe must use the protocol minimum"
    );

    // Other protocol families keep the one-token probe budget.
    for (label, driver, api_style, path, body_pointer) in [
        (
            "anthropic",
            "anthropic",
            None,
            "/v1/messages",
            "/max_tokens",
        ),
        (
            "ollama",
            "ollama",
            None,
            "/api/chat",
            "/options/num_predict",
        ),
        (
            "openai-chat",
            "openai",
            None,
            "/v1/chat/completions",
            "/max_tokens",
        ),
    ] {
        let (server, captured) = spawn_capture_server().await;
        let spec = client_spec(
            driver,
            api_style,
            Some(&server),
            &format!("probe-{label}-model"),
            1,
        );
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            wire_test_provider_client(spec, Duration::from_secs(5)),
        )
        .await
        .expect("probe must not hang");
        let requests = captured_requests(&captured);
        assert_eq!(requests.len(), 1, "{label}: expected one probe request");
        assert_eq!(requests[0].path, path);
        assert_eq!(
            requests[0].json_body().pointer(body_pointer),
            Some(&serde_json::json!(1)),
            "{label}: probe budget must stay one token"
        );
    }
}

#[test]
fn endpoint_helpers_preserve_query_and_fragment() {
    use crate::adapters::endpoint;

    assert_eq!(
        endpoint::join_url("https://gateway.test/v1?api-version=1#frag", "responses"),
        "https://gateway.test/v1/responses?api-version=1#frag"
    );
    assert_eq!(
        endpoint::join_url("https://gateway.test?api-version=1", "v1/messages"),
        "https://gateway.test/v1/messages?api-version=1"
    );
    assert_eq!(
        endpoint::trim_path_trailing_slashes(
            "https://gateway.test/v1/messages/?api-version=1#frag"
        ),
        "https://gateway.test/v1/messages?api-version=1#frag"
    );
    assert_eq!(
        endpoint::trim_path_suffix("https://gateway.test/v1?api-version=1#frag", "/v1"),
        "https://gateway.test?api-version=1#frag"
    );

    assert!(endpoint::path_ends_with(
        "https://gateway.test/v1?next=/other",
        "/v1"
    ));
    assert!(endpoint::path_ends_with(
        "https://gateway.test/v1/#frag",
        "/v1"
    ));
    assert!(
        !endpoint::path_ends_with("https://gateway.test/v2?next=/v1", "/v1"),
        "query content must not satisfy path suffix matching"
    );
    assert!(
        !endpoint::path_ends_with("https://gateway.test/v2#/v1", "/v1"),
        "fragment content must not satisfy path suffix matching"
    );
    assert!(
        !endpoint::path_ends_with("https://v1", "/v1"),
        "authority must not satisfy path suffix matching"
    );
}
