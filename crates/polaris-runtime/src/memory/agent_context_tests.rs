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
        fork_from: None,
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
        images: Vec::new(),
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
    REQUESTED_MEMORY
        .scope(None, session.input(receipt))
        .await
        .unwrap();
    assert_eq!(script.replies.lock().unwrap().len(), 2);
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
async fn tool_feedback_does_not_block_on_catalog_refresh() {
    use crate::llm::models::{ModelProvider, Models};
    use crate::llm::pipeline::TurnPipeline;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Catalog(AtomicUsize);

    #[async_trait::async_trait]
    impl ModelProvider for Catalog {
        fn protocols(&self) -> Vec<&str> { vec!["test"] }
        async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
            unreachable!()
        }
        async fn models(&self, _: &ProviderProfile) -> anyhow::Result<Vec<ModelOption>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(vec![serde_json::from_value(json!({"id":"test","name":"fixture"}))?])
        }
    }

    let (dir, service, _) = setup().await;
    let store = service.store.clone();
    let catalog = Arc::new(Catalog(AtomicUsize::new(0)));
    let models = Arc::new(Models::new(store.clone(), vec![catalog.clone()]));
    let service = service.with_models(models.clone());
    store.put_provider(&ProviderProfile {
        id: "selected".into(), protocol: "test".into(), name: "Connection".into(),
        default_model: "test".into(), endpoint: String::new(), model_catalog_url: None,
    }).await.unwrap();
    let mut app = store.load_app_settings().await.unwrap();
    app.primary_provider = "selected".into();
    app.tuning.catalog_ttl_secs = 0;
    store.save_app_settings(&app).await.unwrap();
    let task = store.queue_task("native".into(), dir.path().to_str().unwrap(), true).await.unwrap();
    let root = store.agents(task).await.unwrap().remove(0);

    // Binding has already attempted discovery. Missing advertised limits
    // are a valid result, not an instruction to retry before every callback.
    assert!(models.limits_for_profile("selected", "test").await.is_none());
    assert_eq!(catalog.0.load(Ordering::SeqCst), 1);
    let script = Script::new(vec![vec![]]);
    let client = TurnPipeline::role(
        script.clone(), store, task, root.role, root.id, Some(service), None, None,
    );
    let session = REQUESTED_MEMORY.scope(None, client.agent().unwrap().start(assignment())).await.unwrap();
    for n in 0..6 {
        let receipt = AgentInput::ToolResult {
            call_id: format!("r{n}"), content: "next result".into(), images: Vec::new(), is_error: false,
        };
        REQUESTED_MEMORY.scope(None, session.input(receipt)).await.unwrap();
    }
    assert_eq!(script.replies.lock().unwrap().len(), 6);
    assert_eq!(catalog.0.load(Ordering::SeqCst), 1);
    // A new binding still sees the configured TTL.
    models.limits_for_profile("selected", "test").await;
    assert_eq!(catalog.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn role_and_chat_recall_use_the_selected_profiles_limits() {
    use crate::llm::pipeline::TurnPipeline;
    let (dir, service, prior) = setup().await;
    let workspace = dir.path().to_str().unwrap();
    let store = &service.store;
    let source = store.memory_evidence(prior, "user_statement", "fixture").await.unwrap();
    store.memory_commit(record(workspace, source.id), 0, "user", "fixture").await.unwrap();

    for chat in [false, true] {
        let task = store.queue_task("rust memory recall".into(), workspace, true).await.unwrap();
        let root = store.agents(task).await.unwrap().remove(0);
        let capture = Arc::new(Capture(Mutex::new(vec![])));
        for input in [1, 64_000] {
            // The same model ID can be rebound to a different connection.
            let limits = Some(ModelLimits { input: Some(input), ..Default::default() });
            let client = if chat {
                service.enrich(capture.clone(), task, root.role, root.id, limits)
            } else {
                TurnPipeline::role(
                    capture.clone(), store.clone(), task, root.role, root.id,
                    Some(service.clone()), None, limits,
                )
            };
            client.complete(request()).await.unwrap();
        }
        let calls = capture.0.lock().unwrap();
        let sent = calls.iter().map(|request| {
            request.messages.iter().any(|message| message.content.contains("cargo check"))
        }).collect::<Vec<_>>();
        assert_eq!(sent, [false, true], "chat={chat}");
    }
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

    let script = Script::new(vec![vec![], vec![], vec![]]);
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
    let receipt = AgentInput::ToolResult { call_id: "read".into(), content: "lookup".into(), images: Vec::new(), is_error: false };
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

    // Disabling memory later preserves the persisted native session and cursors
    // instead of wiping context, while stopping new recall injection.
    store.set_memory_task_enabled(task, false).await.unwrap();
    let resumed = REQUESTED_MEMORY
        .scope(None, agent.start(request(true)))
        .await
        .unwrap();
    drop(resumed);
    assert_eq!(script.assignments.lock().unwrap().len(), 3);
    assert!(script.forgotten.lock().unwrap().is_empty());
    assert!(store.has_context_state(task, root.id, "agent-cursors").await.unwrap());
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
        let AgentInput::Message { text, .. } = input else {
            panic!("unexpected call")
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
    store.send_user_message(task, Uuid::new_v4(), "still forward".into(), vec![root.id], false, None)
        .await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), REQUESTED_MEMORY.scope(None, session.poll()))
        .await.unwrap().unwrap();
    assert_eq!(waiting.received.lock().unwrap().len(), 2);
    assert!(waiting.received.lock().unwrap()[1].contains("still forward"));
    assert!(store.has_context_state(task, root.id, "agent-cursors").await.unwrap());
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
