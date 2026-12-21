use super::*;
use crate::llm::agent_evidence::fixture::{finish, Script};
use serde_json::{json, Value};

fn tool(id: &str, name: &str, args: Value) -> AgentEvent {
    AgentEvent::Tool(FunctionCall {
        name: name.into(),
        call_id: id.into(),
        arguments: args.to_string(),
    })
}

fn setup(events: Vec<AgentEvent>) -> (tempfile::TempDir, Arc<Script>, Executor) {
    let work = tempfile::tempdir().unwrap();
    let script = Script::new(vec![events]);
    let executor = Executor::new(
        script.clone(),
        ModelId::new("agent"),
        work.path().into(),
        "test role".into(),
        vec![],
    );
    (work, script, executor)
}

#[tokio::test]
async fn incompatible_limit_does_not_consume_or_freeze_the_role_input() {
    let (_work, script, mut executor) = setup(vec![AgentEvent::Text("reviewed".into()), finish()]);
    executor.append_context("pending instruction".into());
    executor.task_tokens_left = Some(8_000);
    let error = executor.step().await.unwrap_err();
    assert!(matches!(
        error,
        ExecutorError::Llm(LlmError::TaskBudget {
            remaining: 8_000,
            input: None,
            ..
        })
    ));
    assert!(error.to_string().contains("不支持任务 token 限额"));
    assert!(script.assignments.lock().unwrap().is_empty());
    assert!(!executor.state.initialized);
    assert!(executor.state.inflight.is_none());

    executor.task_tokens_left = None;
    executor.step().await.unwrap();
    let sent = script.assignments.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].goal.matches("pending instruction").count(), 1);
    assert!(!sent[0].goal.contains("Task-wide allowance"));
}

#[tokio::test]
async fn role_scope_and_schema_rejections_never_reach_the_workspace() {
    let (work, script, mut executor) = setup(vec![
        tool(
            "a",
            "delegate",
            json!({"tasks":[],"intent":"scope violation"}),
        ),
        tool(
            "b",
            "edit",
            json!({"file":"new","contents":"forbidden","unexpected":true,"intent":"invalid"}),
        ),
        tool("c", "read", json!({"file":"missing","intent":"inspect"})),
        AgentEvent::Text(r#"{"step":"edit","file":"new","contents":"also forbidden"}"#.into()),
        finish(),
    ]);
    let read = executor.step().await.unwrap();
    assert!(
        matches!(read.kind, EventKind::ToolCall(ref call) if call.tool=="read" && call.error.is_some())
    );
    let last = executor.step().await.unwrap();
    assert!(matches!(last.kind, EventKind::ExecutorExited { .. }));
    assert!(!work.path().join("new").exists());
    let sent = script.assignments.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].tools.iter().any(|v| v["name"] == "delegate"));
    let replies = script.replies.lock().unwrap();
    assert!(matches!(&replies[0],AgentInput::ToolResult{call_id,is_error:true,..} if call_id=="a"));
    assert!(
        matches!(&replies[1],AgentInput::ToolResult{content, is_error:true,..} if content.contains("Exact parameters"))
    );
    assert!(matches!(&replies[2],AgentInput::ToolResult{call_id,is_error:true,..} if call_id=="c"));
    assert_eq!(executor.take_usage().total(), 43);
}

#[tokio::test]
async fn one_agent_read_returns_independent_utf8_windows_in_a_single_callback() {
    let (work, script, mut executor) = setup(vec![
        tool("windows", "read", json!({
            "file":"a", "offset":3, "max_bytes":4, "intent":"compare",
            "also":[{"file":"b","offset":4,"max_bytes":4}]
        })),
        AgentEvent::Text("compared".into()), finish(),
    ]);
    std::fs::write(work.path().join("a"), "开甲!末").unwrap();
    std::fs::write(work.path().join("b"), "head乙!尾").unwrap();
    let (plan, _) = executor.decide_step(None).await.unwrap();
    assert_eq!(plan.steps.len(), 2);
    for step in plan.steps {
        let event = executor.execute_step(step, None).await.unwrap();
        assert!(matches!(&event.kind, EventKind::ToolCall(t) if t.tool == "read" && t.error.is_none()));
    }
    let last = executor.step().await.unwrap();
    assert!(matches!(last.kind, EventKind::ExecutorExited { .. }));
    let replies = script.replies.lock().unwrap();
    assert!(matches!(replies.as_slice(),
        [AgentInput::ToolResult { call_id, content, is_error: false, .. }]
        if call_id == "windows" && content.matches("甲!").count() == 1
            && content.matches("乙!").count() == 1 && content.contains("next_offset=7")
            && content.contains("next_offset=8") && !content.contains("末") && !content.contains("尾")
    ));
}

#[tokio::test]
async fn duplicate_tool_identifiers_cannot_repeat_effects() {
    let (work, _, mut executor) = setup(vec![
        tool(
            "id",
            "edit",
            json!({"file":"note","contents":"once","intent":"write"}),
        ),
        tool(
            "id",
            "edit",
            json!({"file":"note","contents":"twice","intent":"repeat"}),
        ),
    ]);
    executor.step().await.unwrap();
    assert!(executor
        .step()
        .await
        .unwrap_err()
        .to_string()
        .contains("重复"));
    assert_eq!(
        std::fs::read_to_string(work.path().join("note")).unwrap(),
        "once"
    );
}

#[tokio::test]
async fn terminal_acknowledgement_blocks_late_tools_and_preserves_usage() {
    let (work, script, mut executor) = setup(vec![
        tool("ok", "done", json!({"summary":"submitted"})),
        tool(
            "late",
            "edit",
            json!({"file":"late","contents":"forbidden","intent":"late"}),
        ),
        AgentEvent::Text("acknowledged".into()),
        finish(),
    ]);
    executor.step().await.unwrap();
    assert_eq!(executor.terminal_summary().as_deref(), Some("submitted"));
    assert_eq!(executor.take_usage().total(), 43);
    assert!(!work.path().join("late").exists());
    let sent = script.replies.lock().unwrap();
    assert!(matches!(&sent[0],AgentInput::ToolResult{call_id,is_error:false,..} if call_id=="ok"));
    assert!(matches!(&sent[1],AgentInput::ToolResult{call_id,is_error:true,..} if call_id=="late"));
}

#[tokio::test]
async fn delegation_yields_to_an_addressed_message_and_receives_the_report_in_one_session() {
    let (_work, script, executor) = setup(vec![
        tool(
            "d",
            "delegate",
            json!({"tasks":[{"title":"child","role":"executor","instruction":"read",
            "dod":{"criteria":[],"checks":[]}}],"intent":"delegate"}),
        ),
        finish(),
        tool(
            "reply",
            "handoff",
            json!({"reply":"child is working","handoffs":[]}),
        ),
        finish(),
        AgentEvent::Text("verified".into()),
        finish(),
    ]);
    let mut executor = executor.with_role(polaris_core::AgentRole::Assistant);
    executor.step().await.unwrap();
    let step = executor.begin_delegation();
    assert_eq!(executor.take_usage().total(), 43);
    executor.begin_waiting_request(json!({"user_message":{"content":"what is happening?"}}), None);
    let (action, usage) = executor.decide_during_delegation(WaitingRequest::Addressed).await.unwrap();
    assert!(matches!(action, WaitingAction::Reply(_)));
    assert_eq!(usage.total(), 43);
    executor.finish_delegation(step, DelegationResult {
        observations: "child report".into(),
        merged: 1,
        workspace_changed: false,
    });
    executor.step().await.unwrap();
    assert_eq!(executor.terminal_summary().as_deref(), Some("verified"));
    assert_eq!(script.assignments.lock().unwrap().len(), 1);
    let sent = script.replies.lock().unwrap();
    assert!(matches!(&sent[0],AgentInput::ToolResult{call_id,is_error:false,..} if call_id=="d"));
    assert!(matches!(&sent[1],AgentInput::Message{text,..} if text.contains("what is happening?")));
    assert!(
        matches!(&sent[2],AgentInput::ToolResult{call_id,is_error:false,..} if call_id=="reply")
    );
    assert!(matches!(&sent[3],AgentInput::Message{text,..} if text.contains("child report")));
}

#[tokio::test]
async fn interrupted_plugin_supervision_resumes_without_a_fabricated_tool_id() {
    let (work, first, mut original) = setup(vec![tool(
        "previous-process-call", "edit", json!({"file":"note","contents":"once","intent":"write"}),
    )]);
    original.step().await.unwrap();
    let key = first.assignments.lock().unwrap()[0].session_key.clone();
    original.begin_waiting_request(json!({"type":"supervision_fixture"}), None);
    original.freeze_input(Some(WaitingRequest::Supervision)).await.unwrap();
    let checkpoint = original.save_state();
    drop(original);
    let script = Script::new(vec![vec![AgentEvent::Text("fresh".into()), finish()]]);
    let mut restored = Executor::new(script.clone(), ModelId::new("agent"), work.path().into(),
        "test role".into(), vec![]);
    restored.restore_state(checkpoint);
    restored.step().await.unwrap();
    assert_eq!(restored.terminal_summary().as_deref(), Some("fresh"));
    let resumed = script.assignments.lock().unwrap();
    assert!(resumed[0].resume);
    assert_eq!(resumed[0].session_key, key);
    assert!(resumed[0].goal.contains("interrupted"));
    assert!(resumed[0].goal.contains("note"));
    assert!(script.replies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn recovery_resumes_native_session_with_observation_without_synthesizing_history() {
    let (work, original_script, mut original) = setup(vec![tool(
        "previous-process-call",
        "edit",
        json!({"file":"note","contents":"once","intent":"write"}),
    )]);
    original.step().await.unwrap();
    let original_key = original_script.assignments.lock().unwrap()[0]
        .session_key
        .clone()
        .expect("native session key");
    assert!(!original_script.assignments.lock().unwrap()[0].resume);
    let checkpoint = serde_json::to_string(&original.save_state()).unwrap();
    drop(original);
    let file = work.path().join("note");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "once");
    std::fs::write(&file, "updated during interruption").unwrap();
    let script = Script::new(vec![vec![AgentEvent::Text("resumed".into()), finish()]]);
    let mut resumed = Executor::new(
        script.clone(),
        ModelId::new("agent"),
        work.path().into(),
        "test role".into(),
        vec![],
    );
    resumed.restore_state(serde_json::from_str(&checkpoint).unwrap());
    resumed.step().await.unwrap();
    assert_eq!(resumed.terminal_summary().as_deref(), Some("resumed"));
    let assignments = script.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 1);
    assert_eq!(assignments[0].session_key.as_deref(), Some(original_key.as_str()));
    assert!(assignments[0].resume);
    let goal = &assignments[0].goal;
    assert!(goal.contains("Last tool observation") && goal.contains("note"));
    assert!(!goal.contains("Previous role context in Polaris"));
    assert!(!goal.contains("previous-process-call"));
    assert!(script.replies.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "updated during interruption"
    );
}

#[tokio::test]
async fn missing_agent_cursor_opens_an_isolated_session_with_only_frozen_input() {
    use crate::llm::pipeline::TurnPipeline;

    let (work, original_client, mut original) = setup(vec![
        tool("one", "read", json!({"file":"old.txt","intent":"earlier observation"})),
        tool("two", "read", json!({"file":"pending.txt","intent":"latest observation"})),
    ]);
    std::fs::write(work.path().join("old.txt"), "do-not-replay-this").unwrap();
    std::fs::write(work.path().join("pending.txt"), "未提交读取结果").unwrap();
    original.step().await.unwrap();
    original.step().await.unwrap();
    let checkpoint = original.save_state();
    drop(original);
    std::fs::write(work.path().join("pending.txt"), "later file contents").unwrap();

    // A matching plugin key alone cannot prove that the old window is safe.
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(db.path().join("resume.db")).await.unwrap());
    let task = store.queue_task("test role".into(), work.path().to_str().unwrap(), false).await.unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    store.send_user_message(
        task, uuid::Uuid::new_v4(), "authorized correction".into(), vec![root.id], false, None,
    ).await.unwrap();
    let script = Script::new(vec![vec![AgentEvent::Text("resumed".into()), finish()]]);
    let client = TurnPipeline::guidance_only(script.clone(), store, task, root.id);
    let mut current = Executor::new(
        client, ModelId::new("agent"), work.path().into(), "test role".into(), vec![],
    );
    current.restore_state(checkpoint);
    current.continue_from_state("current role assignment".to_owned());
    current.step().await.unwrap();
    let calls = script.assignments.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].resume);
    assert_ne!(calls[0].session_key, original_client.assignments.lock().unwrap()[0].session_key);
    let goal = &calls[0].goal;
    for text in ["test role", "current role assignment", "authorized correction", "未提交读取结果"] {
        assert_eq!(goal.matches(text).count(), 1, "missing or repeated {text}");
    }
    assert!(!goal.contains("do-not-replay-this"));
    assert!(!goal.contains("later file contents"));
    assert!(script.forgotten.lock().unwrap().is_empty());
}

#[tokio::test]
async fn empty_turn_continues_in_the_same_session_without_replaying_a_callback() {
    let (work, script, mut executor) = setup(vec![
        finish(),
        tool("read-once", "read", json!({"file":"receipt","intent":"inspect"})),
        AgentEvent::Text("  ".into()),
        finish(),
        AgentEvent::Text("read".into()),
        finish(),
    ]);
    std::fs::write(work.path().join("receipt"), "original result").unwrap();
    executor.append_context("original instruction".into());
    assert!(matches!(executor.step().await.unwrap().kind, EventKind::ToolCall(_)));
    assert!(matches!(executor.step().await.unwrap().kind, EventKind::ExecutorExited { .. }));
    assert_eq!(executor.take_usage().total(), 3 * 43);
    assert_eq!(executor.take_usage().total(), 0);
    let assignments = script.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 1);
    assert!(assignments[0].goal.contains("original instruction"));
    assert_eq!(executor.state.agent_session, assignments[0].session_key);
    let replies = script.replies.lock().unwrap();
    assert_eq!(replies.len(), 3);
    for i in [0,2] {
        assert!(matches!(&replies[i], AgentInput::Message { text, images }
            if !text.trim().is_empty() && !text.contains("original instruction")
                && !text.contains("original result") && images.is_empty()));
    }
    assert!(matches!(&replies[1], AgentInput::ToolResult { call_id, content, is_error: false, .. }
        if call_id == "read-once" && content.contains("original result")));
}

#[tokio::test]
async fn empty_turn_stops_at_the_repair_limit_and_keeps_usage() {
    let (_work, script, mut executor) = setup(vec![finish(), finish(), finish()]);
    assert!(matches!(executor.step().await,
        Err(ExecutorError::Llm(LlmError::Incomplete { .. }))));
    assert!(executor.terminal_summary().is_none());
    assert_eq!(executor.take_usage().total(), 3 * 43);
    assert_eq!(script.replies.lock().unwrap().len(), 2);
    assert!(executor.state.inflight.is_none());
}

#[tokio::test]
async fn an_empty_end_turn_or_a_provider_failure_cannot_submit_the_task() {
    for events in [
        vec![AgentEvent::Finished { usage: None }, AgentEvent::Failed("denied".into())],
        vec![
            AgentEvent::Text("draft".into()),
            AgentEvent::Failed("denied".into()),
        ],
    ] {
        let (_work, _, mut executor) = setup(events);
        assert!(executor.step().await.is_err());
        assert!(executor.terminal_summary().is_none());
    }
}

#[tokio::test]
async fn agent_receives_and_enforces_the_same_configured_utf8_limit() {
    let old = "界".repeat(341);
    let (work, script, mut executor) = setup(vec![
        tool("a", "replace", json!({"file":"note","old":old,"new":"xx","intent":"over"})),
        tool("b", "replace", json!({"file":"note","old":old,"new":"x","intent":"at limit"})),
    ]);
    let mut settings = polaris_core::AppSettings::default();
    settings.tuning.replace_kib = 1;
    settings.tuning.prompt_profile = polaris_core::PromptProfile::Gemini;
    executor.configure_prompt(&settings);
    let path = work.path().join("note");
    std::fs::write(&path, &old).unwrap();
    executor.step().await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
    executor.step().await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "x");
    let assignments = script.assignments.lock().unwrap();
    let instructions = &assignments[0].instructions;
    assert!(instructions.contains("1024 UTF-8 bytes"));
    assert!(instructions.contains("transcript cursors"));
    assert!(!instructions.contains("delegate"));
    assert!(!instructions.contains("functions directly"));
    let default_limit = (polaris_core::RuntimeTuning::default().replace_kib * 1024).to_string();
    assert!(!assignments[0].tools.iter().any(|tool| tool.to_string().contains(&default_limit)));
    let replies = script.replies.lock().unwrap();
    assert!(matches!(&replies[0], AgentInput::ToolResult { is_error: true, content, .. }
        if content.contains("1024") && content.contains("1025")));
}

#[tokio::test]
async fn oversized_replace_returns_tool_error_instead_of_aborting_task() {
    let huge = "a".repeat(2500);
    let (work, script, mut executor) = setup(vec![
        tool("r1", "read", json!({"file":"sample.txt","intent":"read"})),
        tool(
            "r2",
            "replace",
            json!({"file":"sample.txt","old":huge,"new":"b".repeat(2500),"intent":"big replace"}),
        ),
        tool(
            "r3",
            "replace",
            json!({"file":"sample.txt","old":"hello","new":"world","intent":"small replace"}),
        ),
        AgentEvent::Text("done".into()),
        finish(),
    ]);
    let mut settings = polaris_core::AppSettings::default();
    settings.tuning.replace_kib = 4;
    executor.configure_prompt(&settings);
    let file = work.path().join("sample.txt");
    std::fs::write(&file, format!("{huge}\nhello\n")).unwrap();

    executor.step().await.unwrap();
    let failed_replace = executor.step().await.unwrap();
    assert!(matches!(
        failed_replace.kind,
        EventKind::ToolCall(ref call) if call.tool == "replace" && call.error.as_deref().is_some_and(|e| e.contains("4096"))
    ));
    let ok_replace = executor.step().await.unwrap();
    assert!(matches!(
        ok_replace.kind,
        EventKind::ToolCall(ref call) if call.tool == "replace" && call.error.is_none()
    ));
    executor.step().await.unwrap();
    assert_eq!(executor.terminal_summary().as_deref(), Some("done"));
    assert!(std::fs::read_to_string(&file).unwrap().ends_with("world\n"));
    let replies = script.replies.lock().unwrap();
    assert!(matches!(&replies[1], AgentInput::ToolResult { call_id, is_error: true, content, .. } if call_id == "r2" && content.contains("4096")));
}

#[tokio::test]
async fn queued_parallel_invalid_agent_tools_do_not_exhaust_format_repairs() {
    let (_work, script, mut executor) = setup(vec![
        tool("b1", "run", json!({"command":"","intent":"empty 1"})),
        tool("b2", "run", json!({"command":"","intent":"empty 2"})),
        tool("b3", "run", json!({"command":"","intent":"empty 3"})),
        tool("b4", "run", json!({"command":"","intent":"empty 4"})),
        AgentEvent::Text("recovered".into()),
        finish(),
    ]);
    let event = executor.step().await.unwrap();
    assert!(matches!(event.kind, EventKind::ExecutorExited { .. }));
    assert_eq!(executor.terminal_summary().as_deref(), Some("recovered"));
    let replies = script.replies.lock().unwrap();
    assert_eq!(replies.len(), 4);
    for (idx, id) in ["b1", "b2", "b3", "b4"].iter().enumerate() {
        assert!(matches!(
            &replies[idx],
            AgentInput::ToolResult { call_id, is_error: true, .. } if call_id == id
        ));
    }
}

struct ExpiringClient {
    assignments: std::sync::Mutex<Vec<AgentAssignment>>,
    replies: Arc<std::sync::Mutex<Vec<AgentInput>>>,
    sessions: std::sync::Mutex<VecDeque<(Vec<AgentEvent>, HashSet<String>)>>,
}

impl ExpiringClient {
    fn new(sessions: Vec<(Vec<AgentEvent>, HashSet<String>)>) -> Arc<Self> {
        Arc::new(Self {
            assignments: std::sync::Mutex::new(Vec::new()),
            replies: Arc::new(std::sync::Mutex::new(Vec::new())),
            sessions: std::sync::Mutex::new(sessions.into()),
        })
    }
}

#[async_trait::async_trait]
impl crate::llm::LlmClient for ExpiringClient {
    fn agent(&self) -> Option<&dyn polaris_plugin_sdk::agent::AgentClient> {
        Some(self)
    }

    async fn complete(
        &self,
        _: crate::llm::LlmRequest,
    ) -> std::result::Result<crate::llm::LlmResponse, LlmError> {
        panic!("an agent cannot supply raw inference")
    }
}

#[async_trait::async_trait]
impl polaris_plugin_sdk::agent::AgentClient for ExpiringClient {
    async fn start(&self, assignment: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
        self.assignments.lock().unwrap().push(assignment);
        let (events, expire_ids) = self
            .sessions
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected assignment");
        Ok(Box::new(ExpiringSession {
            events: std::sync::Mutex::new(events.into()),
            expire_ids: std::sync::Mutex::new(expire_ids),
            replies: self.replies.clone(),
        }))
    }
}

struct ExpiringSession {
    events: std::sync::Mutex<VecDeque<AgentEvent>>,
    expire_ids: std::sync::Mutex<HashSet<String>>,
    replies: Arc<std::sync::Mutex<Vec<AgentInput>>>,
}

#[async_trait::async_trait]
impl AgentSession for ExpiringSession {
    async fn input(&self, input: AgentInput) -> anyhow::Result<()> {
        if let AgentInput::ToolResult { ref call_id, .. } = input {
            if self.expire_ids.lock().unwrap().remove(call_id) {
                anyhow::bail!(polaris_plugin_sdk::agent::TOOL_CALLBACK_EXPIRED);
            }
        }
        self.replies.lock().unwrap().push(input);
        Ok(())
    }

    async fn poll(&self) -> anyhow::Result<Vec<AgentEvent>> {
        let event = self
            .events
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected poll");
        Ok(vec![event])
    }
}

#[tokio::test]
async fn expired_terminal_ack_preserves_submission_without_replaying_it() {
    let work = tempfile::tempdir().unwrap();
    let client = ExpiringClient::new(vec![(
        vec![tool("submit", "done", json!({"summary":"ready"}))],
        HashSet::from(["submit".to_owned()]),
    )]);
    let mut executor = Executor::new(
        client.clone(),
        ModelId::new("agent"),
        work.path().into(),
        "finish task".into(),
        vec![],
    );

    let event = executor.step().await.unwrap();
    assert!(matches!(event.kind, EventKind::ExecutorExited { .. }));
    assert_eq!(executor.terminal_summary().as_deref(), Some("ready"));
    assert_eq!(executor.take_usage().total(), 0);
    assert!(executor.assignment.is_none());
    assert!(executor.state.pending_call.is_none());
    let assignments = client.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 1);
    assert!(assignments[0].session_key.is_some());
    assert_eq!(executor.state.agent_session, assignments[0].session_key);
    assert!(client.replies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn terminal_ack_expiry_does_not_mask_failures_or_release_other_requests() {
    let expired = TOOL_CALLBACK_EXPIRED;
    for (name, input_error, failure) in [
        ("done", Some(expired), Some("permission denied")),
        ("done", None, Some(expired)),
        ("done", Some("session closed"), None),
        ("done", Some("cancelled"), None),
        ("delegate", Some(expired), None),
        ("conversation_await_task", Some(expired), None),
    ] {
        let mut assignment = Assignment {
            session: Box::new(TransientSession {
                events: Default::default(),
                fail_input: std::sync::Mutex::new(input_error.map(str::to_owned)),
            }),
            capabilities: polaris_plugin_sdk::agent::AgentCapabilities::default(),
            session_key: "existing".into(),
            queued: failure
                .map(|reason| AgentEvent::Failed(reason.into()))
                .into_iter()
                .collect(),
            seen: HashSet::new(),
            failed: false,
            turn_active: true,
        };
        let AgentEvent::Tool(call) = tool("request", name, json!({})) else {
            unreachable!()
        };
        let error = assignment.acknowledge_boundary(&call).await.unwrap_err();
        assert!(matches!(error, LlmError::Provider(ref reason)
            if reason == failure.or(input_error).unwrap()), "{name}: {error}");
    }
}

#[tokio::test]
async fn expired_tool_callback_resumes_native_session_with_saved_observation() {
    use crate::llm::pipeline::TurnPipeline;

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::Store::open(db.path().join("expire.db")).await.unwrap());
    let task = store
        .queue_task("test role".into(), work.path().to_str().unwrap(), false)
        .await
        .unwrap();
    let root = store.agents(task).await.unwrap().remove(0);

    let client = ExpiringClient::new(vec![
        (
            vec![tool(
                "long-run",
                "edit",
                json!({"file":"note","contents":"built","intent":"long step"}),
            )],
            HashSet::from(["long-run".to_owned()]),
        ),
        (
            vec![AgentEvent::Text("completed after resume".into()), finish()],
            HashSet::new(),
        ),
    ]);
    let pipeline = TurnPipeline::guidance_only(client.clone(), store.clone(), task, root.id);
    let mut executor = Executor::new(
        pipeline,
        ModelId::new("agent"),
        work.path().into(),
        "test role".into(),
        vec![],
    );

    let first = executor.step().await.unwrap();
    assert!(matches!(first.kind, EventKind::ToolCall(ref call) if call.tool == "edit" && call.error.is_none()));
    assert_eq!(std::fs::read_to_string(work.path().join("note")).unwrap(), "built");

    // User guidance sent while the long tool was running must also survive recovery.
    store
        .send_user_message(
            task,
            uuid::Uuid::new_v4(),
            "also confirm output".into(),
            vec![root.id],
            false,
            None,
        )
        .await
        .unwrap();

    let second = executor.step().await.unwrap();
    assert!(matches!(second.kind, EventKind::ExecutorExited { .. }));
    assert_eq!(
        executor.terminal_summary().as_deref(),
        Some("completed after resume")
    );

    let assignments = client.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 2);
    assert!(!assignments[0].resume);
    assert!(assignments[1].resume);
    assert_eq!(assignments[1].session_key, assignments[0].session_key);
    assert!(assignments[1].goal.contains("Last tool observation from the previous session:"));
    assert!(assignments[1].goal.contains("note"));
    assert!(assignments[1].goal.contains("also confirm output"));
    assert!(client.replies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn expired_tool_callback_recovery_is_bounded() {
    let work = tempfile::tempdir().unwrap();
    let client = ExpiringClient::new(vec![(
        vec![tool(
            "long-run",
            "edit",
            json!({"file":"note","contents":"once","intent":"long step"}),
        )],
        HashSet::from(["long-run".to_owned()]),
    )]);
    // Second session fails immediately on start because no second session script is queued?
    // Provide a failing second session via a wrapper that rejects resume start cleanly.
    struct FailingResume(Arc<ExpiringClient>);
    #[async_trait::async_trait]
    impl crate::llm::LlmClient for FailingResume {
        fn agent(&self) -> Option<&dyn polaris_plugin_sdk::agent::AgentClient> {
            Some(self)
        }
        async fn complete(
            &self,
            _: crate::llm::LlmRequest,
        ) -> std::result::Result<crate::llm::LlmResponse, LlmError> {
            panic!()
        }
    }
    #[async_trait::async_trait]
    impl polaris_plugin_sdk::agent::AgentClient for FailingResume {
        async fn start(&self, assignment: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
            if assignment.resume {
                anyhow::bail!(polaris_plugin_sdk::agent::TOOL_CALLBACK_EXPIRED);
            }
            self.0.start(assignment).await
        }
    }

    let mut executor = Executor::new(
        Arc::new(FailingResume(client.clone())),
        ModelId::new("agent"),
        work.path().into(),
        "test role".into(),
        vec![],
    );
    executor.step().await.unwrap();
    let err = executor.step().await.unwrap_err();
    assert_eq!(
        err.to_string(),
        polaris_plugin_sdk::agent::TOOL_CALLBACK_EXPIRED
    );
    assert_eq!(client.assignments.lock().unwrap().len(), 1);
}

struct TransientClient {
    assignments: std::sync::Mutex<Vec<AgentAssignment>>,
    forgotten: std::sync::Mutex<Vec<String>>,
    sessions: std::sync::Mutex<VecDeque<(Vec<AgentEvent>, Option<String>)>>,
}

impl TransientClient {
    fn new(sessions: Vec<(Vec<AgentEvent>, Option<String>)>) -> Arc<Self> {
        Arc::new(Self {
            assignments: std::sync::Mutex::new(Vec::new()),
            forgotten: std::sync::Mutex::new(Vec::new()),
            sessions: std::sync::Mutex::new(sessions.into()),
        })
    }
}

#[async_trait::async_trait]
impl crate::llm::LlmClient for TransientClient {
    fn agent(&self) -> Option<&dyn polaris_plugin_sdk::agent::AgentClient> {
        Some(self)
    }

    async fn complete(
        &self,
        _: crate::llm::LlmRequest,
    ) -> std::result::Result<crate::llm::LlmResponse, LlmError> {
        panic!("an agent cannot supply raw inference")
    }
}

#[async_trait::async_trait]
impl polaris_plugin_sdk::agent::AgentClient for TransientClient {
    async fn start(&self, assignment: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
        self.assignments.lock().unwrap().push(assignment);
        let (events, fail_input) = self
            .sessions
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected session start");
        Ok(Box::new(TransientSession {
            events: std::sync::Mutex::new(events.into()),
            fail_input: std::sync::Mutex::new(fail_input),
        }))
    }

    async fn forget(&self, session_key: &str) -> anyhow::Result<()> {
        self.forgotten.lock().unwrap().push(session_key.to_owned());
        Ok(())
    }
}

struct TransientSession {
    events: std::sync::Mutex<VecDeque<AgentEvent>>,
    fail_input: std::sync::Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl AgentSession for TransientSession {
    async fn input(&self, _input: AgentInput) -> anyhow::Result<()> {
        if let Some(reason) = self.fail_input.lock().unwrap().take() {
            anyhow::bail!(reason);
        }
        Ok(())
    }

    async fn poll(&self) -> anyhow::Result<Vec<AgentEvent>> {
        let event = self
            .events
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected poll");
        Ok(vec![event])
    }
}

#[tokio::test(start_paused = true)]
async fn transient_login_timeout_retries_fresh_session_and_forgets_aborted_key() {
    use polaris_plugin_sdk::llm::TransientKind;

    let work = tempfile::tempdir().unwrap();
    let client = TransientClient::new(vec![
        (
            vec![AgentEvent::Transient {
                kind: TransientKind::Timeout,
                message: "检查 Antigravity 登录状态超时".into(),
                retry_after: Some(std::time::Duration::from_millis(10)),
            }],
            None,
        ),
        (
            vec![AgentEvent::Transient {
                kind: TransientKind::Connection,
                message: "检查 Antigravity 登录状态时网络异常，请检查网络连接".into(),
                retry_after: Some(std::time::Duration::from_millis(10)),
            }],
            None,
        ),
        (
            vec![AgentEvent::Text("recovered after outage".into()), finish()],
            None,
        ),
    ]);

    let mut executor = Executor::new(
        client.clone(),
        ModelId::new("agent"),
        work.path().into(),
        "complete task".into(),
        vec![],
    );
    let event = executor.step().await.unwrap();
    assert!(matches!(event.kind, EventKind::ExecutorExited { .. }));
    assert_eq!(
        executor.terminal_summary().as_deref(),
        Some("recovered after outage")
    );

    let assignments = client.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 3);
    assert!(assignments.iter().all(|a| !a.resume));
    let forgotten = client.forgotten.lock().unwrap();
    assert_eq!(forgotten.len(), 2);
    assert_eq!(
        Some(forgotten[0].as_str()),
        assignments[0].session_key.as_deref()
    );
    assert_eq!(
        Some(forgotten[1].as_str()),
        assignments[1].session_key.as_deref()
    );
}

#[tokio::test(start_paused = true)]
async fn transient_mid_turn_failure_and_closed_input_resume_persisted_session_without_reexecuting_tool() {
    use polaris_plugin_sdk::llm::TransientKind;

    let work = tempfile::tempdir().unwrap();
    let client = TransientClient::new(vec![
        // Session 1: calls edit tool, then dies while host runs the tool;
        // input() returns AGENT_SESSION_CLOSED, while poll() still holds the Transient event.
        (
            vec![
                tool(
                    "write-1",
                    "edit",
                    json!({"file":"out.txt","contents":"exact-once","intent":"write output"}),
                ),
                AgentEvent::Transient {
                    kind: TransientKind::InterruptedStream,
                    message: "Antigravity 会话中断，请检查 agy 登录和网络连接".into(),
                    retry_after: Some(std::time::Duration::from_millis(10)),
                },
            ],
            Some(polaris_plugin_sdk::agent::AGENT_SESSION_CLOSED.into()),
        ),
        // Session 2 (resume attempt 1): hits login status timeout during resume startup.
        (
            vec![AgentEvent::Transient {
                kind: TransientKind::Timeout,
                message: "检查 Antigravity 登录状态超时".into(),
                retry_after: Some(std::time::Duration::from_millis(10)),
            }],
            None,
        ),
        // Session 3 (resume attempt 2): succeeds with the saved tool observation!
        (
            vec![AgentEvent::Text("completed after resume".into()), finish()],
            None,
        ),
    ]);

    let mut executor = Executor::new(
        client.clone(),
        ModelId::new("agent"),
        work.path().into(),
        "write file".into(),
        vec![],
    );
    let first = executor.step().await.unwrap();
    assert!(matches!(first.kind, EventKind::ToolCall(ref call) if call.tool == "edit" && call.error.is_none()));
    assert_eq!(
        std::fs::read_to_string(work.path().join("out.txt")).unwrap(),
        "exact-once"
    );

    let second = executor.step().await.unwrap();
    assert!(matches!(second.kind, EventKind::ExecutorExited { .. }));
    assert_eq!(
        executor.terminal_summary().as_deref(),
        Some("completed after resume")
    );

    let assignments = client.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 3);
    assert!(!assignments[0].resume);
    assert!(assignments[1].resume);
    assert!(assignments[2].resume);
    assert_eq!(assignments[1].session_key, assignments[0].session_key);
    assert_eq!(assignments[2].session_key, assignments[0].session_key);
    assert!(assignments[2]
        .goal
        .contains("Last tool observation from the previous session:"));
    assert!(assignments[2].goal.contains("out.txt"));
    // Committed session key must NEVER be forgotten on mid-turn transient failure.
    assert!(client.forgotten.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn transient_failure_during_boundary_acknowledgement_preserves_validated_step() {
    use polaris_plugin_sdk::llm::TransientKind;

    let work = tempfile::tempdir().unwrap();
    let client = TransientClient::new(vec![(
        vec![
            tool("finish-1", "done", json!({"summary":"all good"})),
            AgentEvent::Transient {
                kind: TransientKind::InterruptedStream,
                message: "Antigravity 会话中断，请检查 agy 登录和网络连接".into(),
                retry_after: None,
            },
        ],
        None,
    )]);

    let mut executor = Executor::new(
        client.clone(),
        ModelId::new("agent"),
        work.path().into(),
        "finish task".into(),
        vec![],
    );
    let event = executor.step().await.unwrap();
    assert!(matches!(event.kind, EventKind::ExecutorExited { .. }));
    assert_eq!(executor.terminal_summary().as_deref(), Some("all good"));
    assert_eq!(client.assignments.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn live_session_empty_followup_after_boundary_sends_continuation_message_instead_of_deadlocking() {
    use polaris_plugin_sdk::agent::{AgentAssignment, AgentClient, AgentSession};
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    struct TurnGatedSession {
        inputs: Arc<Mutex<Vec<AgentInput>>>,
        turn_tx: Mutex<Option<mpsc::UnboundedSender<()>>>,
        turn_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<()>>,
        turns: Arc<Mutex<VecDeque<Vec<AgentEvent>>>>,
    }

    #[async_trait::async_trait]
    impl AgentSession for TurnGatedSession {
        async fn input(&self, input: AgentInput) -> anyhow::Result<()> {
            let starts_turn = matches!(input, AgentInput::Message { .. } | AgentInput::ToolResult { .. });
            self.inputs.lock().unwrap().push(input);
            if starts_turn {
                if let Some(tx) = self.turn_tx.lock().unwrap().as_ref() {
                    let _ = tx.send(());
                }
            }
            Ok(())
        }

        async fn poll(&self) -> anyhow::Result<Vec<AgentEvent>> {
            // Only yield events when a prompt/tool-result turn is actually in flight,
            // matching real agy ACP behavior where idle sessions block on messages.recv().
            let _ = self.turn_rx.lock().await.recv().await;
            let batch = self.turns.lock().unwrap().pop_front().unwrap_or_default();
            Ok(batch)
        }
    }

    struct TurnGatedClient {
        starts: Arc<Mutex<Vec<AgentAssignment>>>,
        inputs: Arc<Mutex<Vec<AgentInput>>>,
        turns: Arc<Mutex<VecDeque<Vec<AgentEvent>>>>,
    }

    #[async_trait::async_trait]
    impl crate::llm::LlmClient for TurnGatedClient {
        async fn complete(&self, _: crate::llm::LlmRequest) -> std::result::Result<crate::llm::LlmResponse, LlmError> {
            unreachable!()
        }
        fn agent(&self) -> Option<&dyn AgentClient> {
            Some(self)
        }
    }

    #[async_trait::async_trait]
    impl AgentClient for TurnGatedClient {
        async fn start(&self, assignment: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
            self.starts.lock().unwrap().push(assignment);
            let (turn_tx, turn_rx) = mpsc::unbounded_channel();
            // `start()` submits the initial prompt.
            turn_tx.send(()).unwrap();
            Ok(Box::new(TurnGatedSession {
                inputs: self.inputs.clone(),
                turn_tx: Mutex::new(Some(turn_tx)),
                turn_rx: tokio::sync::Mutex::new(turn_rx),
                turns: self.turns.clone(),
            }))
        }
    }

    let work = tempfile::tempdir().unwrap();
    let client = Arc::new(TurnGatedClient {
        starts: Arc::new(Mutex::new(Vec::new())),
        inputs: Arc::new(Mutex::new(Vec::new())),
        turns: Arc::new(Mutex::new(VecDeque::from([
            // Turn 1: agent submits `done`.
            vec![tool("done-1", "done", json!({"summary":"first submission"}))],
            // Boundary ack finishes Turn 1 cleanly.
            vec![finish()],
            // Turn 2: after proposal cleared (e.g. request_revision changed with empty pending_input),
            // agent must receive a continuation message so Turn 2 starts and completes.
            vec![tool("done-2", "done", json!({"summary":"second submission"}))],
            vec![finish()],
        ]))),
    });

    let mut executor = Executor::new(
        client.clone(),
        ModelId::new("agent"),
        work.path().into(),
        "test role".into(),
        vec![],
    );

    // Step 1: `done` runs acknowledge_boundary -> live session is now idle (turn_active=false).
    let (plan1, _) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        executor.decide_step(None),
    )
    .await
    .expect("first turn must not hang")
    .unwrap();
    assert!(matches!(plan1.steps.as_slice(), [ExecutorStep::Done { summary, .. }] if summary == "first submission"));

    // Simulate orchestrator clearing proposal and looping back with no pending_input / no pending_call.
    let (plan2, _) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        executor.decide_step(None),
    )
    .await
    .expect("empty follow-up on live idle session must not deadlock")
    .unwrap();
    assert!(matches!(plan2.steps.as_slice(), [ExecutorStep::Done { summary, .. }] if summary == "second submission"));

    assert_eq!(client.starts.lock().unwrap().len(), 1, "must reuse the live session");
    let inputs = client.inputs.lock().unwrap();
    assert!(
        inputs.iter().any(|input| matches!(
            input,
            AgentInput::Message { text, .. } if text == "Continue from the current state."
        )),
        "expected continuation message on empty follow-up, got: {inputs:?}"
    );
}

#[tokio::test]
async fn session_close_event_draining_obeys_agent_capability_flag() {
    use polaris_plugin_sdk::agent::{AgentCapabilities, AGENT_SESSION_CLOSED};

    let mut assignment = Assignment {
        session: Box::new(TransientSession {
            events: std::sync::Mutex::new(
                vec![AgentEvent::Transient {
                    kind: TransientKind::InterruptedStream,
                    message: "network reset".into(),
                    retry_after: None,
                }]
                .into(),
            ),
            fail_input: std::sync::Mutex::new(Some(AGENT_SESSION_CLOSED.into())),
        }),
        capabilities: AgentCapabilities {
            drain_events_on_session_close: false,
            ..AgentCapabilities::default()
        },
        session_key: "cap-test".into(),
        queued: VecDeque::new(),
        seen: HashSet::new(),
        failed: false,
        turn_active: true,
    };
    let err = assignment
        .input(AgentInput::Message {
            text: "ping".into(),
            images: vec![],
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err, LlmError::Provider(ref msg) if msg == AGENT_SESSION_CLOSED),
        "expected raw AGENT_SESSION_CLOSED when capability disabled, got: {err}"
    );
}

#[tokio::test]
async fn external_agent_send_update_and_commentary_continue_same_turn() {
    let (work, script, executor) = setup(vec![
        // Step 1: external CLI agent sends an immediate non-terminal estimate via MCP send_update.
        tool(
            "upd-1",
            "send_update",
            json!({"message": "初步猜测是路径配置问题（猜测，正在核实），我先读 README。"}),
        ),
        // Step 2: still in the same turn, agent emits accompanying text before calling read.
        AgentEvent::Text("正在读取 README 核对具体内容。".into()),
        tool(
            "read-1",
            "read",
            json!({"file": "README.md", "intent": "verify readme"}),
        ),
        // Step 3: agent finishes with done.
        tool("done-1", "done", json!({"summary": "已核实 README 内容为 hello。"})),
        finish(),
    ]);
    let mut executor = executor.with_role(AgentRole::Assistant);
    std::fs::write(work.path().join("README.md"), "hello").unwrap();

    // Step 1: send_update must NOT close the turn and must produce a public Reply.
    let (mut plan1, _) = executor.decide_step(None).await.unwrap();
    assert!(plan1.assistant_text.is_none());
    assert!(matches!(
        plan1.steps.as_slice(),
        [ExecutorStep::SendUpdate { message }] if message.contains("初步猜测")
    ));
    let ev1 = executor.execute_step(plan1.steps.remove(0), None).await.unwrap();
    assert!(matches!(
        ev1.kind,
        EventKind::SelfReport { ref current_action, self_assessment: None, .. }
            if current_action.contains("初步猜测")
    ));
    assert_eq!(
        executor.latest_chat(),
        Some((
            polaris_core::ChatKind::Reply,
            "初步猜测是路径配置问题（猜测，正在核实），我先读 README。".into()
        ))
    );

    // Step 2: tool result delivered back in the same session, and accompanying text becomes assistant_text.
    let (mut plan2, _) = executor.decide_step(None).await.unwrap();
    assert_eq!(
        plan2.assistant_text.as_deref(),
        Some("正在读取 README 核对具体内容。")
    );
    assert!(matches!(plan2.steps.as_slice(), [ExecutorStep::Read { .. }]));
    executor.execute_step(plan2.steps.remove(0), None).await.unwrap();

    // Step 3: done closes the turn normally.
    let (plan3, _) = executor.decide_step(None).await.unwrap();
    assert!(matches!(
        plan3.steps.as_slice(),
        [ExecutorStep::Done { summary, .. }] if summary.contains("hello")
    ));

    assert_eq!(script.assignments.lock().unwrap().len(), 1);
    let inputs = script.replies.lock().unwrap();
    assert!(
        inputs.iter().any(|input| matches!(
            input,
            AgentInput::ToolResult { call_id, content, is_error: false, .. }
                if call_id == "upd-1" && content.contains("(update sent to user; continue working)")
        )),
        "expected non-terminal tool result for send_update, got: {inputs:?}"
    );
}
