use super::*;
use crate::executor::{MemoryLookup, REQUESTED_MEMORY};
use crate::llm::agent_evidence::fixture::Script;
use polaris_plugin_sdk::agent::{AgentAssignment, AgentInput};

fn assignment() -> AgentAssignment {
    AgentAssignment {
        goal: "compare measurement logs".into(),
        instructions: "Use only authorized records.".into(),
        images: vec![],
        model: ModelId::new("test"),
        tools: vec![json!({"type": "function", "name": "recall"})],
        session_key: None,
        resume: false,
    }
}

#[tokio::test]
async fn agent_recall_is_scoped_and_revocation_stops_the_existing_session() {
    let (ws, service, task) = setup().await;
    let evidence = service
        .store
        .memory_evidence(task, "user_statement", "fixture")
        .await
        .unwrap();
    let mut entry = record(ws.path().to_str().unwrap(), evidence.id);
    entry.title = "sapphire".into();
    entry.paths.clear();
    entry.content = "sapphire isotope correction 34".into();
    let saved = service
        .store
        .memory_commit(entry, 0, "user", "fixture")
        .await
        .unwrap()
        .after;
    let script = Script::new(vec![vec![], vec![]]);
    let client = service.client(script.clone(), task, AgentRole::Executor, AgentId::new());
    let agent = client.agent().unwrap();
    let session = REQUESTED_MEMORY
        .scope(None, agent.start(assignment()))
        .await
        .unwrap();
    assert!(!script.assignments.lock().unwrap()[0]
        .goal
        .contains("sapphire"));
    let lookup = MemoryLookup::Read {
        memory_id: saved.id,
        version: saved.version,
        offset: 0,
    };
    let receipt = AgentInput::ToolResult {
        call_id: "r".into(),
        content: "lookup".into(),
        is_error: false,
    };
    REQUESTED_MEMORY
        .scope(Some(lookup), session.input(receipt.clone()))
        .await
        .unwrap();
    assert!(
        matches!(&script.replies.lock().unwrap()[0], AgentInput::ToolResult { content,.. } if content.contains("sapphire isotope"))
    );
    service
        .store
        .set_memory_task_enabled(task, false)
        .await
        .unwrap();
    let error = REQUESTED_MEMORY
        .scope(None, session.input(receipt))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("权限已变更"));
    assert_eq!(script.replies.lock().unwrap().len(), 1);
    let mut next = assignment();
    next.goal = "sapphire".into();
    let _fresh = REQUESTED_MEMORY
        .scope(None, agent.start(next))
        .await
        .unwrap();
    assert!(!script.assignments.lock().unwrap()[1]
        .goal
        .contains("isotope"));
}

#[tokio::test]
async fn native_resume_keeps_the_same_guidance_and_recall_cursors() {
    use crate::llm::pipeline::{agent::AGENT_CURSORS_MISSING, TurnPipeline};

    let (dir, service, prior_task) = setup().await;
    let store = &service.store;
    let workspace = dir.path().to_str().unwrap();
    let task = store.queue_task("native".into(), workspace, true).await.unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    let source = store.memory_evidence(prior_task, "user_statement", "fixture").await.unwrap();
    let mut rule = record(workspace, source.id);
    rule.paths.clear();
    rule.content = "sapphire isotope correction 34".into();
    let rule = store.memory_commit(rule, 0, "user", "fixture").await.unwrap().after;

    let script = Script::new(vec![vec![], vec![]]);
    let client = |id| TurnPipeline::role(
        script.clone(), store.clone(), task, root.role, id, Some(service.clone()), None, None,
    );
    let key = Uuid::new_v4().to_string();
    let request = |resume| AgentAssignment {
        session_key: Some(key.clone()),
        resume,
        ..assignment()
    };
    store.send_user_message(task, Uuid::new_v4(), "prior-note".into(), vec![root.id], false, None).await.unwrap();
    let first = client(root.id);
    let session = REQUESTED_MEMORY
        .scope(None, first.agent().unwrap().start(request(false)))
        .await
        .unwrap();
    let lookup = MemoryLookup::Read { memory_id: rule.id, version: rule.version, offset: 0 };
    let receipt = AgentInput::ToolResult { call_id: "read".into(), content: "lookup".into(), is_error: false };
    REQUESTED_MEMORY.scope(Some(lookup), session.input(receipt)).await.unwrap();
    assert!(matches!(&script.replies.lock().unwrap()[0], AgentInput::ToolResult { content, .. }
        if content.contains("sapphire isotope")));
    drop(session);
    drop(first);

    // A different role or an old close cannot access or erase this window.
    let other = client(AgentId::new());
    let denied = other.agent().unwrap().start(request(true)).await.err().unwrap();
    assert_eq!(denied.to_string(), AGENT_CURSORS_MISSING);
    other.agent().unwrap().forget(&key).await.unwrap();
    let restarted = client(root.id);
    let agent = restarted.agent().unwrap();
    agent.forget("unrelated").await.unwrap();
    assert!(script.forgotten.lock().unwrap().is_empty());
    store.send_user_message(task, Uuid::new_v4(), "latest-note".into(), vec![root.id], false, None).await.unwrap();
    let session = REQUESTED_MEMORY.scope(None, agent.start(request(true))).await.unwrap();
    drop(session);
    {
        let calls = script.assignments.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].goal.contains("prior-note"));
        assert!(calls[1].resume);
        assert_eq!(calls[0].session_key, calls[1].session_key);
        assert_eq!(calls[1].goal.matches("latest-note").count(), 1);
        assert!(!calls[1].goal.contains("prior-note"));
        assert!(!calls[1].goal.contains("sapphire isotope"));
    }
    let cursors = store.context_state::<Value>(task, root.id, "agent-cursors").await.unwrap().unwrap();
    assert_eq!(cursors["cursors"].as_object().unwrap().len(), 2);

    // Authorization must be checked against the original memory cursor.
    store.set_memory_task_enabled(task, false).await.unwrap();
    let error = REQUESTED_MEMORY.scope(None, agent.start(request(true))).await.err().unwrap();
    assert!(error.to_string().contains("权限已变更"));
    assert_eq!(script.assignments.lock().unwrap().len(), 2);
    assert_eq!(*script.forgotten.lock().unwrap(), [key]);
    assert!(!store.has_context_state(task, root.id, "agent-cursors").await.unwrap());
}

#[derive(Clone, Default)]
struct Waiting {
    received: Arc<Mutex<Vec<String>>>,
    wake: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl LlmClient for Waiting {
    fn agent(&self) -> Option<&dyn polaris_plugin_sdk::agent::AgentClient> {
        Some(self)
    }
    async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
        panic!("no inference")
    }
}

#[async_trait::async_trait]
impl polaris_plugin_sdk::agent::AgentClient for Waiting {
    async fn start(
        &self,
        assignment: AgentAssignment,
    ) -> anyhow::Result<Box<dyn polaris_plugin_sdk::agent::AgentSession>> {
        self.received.lock().unwrap().push(assignment.goal);
        Ok(Box::new(self.clone()))
    }
}

#[async_trait::async_trait]
impl polaris_plugin_sdk::agent::AgentSession for Waiting {
    async fn input(&self, input: AgentInput) -> anyhow::Result<()> {
        let text = match input {
            AgentInput::Message { text, .. } => text,
            AgentInput::ToolResult { content, .. } => {
                self.received.lock().unwrap().push(content);
                return Ok(());
            }
        };
        self.received.lock().unwrap().push(text);
        self.wake.notify_one();
        Ok(())
    }
    async fn poll(&self) -> anyhow::Result<Vec<polaris_plugin_sdk::agent::AgentEvent>> {
        self.wake.notified().await;
        Ok(vec![crate::llm::agent_evidence::fixture::finish()])
    }
}

#[tokio::test]
async fn steering_a_live_session_rechecks_revoked_memory_before_sending() {
    let (dir, service, prior) = setup().await;
    let store = &service.store;
    let workspace = dir.path().to_str().unwrap();
    let task = store.queue_task("test".into(), workspace, true).await.unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    let source = store.memory_evidence(prior, "user_statement", "fixture").await.unwrap();
    let mut rule = record(workspace, source.id);
    rule.paths.clear();
    rule.content = "previously authorized evidence".into();
    let saved = store.memory_commit(rule, 0, "user", "fixture").await.unwrap().after;
    let waiting = Arc::new(Waiting::default());
    let client = crate::llm::pipeline::TurnPipeline::role(
        waiting.clone(), store.clone(), task, root.role, root.id, Some(service.clone()), None, None,
    );
    let lookup = MemoryLookup::Read { memory_id: saved.id, version: saved.version, offset: 0 };
    let start = AgentAssignment { session_key: Some(Uuid::new_v4().to_string()), ..assignment() };
    let session = REQUESTED_MEMORY.scope(Some(lookup), client.agent().unwrap().start(start)).await.unwrap();
    assert!(waiting.received.lock().unwrap()[0].contains("previously authorized evidence"));
    store.set_memory_task_enabled(task, false).await.unwrap();
    store.send_user_message(task, Uuid::new_v4(), "do not forward".into(), vec![root.id], false, None)
        .await.unwrap();
    let error = tokio::time::timeout(Duration::from_secs(3), REQUESTED_MEMORY.scope(None, session.poll()))
        .await.unwrap().unwrap_err();
    assert!(error.to_string().contains("权限已变更"));
    assert_eq!(waiting.received.lock().unwrap().len(), 1);
    assert!(!store.has_context_state(task, root.id, "agent-cursors").await.unwrap());
    assert!(store.pending_chat(task, root.id).await.unwrap().is_some());
}

#[tokio::test]
async fn addressed_messages_steer_the_live_session_once_and_in_order() {
    let (dir, service, _) = setup().await;
    let store = &service.store;
    let task = store
        .queue_task("first".into(), dir.path().to_str().unwrap(), false)
        .await
        .unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    let mut child = root.clone();
    child.parent_id = Some(root.id);
    child.id = AgentId::new();
    child.role = AgentRole::Executor;
    store.put_agent(&child).await.unwrap();
    let waiting = Arc::new(Waiting::default());
    let client = crate::llm::pipeline::TurnPipeline::role(
        waiting.clone(),
        store.clone(),
        task,
        root.role,
        root.id,
        Some(service.clone()),
        None,
        None,
    );
    store
        .send_user_message(
            task,
            Uuid::new_v4(),
            "prior-note".into(),
            vec![root.id],
            false,
            None,
        )
        .await
        .unwrap();
    let session = REQUESTED_MEMORY
        .scope(None, client.agent().unwrap().start(assignment()))
        .await
        .unwrap();
    store
        .send_user_message(
            task,
            Uuid::new_v4(),
            "not-for-root".into(),
            vec![child.id],
            false,
            None,
        )
        .await
        .unwrap();
    store
        .send_user_message(
            task,
            Uuid::new_v4(),
            "active-instruction".into(),
            vec![root.id],
            false,
            None,
        )
        .await
        .unwrap();
    // Draining a closed prompt must not send (or mark received) the
    // instruction that arrived while it was finishing.
    assert!(
        tokio::time::timeout(Duration::from_millis(60), session.poll())
            .await
            .is_err()
    );
    assert_eq!(waiting.received.lock().unwrap().len(), 1);
    tokio::time::timeout(
        Duration::from_secs(3),
        REQUESTED_MEMORY.scope(None, session.poll()),
    )
    .await
    .unwrap()
    .unwrap();
    let received = waiting.received.lock().unwrap();
    assert_eq!(received.len(), 2);
    assert!(received[0].contains("prior-note"));
    assert!(received[1].contains("active-instruction"));
    assert!(!received[1].contains("prior-note"));
    assert!(!received[1].contains("not-for-root"));
}

const SOURCE: &str = "Refresh zephyradapter. Refresh zephyradapter.";
const LIMIT: &str = "Package only. Keep the running service unchanged.";

async fn delivery_fixture() -> (tempfile::TempDir, Arc<MemoryService>, TaskId, AgentNode, ChatMessage) {
    let (dir, service, _) = setup().await;
    let store = &service.store;
    let ws = dir.path().to_str().unwrap();
    let prior = store.queue_task("Prior change".into(), ws, true).await.unwrap();
    let author = store.agents(prior).await.unwrap().remove(0).id;
    store.append_event(&Event {
        seq: store.last_event_seq(prior).await.unwrap().next(),
        task_id: prior, agent_id: Some(author), timestamp: Utc::now(),
        kind: EventKind::ToolCall(ToolCall {
            tool: "replace".into(), file: Some("src/old.rs".into()), lines_changed: Some(1),
            error: None, command: None, exit_code: None, required: None,
        }),
        executor_intent: None,
    }).await.unwrap();
    store.role_message(prior, author, vec![], ChatKind::Delivery,
        "Manual refresh remains outstanding.".into(), None).await.unwrap();
    store.send_user_message(prior, Uuid::new_v4(), format!("Project correction: {SOURCE}"),
        vec![author], false, None).await.unwrap();
    store.set_task_status(prior, TaskStatus::Succeeded).await.unwrap();

    let task = store.queue_task("Compare oscillator timestamps".into(), ws, true).await.unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    let mut message = store.role_draft(task, root.id, vec![], ChatKind::Tool, "updated".into(), None).await;
    store.attach_tool_step(&mut message, serde_json::from_value(json!({
        "kind":"edit", "intent":"write", "target":"src/new.rs", "lines_changed":1
    })).unwrap()).await;
    let edit = store.append_chat(message).await.unwrap();
    (dir, service, task, root, edit)
}

#[tokio::test]
async fn agent_delivery_reference_is_bound_to_the_addressed_request() {
    use crate::{acquisition::{Frame, FRAME}, chat::UserMessage, llm::pipeline::TurnPipeline};
    let (dir, service, task, root, edit) = delivery_fixture().await;
    let store = &service.store;
    let waiting = Arc::new(Waiting::default());
    let client = TurnPipeline::role(
        waiting.clone(), store.clone(), task, root.role, root.id, Some(service.clone()), None, None,
    );
    let agent = client.agent().unwrap();
    let start = || AgentAssignment { session_key: Some(Uuid::new_v4().to_string()), ..assignment() };
    let session = REQUESTED_MEMORY.scope(None, agent.start(start())).await.unwrap();
    let frame = Frame {
        workspace: dir.path().into(), need: assignment().goal, edit_receipt: Some(edit.id),
        ..Default::default()
    };
    let receipt = AgentInput::ToolResult {
        call_id: "edit".into(), content: "updated".into(), is_error: false,
    };
    FRAME.scope(frame, REQUESTED_MEMORY.scope(None, session.input(receipt.clone()))).await.unwrap();
    let review = store.delivery_review(task, None).await.unwrap().unwrap();
    // Repeated qualifying changes cannot expire an in-progress draft or
    // silently switch to a different reference.
    let mut next = edit;
    next.id = Uuid::new_v4();
    next.tool.as_mut().unwrap().target = Some("src/second.rs".into());
    store.append_chat(next).await.unwrap();
    assert_eq!(store.delivery_review(task, None).await.unwrap().unwrap().token, review.token);
    let request = UserMessage {
        task, id: Uuid::new_v4(), content: LIMIT.into(), recipients: vec![root.id],
        broadcast: false, confirmation: None, private: false, quote: None, images: vec![],
    };
    store.submit_referenced_message(request, &review.token).await.unwrap();
    let poll = || tokio::time::timeout(Duration::from_secs(3), REQUESTED_MEMORY.scope(None, session.poll()));
    poll().await.unwrap().unwrap();
    REQUESTED_MEMORY.scope(None, session.input(receipt)).await.unwrap();
    store.send_user_message(task, Uuid::new_v4(), "How is it going?".into(), vec![root.id], false, None).await.unwrap();
    assert!(poll().await.unwrap().unwrap_err().to_string().contains("权限已变更"));
    assert!(!store.has_context_state(task, root.id, "agent-cursors").await.unwrap());
    let _fresh = REQUESTED_MEMORY.scope(None, agent.start(start())).await.unwrap();
    let calls = waiting.received.lock().unwrap();
    assert_eq!(calls.len(), 5);
    assert!(calls[1].contains("delivery_scope_check") && !calls[1].contains(SOURCE));
    assert!(calls[2].contains("user_reference") && calls[2].contains(LIMIT));
    assert_eq!(calls[2].matches(SOURCE).count(), 1);
    assert!(!calls[3].contains(SOURCE));
    assert_eq!(calls[4].matches(LIMIT).count(), 1);
    assert!(calls[4].find(LIMIT).unwrap() < calls[4].find("How is it going?").unwrap());
    assert!(!calls[4].contains(SOURCE));
    assert!(!calls.iter().any(|c| c.contains(&review.token)));
}

#[tokio::test]
async fn frozen_retry_requires_the_reference_to_still_be_authorized() {
    struct Timeout {
        store: Arc<Store>,
        revoke: Option<TaskId>,
        calls: Mutex<Vec<Value>>,
    }
    #[async_trait::async_trait]
    impl LlmClient for Timeout {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let first = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(json!(request.response_input()));
                calls.len() == 1
            };
            if first {
                if let Some(task) = self.revoke {
                    self.store.set_memory_task_enabled(task, false).await.unwrap();
                }
                return Err(LlmError::Transient {
                    kind: crate::llm::TransientKind::Timeout, retry_after: Some(Duration::ZERO),
                });
            }
            Ok(LlmResponse { text: "checked".into(), replay: None, tool_calls: vec![], usage: Default::default() })
        }
    }
    for revoke in [false, true] {
        let (_dir, service, task, root, _) = delivery_fixture().await;
        let store = &service.store;
        let review = store.delivery_review(task, None).await.unwrap().unwrap();
        store.submit_referenced_message(crate::chat::UserMessage {
            task, id: Uuid::new_v4(), content: LIMIT.into(), recipients: vec![root.id],
            broadcast: false, confirmation: None, private: false, quote: None, images: vec![],
        }, &review.token).await.unwrap();
        let probe = Arc::new(Timeout { store: store.clone(), revoke: revoke.then_some(task), calls: Mutex::default() });
        let client = crate::llm::pipeline::TurnPipeline::role(
            probe.clone(), store.clone(), task, root.role, root.id, Some(service.clone()), None, None,
        );
        let mut input = request();
        input.prompt_cache_key = Some("retry".into());
        input.messages[0].content = "Check the package.".into();
        let result = client.complete(input).await;
        let calls = probe.calls.lock().unwrap();
        assert!(calls[0].to_string().contains(SOURCE));
        if revoke {
            assert!(result.unwrap_err().to_string().contains("交付参考已失效"));
            assert_eq!(calls.len(), 1);
        } else {
            assert!(result.is_ok());
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0], calls[1]);
        }
    }
}
