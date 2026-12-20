use super::{mock_stream, request, LlmClient, LlmError, ModelId, TransientKind};
use serde_json::{json, Value};

async fn error(protocol: &str, body: &str) -> LlmError {
    let (client, worker) = mock_stream(protocol, "200 OK", body).await;
    let mut input = request();
    if protocol == "gemini" {
        input.model = ModelId::new("gemini-3-test-high");
    }
    let error = client.complete(input).await.unwrap_err();
    worker.await.unwrap();
    error
}

fn assert_usage(error: LlmError, cached: Option<u32>) {
    let LlmError::Incomplete { usage: Some(usage) } = error else {
        panic!("expected measured incomplete generation, got {error:?}");
    };
    assert_eq!((usage.input_tokens, usage.output_tokens), (9, 3));
    assert_eq!(usage.cached_input_tokens, cached);
}

fn chat(delta: Value, reason: &str, usage: Value) -> String {
    let event = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}],"usage":usage});
    format!("data: {event}\n\ndata: [DONE]\n\n")
}

#[tokio::test]
async fn chat_whitespace_and_truncation_keep_metered_usage() {
    let usage = json!({"prompt_tokens":9,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":4}});
    for protocol in ["openai_cc", "xai", "deepseek"] {
        for (content, reason) in [(" \t", "stop"), ("{}", "length"), ("", "length")] {
            let body = chat(json!({"content":content}), reason, usage.clone());
            assert_usage(error(protocol, &body).await, Some(4));
        }
    }
}

#[tokio::test]
async fn chat_truncation_keeps_usage_arriving_after_the_last_choice() {
    let usage = json!({"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":3}});
    let choice = json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}]});
    let body = format!("data: {choice}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
    assert_usage(error("openai_cc", &body).await, None);
}

#[tokio::test]
async fn native_stop_reasons_preserve_counts_across_frames() {
    for reason in ["end_turn", "max_tokens"] {
        let start = json!({"message":{"usage":{"input_tokens":5,"cache_read_input_tokens":4}}});
        let delta = json!({"delta":{"stop_reason":reason},"usage":{"output_tokens":3}});
        let body = format!("event: message_start\ndata: {start}\n\nevent: message_delta\ndata: {delta}\n\nevent: message_stop\ndata: {{}}\n\n");
        assert_usage(error("anthropic", &body).await, Some(4));
    }
    for reason in ["STOP", "MAX_TOKENS"] {
        let event = json!({
            "candidates":[{"content":{"role":"model","parts":[{"text":""}]},"finishReason":reason}],
            "usageMetadata":{"promptTokenCount":9,"cachedContentTokenCount":4,"candidatesTokenCount":3,"totalTokenCount":12}
        });
        assert_usage(
            error("gemini", &format!("data: {event}\n\n")).await,
            Some(4),
        );
    }
}

#[tokio::test]
async fn ollama_thinking_only_and_truncated_keep_metered_usage() {
    for (content, reason) in [("", "stop"), (" \n", "stop"), ("{}", "length")] {
        let start = json!({"message":{"thinking":"internal","content":content},"done":false});
        let end = json!({"done":true,"done_reason":reason,"prompt_eval_count":9,"eval_count":3});
        assert_usage(error("ollama", &format!("{start}\n{end}")).await, None);
    }
}

#[tokio::test]
async fn missing_counts_are_not_a_zero_cost_generation() {
    for usage in [Value::Null, json!({}), json!({"prompt_tokens":9})] {
        let body = chat(json!({"content":""}), "length", usage);
        assert!(matches!(
            error("openai_cc", &body).await,
            LlmError::Incomplete { usage: None }
        ));
    }
    for body in [
        r#"{"done":true}"#,
        r#"{"done":true,"done_reason":"length","eval_count":3}"#,
    ] {
        assert!(matches!(
            error("ollama", body).await,
            LlmError::Incomplete { usage: None }
        ));
    }
}

#[tokio::test]
async fn refusals_tools_and_bad_frames_are_not_empty_generations() {
    let refusal = json!({"delta":{"stop_reason":"refusal"}});
    let anthropic =
        format!("event: message_delta\ndata: {refusal}\n\nevent: message_stop\ndata: {{}}\n\n");
    assert!(matches!(
        error("anthropic", &anthropic).await,
        LlmError::Refused { .. }
    ));
    let safety = json!({"candidates":[{"content":{"parts":[]},"finishReason":"SAFETY"}]});
    let gemini = format!("data: {safety}\n\n");
    assert!(matches!(
        error("gemini", &gemini).await,
        LlmError::Refused { .. }
    ));
    let measured = json!({"prompt_tokens":9,"completion_tokens":3});
    let filtered = chat(json!({}), "content_filter", measured);
    for (protocol, body) in [
        ("openai_cc", filtered.as_str()),
        (
            "ollama",
            r#"{"done":true,"done_reason":"content_filter","prompt_eval_count":9,"eval_count":3}"#,
        ),
        (
            "ollama",
            r#"{"done":true,"message":{"refusal":"blocked"},"prompt_eval_count":9,"eval_count":3}"#,
        ),
    ] {
        let err = error(protocol, body).await;
        assert!(matches!(err, LlmError::Refused { .. }), "{err:?}");
        assert_eq!(err.reported_usage().unwrap().total(), 12);
    }
    for body in [
        chat(json!({}), "tool_calls", Value::Null),
        chat(
            json!({"tool_calls":[{"index":0,"id":"t","function":{"name":"read","arguments":"{}"}}]}),
            "length",
            Value::Null,
        ),
        chat(json!({}), "unknown", Value::Null),
        "data: {bad}\n\ndata: [DONE]\n\n".into(),
    ] {
        assert!(matches!(
            error("openai_cc", &body).await,
            LlmError::Parse(_) | LlmError::Provider(_)
        ));
    }
    for body in [
        r#"{"done":true,"message":{"tool_calls":[{}]}}"#,
        r#"{"done":true,"message":{"content":123}}"#,
        r#"{"done":true,"done_reason":42}"#,
        r#"{"done":true,"error":"failed"}"#,
        r#"{bad}"#,
    ] {
        assert!(matches!(
            error("ollama", body).await,
            LlmError::Parse(_) | LlmError::Provider(_)
        ));
    }
}

#[tokio::test]
async fn dispatch_errors_stay_distinct_from_incomplete_generation() {
    for protocol in ["openai_cc", "ollama"] {
        for status in ["401 Unauthorized", "429 Too Many Requests"] {
            let (client, worker) =
                mock_stream(protocol, status, r#"{"error":"test-secret"}"#).await;
            let error = client.complete(request()).await.unwrap_err();
            worker.await.unwrap();
            assert!(!error.to_string().contains("test-secret"));
            if status.starts_with("401") {
                assert!(matches!(error, LlmError::Provider(_)));
            } else {
                assert!(matches!(
                    error,
                    LlmError::Transient {
                        kind: TransientKind::Http(429),
                        ..
                    }
                ));
            }
        }
    }
}

#[tokio::test]
async fn chat_no_visible_chunks_cannot_disambiguate_refusals() {
    for protocol in ["openai_cc", "xai", "deepseek"] {
        for delta in [json!({"refusal":"blocked"}), json!({"content":""})] {
            let body = chat(
                delta,
                "stop",
                json!({"prompt_tokens":9,"completion_tokens":3}),
            );
            assert!(matches!(error(protocol, &body).await, LlmError::Parse(_)));
        }
    }
}

#[tokio::test]
async fn chat_without_done_is_a_transport_interruption() {
    let body = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\n";
    assert!(matches!(
        error("openai_cc", body).await,
        LlmError::Transient {
            kind: TransientKind::InterruptedStream,
            ..
        }
    ));
}
