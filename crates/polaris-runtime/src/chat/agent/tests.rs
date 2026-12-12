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
