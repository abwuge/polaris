use polaris_core::{Protocol, ProviderProfile};
use polaris_runtime::llm::{
    genai_client::GenaiClient, LlmClient, LlmRequest, Message, ModelId, Role,
};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn fixture(
    terminal: Option<&str>,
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
                "usage":{"input_tokens":9,"output_tokens":3,"total_tokens":12}
            }})
        ));
    }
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
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();
        parsed
    });
    let client = GenaiClient::from_profile_with_key(
        &ProviderProfile {
            id: "test".into(),
            name: "test".into(),
            protocol: Protocol::OpenAi,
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
    assert_eq!(worker.await.unwrap()["stream"], true);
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
