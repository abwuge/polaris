use crate::{
    chat::{persistent_reply_client, respond_pending, respond_pending_with_context, ReplyContext},
    llm::{
        agent_evidence::fixture::{finish, Script},
        FunctionCall, LlmClient, ModelId,
    },
    Store,
};
use polaris_core::*;
use polaris_plugin_sdk::agent::AgentEvent::{Text, Tool};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
async fn standalone_agent_handoffs_use_existing_role_edges_and_delivery_guards() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("chat.db")).await.unwrap());
    let task = store
        .queue_task("project".into(), dir.path().to_str().unwrap(), false)
        .await
        .unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    let worker = AgentId::new();
    let sibling = AgentId::new();
    for id in [worker, sibling] {
        store
            .put_agent(&AgentNode {
                id,
                parent_id: Some(root.id),
                role: AgentRole::Executor,
                instruction: "Inspect output".into(),
                ..root.clone()
            })
            .await
            .unwrap();
    }
    store
        .set_task_status(task, TaskStatus::Running)
        .await
        .unwrap();
    let handoff = |to| {
        vec![
        Text(json!({"reply":"review requested", "handoffs":[{"recipients":[to], "content":"review only the selected file"}]}).to_string()),
        finish(),
    ]
    };
    let script = Script::new(vec![
        handoff(root.id),
        handoff(sibling),
        vec![Text("malformed response".into()), finish()],
        vec![Tool(FunctionCall {
            name: "run".into(),
            call_id: "run".into(),
            arguments: "{}".into(),
        })],
        vec![
            Text(r#"{"reply":"finished","handoffs":[],"stop_children":[]}"#.into()),
            finish(),
        ],
    ]);
    let client: Arc<dyn LlmClient> = script.clone();
    for index in 0..5 {
        let message = store
            .send_user_message(
                task,
                Uuid::new_v4(),
                format!("Request {index}"),
                vec![worker],
                false,
                None,
            )
            .await
            .unwrap();
        let (sent, usage) = respond_pending(&store, task, worker, &client, &"agent".into())
            .await
            .unwrap();
        assert!(sent);
        assert_eq!(usage.total(), if index == 3 { 0 } else { 43 });
        let transcript = store.chat_messages(task).await.unwrap();
        let status = transcript
            .iter()
            .find(|row| row.id == message.id)
            .unwrap()
            .deliveries[0]
            .status;
        assert_eq!(
            status,
            if index == 0 {
                DeliveryStatus::Delivered
            } else {
                DeliveryStatus::Failed
            }
        );
        assert!(store.pending_chat(task, worker).await.unwrap().is_none());
        assert_eq!(script.assignments.lock().unwrap().len(), index + 1);
    }
    let history = store.chat_messages(task).await.unwrap();
    let handoffs: Vec<_> = history
        .iter()
        .filter(|m| m.kind == ChatKind::Handoff)
        .collect();
    assert_eq!(handoffs.len(), 1);
    assert_eq!(handoffs[0].recipients, [root.id]);
    assert_eq!(handoffs[0].content, "review only the selected file");
    assert!(script.replies.lock().unwrap().is_empty());
    assert!(store.pending_chat(task, sibling).await.unwrap().is_none());

    let message = store
        .send_user_message(
            task,
            Uuid::new_v4(),
            "finite budget".into(),
            vec![worker],
            false,
            None,
        )
        .await
        .unwrap();
    let wrapped = persistent_reply_client(&store, task, worker, client);
    let (_, usage) = respond_pending_with_context(
        &store,
        task,
        worker,
        &wrapped,
        &ModelId::new("agent"),
        ReplyContext {
            task_tokens_left: Some(1_000),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(usage.total(), 0);
    assert_eq!(script.assignments.lock().unwrap().len(), 5);
    let history = store.chat_messages(task).await.unwrap();
    let delivery = &history
        .iter()
        .find(|row| row.id == message.id)
        .unwrap()
        .deliveries[0];
    assert_eq!(delivery.status, DeliveryStatus::Failed);
    assert!(delivery.error.as_deref().unwrap().contains("token"));
}

#[tokio::test]
async fn qa_chat_reads_only_its_latest_recorded_verdict_in_a_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("chat.db")).await.unwrap());
    let task = store
        .queue_task(
            "Synthetic delivery".into(),
            dir.path().to_str().unwrap(),
            false,
        )
        .await
        .unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    let own = AgentId::new();
    let peer = AgentId::new();
    for id in [own, peer] {
        store
            .put_agent(&AgentNode {
                id,
                parent_id: None,
                title: "QA".into(),
                instruction: "Review actual delivery".into(),
                role: AgentRole::QualityGate,
                status: AgentStatus::Succeeded,
                ..root.clone()
            })
            .await
            .unwrap();
    }
    for (seq, reviewer, passed, reason) in [
        (1, own, false, "old own verdict"),
        (2, own, true, "latest own verdict"),
        (3, peer, false, "unrelated peer verdict"),
    ] {
        store
            .append_event(&Event {
                seq: EventSeq(seq),
                task_id: task,
                agent_id: Some(reviewer),
                timestamp: chrono::Utc::now(),
                kind: EventKind::QualityReview {
                    subject: root.id,
                    passed,
                    reason: reason.into(),
                    criteria: vec![],
                    checks: vec!["existing check details intentionally not replayed".into()],
                    evidence: vec![],
                },
                executor_intent: None,
            })
            .await
            .unwrap();
    }
    store
        .set_task_status(task, TaskStatus::Succeeded)
        .await
        .unwrap();
    let script = Script::new(vec![
        vec![
            Text(r#"{"reply":"I found the recorded verdict.","handoffs":[]}"#.into()),
            finish(),
        ];
        2
    ]);
    let client: Arc<dyn LlmClient> = script.clone();
    for role in [own, root.id] {
        store
            .submit_user_message(crate::chat::UserMessage {
                task,
                id: Uuid::new_v4(),
                content: "Why?".into(),
                recipients: vec![role],
                broadcast: false,
                confirmation: None,
                private: true,
                quote: None,
                images: vec![],
                files: Vec::new(),
            })
            .await
            .unwrap();
        assert!(
            respond_pending(&store, task, role, &client, &"agent".into())
                .await
                .unwrap()
                .0
        );
    }
    let calls = script.assignments.lock().unwrap();
    assert!(calls
        .iter()
        .all(|a| a.session_key.is_none() && !a.resume && a.tools.is_empty()));
    let evidence = calls[0]
        .goal
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|row| row.get("latest_recorded_quality_review").cloned())
        .unwrap();
    assert_eq!(evidence["event_seq"], 2);
    assert_eq!(evidence["subject"], root.id.to_string());
    assert_eq!(evidence["reason"], "latest own verdict");
    assert_eq!(evidence["passed"], true);
    assert!(evidence["scope"]
        .as_str()
        .is_some_and(|s| s.contains("Historical verdict")));
    assert!(!calls[0].goal.contains("old own verdict"));
    assert!(!calls[0].goal.contains("unrelated peer verdict"));
    assert!(!calls[0].goal.contains("existing check details"));
    assert!(!calls[1].goal.contains("latest_recorded_quality_review"));
}

#[tokio::test]
async fn chat_agent_retries_transient_login_timeout_automatically() {
    use polaris_plugin_sdk::{agent::AgentEvent, llm::TransientKind};

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("chat-retry.db")).await.unwrap());
    let task = store
        .queue_task("project".into(), dir.path().to_str().unwrap(), false)
        .await
        .unwrap();
    let root = store.agents(task).await.unwrap().remove(0);
    store
        .send_user_message(
            task,
            Uuid::new_v4(),
            "status?".into(),
            vec![root.id],
            false,
            None,
        )
        .await
        .unwrap();

    let script = Script::new(vec![
        vec![AgentEvent::Transient {
            kind: TransientKind::Timeout,
            message: "检查 Antigravity 登录状态超时".into(),
            retry_after: Some(std::time::Duration::from_millis(10)),
        }],
        vec![
            Text(json!({"reply":"all good after retry", "handoffs":[]}).to_string()),
            finish(),
        ],
    ]);
    let client: Arc<dyn LlmClient> = script.clone();
    let (replied, _) = respond_pending(&store, task, root.id, &client, &ModelId::new("agent"))
        .await
        .expect("chat agent should automatically retry transient login timeout");
    assert!(replied);
    assert_eq!(script.assignments.lock().unwrap().len(), 2);
}
