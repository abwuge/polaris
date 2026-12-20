use super::*;
use crate::llm::{FunctionCall, LlmResponse, ReplayHistory};
use serde_json::json;

#[tokio::test]
async fn empty_turn_repairs_share_the_format_limit_and_meter_only_known_usage() {
    let work = tempfile::tempdir().unwrap();
    let model = Scripted::new(vec![
        Err(LlmError::Incomplete { usage: None }),
        response("bad json", 30),
        Err(LlmError::Incomplete {
            usage: Some(TokenUsage {
                input_tokens: 40,
                output_tokens: 2,
                ..Default::default()
            }),
        }),
    ]);
    let mut executor = Executor::new(
        model.clone(),
        "text".into(),
        work.path().into(),
        "inspect".into(),
        vec![],
    );
    assert!(matches!(
        executor.step().await,
        Err(ExecutorError::Llm(LlmError::Incomplete { .. }))
    ));
    assert_eq!(executor.take_usage().total(), 33 + 42);
    assert!(executor.terminal_summary().is_none());
    assert_eq!(model.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_refusal_is_billed_even_when_it_has_no_text_and_is_never_repaired() {
    let work = tempfile::tempdir().unwrap();
    let model = Scripted::new(vec![Err(LlmError::Refused {
        usage: Some(TokenUsage {
            input_tokens: 14,
            output_tokens: 6,
            ..Default::default()
        }),
    })]);
    let mut executor = Executor::new(
        model.clone(),
        "text".into(),
        work.path().into(),
        "inspect".into(),
        vec![],
    );
    assert!(matches!(
        executor.step().await,
        Err(ExecutorError::Llm(LlmError::Refused { .. }))
    ));
    assert_eq!(executor.take_usage().total(), 20);
    assert!(executor.terminal_summary().is_none());
    assert_eq!(model.requests.lock().unwrap().len(), 1);
}

#[derive(Default)]
struct Native {
    requests: Mutex<Vec<LlmRequest>>,
}

#[async_trait::async_trait]
impl LlmClient for Native {
    fn supports_native_tools(&self) -> bool {
        true
    }

    async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(request.clone());
        let mut input = request
            .replay
            .as_ref()
            .map(|r| r.input.clone())
            .unwrap_or_default();
        input.extend(request.response_input());
        let sent_len = input.len();
        let read = |id: &str| FunctionCall {
            call_id: id.to_owned(),
            name: "read".into(),
            arguments: json!({"file":"doc","intent":"inspect"}).to_string(),
        };
        let mut reply = response("", 10)?;
        match requests.len() {
            1 => reply.tool_calls = vec![read("accepted")],
            2 => {
                return Err(LlmError::Incomplete {
                    usage: Some(reply.usage),
                })
            }
            3 => reply.tool_calls = vec![read("rejected-a"), read("rejected-b")],
            4 => reply.text = "Read complete".into(),
            _ => panic!("unexpected inference"),
        }
        for call in &reply.tool_calls {
            input.push(json!({"type":"function_call","name":call.name,
                "call_id":call.call_id, "arguments":call.arguments,"status":"completed"}));
        }
        reply.replay = Some(ReplayHistory {
            scope: "fixture".into(),
            parameters: json!({"model":request.model.id}),
            input,
            sent_len,
        });
        Ok(reply)
    }
}

#[tokio::test]
async fn empty_turn_and_multiple_calls_preserve_only_the_accepted_receipt() {
    for durable in [false, true] {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::Store::open(db.path().join("test.db")).await.unwrap());
        let task = store
            .queue_task("inspect".into(), work.path().to_str().unwrap(), false)
            .await
            .unwrap();
        let agent = store.agents(task).await.unwrap()[0].id;
        std::fs::write(work.path().join("doc"), "read-once").unwrap();
        let model = Arc::new(Native::default());
        let client: Arc<dyn LlmClient> = if durable {
            crate::llm::durable::scoped(model.clone(), store.clone(), task, agent)
        } else {
            model.clone()
        };
        let mut executor = Executor::new(
            client,
            "native".into(),
            work.path().into(),
            "inspect".into(),
            vec![],
        )
        .with_agent(agent)
        .with_durable_context(store, task, agent);
        assert!(matches!(
            executor.step().await.unwrap().kind,
            EventKind::ToolCall(_)
        ));
        assert!(matches!(
            executor.step().await.unwrap().kind,
            EventKind::ExecutorExited { .. }
        ));
        assert_eq!(executor.take_usage().total(), 4 * 13);
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        for request in &requests[1..] {
            let sent = request.response_input();
            let outputs: Vec<_> = sent
                .iter()
                .filter(|i| i["type"] == "function_call_output")
                .collect();
            assert_eq!(outputs.len(), 1);
            assert_eq!(outputs[0]["call_id"], "accepted");
            assert!(outputs[0]["output"].as_str().unwrap().contains("read-once"));
            if durable {
                let history = &request.replay.as_ref().unwrap().input;
                assert_eq!(
                    history
                        .iter()
                        .filter(|i| i["type"] == "function_call")
                        .count(),
                    1
                );
                assert!(history.iter().any(|i| i["call_id"] == "accepted"));
            }
        }
    }
}
