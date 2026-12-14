use super::*;
use polaris_plugin_sdk::llm::{StreamEvent, STREAM_SINK};
use std::sync::{Arc, Mutex};

fn params() -> Value {
    json!({"tools":[{"type":"function","name":"inspect"}]})
}
fn call() -> Value {
    json!({"id":"fc_tmp","call_id":"call_one","type":"function_call","name":"inspect",
        "arguments":r#"{"path":"file"}"#,"status":"completed"})
}
fn added() -> Value {
    let mut item = call();
    item["arguments"] = "".into();
    item["status"] = "in_progress".into();
    json!({"type":"response.output_item.added","item":item})
}
fn done(item: Value) -> Value {
    json!({"type":"response.output_item.done","item":item})
}
fn completed(items: Vec<Value>) -> Value {
    json!({"type":"response.completed","response":{"id":"r1","status":"completed","output":items}})
}
fn args(delta: &str) -> Value {
    json!({"type":"response.function_call_arguments.delta","item_id":"fc_tmp","delta":delta})
}
fn text(delta: &str) -> Value {
    json!({"type":"response.output_text.delta","delta":delta})
}

#[tokio::test]
async fn sse_dispatches_a_complete_item_once_and_replays_portable_ids() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    STREAM_SINK.scope(Arc::new(move |e| seen.lock().unwrap().push(e)), async {
        let params = params();
        let mut stream = ResponseStream::new(None, &params, &[], Default::default());
        let reasoning = json!({"type":"reasoning","id":"rs_tmp","encrypted_content":"opaque"});
        let message = json!({"type":"message","id":"msg_tmp","role":"assistant","content":[{"type":"output_text","text":"Checking."}]});
        for event in [
            json!({"type":"response.reasoning_summary_text.delta","delta":"private"}),
            done(reasoning.clone()), text("Checking."), done(message.clone()),
            added(), args(r#"{"path":"#), args(r#""file"}"#),
            json!({"type":"response.function_call_arguments.done","item_id":"fc_tmp","arguments":call()["arguments"]})
        ] {
            stream.line(&format!("data: {event}")).unwrap();
            stream.line("").unwrap();
        }
        assert!(matches!(
            &events.lock().unwrap()[..],
            [
                StreamEvent::Reasoning,
                StreamEvent::Text(s),
                StreamEvent::ToolStarted(n),
                StreamEvent::ToolDelta(d1),
                StreamEvent::ToolDelta(d2),
            ] if s == "Checking." && n == "inspect" && d1 == r#"{"path":"# && d2 == r#""file"}"#
        ));
        stream.event(&done(call())).unwrap();
        assert!(matches!(events.lock().unwrap().last(), Some(StreamEvent::ToolDone(c)) if c.call_id == "call_one"));
        stream.event(&done(call())).unwrap();
        stream.event(&completed(vec![reasoning,message,call()])).unwrap();
        assert_eq!(events.lock().unwrap().len(), 6);
        let output = stream.take_output();
        assert_eq!(output.len(), 3);
        assert!(output.iter().all(|item| item.get("id").is_none()));
        assert_eq!(output[0]["encrypted_content"],"opaque");
        assert_eq!(output[2]["call_id"],"call_one");
        let response = stream.finish().unwrap();
        assert_eq!(response.tool_calls.len(),1);
        assert_eq!(response.text,"Checking.");
    }).await;
}

#[test]
fn terminal_snapshot_without_deltas_or_done_can_be_tool_only_or_text() {
    let params = params();
    let mut stream = ResponseStream::new(None, &params, &[], Default::default());
    stream.event(&completed(vec![call()])).unwrap();
    let result = stream.finish().unwrap();
    assert_eq!(result.tool_calls[0].arguments, call()["arguments"]);
    assert!(result.text.is_empty());
    let mut stream = ResponseStream::default();
    stream.event(&completed(vec![
        json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"final"}]})
    ])).unwrap();
    assert_eq!(stream.finish().unwrap().text, "final");
}

#[test]
fn malformed_unregistered_and_truncated_calls_do_not_dispatch() {
    let params = params();
    for (key, value) in [
        ("arguments", "{}{}"),
        ("arguments", "[]"),
        ("arguments", "{"),
        ("status", "incomplete"),
        ("call_id", " "),
        ("name", "unknown"),
    ] {
        let mut item = call();
        item[key] = value.into();
        let mut stream = ResponseStream::new(None, &params, &[], Default::default());
        assert!(stream.event(&done(item)).is_err());
    }
    let prior = [call()];
    let mut stream = ResponseStream::new(None, &params, &prior, Default::default());
    assert!(stream.event(&done(call())).is_err());
    let mut stream = ResponseStream::new(None, &params, &[], Default::default());
    stream.event(&added()).unwrap();
    stream.event(&args("{}")).unwrap();
    assert!(stream.event(&done(call())).is_err());
    assert!(stream
        .disconnected(LlmError::transient(TransientKind::Timeout))
        .is_err());
    let mut stream = ResponseStream::new(None, &params, &[], Default::default());
    assert!(stream.event(&completed(vec![call(), call()])).is_err());
}

#[test]
fn explicit_error_changed_call_and_multiple_calls_after_dispatch_never_retry() {
    let params = params();
    let mut second = call();
    second["call_id"] = "call_two".into();
    let mut changed = call();
    changed["arguments"] = "{}".into();
    for event in [
        json!({"type":"error","error":{"code":"previous_response_not_found"}}),
        json!({"type":"response.failed","response":{"error":{"code":"server_error"}}}),
        json!({"type":"error","error":{"code":"context_length_exceeded"}}),
        json!({"type":"response.incomplete"}),
        done(second.clone()),
        completed(vec![call(), second]),
        completed(vec![changed]),
    ] {
        let mut stream = ResponseStream::new(None, &params, &[], Default::default());
        stream.event(&done(call())).unwrap();
        assert!(matches!(stream.event(&event), Err(LlmError::Provider(_))));
    }
    let mut stream = ResponseStream::new(None, &params, &[], Default::default());
    stream.event(&done(call())).unwrap();
    stream.line("data: malformed").unwrap();
    assert!(matches!(stream.line(""), Err(LlmError::Parse(_))));
}

#[test]
fn recover_only_the_one_complete_tool_on_repetition_or_disconnect() {
    let params = params();
    for kind in ["suffix", "text", "timeout", "eof"] {
        let mut stream = ResponseStream::new(None, &params, &[], Default::default());
        stream
            .event(&done(
                json!({"type":"reasoning","id":"tmp","encrypted_content":"opaque"}),
            ))
            .unwrap();
        stream.event(&text("partial")).unwrap();
        stream
            .event(&done(
                json!({"type":"message","role":"assistant","content":[]}),
            ))
            .unwrap();
        stream.event(&added()).unwrap();
        stream
            .event(&args(call()["arguments"].as_str().unwrap()))
            .unwrap();
        if kind == "suffix" {
            for _ in 0..4 {
                stream.event(&args(&".".repeat(64))).unwrap();
            }
        } else {
            stream.event(&done(call())).unwrap();
            match kind {
                "text" => stream.event(&text(&"again. ".repeat(200))).unwrap(),
                "timeout" => stream
                    .disconnected(LlmError::transient(TransientKind::Timeout))
                    .unwrap(),
                _ => stream
                    .disconnected(LlmError::transient(TransientKind::InterruptedStream))
                    .unwrap(),
            }
        }
        assert!(stream.salvaged());
        let output = stream.take_output();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0]["encrypted_content"], "opaque");
        assert_eq!(output[1]["arguments"], call()["arguments"]);
        assert_eq!(output[1]["call_id"], call()["call_id"]);
        let result = stream.finish().unwrap();
        assert!(result.text.is_empty());
        assert_eq!(result.tool_calls.len(), 1);
    }
}

#[test]
fn incomplete_or_ambiguous_arguments_and_plain_loops_are_never_salvaged() {
    let params = params();
    for prefix in ["{", "{}", "{}junk", r#"{"partial":1}{"second":2}"#] {
        let mut stream = ResponseStream::new(None, &params, &[], Default::default());
        if prefix != "{}" {
            stream.event(&added()).unwrap();
        }
        stream.event(&args(prefix)).unwrap();
        assert!(matches!(
            stream.event(&args(&" ".repeat(1200))),
            Err(LlmError::Repetition)
        ));
    }
    let mut stream = ResponseStream::new(None, &params, &[], Default::default());
    assert!(matches!(
        stream.event(&text(&"again".repeat(300))),
        Err(LlmError::Repetition)
    ));
}

#[test]
fn reasoning_has_a_separate_repetition_window_and_never_reaches_output() {
    for kind in [
        "response.reasoning_summary_text.delta",
        "response.reasoning_text.delta",
    ] {
        let mut stream = ResponseStream::default();
        stream.event(&text(&"a".repeat(600))).unwrap();
        stream
            .event(&json!({"type":kind,"delta":"a".repeat(600)}))
            .unwrap();
        assert!(matches!(
            stream.event(&json!({"type":kind,"delta":"a".repeat(600)})),
            Err(LlmError::Repetition)
        ));
        assert!(stream.take_output().is_empty());
    }
}

#[test]
fn a_delta_cannot_substitute_another_tool_or_item() {
    let params = params();
    for (field, value) in [
        ("call_id", json!("other")),
        ("name", json!("other")),
        ("item_id", json!("fc_2")),
        ("output_index", json!(2)),
    ] {
        let mut stream = ResponseStream::new(None, &params, &[], Default::default());
        let mut start = added();
        start["output_index"] = 1.into();
        stream.event(&start).unwrap();
        let mut delta = args("{}");
        delta[field] = value;
        assert!(matches!(stream.event(&delta), Err(LlmError::Provider(_))));
    }
}
