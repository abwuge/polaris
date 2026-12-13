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
            // cmd includes spaces around redirection in the echoed text.
            Answer::Run(r#"{"command":"echo proof && echo once>>marker","intent":"verify"}"#),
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
    let marker = std::fs::read_to_string(&model.marker).unwrap();
    assert_eq!(marker.lines().collect::<Vec<_>>(), ["once"]);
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
    let example = r#"{"step":"run","command":"echo unexpected>marker","intent":"example"}"#;
    let model = Model::new(
        dir.path(),
        vec![
            Answer::Run(r#"{"command":"echo unexpected>marker"}"#),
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

#[test]
fn partial_json_extractor_and_tool_preview_expose_streaming_fields() {
    let raw = r#"{"file":"web/src/App.svelte","intent":"更新状态","old":"old\nline","new":"new\nli"#;
    assert_eq!(
        extract_partial_json_string(raw, "file").as_deref(),
        Some("web/src/App.svelte")
    );
    assert_eq!(
        extract_partial_json_string(raw, "new").as_deref(),
        Some("new\nli")
    );
    let (status, text, detail) = render_tool_preview("replace", raw, false);
    assert!(status.contains("正在准备修改文件 App.svelte"));
    assert!(status.contains("更新状态"));
    assert!(text.is_none());
    let detail = detail.expect("replace preview detail");
    assert!(detail.contains("-old\n-line"));
    assert!(detail.contains("+new\n+li"));

    let (run_status, run_text, run_detail) = render_tool_preview(
        "run",
        r#"{"command":"cargo test --lib","intent":"验证单测"}"#,
        false,
    );
    assert!(run_status.contains("正在准备运行命令"));
    assert!(run_text.is_none());
    assert_eq!(run_detail.as_deref(), Some("$ cargo test --lib"));

    let (done_status, done_text, done_detail) = render_tool_preview(
        "done",
        r###"{"summary":"## 修复完成\n- 支持 **Markdown** 流式渲染"###,
        false,
    );
    assert!(done_status.contains("正在准备整理结果"));
    assert_eq!(
        done_text.as_deref(),
        Some("## 修复完成\n- 支持 **Markdown** 流式渲染")
    );
    assert!(done_detail.is_none());
}

#[tokio::test]
async fn streaming_preserves_assistant_commentary_and_emits_live_tool_details() {
    struct CommentaryModel;
    #[async_trait::async_trait]
    impl LlmClient for CommentaryModel {
        fn supports_native_tools(&self) -> bool {
            true
        }
        async fn complete(&self, _request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            let args = r#"{"command":"echo live-line","intent":"验证实时输出"}"#;
            let call = FunctionCall {
                call_id: "call_live".into(),
                name: "run".into(),
                arguments: args.into(),
            };
            stream_event(StreamEvent::Text("我会先运行测试确认结果。".into()));
            stream_event(StreamEvent::ToolStarted("run".into()));
            stream_event(StreamEvent::ToolDelta(args[..28].into()));
            stream_event(StreamEvent::ToolDelta(args[28..].into()));
            stream_event(StreamEvent::ToolDone(call.clone()));
            Ok(LlmResponse {
                tool_calls: vec![call],
                text: "我会先运行测试确认结果。".into(),
                usage: TokenUsage {
                    input_tokens: 20,
                    output_tokens: 10,
                    ..Default::default()
                },
                replay: None,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        crate::Store::open(&dir.path().join("commentary.db"))
            .await
            .unwrap(),
    );
    let task = store
        .queue_task("verify commentary".into(), dir.path().to_str().unwrap(), false)
        .await
        .unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let mut updates = store.subscribe_updates();

    let mut ex = executor(Arc::new(CommentaryModel), dir.path())
        .with_agent(agent)
        .with_durable_context(store.clone(), task, agent);
    let (plan, _) = ex.decide_step(None).await.unwrap();
    assert_eq!(
        plan.assistant_text.as_deref(),
        Some("我会先运行测试确认结果。")
    );
    ex.execute_step(plan.steps.into_iter().next().unwrap(), None)
        .await
        .unwrap();

    let mut saw_tool_prep_detail = false;
    let mut saw_live_stdout = false;
    while let Ok(update) = updates.try_recv() {
        if let crate::store::TaskUpdate::Generation { status, detail, .. } = update {
            if status.contains("正在处理运行命令")
                && detail.as_deref().is_some_and(|d| d.contains("$ echo live-line"))
            {
                saw_tool_prep_detail = true;
            }
            if status.contains("正在运行")
                && detail.as_deref().is_some_and(|d| d.lines().any(|line| line == "live-line"))
            {
                saw_live_stdout = true;
            }
        }
    }
    assert!(saw_tool_prep_detail, "expected streaming tool call detail preview");
    assert!(saw_live_stdout, "expected live stdout detail during command execution");
}
