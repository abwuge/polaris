use polaris_core::{ProviderProfile, ReasoningEffort};
use polaris_api_models::genai_client::GenaiClient;
use polaris_runtime::llm::{LlmClient, LlmError, LlmRequest, Message, ModelId, Role, TransientKind};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "transport/completion.rs"]
mod completion;

async fn fixture(
    terminal: Option<&str>,
) -> (GenaiClient, tokio::task::JoinHandle<serde_json::Value>) {
    fixture_for_protocol(terminal, "200 OK", "openai").await
}

async fn fixture_response(
    terminal: Option<&str>,
    status: &str,
) -> (GenaiClient, tokio::task::JoinHandle<serde_json::Value>) {
    fixture_for_protocol(terminal, status, "openai").await
}

async fn fixture_for_protocol(
    terminal: Option<&str>,
    status: &str,
    protocol: &str,
) -> (GenaiClient, tokio::task::JoinHandle<serde_json::Value>) {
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
    if matches!(protocol, "openai_cc" | "xai" | "deepseek") && status == "200 OK" {
        body = format!("data: {}\n\ndata: [DONE]\n\n", json!({
            "id":"test", "object":"chat.completion.chunk", "created":0, "model":"gpt-6-luna",
            "choices":[{"index":0,"delta":{"content":"Seen"},"finish_reason":"stop"}],
        }));
    }
    if protocol == "ollama" {
        body = [
            json!({"message":{"thinking":"internal"},"done":false}).to_string(),
            json!({"message":{"content":"Seen"},"done":false}).to_string(),
            json!({"done":true,"done_reason":"stop","prompt_eval_count":9,"eval_count":3}).to_string(),
        ].join("\n");
        if terminal == Some("interrupted") {
            body.truncate(body.rfind('\n').unwrap());
        }
    }
    if status != "200 OK" {
        body = r#"{"error":{"message":"test-secret-in-response"}}"#.into();
    }
    mock_stream(protocol, status, &body).await
}

async fn mock_stream(
    protocol: &str,
    status: &str,
    body: &str,
) -> (GenaiClient, tokio::task::JoinHandle<serde_json::Value>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let response = format!("HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let path = match protocol {
        "openai_cc" | "xai" | "deepseek" => "/v1/chat/completions",
        "anthropic" => "/v1/messages",
        "gemini" => "/v1/models/gemini-3-test-high:streamGenerateContent?alt=sse",
        "ollama" => "/v1/api/chat",
        _ => "/v1/responses",
    };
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
        assert!(headers.starts_with(&format!("POST {path} ")), "unexpected request line");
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
            protocol: protocol.into(),
            model_catalog_url: None, endpoint: format!("http://{address}/v1/"),
            default_model: "gpt-6-luna".into(),
        },
        "test-key".into(),
    )
    .unwrap();
    (client, worker)
}

fn request() -> LlmRequest {
    LlmRequest { tools: vec![], replay: None,
        context_items: vec![],
        prompt_cache_key: None,
        model: ModelId::new("gpt-6-luna"),
        system: None,
        messages: vec![Message {
            role: Role::User,
            images: Vec::new(),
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
    let body = worker.await.unwrap();
    assert_eq!(body["stream"], true);
    assert_eq!(body["reasoning"], json!({"effort":"medium"}));
}

#[tokio::test]
async fn chat_completions_preserve_model_suffixes_and_provider_efforts() {
    for (protocol, effort) in [
        ("openai_cc", "medium"), ("openai_cc", "max"), ("openai_cc", "future"),
        ("xai", "low"), ("deepseek", "high"),
    ] {
        let (client, worker) = fixture_for_protocol(None, "200 OK", protocol).await;
        let mut input = request();
        input.model = ModelId::new("vendor-max").with_effort(ReasoningEffort::new(effort).unwrap());
        assert_eq!(client.complete(input).await.unwrap().text, "Seen");
        let body = worker.await.unwrap();
        assert_eq!(body["model"], "vendor-max");
        assert_eq!(body["reasoning_effort"], effort);
    }
}

#[tokio::test]
async fn native_protocols_use_selected_effort_instead_of_model_suffix() {
    for (protocol, model, path, level) in [
        ("anthropic", "claude-opus-4-6-high", "/output_config/effort", "medium"),
        ("gemini", "gemini-3-test-high", "/generationConfig/thinkingConfig/thinkingLevel", "MEDIUM"),
    ] {
        let (client, worker) = fixture_for_protocol(None, "400 Bad Request", protocol).await;
        let mut input = request();
        input.model = ModelId::new(model);
        assert!(client.complete(input).await.is_err());
        let body = worker.await.unwrap();
        if protocol == "anthropic" {
            assert_eq!(body["model"], model);
        }
        assert_eq!(body.pointer(path).unwrap(), level);
    }
}

#[tokio::test]
async fn ollama_sends_think_and_collects_only_visible_output() {
    let (client, worker) = fixture_for_protocol(None, "200 OK", "ollama").await;
    let mut input = image_only_request();
    input.model = ModelId::new("gpt-oss").with_effort(ReasoningEffort::new("high").unwrap());
    let result = client.complete(input).await.unwrap();
    assert_eq!(result.text, "Seen");
    assert_eq!(result.usage.total(), 12);
    let body = worker.await.unwrap();
    assert_eq!(body["model"], "gpt-oss");
    assert_eq!(body["think"], "high");
    assert_eq!(body["options"]["num_predict"], 256);
    assert!(body["messages"][0]["images"][0].is_string());
}

#[tokio::test]
async fn ollama_stream_without_a_terminal_event_is_not_successful() {
    let (client, worker) = fixture_for_protocol(Some("interrupted"), "200 OK", "ollama").await;
    assert!(matches!(client.complete(request()).await, Err(LlmError::Transient {
        kind: TransientKind::InterruptedStream, ..
    })));
    assert_eq!(worker.await.unwrap()["think"], "medium");
}

#[tokio::test]
async fn responses_preserve_append_only_message_boundaries() {
    let (client, worker) = fixture(Some("completed")).await;
    let mut request = request();
    request.model = ModelId::new("gpt-6.2-sol").with_effort(ReasoningEffort::new("persistent").unwrap());
    request.prompt_cache_key = Some("executor-session".into());
    request.system = Some("Stable instructions".into());
    client.complete(request.clone()).await.unwrap();
    let before = worker.await.unwrap();
    let (client, worker) = fixture(Some("completed")).await;
    request.messages.push(Message {
        role: Role::User,
        images: Vec::new(),
        content: "Step observation".into(),
    });
    request.messages.push(Message {
        role: Role::User,
        images: Vec::new(),
        content: "Current recalled context".into(),
    });
    client.complete(request).await.unwrap();
    let after = worker.await.unwrap();
    assert_eq!(before["prompt_cache_key"], "executor-session");
    assert_eq!(before["reasoning"], json!({"effort":"persistent"}));
    assert_eq!(after["reasoning"], before["reasoning"]);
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
    let (client, worker) = fixture_response(None, "401 Unauthorized").await;
    let error = client.complete(request()).await.unwrap_err();
    assert!(matches!(error, LlmError::Provider(_)));
    assert!(error.to_string().contains("请检查密钥"));
    assert!(!error.to_string().contains("test-secret-in-response"));
    worker.await.unwrap();

    let (client, worker) = fixture_response(None, "429 Too Many Requests").await;
    let error = client.complete(request()).await.unwrap_err();
    assert!(matches!(error, LlmError::Transient { kind: TransientKind::Http(429), .. }));
    assert!(!error.to_string().contains("test-secret-in-response"));
    worker.await.unwrap();
}

async fn exchange(
    socket: &mut tokio::net::TcpStream,
    path: &str,
    content_type: &str,
    body: &str,
    keep_alive: bool,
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
    let connection = if keep_alive { "keep-alive" } else { "close" };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: {connection}\r\n\r\n{body}",
        body.len(),
    );
    socket.write_all(response.as_bytes()).await.unwrap();
    if !keep_alive {
        socket.shutdown().await.unwrap();
    }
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
        let initial_output = json!([
            {"type":"reasoning","id":"rs_original","encrypted_content":"prior opaque reasoning"},
            {"type":"message","id":"msg_original","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"actual prior output"}]}
        ]);
        let body = format!("data: {}\n\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","delta":"actual prior output"}),
            json!({"type":"response.completed","response":{"id":"original","status":"completed","output":initial_output,"usage":{"input_tokens":42,"output_tokens":3}}}));
        let first = exchange(&mut socket, "/v1/responses", "text/event-stream", &body, true).await;
        let body = json!({"object":"response.compaction","output":window,"usage":{"input_tokens":45,"output_tokens":7,"input_tokens_details":{"cached_tokens":42}}}).to_string();
        let compact = exchange(
            &mut socket,
            "/v1/responses/compact",
            "application/json",
            &body,
            true,
        )
        .await;
        let body = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","delta":"continued"}),
            json!({"type":"response.completed","response":{"id":"continued","model":"gpt-6-luna","status":"completed","output":[],"usage":{"input_tokens":12,"output_tokens":3}}})
        );
        let continuation = exchange(
            &mut socket,
            "/v1/responses",
            "text/event-stream",
            &body,
            false,
        )
        .await;
        (first, compact, continuation)
    });
    let http = polaris_responses::Transport::default();
    let endpoint = format!("http://{address}/v1");
    let mut input = request();
    input.model.effort = ReasoningEffort::new("high").unwrap();
    input.system = Some("trusted instructions".into());
    input.prompt_cache_key = Some("same-cache-key".into());
    // Missing original replay is an error, never a reason to synthesize one.
    assert!(polaris_responses::remote_compaction::compact(http.regular(&endpoint), &endpoint, "fixture-key", "fixture", input.clone(), None).await.is_err());
    let initial = polaris_responses::responses::complete(&http, &endpoint, Some("fixture-key"), "fixture", input.clone(), None).await.unwrap();
    let replay = initial.replay.unwrap();
    let original = replay.input.clone();
    let mut compact_request = input.clone();
    compact_request.replay = Some(replay.clone());
    compact_request.system = None;
    compact_request.messages.clear();
    let compacted =
        polaris_responses::remote_compaction::compact(http.regular(&endpoint), &endpoint, "fixture-key", "fixture", compact_request, None)
            .await
            .unwrap();
    assert_eq!(compacted.output, expected.as_array().unwrap().clone());
    assert_eq!(compacted.usage.total(), 52);
    assert_eq!(compacted.usage.cached_input_tokens, Some(42));
    let mut next = input;
    next.system=None;
    next.messages.clear();
    next.messages.push(polaris_plugin_sdk::llm::Message {role:polaris_plugin_sdk::llm::Role::User,content:"unseen result".into(),images:vec![]});
    next.replay = Some(polaris_plugin_sdk::llm::ReplayHistory {
        sent_len: compacted.output.len(), input: compacted.output, ..replay
    });
    let response =
        polaris_responses::responses::complete(&http, &endpoint, Some("fixture-key"), "fixture", next, None)
            .await
            .unwrap();
    assert_eq!(response.text, "continued");
    let (first, compact, next) = worker.await.unwrap();
    assert_eq!(first["input"].as_array().unwrap().as_slice(), &original[..original.len()-2]);
    assert_eq!(first["prompt_cache_key"], compact["prompt_cache_key"]);
    assert_eq!(compact["input"], json!(original));
    assert_eq!(compact["reasoning"], json!({"effort":"high"}));
    assert_eq!(next["reasoning"], compact["reasoning"]);
    assert!(compact.get("instructions").is_none());
    assert_eq!(compact["prompt_cache_key"], "same-cache-key");
    assert_eq!(next["prompt_cache_key"], compact["prompt_cache_key"]);
    assert_eq!(next["store"], false);
    let actual = next["input"].as_array().unwrap();
    assert_eq!(&actual[..3], expected.as_array().unwrap().as_slice());
    assert_eq!(actual.len(), 4);
    assert_eq!(actual[3]["content"], "unseen result");
}

type TestSocket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

async fn ws_request(socket: &mut TestSocket) -> serde_json::Value {
    use futures_util::StreamExt;

    let message = socket.next().await.unwrap().unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

async fn ws_event(socket: &mut TestSocket, event: serde_json::Value) {
    use futures_util::SinkExt;

    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            event.to_string(),
        ))
        .await
        .unwrap();
}

async fn ws_complete(socket: &mut TestSocket, id: &str) {
    ws_event(
        socket,
        json!({"type":"response.output_text.delta","delta":"ok"}),
    )
    .await;
    ws_event(
        socket,
        json!({
            "type":"response.completed",
            "response":{"id":id,"usage":{"input_tokens":20,"output_tokens":1,
                "input_tokens_details":{"cached_tokens":12}}}
        }),
    )
    .await;
}

fn executor_client(address: std::net::SocketAddr) -> std::sync::Arc<dyn LlmClient> {
    GenaiClient::from_profile_with_key(
        &ProviderProfile {
            id: "test".into(),
            name: "test".into(),
            protocol: "openai".into(),
            model_catalog_url: None, endpoint: format!("http://{address}/v1"),
            default_model: "gpt-6-luna".into(),
        },
        "fixture-key".into(),
    )
    .unwrap()
    .execution_session()
    .unwrap()
}

#[tokio::test]
async fn websocket_appends_to_native_prefix_and_reuses_it_after_eviction() {
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client = executor_client(address);
    let worker = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        // Tungstenite defines the handshake callback error as a full HTTP response.
        #[allow(clippy::result_large_err)]
        let handshake = |request: &Request, mut response: Response| {
            assert_eq!(request.uri().path(), "/v1/responses");
            assert_eq!(request.headers()["authorization"], "Bearer fixture-key");
            assert_eq!(request.headers()["session_id"], "test-scope");
            response
                .headers_mut()
                .insert("x-codex-turn-state", "fixture-state".parse().unwrap());
            Ok(response)
        };
        let mut ws = tokio_tungstenite::accept_hdr_async(socket, handshake)
            .await
            .unwrap();
        let first = ws_request(&mut ws).await;
        assert_eq!(first["type"], "response.create");
        assert_eq!(first["reasoning"], json!({"effort":"medium"}));
        assert_eq!(first["store"], false);
        assert_eq!(
            first["client_metadata"]["x-codex-turn-state"],
            "fixture-state"
        );
        assert_eq!(
            first["input"],
            json!([{"role":"user","content":"Return JSON"}])
        );
        assert!(first.get("previous_response_id").is_none());
        ws_complete(&mut ws, "resp_first").await;

        let delta = ws_request(&mut ws).await;
        assert_eq!(delta["reasoning"], first["reasoning"]);
        assert_eq!(delta["previous_response_id"], "resp_first");
        assert_eq!(
            delta["input"],
            json!([{"role":"user","content":"tool output"}])
        );
        ws_complete(&mut ws, "resp_second").await;

        let changed = ws_request(&mut ws).await;
        assert_eq!(changed["previous_response_id"],"resp_second");
        assert_eq!(changed["input"],json!([{"role":"user","content":"corrected goal"}]));
        ws_complete(&mut ws, "resp_fresh").await;

        let evicted = ws_request(&mut ws).await;
        assert_eq!(evicted["previous_response_id"], "resp_fresh");
        ws_event(
            &mut ws,
            json!({"type":"error","error":{"code":"previous_response_not_found"}}),
        )
        .await;

        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        let rebuilt = ws_request(&mut ws).await;
        assert!(rebuilt.get("previous_response_id").is_none());
        assert!(rebuilt["client_metadata"].is_null());
        assert_eq!(
            rebuilt["input"],
            json!([
                {"role":"user","content":"Return JSON"},
                {"role":"user","content":"tool output"},
                {"role":"user","content":"corrected goal"},
                {"role":"user","content":"another step"}
            ])
        );
        ws_event(
            &mut ws,
            json!({
                "type":"response.output_item.done",
                "item":{"id":"msg_transient","type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":"ok","annotations":[]}]}
            }),
        ).await;
        ws_event(&mut ws, json!({"type":"response.output_item.done","item":{"id":"rs_ephemeral","type":"reasoning","encrypted_content":"opaque-fixture","summary":[]}})).await;
        ws_complete(&mut ws, "resp_rebuilt").await;
        ws.close(None).await.unwrap();

        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        let reconnected = ws_request(&mut ws).await;
        assert!(reconnected.get("previous_response_id").is_none());
        assert_eq!(reconnected["input"].as_array().unwrap().len(), 7);
        assert_eq!(reconnected["input"][4]["role"], "assistant");
        assert_eq!(reconnected["input"][4]["content"][0]["text"], "ok");
        assert!(reconnected["input"][4].get("id").is_none());
        assert_eq!(reconnected["input"][5]["encrypted_content"], "opaque-fixture");
        assert!(reconnected["input"][5].get("id").is_none());
        assert_eq!(reconnected["input"][6]["content"], "after disconnect");
        ws_complete(&mut ws, "resp_reconnected").await;
    });

    let mut request = request();
    request.prompt_cache_key = Some("test-scope".into());
    let response = client.complete(request.clone()).await.unwrap();
    assert_eq!(response.text, "ok");
    assert_eq!(response.usage.cached_input_tokens, Some(12));
    request.replay = response.replay;
    request.messages.clear();
    request.system=None;
    request.messages.push(Message {
        role: Role::User,
        images: Vec::new(),
        content: "tool output".into(),
    });
    request.replay = client.complete(request.clone()).await.unwrap().replay;
    request.messages[0].content="corrected goal".into();
    request.replay=client.complete(request.clone()).await.unwrap().replay;
    request.messages[0].content="another step".into();
    request.replay=client.complete(request.clone()).await.unwrap().replay;
    request.messages[0].content="after disconnect".into();
    drop(client);
    let client = executor_client(address);
    request.replay = serde_json::from_str(&serde_json::to_string(&request.replay).unwrap()).unwrap();
    client.complete(request).await.unwrap();
    worker.await.unwrap();
}

#[tokio::test]
async fn idle_websocket_answers_ping_and_retains_continuation() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as Frame;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = executor_client(listener.local_addr().unwrap());
    let (pong_received, pong) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        ws_request(&mut ws).await;
        ws_complete(&mut ws, "resp_initial").await;
        ws.send(Frame::Ping(vec![1])).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Frame::Pong(vec![1]));
        pong_received.send(()).unwrap();
        let next = ws_request(&mut ws).await;
        assert_eq!(next["previous_response_id"], "resp_initial");
        assert_eq!(next["input"], json!([{"role":"user","content":"follow-up"}]));
        ws_complete(&mut ws, "resp_followup").await;
    });

    let mut request = request();
    request.prompt_cache_key = Some("test-idle".into());
    request.replay = client.complete(request.clone()).await.unwrap().replay;
    tokio::time::timeout(std::time::Duration::from_secs(2), pong)
        .await
        .unwrap()
        .unwrap();
    request.messages.clear();
    request.system=None;
    request.messages.push(Message {
        role: Role::User,
        images: Vec::new(),
        content: "follow-up".into(),
    });
    client.complete(request).await.unwrap();
    worker.await.unwrap();
}

#[tokio::test]
async fn rejected_upgrade_uses_http_for_the_rest_of_the_execution() {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let http = polaris_responses::Transport::default();
    let mut session = polaris_responses::responses_ws::Session::default();
    let worker = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        {
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET /v1/responses "));
            while line != "\r\n" {
                line.clear();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            }
        }
        socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
        let response = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"http\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{}}\n\n";
        let (mut socket, _) = listener.accept().await.unwrap();
        for keep_alive in [true, false] {
            let body = exchange(
                &mut socket,
                "/v1/responses",
                "text/event-stream",
                response,
                keep_alive,
            )
            .await;
            assert!(body.get("previous_response_id").is_none());
            assert_eq!(body["input"][0]["content"], "Return JSON");
        }
    });
    let mut request = request();
    request.prompt_cache_key = Some("http-fallback".into());
    for _ in 0..2 {
        let response = session
            .complete(&http, &endpoint, Some("fixture-key"), "fixture", request.clone(), None)
            .await
            .unwrap();
        assert_eq!(response.text, "http");
    }
    worker.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn websocket_idle_timeout_resets_on_frames_and_allows_replay() {
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio::time::{advance, resume, timeout, Instant};
    use tokio_tungstenite::{accept_async, tungstenite::Message as Frame};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let (tuning, receiver) = tokio::sync::watch::channel(polaris_core::RuntimeTuning::default());
    let api = polaris_api_models::providers(home.path().into(), receiver).remove(0);
    let profile = ProviderProfile {
        id: "test".into(), name: "Test".into(), protocol: "openai".into(),
        model_catalog_url: None, endpoint: format!("http://{}/v1", listener.local_addr().unwrap()),
        default_model: "gpt-6-luna".into(),
    };
    api.set_api_key(&profile, "fixture-key").unwrap();
    let _existing = api.client(&profile).await.unwrap();
    tuning.send_modify(|t| t.model_idle_secs = 75);
    let client = api.client(&profile).await.unwrap().execution_session().unwrap();
    let mut request = request();
    request.prompt_cache_key = Some("idle-timeout".into());

    // Drive the clock manually while synchronizing with real socket I/O.
    let clock_guard = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    let start = Instant::now();
    let first = tokio::spawn({
        let client = client.clone();
        let request = request.clone();
        async move { client.complete(request).await }
    });
    let (socket, _) = listener.accept().await.unwrap();
    let mut ws = accept_async(socket).await.unwrap();
    let first_body = ws_request(&mut ws).await;
    ws_event(
        &mut ws,
        json!({"type":"response.output_text.delta","delta":"{\"action\":\"run\"}"}),
    )
    .await;
    for tick in 1..=6 {
        advance(Duration::from_secs(60)).await;
        ws_event(&mut ws, json!({"type":"response.in_progress"})).await;
        ws.send(Frame::Ping(vec![tick])).await.unwrap();
        // Pong confirms the client read past the preceding application event.
        assert_eq!(ws.next().await.unwrap().unwrap(), Frame::Pong(vec![tick]));
        assert!(!first.is_finished());
    }
    // Active for 360 seconds. A keepalive does not reset the new client's
    // 75-second model activity deadline.
    advance(Duration::from_secs(30)).await;
    ws.send(Frame::Ping(vec![7])).await.unwrap();
    assert_eq!(ws.next().await.unwrap().unwrap(), Frame::Pong(vec![7]));
    clock_guard.abort();
    let result = first.await.unwrap();
    assert!(
        matches!(
            result,
            Err(LlmError::Transient {
                kind: TransientKind::Timeout,
                ..
            })
        ),
        "{result:?}"
    );
    assert!(start.elapsed() >= Duration::from_secs(435));
    assert!(start.elapsed() < Duration::from_secs(436));

    resume();
    timeout(Duration::from_secs(2), async {
        assert!(!matches!(ws.next().await, Some(Ok(_))));
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(socket).await.unwrap();
            assert_eq!(ws_request(&mut ws).await, first_body);
            ws_complete(&mut ws, "resp_recovered").await;
        };
        let (response, ()) = tokio::join!(client.complete(request), server);
        assert_eq!(response.unwrap().text, "ok");
    })
    .await
    .expect("socket must close and recovery must complete");
}

#[tokio::test]
async fn cancelling_websocket_continuation_drops_socket_and_parent() {
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio::time::timeout;
    use tokio_tungstenite::{accept_async, tungstenite::Message as Frame};

    timeout(Duration::from_secs(5), async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = executor_client(listener.local_addr().unwrap());
        let mut request = request();
        request.prompt_cache_key = Some("cancel-continuation".into());

        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(socket).await.unwrap();
            ws_request(&mut ws).await;
            ws_complete(&mut ws, "resp_parent").await;
            ws
        };
        let (response, mut ws) = tokio::join!(client.complete(request.clone()), server);
        request.replay = response.unwrap().replay;
        request.messages.clear();
        request.system=None;

        request.messages.push(Message {
            role: Role::User,
            content: "next step".into(),
            images: vec![],
        });
        let attempt = tokio::spawn({
            let client = client.clone();
            let request = request.clone();
            async move { client.complete(request).await }
        });
        let delta = ws_request(&mut ws).await;
        assert_eq!(delta["previous_response_id"], "resp_parent");
        ws_event(
            &mut ws,
            json!({"type":"response.output_text.delta","delta":"partial"}),
        )
        .await;
        ws.send(Frame::Ping(vec![1])).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Frame::Pong(vec![1]));
        attempt.abort();
        assert!(attempt.await.unwrap_err().is_cancelled());
        assert!(!matches!(ws.next().await, Some(Ok(_))));

        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(socket).await.unwrap();
            let rebuilt = ws_request(&mut ws).await;
            assert!(rebuilt.get("previous_response_id").is_none());
            let mut expected=request.replay.as_ref().unwrap().input.clone();
            expected.extend(request.response_input());
            assert_eq!(rebuilt["input"], json!(expected));
            ws_complete(&mut ws, "resp_rebuilt").await;
        };
        let (response, ()) = tokio::join!(client.complete(request.clone()), server);
        assert_eq!(response.unwrap().text, "ok");
    })
    .await
    .expect("cancellation must release the session and close the socket");
}

#[tokio::test]
async fn websocket_disconnect_after_output_surfaces_typed_failure_to_caller() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = executor_client(listener.local_addr().unwrap());
    let worker = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        ws_request(&mut ws).await;
        ws_event(
            &mut ws,
            json!({"type":"response.output_text.delta","delta":"partial"}),
        )
        .await;
        ws.close(None).await.unwrap();
    });
    let mut request = request();
    request.prompt_cache_key = Some("partial-output".into());
    assert!(matches!(client.complete(request).await, Err(LlmError::Transient {
        kind: TransientKind::InterruptedStream, ..
    })));
    worker.await.unwrap();
}

fn image_only_request() -> LlmRequest {
    let mut request = request();
    request.messages[0].content.clear();
    request.messages[0].images = vec![polaris_core::ImageAttachment {
        mime: polaris_core::ImageMime::Png,
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".into(),
    }];
    request
}

#[tokio::test]
async fn raster_images_reach_responses_and_compatible_transports() {
    let request = image_only_request();
    let url = request.messages[0].images[0].data_url();
    let (client, worker) = fixture(Some("completed")).await;
    client.complete(request.clone()).await.unwrap();
    assert_eq!(worker.await.unwrap()["input"][0]["content"], json!([
        {"type":"input_image", "image_url":url, "detail":"auto"}
    ]));

    let (client, worker) = fixture_for_protocol(None, "200 OK", "openai_cc").await;
    assert_eq!(client.complete(request).await.unwrap().text, "Seen");
    assert_eq!(worker.await.unwrap()["messages"][0]["content"], json!([
        {"type":"image_url", "image_url":{"url":url}}
    ]));
}

#[tokio::test]
async fn unsupported_images_return_an_actionable_error() {
    let (client, worker) = fixture_for_protocol(None, "200 OK", "deepseek").await;
    assert!(client.complete(image_only_request()).await.unwrap_err().to_string().contains("移除图片"));
    assert!(!worker.is_finished());
    worker.abort();

    let (client, worker) = fixture_response(None, "400 Bad Request").await;
    let error = client.complete(image_only_request()).await.unwrap_err().to_string();
    assert!(error.contains("支持图片输入"));
    assert!(!error.contains("test-secret-in-response"));
    worker.await.unwrap();
}

#[tokio::test]
async fn bounded_websocket_does_not_resubmit_after_server_accepts_without_a_receipt() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = executor_client(listener.local_addr().unwrap());
    let worker = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        ws_request(&mut ws).await;
        ws.close(None).await.unwrap();
        listener
    });
    let mut request = request();
    request.prompt_cache_key = Some("bounded-interruption".into());
    let result=tokio::time::timeout(std::time::Duration::from_secs(3),
        polaris_plugin_sdk::llm::SINGLE_ACCOUNTED_SEND.scope((),client.complete(request))).await.unwrap();
    assert!(matches!(result, Err(LlmError::Transient { .. })));
    let listener=worker.await.unwrap();
    assert!(tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept()).await.is_err());
}

#[tokio::test]
async fn catalog_uses_configured_path_and_key_without_following_redirects() {
    let home = tempfile::tempdir().unwrap();
    let api = polaris_api_models::providers(home.path().into(), tokio::sync::watch::channel(Default::default()).1).remove(0);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let mut profile = ProviderProfile {
        id: "test".into(), name: "Test".into(), protocol: "openai".into(),
        endpoint: format!("{origin}/v1/"), default_model: "new".into(),
        model_catalog_url: Some(format!("{origin}/custom?v=1")),
    };
    api.set_api_key(&profile, "fixture-key").unwrap();
    let worker = tokio::spawn(async move {
        for (path, status, body) in [
            ("/custom?v=1", "200 OK", r#"{"models":[{"slug":"new","supported_reasoning_levels":["future"],"default_reasoning_effort":"future"}]}"#),
            ("/custom?v=1", "302 Found", "private"),
            ("/v1/models", "403 Forbidden", "private"),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                assert!(socket.read_buf(&mut request).await.unwrap() > 0);
            }
            let headers = String::from_utf8(request).unwrap().to_lowercase();
            assert!(headers.starts_with(&format!("get {path} ")));
            assert!(headers.contains("authorization: bearer fixture-key"));
            let response = format!("HTTP/1.1 {status}\r\nLocation: /wrong\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let models = api.models(&profile).await.unwrap();
    assert_eq!(models[0].reasoning_efforts.as_ref().unwrap(), &["future"]);
    assert_eq!(models[0].default_reasoning_effort.as_deref(), Some("future"));
    assert!(api.models(&profile).await.unwrap_err().to_string().contains("重定向"));
    profile.model_catalog_url = None;
    let error = api.models(&profile).await.unwrap_err().to_string();
    assert!(error.contains("403") && !error.contains("private"));
    worker.await.unwrap();
}

fn native_request() -> LlmRequest {
    let mut request = request();
    request.prompt_cache_key = Some("tool-session".into());
    request.tools = vec![json!({"type":"function","name":"inspect","parameters":{"type":"object"}})];
    request
}

fn inspect_item() -> serde_json::Value {
    json!({"id":"temporary","type":"function_call","name":"inspect",
        "call_id":"call_1","arguments":"{}","status":"completed"})
}

#[tokio::test]
async fn runaway_tool_suffix_drops_the_socket_and_replays_only_valid_arguments() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = executor_client(listener.local_addr().unwrap());
    let worker = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        let body = ws_request(&mut ws).await;
        assert_eq!(body["tools"][0]["name"], "inspect");
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["parallel_tool_calls"], false);
        let mut item = inspect_item();
        item["arguments"] = format!("{{}}{}", ".".repeat(300)).into();
        ws_event(&mut ws, json!({"type":"response.completed",
            "response":{"id":"must_not_reuse","output":[item]}})).await;
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        let body = ws_request(&mut ws).await;
        assert!(body.get("previous_response_id").is_none());
        assert_eq!(body["input"].as_array().unwrap().len(), 3);
        assert_eq!(body["input"][1]["arguments"], "{}");
        assert!(body["input"][1].get("id").is_none());
        assert_eq!(body["input"][1]["call_id"], "call_1");
        assert_eq!(body["input"][2]["type"], "function_call_output");
        assert_eq!(body["input"][2]["call_id"], "call_1");
        ws_complete(&mut ws, "new_response").await;
    });
    let mut request = native_request();
    let first = client.complete(request.clone()).await.unwrap();
    assert!(first.text.is_empty());
    assert_eq!(first.tool_calls[0].arguments, "{}");
    request.replay = first.replay;
    request.messages.clear();
    request.context_items = vec![json!({"type":"function_call_output","call_id":"call_1","output":"ok"})];
    let next = tokio::time::timeout(std::time::Duration::from_secs(3), client.complete(request)).await.unwrap();
    assert_eq!(next.unwrap().text, "ok");
    worker.await.unwrap();
}

#[tokio::test]
async fn websocket_refusal_is_terminal_across_disconnect_and_parent_eviction() {
    for evicted in [false,true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = executor_client(listener.local_addr().unwrap());
        let worker = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
            ws_request(&mut ws).await;
            ws_complete(&mut ws, "prefix").await;
            assert_eq!(ws_request(&mut ws).await["previous_response_id"], "prefix");
            if evicted {
                ws_event(&mut ws, json!({"type":"response.content_part.added","part":{"type":"refusal"}})).await;
                ws_event(&mut ws, json!({"type":"error","error":{"code":"previous_response_not_found"}})).await;
            } else {
                ws_event(&mut ws, json!({"type":"response.refusal.delta","delta":"blocked"})).await;
            }
            listener
        });
        let mut request = native_request();
        request.replay = client.complete(request.clone()).await.unwrap().replay;
        let response = tokio::time::timeout(std::time::Duration::from_secs(3), client.complete(request)).await.unwrap();
        assert!(matches!(response, Err(LlmError::Refused { .. })), "{response:?}");
        let listener = worker.await.unwrap();
        assert!(tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept()).await.is_err());
    }
}

#[tokio::test]
async fn websocket_late_previous_response_error_never_reissues_a_completed_tool() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = executor_client(listener.local_addr().unwrap());
    let worker = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        ws_request(&mut ws).await;
        ws_complete(&mut ws, "prefix").await;
        assert_eq!(ws_request(&mut ws).await["previous_response_id"], "prefix");
        ws_event(&mut ws, json!({"type":"response.output_item.done","item":inspect_item()})).await;
        ws_event(&mut ws, json!({"type":"error","error":{"code":"previous_response_not_found"}})).await;
        listener
    });
    let mut request = native_request();
    request.replay = client.complete(request.clone()).await.unwrap().replay;
    let next = tokio::time::timeout(std::time::Duration::from_secs(3), client.complete(request)).await.unwrap();
    assert!(matches!(next, Err(LlmError::ToolStreamInterrupted { .. })));
    let listener = worker.await.unwrap();
    assert!(tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept()).await.is_err());
}

#[tokio::test]
async fn scoped_http_fallback_is_sticky_and_sse_eof_keeps_a_completed_tool() {
    use polaris_plugin_sdk::llm::{HTTP_FALLBACK, SINGLE_ACCOUNTED_SEND};
    use polaris_responses::{responses::input_token_bound, responses_ws::Session};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let http = polaris_responses::Transport::default();
    let worker = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let count = exchange(&mut socket, "/v1/responses/input_tokens", "application/json",
            r#"{"object":"response.input_tokens","input_tokens":99}"#, true).await;
        let event = json!({"type":"response.output_item.done","item":inspect_item()});
        let body = exchange(&mut socket, "/v1/responses", "text/event-stream",
            &format!("data: {event}\n\n"), false).await;
        assert_eq!(body["reasoning"], json!({"effort":"medium"}));
        for key in ["input", "reasoning", "tools", "tool_choice", "parallel_tool_calls"] {
            assert_eq!(body[key], count[key]);
        }
        let (mut socket, _) = listener.accept().await.unwrap();
        let result = json!({"type":"response.completed","response":{"output":[
            {"type":"message","content":[{"type":"output_text","text":"finished"}]}]}});
        exchange(&mut socket, "/v1/responses", "text/event-stream",
            &format!("data: {result}\n\n"), false).await;
    });
    let mut request = native_request();
    let mut session = Session::default();
    assert!(input_token_bound(http.regular(&endpoint), &endpoint, None, "scope", &request).await.unwrap() > 99);
    let result = HTTP_FALLBACK.scope((), session.complete(&http, &endpoint, None, "scope", request.clone(), None))
        .await.unwrap();
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].call_id, "call_1");
    request.replay = result.replay;
    request.messages.clear();
    request.context_items = vec![json!({"type":"function_call_output","call_id":"call_1","output":"ok"})];
    let next = SINGLE_ACCOUNTED_SEND.scope((), session.complete(&http, &endpoint, None, "scope", request, None))
        .await.unwrap();
    assert_eq!(next.text,"finished");
    worker.await.unwrap();
}
