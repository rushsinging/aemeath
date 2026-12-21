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

async fn receive_reply(listener: &TcpListener, reply: &str) -> (String, serde_json::Value) {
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
    socket.write_all(reply.as_bytes()).await.unwrap();
    (path, body)
}

async fn receive(listener: &TcpListener, response: &str) -> (String, serde_json::Value) {
    let frame = serde_json::json!({"choices":[{"delta":{"content":response},"finish_reason":"stop"}],"usage":{"prompt_tokens":24,"completion_tokens":7}});
    let body_text = format!("data: {frame}\n\ndata: [DONE]\n\n");
    let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body_text}",body_text.len());
    receive_reply(listener, &reply).await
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
    // The isolated Task transport's OpenAI chat request must explicitly disable
    // reasoning with the standard wire value; ordinary chat stays untouched.
    assert_eq!(
        task_body.get("reasoning_effort"),
        Some(&serde_json::json!("none")),
        "isolated task request must send explicit reasoning_effort=none: {task_body}"
    );
    assert!(task_body.get("reasoning").is_none(), "{task_body}");
    assert!(chat_body.get("reasoning_effort").is_none(), "{chat_body}");
    assert!(chat_body.get("reasoning").is_none(), "{chat_body}");
}

#[tokio::test]
async fn explicit_off_reasoning_is_not_escalated_by_driver_effort_mapping() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { receive(&listener, r#"{"decision":"none"}"#).await });
    let mut config = Config::default();
    config.task.mode = TaskMode::Llm;
    config.task.model = Some("side/gpt-6.1-fixture".into());
    config.task.reasoning = ReasoningLevel::Off;
    config.models.providers.insert(
        "side".into(),
        ProviderModelsConfig {
            driver: "openai".into(),
            base_url: "http://127.0.0.1:1".into(),
            final_url: Some(format!("{base}/custom/task")),
            api_key: "fixture".into(),
            models: vec![ModelEntryConfig {
                id: "gpt-6.1-fixture".into(),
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
    let (path, task_body) = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(path, "POST /custom/task HTTP/1.1");
    assert_eq!(task_body["model"], "gpt-6.1-fixture");
    // gpt-6.1 maps Off to Medium inside the OpenAI driver; the isolated Task
    // request must still carry explicit reasoning_effort=none, not escalate.
    assert_eq!(
        task_body.get("reasoning_effort"),
        Some(&serde_json::json!("none")),
        "explicit reasoning=off escalated: {task_body}"
    );
    assert!(task_body.get("reasoning").is_none(), "{task_body}");
}

#[tokio::test]
async fn default_url_isolated_task_and_main_chat_keep_distinct_reasoning_fields() {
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
            base_url: base.clone(),
            final_url: None,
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
    let ((path, task_body), (chat_path, chat_body)) =
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(path, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(chat_path, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(task_body["model"], "small");
    assert_eq!(
        task_body.get("reasoning_effort"),
        Some(&serde_json::json!("none")),
        "default-url isolated task request must send explicit reasoning_effort=none: {task_body}"
    );
    assert!(task_body.get("reasoning").is_none(), "{task_body}");
    assert!(chat_body.get("reasoning_effort").is_none(), "{chat_body}");
    assert!(chat_body.get("reasoning").is_none(), "{chat_body}");
}

#[tokio::test]
async fn non_openai_isolated_task_driver_keeps_existing_off_wire_shape() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { receive(&listener, r#"{"decision":"none"}"#).await });
    let mut config = Config::default();
    config.task.mode = TaskMode::Llm;
    config.task.model = Some("side/small".into());
    config.task.reasoning = ReasoningLevel::Off;
    config.models.providers.insert(
        "side".into(),
        ProviderModelsConfig {
            driver: "deepseek".into(),
            base_url: "http://127.0.0.1:1".into(),
            final_url: Some(format!("{base}/custom/task")),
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
    let (path, task_body) = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(path, "POST /custom/task HTTP/1.1");
    assert_eq!(task_body["model"], "small");
    assert!(
        task_body.get("reasoning_effort").is_none(),
        "other drivers must keep their existing Off wire shape: {task_body}"
    );
    assert_eq!(
        task_body["thinking"],
        serde_json::json!({"type": "disabled"}),
        "{task_body}"
    );
}

async fn analyze_against_502(body: &str) -> Result<Decision, sdk::task::TaskAnalysisReason> {
    let reply = format!(
        "HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { receive_reply(&listener, &reply).await });
    let mut config = Config::default();
    config.task.mode = TaskMode::Llm;
    config.task.model = Some("side/small".into());
    config.task.reasoning = ReasoningLevel::Off;
    config.models.providers.insert(
        "side".into(),
        ProviderModelsConfig {
            driver: "openai".into(),
            base_url: "http://127.0.0.1:1".into(),
            final_url: Some(format!("{base}/custom/task")),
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
    let result = service
        .execute(
            capture,
            analyzer.input_tokens(&input),
            |req| analyzer.analyze(req, input),
            std::convert::identity,
        )
        .await;
    let (path, request_body) = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(path, "POST /custom/task HTTP/1.1");
    assert_eq!(
        request_body.get("reasoning_effort"),
        Some(&serde_json::json!("none")),
        "{request_body}"
    );
    result
}

#[tokio::test]
async fn upstream_502_output_exhaustion_maps_to_truncated_while_plain_or_empty_stays_unavailable() {
    let truncated =
        r#"{"error":{"message":"all 1536 output tokens consumed by reasoning, content empty"}}"#;
    let reason = match analyze_against_502(truncated).await {
        Ok(_) => panic!("expected upstream 502 output exhaustion to fail"),
        Err(reason) => reason,
    };
    assert!(
        matches!(reason, sdk::task::TaskAnalysisReason::Truncated),
        "reason={reason:?}"
    );

    for body in ["", "502 Bad Gateway", "secret-token-in-body"] {
        let reason = match analyze_against_502(body).await {
            Ok(_) => panic!("expected upstream 502 to fail for body={body:?}"),
            Err(reason) => reason,
        };
        assert!(
            matches!(reason, sdk::task::TaskAnalysisReason::Unavailable),
            "body={body:?} reason={reason:?}"
        );
    }
}
