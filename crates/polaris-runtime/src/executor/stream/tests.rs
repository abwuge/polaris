use super::*;
use crate::llm::{stream_event, CompactResponse, ReplayHistory};
use serde_json::json;
use std::collections::VecDeque;

enum Answer {
    Run(&'static str),
    InterruptedRun(&'static str),
    Tool(&'static str, &'static str),
    StreamedTool(&'static str, &'static str),
    Text(&'static str),
    Repeat,
}

struct Model {
    answers: Mutex<VecDeque<Answer>>,
    requests: Mutex<Vec<LlmRequest>>,
    marker: PathBuf,
    provider_done: tokio::sync::Notify,
}

impl Model {
    fn new(root: &Path, answers: Vec<Answer>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            requests: Default::default(),
            marker: root.join("marker"),
            provider_done: Default::default(),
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
        let streamed = matches!(answer, Answer::StreamedTool(..));
        let interrupt = matches!(answer, Answer::InterruptedRun(..));
        match answer {
            Answer::Repeat => return Err(LlmError::Repetition),
            Answer::Run(arguments) | Answer::InterruptedRun(arguments) => {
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
                self.provider_done.notify_one();
                if interrupt {
                    return Err(LlmError::ToolStreamInterrupted { usage: Some(response.usage) });
                }
                input.push(json!({"type":"function_call","name":call.name,"arguments":call.arguments,"call_id":call.call_id}));
                response.tool_calls.push(call);
            }
            Answer::Tool(name, arguments) | Answer::StreamedTool(name, arguments) => {
                let call = FunctionCall { call_id: "saved-call".into(), name: name.into(), arguments: arguments.into() };
                if streamed {
                    stream_event(StreamEvent::ToolDone(call.clone()));
                }
                input.push(json!({"type":"function_call","name":name,"arguments":arguments,"call_id":call.call_id}));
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
    .with_role(polaris_core::AgentRole::Assistant)
}

#[tokio::test]
async fn native_receipt_keeps_the_original_command_once_through_restart_and_compaction() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(
        crate::Store::open(db.path().join("executor.db"))
            .await
            .unwrap(),
    );
    let task = store
        .queue_task("verify".into(), work.path().to_str().unwrap(), false)
        .await
        .unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let args = r#"{"command":"echo result && echo original-script>>marker","required":true,"intent":"check"}"#;
    let model = Model::new(
        work.path(),
        vec![Answer::Tool("run", args), Answer::Text("done")],
    );
    let make = || {
        let client = crate::llm::durable::scoped(model.clone(), store.clone(), task, agent);
        executor(client, work.path())
            .with_agent(agent)
            .with_durable_context(store.clone(), task, agent)
            .with_context(polaris_core::ContextSettings {
                enabled: true,
                trigger_bytes: Some(1),
                keep_recent_steps: 1,
            })
    };
    let mut first = make();
    first.step().await.unwrap();
    let check = first.take_check_result().unwrap();
    assert!(check.command.contains("original-script"));
    assert_eq!(check.exit_code, 0);
    first.checkpoint(None::<&()>, None).await.unwrap();
    drop(first);

    let mut restored = make();
    assert!(restored.restore_context().await.unwrap());
    assert!(restored
        .latest_evidence()
        .unwrap()
        .0
        .contains("original-script"));
    restored.step().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&model.marker).unwrap().trim(),
        "original-script"
    );
    let requests = model.requests.lock().unwrap();
    let request = &requests[1];
    let prefix = &request.replay.as_ref().unwrap().input;
    assert_eq!(prefix[0]["type"], "compaction");
    assert_eq!(prefix.last().unwrap()["arguments"], args);
    assert_eq!(request.context_items.len(), 1);
    let output = &request.context_items[0];
    assert_eq!(output["call_id"], "saved-call");
    let receipt = output["output"].as_str().unwrap();
    assert!(receipt.contains("exit=0 stdout=result"));
    assert!(receipt.contains(r#""required":true"#));
    let wire = serde_json::to_string(request).unwrap();
    assert_eq!(wire.matches("original-script").count(), 1);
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

// Crash after the provider turn is durable but before the scheduler settles
// its audience. Restart as the main assignment, not a waiting parent.
async fn resume_waiting(answer: Answer, trigger: WaitingRequest) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("resume.db")).await.unwrap());
    let task = store.queue_task("verify".into(), dir.path().to_str().unwrap(), false).await.unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let has_call = matches!(answer, Answer::Tool(..));
    let model = Model::new(dir.path(), vec![answer, Answer::Text("fresh assignment result")]);
    let make = || {
        let client = crate::llm::durable::scoped(model.clone(), store.clone(), task, agent);
        executor(client, dir.path()).with_agent(agent).with_durable_context(store.clone(), task, agent)
    };
    let mut original = make();
    original.begin_waiting_request(json!({"type":"waiting_fixture"}), None);
    original.decide_during_delegation(trigger).await.unwrap();
    drop(original);
    let mut restored = make();
    assert!(restored.restore_context().await.unwrap());
    restored.append_context("Reconcile the original task after an interruption.".into());
    restored.step().await.unwrap();
    assert!(!model.marker.exists(), "a stale tool call must not run on restart");
    assert_eq!(restored.terminal_summary().as_deref(), Some("fresh assignment result"));
    drop(restored);
    // The information closing the old turn was already in the committed
    // input of the new decision. Losing its local acknowledgement again
    // must not append the neutral output or fetch another model response.
    let mut second = make();
    assert!(second.restore_context().await.unwrap());
    second.step().await.unwrap();
    assert_eq!(second.terminal_summary().as_deref(), Some("fresh assignment result"));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "one new decision, not a replay of the supervisor");
    let retained = &requests[1].replay.as_ref().unwrap().input;
    assert!(retained.starts_with(&requests[0].response_input()));
    assert!(requests[1].messages.iter().any(|m| m.content.contains("Reconcile the original")));
    assert_eq!(requests[1].context_items.len(), usize::from(has_call));
    if has_call {
        assert_eq!(requests[1].context_items[0]["call_id"], "saved-call");
        assert_eq!(requests[1].context_items[0]["type"], "function_call_output");
        assert!(requests[1].context_items[0]["output"].as_str().unwrap().contains("interrupted"));
    }
}

#[tokio::test]
async fn interrupted_unsent_waiting_input_preserves_the_previous_tool_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("resume.db")).await.unwrap());
    let task = store.queue_task("verify".into(), dir.path().to_str().unwrap(), false).await.unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    std::fs::write(dir.path().join("observation"), "receipt_marker").unwrap();
    let model = Model::new(dir.path(), vec![
        Answer::Tool("read", r#"{"file":"observation","intent":"read result"}"#),
        Answer::Text("fresh"),
    ]);
    let make = || {
        let client = crate::llm::durable::scoped(model.clone(), store.clone(), task, agent);
        executor(client, dir.path()).with_agent(agent).with_durable_context(store.clone(), task, agent)
    };
    let mut original = make();
    original.step().await.unwrap();
    original.begin_waiting_request(json!({"type":"waiting_fixture"}), None);
    let batch = original.freeze_input(Some(WaitingRequest::Supervision)).await.unwrap();
    original.checkpoint(None::<&()>, None).await.unwrap();
    drop(original);
    let mut restored = make();
    assert!(restored.restore_context().await.unwrap());
    restored.step().await.unwrap();
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let second = &requests[1];
    assert_eq!(second.context_items, [batch.output.unwrap()]);
    assert!(second.context_items[0]["output"].as_str().unwrap().contains("receipt_marker"));
    assert_eq!(second.messages.iter().filter(|m| m.content.contains("waiting_fixture")).count(), 1);
    assert!(second.messages.iter().any(|m| m.content.contains("interrupted")));
}

#[tokio::test]
async fn early_dispatch_recovers_only_call_ids_committed_in_the_provider_window() {
    // Simulate stopping after the operation checkpoint but before recording
    // its result. The provider can settle on either side of that interruption.
    for committed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("source"), "known receipt").unwrap();
        let store = Arc::new(crate::Store::open(db.path().join("resume.db")).await.unwrap());
        let task = store.queue_task("verify".into(), dir.path().to_str().unwrap(), false).await.unwrap();
        let agent = store.agents(task).await.unwrap()[0].id;
        let args = r#"{"command":"echo once>>marker","intent":"record one dispatch"}"#;
        let model = Model::new(dir.path(), vec![
            Answer::Tool("read",r#"{"file":"source","intent":"check source"}"#),
            if committed { Answer::Run(args) } else { Answer::InterruptedRun(args) },
            Answer::Text("verified"),
        ]);
        let make = || {
            let client = crate::llm::durable::scoped(model.clone(),store.clone(),task,agent);
            executor(client, dir.path()).with_agent(agent).with_durable_context(store.clone(),task,agent)
        };
        let mut first = make();
        first.step().await.unwrap();
        first.checkpoint(None::<&()>,None).await.unwrap();
        assert_eq!(first.take_usage().total(),91_005);
        let (mut plan, _) = first.decide_step(None).await.unwrap();
        assert!(first.streaming());
        first.checkpoint(None::<&()>,None).await.unwrap();
        let result = first.execute_step(plan.steps.remove(0),None).await;
        assert_eq!(result.is_ok(),committed);
        let usage = first.take_usage();
        drop(first);
        let mut resumed = make();
        assert!(resumed.restore_context().await.unwrap());
        resumed.append_context("Verify the interrupted operation before continuing.".into());
        resumed.step().await.unwrap();
        assert_eq!(std::fs::read_to_string(&model.marker).unwrap().lines().count(),1);
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(),3);
        let last = &requests[2];
        let mut items = last.replay.as_ref().unwrap().input.clone();
        items.extend(last.response_input());
        let ids = |kind: &str| items.iter().filter(|i|i["type"]==kind)
            .map(|i|i["call_id"].as_str().unwrap()).collect::<Vec<_>>();
        let calls = ids("function_call");
        assert_eq!(ids("function_call_output"),calls);
        assert_eq!(calls.contains(&"call_one"),committed);
        assert!(items.iter().any(|item|item["output"].as_str().is_some_and(|s|s.contains("known receipt"))));
        assert_eq!(usage.total(),91_005);
    }
}

#[tokio::test]
async fn early_dispatch_keeps_settled_usage_if_the_running_command_is_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let args = if cfg!(windows) {
        r#"{"command":"echo once>>marker & ping -n 11 127.0.0.1 >nul","intent":"wait"}"#
    } else {
        r#"{"command":"echo once>>marker; sleep 10","intent":"wait"}"#
    };
    let model = Model::new(dir.path(),vec![Answer::Run(args)]);
    let mut ex = executor(model.clone(),dir.path());
    tokio::select! {
        _ = ex.step() => panic!("the command should still be running"),
        ready = tokio::time::timeout(Duration::from_secs(6), model.provider_done.notified()) => ready.unwrap(),
    }
    assert_eq!(ex.take_usage().total(),91_005);
    assert_eq!(ex.take_usage().total(),0);
    assert_eq!(model.requests.lock().unwrap().len(),1);
}

#[tokio::test]
async fn interrupted_main_tool_keeps_its_dispatch_and_receipt() {
    interrupted_tool(Answer::Tool).await;
}

#[tokio::test]
async fn completed_stream_is_durable_before_tool_dispatch() {
    // ToolDone and the final response arrive in one poll. Pausing the
    // latter can park the SQLite writer ahead of the action checkpoint.
    interrupted_tool(Answer::StreamedTool).await;
}

async fn interrupted_tool(answer: fn(&'static str, &'static str) -> Answer) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("resume.db")).await.unwrap());
    let task = store.queue_task("verify".into(), dir.path().to_str().unwrap(), false).await.unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let model = Model::new(dir.path(), vec![
        answer("run", r#"{"command":"echo once>>marker","intent":"record one dispatch"}"#),
        Answer::Text("recorded"),
    ]);
    let make = || {
        let client = crate::llm::durable::scoped(model.clone(), store.clone(), task, agent);
        executor(client, dir.path()).with_agent(agent).with_durable_context(store.clone(), task, agent)
    };
    let mut original = make();
    original.decide_step(None).await.unwrap();
    assert!(!original.streaming());
    assert_eq!(original.take_usage().total(), 91_005);
    drop(original);
    assert!(!model.marker.exists());
    let mut restored = make();
    assert!(restored.restore_context().await.unwrap());
    restored.step().await.unwrap();
    restored.checkpoint(None::<&()>, None).await.unwrap();
    drop(restored);
    let mut second = make();
    assert!(second.restore_context().await.unwrap());
    second.step().await.unwrap();
    assert_eq!(std::fs::read_to_string(&model.marker).unwrap().lines().count(), 1);
    assert_eq!(second.terminal_summary().as_deref(), Some("recorded"));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let output = &requests[1].context_items[0];
    assert_eq!(output["call_id"], "saved-call");
    assert!(!output["output"].as_str().unwrap().contains("interrupted"));
}

#[tokio::test]
async fn interrupted_supervision_text_cannot_become_a_work_result() {
    resume_waiting(Answer::Text("watchdog draft"), WaitingRequest::Supervision).await;
}

#[tokio::test]
async fn interrupted_supervision_submission_cannot_become_a_work_result() {
    resume_waiting(Answer::Tool("done", r#"{"summary":"watchdog draft"}"#), WaitingRequest::Supervision).await;
}

#[tokio::test]
async fn interrupted_waiting_tool_is_not_dispatched_as_new_work() {
    resume_waiting(Answer::Tool("run", r#"{"command":"echo stale>marker","intent":"exercise stale call"}"#),
        WaitingRequest::Supervision).await;
}

#[tokio::test]
async fn interrupted_addressed_answer_cannot_become_a_work_result() {
    resume_waiting(Answer::Text("addressed answer"), WaitingRequest::Addressed).await;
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
fn preview_preserves_text_and_respects_utf8_byte_limit() {
    let secrets = vec!["test-with-overlap-test".to_string()];
    let secret = &secrets[0];
    assert_eq!(
        preview_text(&format!("结果 {secret}"), Some(&secrets), 16_384),
        format!("结果 {secret}")
    );
    let bounded = preview_text(&"语言".repeat(10000), Some(&secrets), 16_384);
    assert!(bounded.len() <= 16384 && bounded.ends_with("语言"));
}

#[test]
fn partial_json_extractor_and_tool_preview_expose_streaming_fields() {
    let raw = r#"{"file":"web/src/App.svelte","intent":"更新状态","old":"old\nline","new":"new\nli"#;
    let tuning = RuntimeTuning::default();
    let fields = preview_fields(raw);
    assert_eq!(fields["file"], "web/src/App.svelte");
    assert_eq!(fields["new"], "new\nli");
    let (status, text, detail) = render_tool_preview("replace", raw, false, &tuning, true);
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
        &tuning,
        true,
    );
    assert!(run_status.contains("正在准备运行命令"));
    assert!(run_text.is_none());
    assert_eq!(run_detail.as_deref(), Some("$ cargo test --lib"));

    let (done_status, done_text, done_detail) = render_tool_preview(
        "done",
        r###"{"summary":"## 修复完成\n- 支持 **Markdown** 流式渲染"###,
        false,
        &tuning,
        true,
    );
    assert!(done_status.contains("正在准备整理结果"));
    assert_eq!(
        done_text.as_deref(),
        Some("## 修复完成\n- 支持 **Markdown** 流式渲染")
    );
    assert!(done_detail.is_none());
}

#[tokio::test]
async fn supervision_hides_text_and_tool_previews_but_not_the_next_addressed_reply() {
    struct Supervisor;
    #[async_trait::async_trait]
    impl LlmClient for Supervisor {
        fn supports_native_tools(&self) -> bool { true }
        async fn complete(&self, _: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            let call = FunctionCall {
                call_id: "notice".into(), name: "handoff".into(),
                arguments: json!({"reply":"summary_marker","handoffs":[]}).to_string(),
            };
            stream_event(StreamEvent::Text("commentary_marker".into()));
            stream_event(StreamEvent::ToolStarted(call.name.clone()));
            stream_event(StreamEvent::ToolDelta(call.arguments.clone()));
            stream_event(StreamEvent::ToolDone(call.clone()));
            Ok(LlmResponse { tool_calls: vec![call], text: "commentary_marker".into(),
                usage: TokenUsage::default(), replay: None })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("preview.db")).await.unwrap());
    let task = store.queue_task("test".into(), dir.path().to_str().unwrap(), false).await.unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let mut ex = executor(Arc::new(Supervisor), dir.path()).with_agent(agent)
        .with_durable_context(store.clone(), task, agent);
    for addressed in [false, true] {
        let mut updates = store.subscribe_updates();
        ex.begin_waiting_request(json!({"addressed":addressed}), addressed.then_some("progress?"));
        let request = if addressed { WaitingRequest::Addressed } else { WaitingRequest::Supervision };
        let (action, _) = ex.decide_during_delegation(request).await.unwrap();
        assert!(matches!(action, WaitingAction::Reply(_)));
        let mut observed = String::new();
        let mut statuses = 0;
        while let Ok(update) = updates.try_recv() {
            if let crate::store::TaskUpdate::Generation { text, detail, status, .. } = update {
                statuses += usize::from(!status.is_empty());
                observed.push_str(&format!("{text}{status}{detail:?}"));
            }
        }
        assert!(statuses > 0);
        assert_eq!(observed.contains("summary_marker"), addressed);
        assert_eq!(observed.contains("commentary_marker"), addressed);
    }
}

#[tokio::test]
async fn supervision_hides_pending_conversation_send_but_preserves_its_directed_receipt() {
    struct PeerModel(polaris_core::TaskId, polaris_core::AgentId);
    #[async_trait::async_trait]
    impl LlmClient for PeerModel {
        fn supports_native_tools(&self) -> bool { true }
        async fn complete(&self, req: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            assert!(req.tools.iter().any(|tool| tool["name"] == "conversation_send"));
            let call = FunctionCall {
                call_id: "peer".into(), name: "conversation_send".into(),
                arguments: json!({"task_id":self.0,"recipient":self.1,"intent":"Coordinate with peer",
                    "content":"directed_message_marker"}).to_string(),
            };
            stream_event(StreamEvent::Text("commentary_marker".into()));
            stream_event(StreamEvent::ToolStarted(call.name.clone()));
            stream_event(StreamEvent::ToolDelta(call.arguments.clone()));
            stream_event(StreamEvent::ToolDone(call.clone()));
            Ok(LlmResponse { tool_calls: vec![call], text: "commentary_marker".into(),
                usage: TokenUsage::default(), replay: None })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("preview.db")).await.unwrap());
    let workspace = dir.path().to_str().unwrap();
    let source = store.queue_task("source".into(), workspace, false).await.unwrap();
    let agent = store.agents(source).await.unwrap()[0].id;
    for addressed in [false, true] {
        let target = store.queue_task("target".into(), workspace, false).await.unwrap();
        store.set_task_status(target, polaris_core::TaskStatus::Running).await.unwrap();
        let peer = store.agents(target).await.unwrap()[0].id;
        let mut ex = executor(Arc::new(PeerModel(target, peer)), dir.path()).with_agent(agent).with_conversations()
            .with_durable_context(store.clone(), source, agent);
        let mut updates = store.subscribe_updates();
        let request = if addressed { WaitingRequest::Addressed } else { WaitingRequest::Supervision };
        let (action, _) = ex.decide_during_delegation(request).await.unwrap();
        let WaitingAction::Plan(plan) = action else { panic!("expected a directed tool call") };
        assert_eq!(plan.assistant_text.is_some(), addressed);
        let mut previews = String::new();
        while let Ok(update) = updates.try_recv() {
            if let crate::store::TaskUpdate::Generation { text, detail, status, .. } = update {
                previews.push_str(&format!("{text}{status}{detail:?}"));
            }
        }
        assert!(previews.contains("Coordinate with peer"));
        assert_eq!(previews.contains("directed_message_marker"), addressed);
        assert!(store.pending_chat(target, peer).await.unwrap().is_none());
        let access = ConversationAccess { store: &store, current: source, agent, dispatch: Some(&|_, _| {}) };
        let event = ex.execute_step(plan.steps.into_iter().next().unwrap(), Some(&access)).await.unwrap();
        assert!(matches!(event.kind, EventKind::ToolCall(ToolCall { ref tool, error: None, .. }) if tool == "conversation"));
        let incoming = store.pending_chat(target, peer).await.unwrap().unwrap();
        assert!(incoming.private);
        assert_eq!(incoming.recipients, [peer]);
        assert_eq!(incoming.content, "directed_message_marker");
        assert!(!ex.latest_chat().unwrap().1.contains("directed_message_marker"));
    }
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

#[test]
fn preview_fields_keep_utf8_boundaries_and_skip_nested_arguments() {
    let raw = r#"{"nested":[{"intent":"nested"}],"intent":"ok","file":"\uD83D\uDE00"}"#;
    let fields = preview_fields(raw);
    assert_eq!(fields["intent"], "ok");
    assert_eq!(fields["file"], "😀");
    for malformed in [r#"{"file":"\u汉字"}"#, r#"{"file":"\uD83D\u汉字"}"#] {
        for (end, _) in malformed.char_indices() {
            let _ = preview_fields(&malformed[..end]);
        }
    }
    assert_eq!(single_line_excerpt("  a\n b  中文  ", 4), "a b …");
}

#[tokio::test]
async fn preview_limit_never_splices_across_a_split_utf8_character() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("preview.db")).await.unwrap());
    let mut settings = polaris_core::AppSettings::default();
    settings.tuning.tool_args_preview_kib = 1;
    store.save_app_settings(&settings).await.unwrap();
    let model = Model::new(dir.path(), vec![]);
    let mut ex = executor(model, dir.path()).with_durable_context(
        store, polaris_core::TaskId::new(), polaris_core::AgentId::new(),
    );
    let mut preview = ex.start_preview(None).await;
    preview.event(StreamEvent::ToolStarted("edit".into()));
    preview.event(StreamEvent::ToolDelta(format!("{}文", "x".repeat(1023))));
    preview.event(StreamEvent::ToolDelta("y".into()));
    assert!(preview.args_full);
    assert_eq!(preview.tool_args, "x".repeat(1023));
}

#[tokio::test]
async fn burst_of_tool_deltas_keeps_final_preview_authoritative() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(dir.path().join("preview.db")).await.unwrap());
    let task = polaris_core::TaskId::new();
    let agent = polaris_core::AgentId::new();
    let model = Model::new(dir.path(), vec![]);
    let mut ex = executor(model, dir.path()).with_durable_context(store.clone(), task, agent);
    let mut updates = store.subscribe_updates();
    let mut preview = ex.start_preview(None).await;
    let args = format!(r#"{{"file":"page","contents":"{}end","intent":"write"}}"#, "a".repeat(65_536));
    let started = Instant::now();
    preview.event(StreamEvent::ToolStarted("edit".into()));
    for chunk in args.as_bytes().chunks(128) {
        preview.event(StreamEvent::ToolDelta(String::from_utf8(chunk.to_vec()).unwrap()));
    }
    preview.event(StreamEvent::ToolDone(FunctionCall {
        name: "edit".into(), arguments: args, call_id: "edit-1".into(),
    }));
    let elapsed = started.elapsed();
    assert!(preview.tool_args.is_empty(), "a complete call should not be retained twice");
    let mut frames = 0;
    let mut final_detail = None;
    while let Ok(crate::store::TaskUpdate::Generation { detail, .. }) = updates.try_recv() {
        frames += 1;
        final_detail = detail;
    }
    eprintln!("64 KiB tool replay, 128-byte chunks: {elapsed:?}, {frames} frames");
    assert!(final_detail.unwrap().ends_with("end"));
}

#[tokio::test]
async fn send_update_streams_live_preview_and_deduplicates_assistant_text() {
    let tuning = polaris_core::RuntimeTuning::default();
    let (status, text, detail) = render_tool_preview(
        "send_update",
        r#"{"message":"初步猜测问题在索引重建（猜测，正在核实）。"}"#,
        false,
        &tuning,
        true,
    );
    assert!(status.contains("回复用户"));
    assert_eq!(
        text.as_deref(),
        Some("初步猜测问题在索引重建（猜测，正在核实）。")
    );
    assert!(detail.is_none());

    struct DuplicateUpdateModel;
    #[async_trait::async_trait]
    impl LlmClient for DuplicateUpdateModel {
        fn supports_native_tools(&self) -> bool {
            true
        }
        async fn complete(&self, _request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            let args = r#"{"message":"初步估计是配置未生效，正在核实。"}"#;
            let call = FunctionCall {
                call_id: "call_update".into(),
                name: "send_update".into(),
                arguments: args.into(),
            };
            Ok(LlmResponse {
                tool_calls: vec![call],
                text: "初步估计是配置未生效，正在核实。".into(),
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 8,
                    ..Default::default()
                },
                replay: None,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let mut ex = executor(Arc::new(DuplicateUpdateModel), dir.path());
    let (plan, _) = ex.decide_step(None).await.unwrap();
    assert!(
        plan.assistant_text.is_none(),
        "send_update must not also publish duplicate assistant_text"
    );
    assert!(matches!(
        plan.steps.as_slice(),
        [ExecutorStep::SendUpdate { message }] if message == "初步估计是配置未生效，正在核实。"
    ));
}
