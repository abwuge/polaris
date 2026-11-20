use polaris_core::ProviderProfile;
use polaris_model_plugins::genai_client::GenaiClient;
use polaris_runtime::llm::{LlmClient, LlmRequest, Message, ModelId, Role};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn fixture(
    terminal: Option<&str>,
) -> (GenaiClient, tokio::task::JoinHandle<serde_json::Value>) {
    fixture_response(terminal, "200 OK").await
}

async fn fixture_response(
    terminal: Option<&str>,
    status: &str,
) -> (GenaiClient, tokio::task::JoinHandle<serde_json::Value>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut body = String::new();
    for text in ["{\"ok\":", "true}"] {
        body.push_str(&format!(
            "event: response.output_text.delta\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","delta":text})
        ));
    }
    if let Some(status) = terminal {
        let kind = if status == "completed" {
            "response.completed"
        } else {
            "response.incomplete"
        };
        body.push_str(&format!(
            "event: {kind}\ndata: {}\n\n",
            json!({"type":kind,"response":{
                "id":"test-response","status":status,"model":"gpt-6-luna","output":[],
                "usage":{"input_tokens":9,"output_tokens":3,"total_tokens":12,"input_tokens_details":{"cached_tokens":4}}
            }})
        ));
    }
    if status != "200 OK" {
        body = r#"{"error":{"message":"test-secret-in-response"}}"#.into();
    }
    let response = format!("HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let worker = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let boundary;
        loop {
            let mut bytes = [0; 4096];
            let count = socket.read(&mut bytes).await.unwrap();
            assert!(count > 0);
            request.extend_from_slice(&bytes[..count]);
            if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                boundary = pos + 4;
                break;
            }
        }
        let headers = String::from_utf8_lossy(&request[..boundary]);
        assert!(headers.starts_with("POST /v1/responses "));
        let size: usize = headers
            .lines()
            .find_map(|line| {
                line.to_lowercase()
                    .strip_prefix("content-length:")
                    .map(|value| value.trim().parse().unwrap())
            })
            .unwrap();
        while request.len() < boundary + size {
            let mut bytes = [0; 4096];
            let count = socket.read(&mut bytes).await.unwrap();
            assert!(count > 0);
            request.extend_from_slice(&bytes[..count]);
        }
        let parsed = serde_json::from_slice(&request[boundary..boundary + size]).unwrap();
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();
        parsed
    });
    let client = GenaiClient::from_profile_with_key(
        &ProviderProfile {
            id: "test".into(),
            name: "test".into(),
            protocol: "openai".into(),
            endpoint: format!("http://{address}/v1/"),
            default_model: "gpt-6-luna".into(),
        },
        "test-key".into(),
    )
    .unwrap();
    (client, worker)
}

fn request() -> LlmRequest {
    LlmRequest {
        context_items: vec![],
        prompt_cache_key: None,
        model: ModelId::new("gpt-6-luna"),
        system: None,
        messages: vec![Message {
            role: Role::User,
            content: "Return JSON".into(),
        }],
        temperature: None,
        max_tokens: Some(256),
    }
}

#[tokio::test]
async fn streaming_responses_collect_text_and_usage() {
    let (client, worker) = fixture(Some("completed")).await;
    let response = client.complete(request()).await.unwrap();
    assert_eq!(response.text, "{\"ok\":true}");
    assert_eq!(response.usage.total(), 12);
    assert_eq!(response.usage.cached_input_tokens, Some(4));
    assert_eq!(worker.await.unwrap()["stream"], true);
}

#[tokio::test]
async fn responses_preserve_append_only_message_boundaries() {
    let (client, worker) = fixture(Some("completed")).await;
    let mut request = request();
    request.model = ModelId::new("gpt-6.2-sol");
    request.prompt_cache_key = Some("executor-session".into());
    request.system = Some("Stable instructions".into());
    client.complete(request.clone()).await.unwrap();
    let before = worker.await.unwrap();
    let (client, worker) = fixture(Some("completed")).await;
    request.messages.push(Message {
        role: Role::User,
        content: "Step observation".into(),
    });
    request.messages.push(Message {
        role: Role::User,
        content: "Current recalled context".into(),
    });
    client.complete(request).await.unwrap();
    let after = worker.await.unwrap();
    assert_eq!(before["prompt_cache_key"], "executor-session");
    assert_eq!(after["prompt_cache_key"], before["prompt_cache_key"]);
    let before_input = before["input"].as_array().unwrap();
    let after_input = after["input"].as_array().unwrap();
    assert_eq!(before_input.len(), 2);
    assert_eq!(after_input.len(), 4);
    assert!(after_input.starts_with(before_input));
    assert_eq!(after_input[2]["content"], "Step observation");
    assert_eq!(after_input[3]["content"], "Current recalled context");
}

#[tokio::test]
async fn truncated_generation_is_rejected_even_if_json_parses() {
    let (client, worker) = fixture(Some("incomplete")).await;
    assert!(client.complete(request()).await.is_err());
    worker.await.unwrap();
}

#[tokio::test]
async fn disconnected_stream_without_completion_is_rejected() {
    let (client, worker) = fixture(None).await;
    assert!(client.complete(request()).await.is_err());
    worker.await.unwrap();
}

#[tokio::test]
async fn http_failures_explain_recovery_without_exposing_response_bodies() {
    for (status, expected) in [
        ("401 Unauthorized", "请检查密钥"),
        ("429 Too Many Requests", "用量或速率限制"),
    ] {
        let (client, worker) = fixture_response(None, status).await;
        let error = client.complete(request()).await.unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("test-secret-in-response"));
        worker.await.unwrap();
    }
}

async fn exchange(
    socket: &mut tokio::net::TcpStream,
    path: &str,
    content_type: &str,
    status: &str,
    body: &str,
) -> serde_json::Value {
    let mut request = Vec::new();
    let boundary;
    loop {
        let mut bytes = [0; 4096];
        let n = socket.read(&mut bytes).await.unwrap();
        assert!(n > 0);
        request.extend_from_slice(&bytes[..n]);
        if let Some(index) = request.windows(4).position(|s| s == b"\r\n\r\n") {
            boundary = index + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&request[..boundary]);
    assert!(headers.starts_with(&format!("POST {path} ")));
    let length: usize = headers
        .lines()
        .find_map(|line| {
            line.to_lowercase()
                .strip_prefix("content-length:")
                .map(|size| size.trim().parse().unwrap())
        })
        .unwrap();
    while request.len() < boundary + length {
        let mut bytes = [0; 4096];
        let n = socket.read(&mut bytes).await.unwrap();
        assert!(n > 0);
        request.extend_from_slice(&bytes[..n]);
    }
    let value = serde_json::from_slice(&request[boundary..boundary + length]).unwrap();
    let response = format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
    socket.write_all(response.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
    value
}

#[tokio::test]
async fn remote_compaction_and_continuation_use_same_endpoint_and_preserve_canonical_window() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let window = json!([
        {"type":"message","role":"user","content":[{"type":"input_text","text":"retained goal"}]},
        {"type":"compaction","id":"cmp_1","encrypted_content":"opaque-state","extra":"preserve"},
        {"type":"reasoning","id":"rs_1","encrypted_content":"opaque-reasoning"}
    ]);
    let expected = window.clone();
    let worker = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let body = json!({"object":"response.compaction","output":window,"usage":{"input_tokens":45,"output_tokens":7}}).to_string();
        let compact = exchange(
            &mut socket,
            "/v1/responses/compact",
            "application/json",
            "200 OK",
            &body,
        )
        .await;
        let (mut socket, _) = listener.accept().await.unwrap();
        let body = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","delta":"continued"}),
            json!({"type":"response.completed","response":{"id":"continued","model":"gpt-6-luna","status":"completed","output":[],"usage":{"input_tokens":12,"output_tokens":3}}})
        );
        let continuation = exchange(
            &mut socket,
            "/v1/responses",
            "text/event-stream",
            "200 OK",
            &body,
        )
        .await;
        (compact, continuation)
    });
    let client = GenaiClient::from_profile_with_key(
        &ProviderProfile {
            id: "test".into(),
            name: "test".into(),
            protocol: "openai".into(),
            endpoint: format!("http://{address}/v1"),
            default_model: "gpt-6-luna".into(),
        },
        "fixture-key".into(),
    )
    .unwrap();
    let mut input = request();
    input.system = Some("trusted instructions".into());
    input.context_items = vec![
        json!({"type":"function_call","call_id":"call_1","name":"read","arguments":"{}"}),
        json!({"type":"function_call_output","call_id":"call_1","output":"observed"}),
    ];
    let compacted = client.compact(input).await.unwrap();
    assert_eq!(compacted.output, expected.as_array().unwrap().clone());
    assert_eq!(compacted.usage.total(), 52);
    let mut next = request();
    next.system = Some("current trusted instructions".into());
    next.context_items = compacted.output;
    let response = client.complete(next).await.unwrap();
    assert_eq!(response.text, "continued");
    let (compact, next) = worker.await.unwrap();
    assert_eq!(compact["instructions"], "trusted instructions");
    assert_eq!(compact["input"][0]["type"], "function_call");
    assert_eq!(next["store"], false);
    let actual = next["input"].as_array().unwrap();
    assert_eq!(actual[0]["content"], "current trusted instructions");
    assert_eq!(&actual[1..4], expected.as_array().unwrap().as_slice());
    assert_eq!(actual[4]["content"], "Return JSON");
}
