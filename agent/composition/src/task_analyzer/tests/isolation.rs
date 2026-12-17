//! Exercise both production clients against the same loopback server.
use super::*;
use runtime::{composition::TaskAnalysis, ProviderBuildSpecData, ProviderFactory};
use share::config::{
    domain::snapshot::ConfigSnapshot, task::TaskMode, Config, ModelEntryConfig,
    ProviderModelsConfig,
};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn receive(listener: &TcpListener, response: &str) -> (String, serde_json::Value) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    let (path, body) = loop {
        let count = socket.read(&mut chunk).await.unwrap();
        assert_ne!(count, 0);
        bytes.extend_from_slice(&chunk[..count]);
        let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") else {
            continue;
        };
        let header = std::str::from_utf8(&bytes[..end]).unwrap();
        let length = header
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
            .unwrap()
            .1
            .trim()
            .parse::<usize>()
            .unwrap();
        if bytes.len() >= end + 4 + length {
            break (
                header.lines().next().unwrap().to_string(),
                serde_json::from_slice(&bytes[end + 4..]).unwrap(),
            );
        }
    };
    let frame = serde_json::json!({"choices":[{"delta":{"content":response},"finish_reason":"stop"}],"usage":{"prompt_tokens":24,"completion_tokens":7}});
    let body_text = format!("data: {frame}\n\ndata: [DONE]\n\n");
    let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body_text}",body_text.len());
    socket.write_all(reply.as_bytes()).await.unwrap();
    (path, body)
}

#[tokio::test]
async fn only_the_isolated_model_receives_the_proposal_protocol() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let analysis = receive(&listener, r#"{"decision":"none"}"#).await;
        let main = receive(&listener, "ok").await;
        (analysis, main)
    });
    let mut config = Config::default();
    config.task.mode = TaskMode::Llm;
    config.task.model = Some("side/small".into());
    config.task.reasoning = ReasoningLevel::Off;
    config.models.providers.insert(
        "side".into(),
        ProviderModelsConfig {
            driver: "openai".into(),
            base_url: "http://127.0.0.1:1".into(),
            final_url: Some(format!("{base}/custom/task?tenant=fixture")),
            api_key: "fixture".into(),
            models: vec![ModelEntryConfig {
                id: "small".into(),
                context_window: 4096,
                max_tokens: 4096,
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    let snapshot = ConfigSnapshot::new(config);
    let (_tx, rx) = tokio::sync::watch::channel(snapshot.clone());
    let service = TaskAnalysis::new(rx, snapshot.scoring().clone(), None);
    let analyzer = Analyzer::new();
    let input = batch(&TaskStore::new(), 1, "task-only");
    let capture = service.capture("fixture", false).unwrap();
    let decision = service
        .execute(
            capture,
            analyzer.input_tokens(&input),
            |req| analyzer.analyze(req, input),
            std::convert::identity,
        )
        .await
        .unwrap();
    assert!(matches!(decision, Decision::NoChange));
    assert_eq!(service.status("fixture").input_tokens, 24);
    let binding = crate::provider::provider_factory()
        .build(ProviderBuildSpecData {
            driver: "openai".into(),
            source_key: "main".into(),
            api_style: None,
            api_key: "main-fixture".into(),
            base_url: Some(base),
            model: "primary".into(),
            max_tokens: 128,
            requested_reasoning: ReasoningLevel::Off,
            context_window: Some(4096),
            timeout: Duration::from_secs(5),
            user_agent: "fixture".into(),
        })
        .unwrap();
    let request = ProviderRequestData::new(
        "primary".into(),
        [Message::user("chat-only")],
        128,
        ReasoningLevel::Off,
    );
    binding
        .provider
        .invoke_text(&binding.model, &request)
        .await
        .unwrap();
    let ((path, task_body), (_, chat_body)) = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(path, "POST /custom/task?tenant=fixture HTTP/1.1");
    assert_eq!(task_body["model"], "small");
    assert!(task_body.get("tools").is_none());
    assert_eq!(task_body["messages"][0]["content"], constants::INSTRUCTIONS);
    assert!(task_body.to_string().contains("task-only"));
    assert!(!task_body.to_string().contains("private-event"));
    assert_eq!(chat_body["model"], "primary");
    assert_eq!(
        chat_body["messages"],
        serde_json::json!([{"role":"user","content":"chat-only"}])
    );
}
