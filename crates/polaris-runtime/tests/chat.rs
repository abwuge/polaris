use async_trait::async_trait;
use polaris_core::*;
use polaris_runtime::{
    chat::{respond_pending, scoped_client},
    llm::*,
    Store,
};
use serde_json::json;
use std::sync::{Arc, Mutex};
use uuid::Uuid;
struct Capture {
    requests: Mutex<Vec<LlmRequest>>,
    reply: serde_json::Value,
}
#[async_trait]
impl LlmClient for Capture {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(request);
        Ok(LlmResponse { tool_calls: vec![], replay: None,
            text: self.reply.to_string(),
            usage: TokenUsage {
                input_tokens: 7,
                output_tokens: 3,
                ..TokenUsage::default()
            },
        })
    }
}
fn capture(reply: serde_json::Value) -> Arc<Capture> {
    Arc::new(Capture {
        requests: Mutex::new(vec![]),
        reply,
    })
}
struct Team {
    task: TaskId,
    root: AgentId,
    left: AgentId,
    right: AgentId,
    quality: AgentId,
}
async fn team(store: &Store) -> Team {
    let goal = Goal {
        id: GoalId::new(),
        text: "task".into(),
    };
    store.put_goal(&goal).await.unwrap();
    let task = TaskId::new();
    store
        .put_task(
            &TaskState {
                id: task,
                goal_id: goal.id,
                status: TaskStatus::Running,
            },
            "/tmp",
        )
        .await
        .unwrap();
    let root = AgentId::new();
    let left = AgentId::new();
    let right = AgentId::new();
    let quality = AgentId::new();
    for (id, role, parent, title) in [
        (root, AgentRole::Assistant, None, "root"),
        (left, AgentRole::Executor, Some(root), "left"),
        (right, AgentRole::Executor, Some(root), "right"),
        (quality, AgentRole::QualityGate, None, "quality"),
    ] {
        store
            .put_agent(&AgentNode {
                id,
                task_id: task,
                parent_id: parent,
                role,
                model_binding: None,
                title: title.into(),
                instruction: title.into(),
                verification: None,
                status: AgentStatus::Running,
                wait_reason: None,
                wait_target: None,
                result: String::new(),
            })
            .await
            .unwrap();
    }
    Team {
        task,
        root,
        left,
        right,
        quality,
    }
}
fn request() -> LlmRequest {
    LlmRequest { tools: vec![], replay: None,
        context_items: vec![],
        prompt_cache_key: None,
        model: "mock".into(),
        system: None,
        messages: vec![],
        temperature: None,
        max_tokens: None,
    }
}
#[tokio::test]
async fn addressed_chat_is_durable_idempotent_and_distinguishes_workers_with_same_role() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Arc::new(Store::open(&path).await.unwrap());
    let t = team(&store).await;
    let default = store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "progress".into(),
            vec![],
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(default.recipients, vec![t.root]);
    let private = store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "private-left-instruction".into(),
            vec![t.left],
            false,
            None,
        )
        .await
        .unwrap();
    store
        .send_user_message(
            t.task,
            private.id,
            private.content.clone(),
            private.recipients.clone(),
            false,
            None,
        )
        .await
        .unwrap();
    assert!(store
        .send_user_message(
            t.task,
            private.id,
            "changed".into(),
            vec![t.right],
            false,
            None
        )
        .await
        .is_err());
    let reopened = Store::open(&path).await.unwrap();
    assert_eq!(reopened.agents(t.task).await.unwrap().len(), 4);
    assert_eq!(reopened.chat_messages(t.task).await.unwrap().len(), 2);
    let model = capture(json!({"reply":"received","handoffs":[]}));
    let inner: Arc<dyn LlmClient> = model.clone();
    for id in [t.left, t.right, t.quality] {
        scoped_client(inner.clone(), store.clone(), t.task, id)
            .complete(request())
            .await
            .unwrap();
    }
    let calls = model.requests.lock().unwrap();
    assert!(calls[0]
        .messages
        .iter()
        .any(|m| m.content.contains("private-left-instruction")));
    assert!(calls[1].messages.is_empty());
    assert!(calls[2].messages.is_empty());
}
#[tokio::test]
async fn new_user_guidance_appends_to_an_execution_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("db")).await.unwrap());
    let t = team(&store).await;
    let model = capture(json!({"reply": "received", "handoffs": []}));
    let scoped = scoped_client(model.clone(), store.clone(), t.task, t.left);
    let mut current = request();
    current.prompt_cache_key = Some("execution".into());
    current.messages.push(Message {
        role: Role::User,
        images: Vec::new(),
        content: "goal".into(),
    });

    for instruction in ["first correction", "second correction"] {
        store
            .send_user_message(
                t.task,
                Uuid::new_v4(),
                instruction.into(),
                vec![t.left],
                false,
                None,
            )
            .await
            .unwrap();
        scoped.complete(current.clone()).await.unwrap();
        current.messages.push(Message {
            role: Role::User,
            images: Vec::new(),
            content: "tool observation".into(),
        });
    }

    let calls = model.requests.lock().unwrap();
    let previous = calls[0].response_input();
    let latest = calls[1].response_input();
    assert!(latest.starts_with(&previous));
    let appended = latest.last().unwrap()["content"].as_str().unwrap();
    assert!(appended.contains("second correction"));
    assert!(!appended.contains("first correction"));
}

#[tokio::test]
async fn quality_history_survives_reopen_outside_recent_window() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).await.unwrap();
    let t = team(&store).await;
    let other = team(&store).await;
    let start = store.last_event_seq(t.task).await.unwrap().0;
    let activity = |role| EventKind::RoleActivity {
        role, status: RoleStatus::Completed, model: "test".into(), model_binding: None,
        summary: "summary only".into(), input_tokens: 0, output_tokens: 0,
        cached_input_tokens: None,
    };
    let review = |passed| EventKind::QualityReview {
        subject: t.root, passed, reason: "review reason".into(),
        criteria: vec![], checks: vec![], evidence: vec![],
    };
    for (i, kind) in [activity(AgentRole::QualityGate), review(false),
        activity(AgentRole::Assistant), review(true), activity(AgentRole::Assistant)]
        .into_iter().enumerate()
    {
        store.append_event(&Event {
            task_id: t.task, seq: EventSeq(start + i as u64 + 1), timestamp: chrono::Utc::now(),
            agent_id: Some(t.quality), kind, executor_intent: None,
        }).await.unwrap();
    }
    drop(store);
    let reopened = Store::open(&path).await.unwrap();
    let snapshot = reopened.recent_events(t.task, 2).await.unwrap();
    assert_eq!(snapshot.iter().map(|e| e.seq.0 - start).collect::<Vec<_>>(), [1, 2, 4, 5]);
    assert!(matches!(snapshot[1].kind, EventKind::QualityReview { passed: false, .. }));
    assert!(matches!(snapshot[2].kind, EventKind::QualityReview { passed: true, .. }));
    assert!(reopened.recent_events(other.task, 2).await.unwrap().iter().all(|e| e.agent_id != Some(t.quality)));
}

#[tokio::test]
async fn broadcast_requires_confirmation_and_cannot_address_other_task_members() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db")).await.unwrap();
    let t = team(&store).await;
    let other = team(&store).await;
    assert!(store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "x".into(),
            vec![other.root],
            false,
            None
        )
        .await
        .is_err());
    assert!(store
        .send_user_message(t.task, Uuid::new_v4(), "x".into(), vec![], true, None)
        .await
        .is_err());
    assert!(store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "x".into(),
            vec![t.root, t.left, t.right, t.quality],
            false,
            None
        )
        .await
        .is_err());
    let message = store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "x".into(),
            vec![],
            true,
            Some("YES"),
        )
        .await
        .unwrap();
    assert_eq!(message.recipients.len(), 4);
}
#[tokio::test]
async fn explicit_handoffs_follow_parent_child_edges_and_do_not_forward_private_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("db")).await.unwrap());
    let t = team(&store).await;
    store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "private root discussion".into(),
            vec![],
            false,
            None,
        )
        .await
        .unwrap();
    let model: Arc<dyn LlmClient> = capture(
        json!({"reply":"will delegate","handoffs":[{"recipients":[t.left],"content":"implement bounded instruction"}]}),
    );
    respond_pending(&store, t.task, t.root, &model, &"mock".into())
        .await
        .unwrap();
    let observer = capture(json!({"ok":true}));
    let inner: Arc<dyn LlmClient> = observer.clone();
    scoped_client(inner, store.clone(), t.task, t.left)
        .complete(request())
        .await
        .unwrap();
    let prompt = observer.requests.lock().unwrap()[0].messages[0]
        .content
        .clone();
    assert!(prompt.contains("implement bounded instruction"));
    assert!(!prompt.contains("private root discussion"));
    // A handoff is now a durable addressed request. Settle it before sending
    // the next request; responding once must not skip the earlier handoff.
    let handoff = store.chat_messages(t.task).await.unwrap().into_iter()
        .find(|m|m.kind==ChatKind::Handoff && m.content=="implement bounded instruction").unwrap();
    assert_eq!(handoff.deliveries[0].status, DeliveryStatus::Processing);
    let ack: Arc<dyn LlmClient> = capture(json!({"reply":"received","handoffs":[]}));
    respond_pending(&store,t.task,t.left,&ack,&"mock".into()).await.unwrap();
    let sibling = store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "tell right".into(),
            vec![t.left],
            false,
            None,
        )
        .await
        .unwrap();
    let bad: Arc<dyn LlmClient> = capture(
        json!({"reply":"forwarding","handoffs":[{"recipients":[t.right],"content":"sibling command"}]}),
    );
    respond_pending(&store, t.task, t.left, &bad, &"mock".into())
        .await
        .unwrap();
    let messages = store.chat_messages(t.task).await.unwrap();
    let status = &messages
        .iter()
        .find(|m| m.id == sibling.id)
        .unwrap()
        .deliveries[0];
    assert_eq!(status.status, DeliveryStatus::Failed);
    assert!(!messages.iter().any(|m| m.content == "sibling command"));
}
#[tokio::test]
async fn completion_is_atomic_with_delivery_and_latest_user_revision() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db")).await.unwrap();
    let t = team(&store).await;
    let first = store
        .send_user_message(t.task, Uuid::new_v4(), "first".into(), vec![], false, None)
        .await
        .unwrap();
    let reviewed = store.latest_user_message(t.task).await.unwrap();
    let late = store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "late".into(),
            vec![t.left],
            false,
            None,
        )
        .await
        .unwrap();
    assert!(!store
        .complete_task_after_chat(t.task, reviewed, t.root, "done")
        .await
        .unwrap());
    let latest = store.latest_user_message(t.task).await.unwrap();
    assert!(!store
        .complete_task_after_chat(t.task, latest, t.root, "done")
        .await
        .unwrap());
    assert_eq!(
        store
            .pending_chat(t.task, t.root)
            .await
            .unwrap()
            .unwrap()
            .id,
        first.id
    );
    store.finish_delivery(late.id, t.left, None).await.unwrap();
    assert!(store
        .complete_task_after_chat(
            t.task,
            store.latest_user_message(t.task).await.unwrap(),
            t.root,
            "done",
        )
        .await
        .unwrap());
    let messages = store.chat_messages(t.task).await.unwrap();
    assert_eq!(
        messages
            .iter()
            .find(|message| message.id == first.id)
            .unwrap()
            .deliveries[0]
            .status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.kind == ChatKind::Delivery)
            .count(),
        1
    );
}
#[tokio::test]
async fn failed_reply_and_task_end_set_delivery_status_without_claiming_execution() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("db")).await.unwrap());
    let t = team(&store).await;
    let bad = store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "question".into(),
            vec![t.left],
            false,
            None,
        )
        .await
        .unwrap();
    let model: Arc<dyn LlmClient> = capture(json!({"invalid":true}));
    let (_, usage) = respond_pending(&store, t.task, t.left, &model, &"mock".into())
        .await
        .unwrap();
    assert_eq!(usage.total(), 10);
    let pending = store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "pending".into(),
            vec![t.right],
            false,
            None,
        )
        .await
        .unwrap();
    store
        .finish_task_and_pending_chat(t.task, TaskStatus::Aborted)
        .await
        .unwrap();
    let changes = store.chat_since(t.task, bad.seq, &[bad.id]).await.unwrap();
    assert_eq!(
        changes.iter().map(|m| m.id).collect::<Vec<_>>(),
        [bad.id, pending.id]
    );
    assert_eq!(changes[0].deliveries[0].status, DeliveryStatus::Failed);
    assert!(store
        .chat_since(t.task, pending.seq, &[])
        .await
        .unwrap()
        .is_empty());
    let messages = store.chat_messages(t.task).await.unwrap();
    assert_eq!(messages.iter().find(|m| m.id == bad.id).unwrap().deliveries[0].status, DeliveryStatus::Failed);
    assert_eq!(messages.iter().find(|m| m.id == pending.id).unwrap().deliveries[0].status, DeliveryStatus::Interrupted);
    assert!(store.tasks_with_pending_chat().await.unwrap().is_empty());
    // A late response cannot mark an interrupted request delivered.
    store.finish_delivery(pending.id, t.right, None).await.unwrap();
    assert_eq!(store.chat_messages(t.task).await.unwrap().iter().find(|m| m.id == pending.id).unwrap().deliveries[0].status, DeliveryStatus::Interrupted);
}

#[tokio::test]
async fn removing_a_closed_conversation_deletes_only_its_task_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).await.unwrap();
    let removed = team(&store).await;
    let kept = team(&store).await;

    for task in [removed.task, kept.task] {
        store
            .send_user_message(
                task,
                Uuid::new_v4(),
                "user message".into(),
                vec![],
                false,
                None,
            )
            .await
            .unwrap();
        store.put_progress(task, 1, 10, 2, 5).await.unwrap();
    }

    assert!(store.delete_task(removed.task).await.is_err());
    assert_eq!(store.chat_messages(removed.task).await.unwrap().len(), 1);
    store
        .set_task_status(removed.task, TaskStatus::Succeeded)
        .await
        .unwrap();
    store.delete_task(removed.task).await.unwrap();
    store.delete_task(removed.task).await.unwrap();

    let reopened = Store::open(&path).await.unwrap();
    assert_eq!(reopened.list_tasks().await.unwrap().len(), 1);
    assert!(reopened.get_task(removed.task).await.is_err());
    assert!(reopened
        .chat_messages(removed.task)
        .await
        .unwrap()
        .is_empty());
    assert!(reopened.agents(removed.task).await.unwrap().is_empty());
    assert!(reopened.get_progress(removed.task).await.unwrap().is_none());
    assert_eq!(reopened.chat_messages(kept.task).await.unwrap().len(), 1);
}

#[tokio::test]
async fn image_only_direct_message_reaches_only_the_addressed_worker() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).await.unwrap();
    let t = team(&store).await;
    let image = ImageAttachment {
        mime: ImageMime::Png,
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".into(),
    };
    let id = Uuid::new_v4();
    store
        .submit_user_message(
            polaris_runtime::chat::UserMessage {
                task: t.task,
                id,
                content: String::new(),
                recipients: vec![t.left],
                broadcast: false,
                confirmation: None,
                private: true,
                quote: None,
                images: vec![image.clone()],
                files: Vec::new(),
            },
        )
        .await
        .unwrap();
    drop(store);

    let store = Arc::new(Store::open(&path).await.unwrap());
    assert_eq!(
        store
            .pending_chat(t.task, t.left)
            .await
            .unwrap()
            .unwrap()
            .images.as_slice(),
        std::slice::from_ref(&image)
    );
    let captured = capture(json!({ "reply": "seen", "handoffs": [] }));
    for role in [t.right, t.root, t.quality, t.left] {
        scoped_client(captured.clone(), store.clone(), t.task, role)
            .complete(request())
            .await
            .unwrap();
    }
    let client: Arc<dyn LlmClient> = captured.clone();
    assert!(
        respond_pending(&store, t.task, t.left, &client, &"mock".into())
            .await
            .unwrap()
            .0
    );
    let requests = captured.requests.lock().unwrap();
    assert!(requests[..3].iter().all(|request| !request.has_images()));
    assert!(requests[3..].iter().all(|request| request
        .messages
        .iter()
        .any(|message| message.images == [image.clone()])));
}

#[tokio::test]
async fn chat_is_read_while_model_is_running_and_still_awaits_a_reply() {
    struct Paused {
        started: tokio::sync::Notify,
        resume: tokio::sync::Notify,
    }
    #[async_trait]
    impl LlmClient for Paused {
        async fn complete(&self, _request: LlmRequest) -> Result<LlmResponse, LlmError> {
            self.started.notify_one();
            self.resume.notified().await;
            Ok(LlmResponse { tool_calls: vec![], replay: None,
                text: json!({"reply":"confirmed","handoffs":[]}).to_string(),
                usage: TokenUsage::default(),
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("db")).await.unwrap());
    let t = team(&store).await;
    let message = store
        .send_user_message(
            t.task,
            Uuid::new_v4(),
            "progress".into(),
            vec![t.root, t.left],
            false,
            None,
        )
        .await
        .unwrap();
    let before = store.chat_signature(t.task).await.unwrap();
    let provider = Arc::new(Paused {
        started: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
    });
    let scoped = scoped_client(provider.clone(), store.clone(), t.task, t.root);
    let completing = tokio::spawn(async move { scoped.complete(request()).await });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        provider.started.notified(),
    )
    .await
    .unwrap();
    let observed = store.chat_messages(t.task).await.unwrap();
    let deliveries = &observed
        .iter()
        .find(|row| row.id == message.id)
        .unwrap()
        .deliveries;
    let status = |role| {
        deliveries
            .iter()
            .find(|delivery| delivery.role == role)
            .unwrap()
            .status
    };
    assert_eq!(status(t.root), DeliveryStatus::Processing);
    assert_eq!(status(t.left), DeliveryStatus::Pending);
    assert_ne!(before, store.chat_signature(t.task).await.unwrap());
    assert_eq!(
        store
            .pending_chat(t.task, t.root)
            .await
            .unwrap()
            .unwrap()
            .id,
        message.id
    );
    assert_eq!(store.tasks_with_pending_chat().await.unwrap(), vec![t.task]);
    provider.resume.notify_one();
    completing.await.unwrap().unwrap();
    let client: Arc<dyn LlmClient> = capture(json!({"reply":"confirmed","handoffs":[]}));
    respond_pending(&store, t.task, t.root, &client, &"mock".into())
        .await
        .unwrap();
    assert!(store.pending_chat(t.task, t.root).await.unwrap().is_none());
    let observed = store.chat_messages(t.task).await.unwrap();
    assert!(observed.iter().any(|row| row.reply_to == Some(message.id)));
}

#[tokio::test]
async fn reply_prompt_contains_only_role_scoped_evidence_and_authorized_roster() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("db")).await.unwrap());
    let t = team(&store).await;
    let (state, _) = store.get_task(t.task).await.unwrap();
    let mut goal = store.get_goal(state.goal_id).await.unwrap();
    goal.text = "ROOT_PRIVATE_GOAL_SENTINEL".into();
    store.put_goal(&goal).await.unwrap();
    // Parent/other-role metadata is a separate negative control.
    let mut sibling = store.agent(t.task, t.right).await.unwrap();
    sibling.result = "SIBLING_RESULT_SENTINEL".into();
    sibling.instruction = "SIBLING_INSTRUCTION_SENTINEL".into();
    sibling.status = AgentStatus::Succeeded;
    store.put_agent(&sibling).await.unwrap();
    let mut root = store.agent(t.task, t.root).await.unwrap();
    root.instruction = goal.text;
    root.result = "PARENT_PRIVATE_RESULT_SENTINEL".into();
    store.put_agent(&root).await.unwrap();
    store.send_user_message(t.task, Uuid::new_v4(), "What is your progress?".into(), vec![t.left], false, None).await.unwrap();
    let observer = capture(json!({"reply":"my own progress","handoffs":[]}));
    let client: Arc<dyn LlmClient> = observer.clone();
    respond_pending(&store,t.task,t.left,&client,&"mock".into()).await.unwrap();
    let requests = observer.requests.lock().unwrap();
    let prompt = serde_json::to_string(&requests[0]).unwrap();
    for secret in ["SIBLING_RESULT_SENTINEL","SIBLING_INSTRUCTION_SENTINEL","PARENT_PRIVATE_RESULT_SENTINEL","ROOT_PRIVATE_GOAL_SENTINEL"] {
        assert!(!prompt.contains(secret), "unaddressed data reached model: {secret}");
    }
    assert!(!prompt.contains(&t.right.to_string()));
    assert!(prompt.contains(&t.root.to_string()));
}

#[tokio::test]
async fn historical_member_action_request_stays_interrupted() {
    let dir=tempfile::tempdir().unwrap();
    let store=Arc::new(Store::open(dir.path().join("db")).await.unwrap());
    let t=team(&store).await;
    store.set_task_status(t.task,TaskStatus::Succeeded).await.unwrap();
    let message=store.send_user_message(t.task,Uuid::new_v4(),"Create a new file.".into(),vec![t.left],false,None).await.unwrap();
    let model:Arc<dyn LlmClient>=capture(json!({"reply":"This requires resuming execution.","handoffs":[],"blocked_reason":"Cannot write from historical chat."}));
    respond_pending(&store,t.task,t.left,&model,&"mock".into()).await.unwrap();
    let messages=store.chat_messages(t.task).await.unwrap();
    let d=&messages.iter().find(|m|m.id==message.id).unwrap().deliveries[0];
    assert_eq!(d.status,DeliveryStatus::Interrupted);
    assert!(d.error.as_deref().unwrap().contains("Cannot write"));
    assert!(messages.iter().any(|m|m.reply_to==Some(message.id)));
    assert!(store.pending_chat(t.task,t.left).await.unwrap().is_none());
}
