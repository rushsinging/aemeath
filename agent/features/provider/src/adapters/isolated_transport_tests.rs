//! Isolated `TransportPool` 行为测试：
//! - loopback 30x 重定向目标端收不到任何连接（三个协议族 driver 全部覆盖）；
//! - 默认池仍按既有 reqwest 行为跟随重定向；
//! - 隔离池装配出的 client 不记录请求正文 / 响应 / 密钥相关 payload，
//!   默认池的 debug/trace 诊断日志保持原样。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::composition::{wire_provider_client, ProviderClientSpecData, TransportPool};
use crate::domain::capability::ReasoningLevel;
use crate::published_language::{ModelInfo, ProviderRequestData};
use share::message::Message;

/// Spawns a loopback HTTP server that serves one fixed raw response to every
/// accepted connection and counts accepted connections.
async fn spawn_fixed_response_server(response: String) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_in_server = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(_) => break,
            };
            hits_in_server.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0_u8; 8192];
            let _ = socket.read(&mut buffer).await;
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{addr}"), hits)
}

fn redirect_response(status_line: &str, target_url: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status_line}\r\nlocation: {target_url}/redirect-target\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn ok_response() -> String {
    "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 2\r\n\r\nok".to_string()
}

fn client_spec(
    driver: &str,
    api_style: Option<&str>,
    base_url: &str,
    model: &str,
) -> ProviderClientSpecData {
    ProviderClientSpecData {
        driver: driver.to_string(),
        source_key: format!("test-{driver}"),
        api_style: api_style.map(str::to_string),
        api_key: "test-api-key".to_string(),
        base_url: Some(base_url.to_string()),
        model: model.to_string(),
        max_tokens: 512,
        reasoning: false,
        reasoning_config: None,
        timeout_secs: 10,
        user_agent: Some("aemeath-test/1.0".to_string()),
    }
}

fn model_info(model: &str) -> ModelInfo {
    ModelInfo {
        provider: "test-provider".to_string(),
        model: model.to_string(),
        supports_tools: true,
        supports_parallel_tool_calls: false,
        supports_streaming: true,
        supported_reasoning: vec![ReasoningLevel::Off],
        server_effort_map: Vec::new(),
        context_limit: Some(128_000),
        output_limit: Some(8_192),
    }
}

fn task_request(model: &str, system: &str, user_text: &str) -> ProviderRequestData {
    let mut request = ProviderRequestData::new(
        model.to_string(),
        vec![Message::user(user_text)],
        256,
        ReasoningLevel::Off,
    );
    request.system = system.to_string();
    request
}

fn driver_cases() -> [(&'static str, &'static str, Option<&'static str>); 4] {
    [
        ("anthropic", "anthropic", None),
        ("ollama", "ollama", None),
        ("openai-chat", "openai", None),
        ("openai-responses", "openai", Some("responses")),
    ]
}

#[tokio::test]
async fn isolated_pool_drivers_make_one_request_and_never_reach_redirect_target() {
    let (target_url, target_hits) = spawn_fixed_response_server(ok_response()).await;
    let body = "redirect response body";
    let redirect = redirect_response("307 Temporary Redirect", &target_url, body);
    let (source_url, source_hits) = spawn_fixed_response_server(redirect).await;
    let pool = TransportPool::isolated();

    for (label, driver, api_style) in driver_cases() {
        let model = format!("{label}-model");
        let (client, model_info) = wire_provider_client(
            client_spec(driver, api_style, &source_url, &model),
            model_info(&model),
            &pool,
        )
        .unwrap_or_else(|error| panic!("{label} client must wire through isolated pool: {error}"));
        let before = source_hits.load(Ordering::SeqCst);
        let request = task_request(&model, "system prompt", "task input");
        let _ = client.invoke(&model_info, &request).await;
        assert_eq!(
            source_hits.load(Ordering::SeqCst),
            before + 1,
            "{label} must send exactly one request to the configured endpoint"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            target_hits.load(Ordering::SeqCst),
            0,
            "{label} must not follow the 307 redirect to the second endpoint"
        );
    }
}

#[tokio::test]
async fn isolated_pool_rejects_every_loopback_3xx_status() {
    let (target_url, target_hits) = spawn_fixed_response_server(ok_response()).await;
    let pool = TransportPool::isolated();

    for status_line in [
        "301 Moved Permanently",
        "302 Found",
        "303 See Other",
        "307 Temporary Redirect",
        "308 Permanent Redirect",
    ] {
        let redirect = redirect_response(status_line, &target_url, "moved");
        let (source_url, source_hits) = spawn_fixed_response_server(redirect).await;
        let model = "openai-model";
        let (client, model_info) = wire_provider_client(
            client_spec("openai", None, &source_url, model),
            model_info(model),
            &pool,
        )
        .expect("openai client must wire through isolated pool");
        let request = task_request(model, "system prompt", "task input");
        let _ = client.invoke(&model_info, &request).await;
        assert_eq!(source_hits.load(Ordering::SeqCst), 1, "{status_line}");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            target_hits.load(Ordering::SeqCst),
            0,
            "{status_line} must not be followed"
        );
    }
}

#[tokio::test]
async fn default_pool_keeps_following_redirects() {
    let (target_url, target_hits) = spawn_fixed_response_server(ok_response()).await;
    let redirect = redirect_response("307 Temporary Redirect", &target_url, "moved");
    let (source_url, source_hits) = spawn_fixed_response_server(redirect).await;
    let model = "openai-model";
    let (client, model_info) = wire_provider_client(
        client_spec("openai", None, &source_url, model),
        model_info(model),
        &TransportPool::new(),
    )
    .expect("openai client must wire through default pool");
    let request = task_request(model, "system prompt", "task input");
    let _ = client.invoke(&model_info, &request).await;
    assert_eq!(source_hits.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        target_hits.load(Ordering::SeqCst),
        1,
        "default pool must keep existing automatic redirect behavior"
    );
}

#[tokio::test]
async fn isolated_pool_does_not_log_request_or_error_response_payloads() {
    crate::adapters::test_log_capture::install();

    let request_sentinel = "ISOLATED-REQUEST-LEAK-SENTINEL-2f9c";
    let response_sentinel = "ISOLATED-RESPONSE-LEAK-SENTINEL-7b1e";
    let error_body = format!("{{\"error\":\"{response_sentinel}\"}}");
    let response = format!(
        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{error_body}",
        error_body.len()
    );
    let (base_url, source_hits) = spawn_fixed_response_server(response).await;
    let isolated_pool = TransportPool::isolated();

    for (label, driver, api_style) in driver_cases() {
        let model = format!("{label}-model");
        let (client, model_info) = wire_provider_client(
            client_spec(driver, api_style, &base_url, &model),
            model_info(&model),
            &isolated_pool,
        )
        .expect("isolated client must wire");
        let before = source_hits.load(Ordering::SeqCst);
        let request = task_request(
            &model,
            &format!("system {request_sentinel}"),
            &format!("user {request_sentinel}"),
        );
        let _ = client.invoke(&model_info, &request).await;
        assert_eq!(source_hits.load(Ordering::SeqCst), before + 1, "{label}");
    }

    assert!(
        crate::adapters::test_log_capture::captured_logs_containing(request_sentinel).is_empty(),
        "isolated pool must not log request body/system content at debug/trace"
    );
    assert!(
        crate::adapters::test_log_capture::captured_logs_containing(response_sentinel).is_empty(),
        "isolated pool must not log error response body content"
    );

    // Positive control：默认池在同一 400 场景下确实会记录请求与错误响应
    // payload，证明捕获器覆盖了生产 debug/trace/error 日志路径。
    let control_request_sentinel = "DEFAULT-REQUEST-LOG-CONTROL-5a0d";
    let control_response_sentinel = "DEFAULT-RESPONSE-LOG-CONTROL-9c3e";
    let control_body = format!("{{\"error\":\"{control_response_sentinel}\"}}");
    let control_response = format!(
        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{control_body}",
        control_body.len()
    );
    let (control_url, _) = spawn_fixed_response_server(control_response).await;
    let model = "control-model";
    let (client, model_info) = wire_provider_client(
        client_spec("openai", None, &control_url, model),
        model_info(model),
        &TransportPool::new(),
    )
    .expect("default client must wire");
    let request = task_request(
        model,
        &format!("system {control_request_sentinel}"),
        &format!("user {control_request_sentinel}"),
    );
    let _ = client.invoke(&model_info, &request).await;
    assert!(
        !crate::adapters::test_log_capture::captured_logs_containing(control_request_sentinel)
            .is_empty(),
        "default pool must keep request debug/trace diagnostics"
    );
    assert!(
        !crate::adapters::test_log_capture::captured_logs_containing(control_response_sentinel)
            .is_empty(),
        "default pool must keep error response diagnostics"
    );
}

#[tokio::test]
async fn isolated_pool_does_not_log_streamed_response_payloads() {
    crate::adapters::test_log_capture::install();

    let isolated_sentinel = "ISOLATED-STREAM-LEAK-SENTINEL-4d72";
    let control_sentinel = "DEFAULT-STREAM-LOG-CONTROL-8e15";

    async fn invoke_ollama(pool: &TransportPool, sentinel: &str) -> Result<(), String> {
        let ndjson = format!(
            "{{\"message\":{{\"role\":\"assistant\",\"content\":\"{sentinel}\"}},\"done\":false}}\n\
             {{\"message\":{{\"role\":\"assistant\",\"content\":\"\"}},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":1,\"eval_count\":1}}\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\ncontent-length: {}\r\n\r\n{ndjson}",
            ndjson.len()
        );
        let (base_url, _) = spawn_fixed_response_server(response).await;
        let model = "ollama-model";
        let (client, model_info) = wire_provider_client(
            client_spec("ollama", None, &base_url, model),
            model_info(model),
            pool,
        )
        .map_err(|error| error.to_string())?;
        let request = task_request(model, "system", "request input");
        let _ = client.invoke(&model_info, &request).await;
        Ok(())
    }

    invoke_ollama(&TransportPool::isolated(), isolated_sentinel)
        .await
        .expect("isolated ollama client must wire");
    assert!(
        crate::adapters::test_log_capture::captured_logs_containing(isolated_sentinel).is_empty(),
        "isolated stream trace must not log raw response lines"
    );

    invoke_ollama(&TransportPool::new(), control_sentinel)
        .await
        .expect("default ollama client must wire");
    assert!(
        !crate::adapters::test_log_capture::captured_logs_containing(control_sentinel).is_empty(),
        "default ollama stream must keep trace diagnostics"
    );

    let isolated_reasoning_sentinel = "ISOLATED-REASONING-LEAK-SENTINEL-a81f";
    let control_reasoning_sentinel = "DEFAULT-REASONING-LOG-CONTROL-c26b";
    async fn invoke_openai_chat(pool: &TransportPool, sentinel: &str) -> Result<(), String> {
        let sse = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":\"{sentinel}\"}},\"finish_reason\":null}}]}}\n\n\
             data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
             data: [DONE]\n\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{sse}",
            sse.len()
        );
        let (base_url, _) = spawn_fixed_response_server(response).await;
        let model = "openai-model";
        let (client, model_info) = wire_provider_client(
            client_spec("openai", None, &base_url, model),
            model_info(model),
            pool,
        )
        .map_err(|error| error.to_string())?;
        let request = task_request(model, "system", "request input");
        let _ = client.invoke(&model_info, &request).await;
        Ok(())
    }

    invoke_openai_chat(&TransportPool::isolated(), isolated_reasoning_sentinel)
        .await
        .expect("isolated openai client must wire");
    assert!(
        crate::adapters::test_log_capture::captured_logs_containing(isolated_reasoning_sentinel)
            .is_empty(),
        "isolated stream trace must not log reasoning previews"
    );
    invoke_openai_chat(&TransportPool::new(), control_reasoning_sentinel)
        .await
        .expect("default openai client must wire");
    assert!(
        !crate::adapters::test_log_capture::captured_logs_containing(control_reasoning_sentinel)
            .is_empty(),
        "default openai stream must keep trace reasoning diagnostics"
    );
}
