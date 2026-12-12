use super::*;
use crate::llm::{stream_event, CompactResponse, ReplayHistory};
use serde_json::json;
use std::collections::VecDeque;

enum Answer {
    Run(&'static str),
    Text(&'static str),
    Repeat,
}

struct Model {
    answers: Mutex<VecDeque<Answer>>,
    requests: Mutex<Vec<LlmRequest>>,
    marker: PathBuf,
}

impl Model {
    fn new(root: &Path, answers: Vec<Answer>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            requests: Default::default(),
            marker: root.join("marker"),
        })
    }
}

#[async_trait::async_trait]
impl LlmClient for Model {
    fn supports_native_tools(&self) -> bool {
        true
    }
    fn uses_remote_compaction(&self, _: &ModelId) -> bool {
        true
    }
    async fn compact(&self, request: LlmRequest) -> std::result::Result<CompactResponse, LlmError> {
        let input = request.replay.unwrap().input;
        assert!(!input.iter().any(|item| item["type"] == "function_call"));
        Ok(CompactResponse {
            output: vec![json!({"type":"compaction","encrypted_content":"compact"})],
            usage: Default::default(),
        })
    }
    async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        assert!(request.tools.iter().any(|tool| tool["name"] == "run"));
        assert!(!request.tools.iter().any(|tool| tool["name"] == "recall"));
        let mut input = request
            .replay
            .as_ref()
            .map(|r| r.input.clone())
            .unwrap_or_default();
        input.extend(request.response_input());
        let sent_len = input.len();
        let parameters = json!({"model":request.model.id,"tools":request.tools});
        self.requests.lock().unwrap().push(request);
        let answer = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .expect("unplanned generation");
        let mut response = LlmResponse {
            tool_calls: vec![],
            text: String::new(),
            replay: None,
            usage: TokenUsage {
                input_tokens: 91000,
                output_tokens: 5,
                ..Default::default()
            },
        };
        match answer {
            Answer::Repeat => return Err(LlmError::Repetition),
            Answer::Run(arguments) => {
                let call = FunctionCall {
                    call_id: "call_one".into(),
                    name: "run".into(),
                    arguments: arguments.into(),
                };
                stream_event(StreamEvent::ToolStarted(call.name.clone()));
                assert!(!self.marker.exists());
                stream_event(StreamEvent::ToolDone(call.clone()));
                if arguments.contains("intent") {
                    // A provider that waits for the effect before completing
                    // the response would deadlock a buffered implementation.
                    tokio::time::timeout(Duration::from_secs(5), async {
                        while !self.marker.exists() {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                    .await
                    .expect("operation did not start on item completion");
                }
                input.push(json!({"type":"function_call","name":call.name,"arguments":call.arguments,"call_id":call.call_id}));
                response.tool_calls.push(call);
            }
            Answer::Text(text) => {
                response.text = text.to_string();
                input.push(json!({"type":"message","role":"assistant","content":text}));
            }
        }
        response.replay = Some(ReplayHistory {
            input,
            sent_len,
            parameters,
            scope: "test".into(),
        });
        Ok(response)
    }
}

fn executor(model: Arc<dyn LlmClient>, root: &Path) -> Executor {
    Executor::new(
        model,
        "gpt-test".into(),
        root.to_path_buf(),
        "verify".into(),
        vec![],
    )
    .as_controller()
}

#[tokio::test]
async fn dispatch_before_completion_preserves_one_output_through_restart_compaction_and_repetition()
{
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        crate::Store::open(&dir.path().join("state.db"))
            .await
            .unwrap(),
    );
    let task = store
        .queue_task("verify".into(), dir.path().to_str().unwrap(), false)
        .await
        .unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let model = Model::new(
        dir.path(),
        vec![
            Answer::Run(r#"{"command":"echo once >> marker && echo proof","intent":"verify"}"#),
            Answer::Repeat,
            Answer::Text("all done"),
        ],
    );
    let make = || {
        let client = crate::llm::durable::scoped(model.clone(), store.clone(), task, agent);
        let mut ex = executor(client, dir.path())
            .with_agent(agent)
            .with_durable_context(store.clone(), task, agent);
        ex.model_limits = Some(polaris_core::ModelLimits {
            context: Some(100000),
            ..Default::default()
        });
        ex
    };
    let mut first = make();
    first.step().await.unwrap();
    assert_eq!(first.take_usage().total(), 91005);
    first.checkpoint(None::<&()>, None).await.unwrap();
    drop(first);
    let mut restored = make();
    assert!(restored.restore_context().await.unwrap());
    restored.step().await.unwrap();
    assert_eq!(std::fs::read_to_string(&model.marker).unwrap(), "once\n");
    assert_eq!(restored.terminal_summary().as_deref(), Some("all done"));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        let prefix = &request.replay.as_ref().unwrap().input;
        assert_eq!(prefix[0]["type"], "compaction");
        assert_eq!(prefix.last().unwrap()["call_id"], "call_one");
        assert_eq!(request.context_items.len(), 1);
        assert_eq!(request.context_items[0]["type"], "function_call_output");
        assert_eq!(request.context_items[0]["call_id"], "call_one");
        assert!(request.context_items[0]["output"]
            .as_str()
            .unwrap()
            .contains("proof"));
        assert!(!request.messages.iter().any(|m| m.content.contains("proof")));
    }
}

#[tokio::test]
async fn malformed_call_gets_an_error_and_text_never_executes() {
    let dir = tempfile::tempdir().unwrap();
    let example = r#"{"step":"run","command":"touch marker","intent":"example"}"#;
    let model = Model::new(
        dir.path(),
        vec![
            Answer::Run(r#"{"command":"touch marker"}"#),
            Answer::Text(example),
        ],
    );
    let mut ex = executor(model.clone(), dir.path());
    ex.step().await.unwrap();
    assert_eq!(ex.terminal_summary().as_deref(), Some(example));
    assert!(!model.marker.exists());
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests[1].context_items[0]["call_id"], "call_one");
    assert!(requests[1].context_items[0]["output"]
        .as_str()
        .unwrap()
        .contains("Rejected"));
}

#[tokio::test]
async fn runaway_without_action_has_a_finite_repair_budget() {
    let dir = tempfile::tempdir().unwrap();
    let model = Model::new(
        dir.path(),
        vec![Answer::Repeat, Answer::Repeat, Answer::Repeat],
    );
    let mut ex = executor(model.clone(), dir.path());
    assert!(matches!(
        ex.step().await,
        Err(ExecutorError::Llm(LlmError::Repetition))
    ));
    assert!(ex.history.is_empty());
    assert_eq!(model.requests.lock().unwrap().len(), 3);
}

#[test]
fn preview_keeps_partial_and_complete_credentials_out_of_every_snapshot() {
    let secrets = vec!["test-with-overlap-test".to_string()];
    let secret = &secrets[0];
    for end in 1..secret.len() {
        assert_eq!(
            preview_text(&format!("结果 {}", &secret[..end]), Some(&secrets)),
            "结果 "
        );
    }
    assert_eq!(
        preview_text(&format!("结果 {secret}"), Some(&secrets)),
        "结果 [REDACTED]"
    );
    let bounded = preview_text(&"语言".repeat(10000), Some(&secrets));
    assert!(bounded.len() <= 16384 && bounded.ends_with("语言"));
}
