use super::*;
use crate::llm::{LlmClient, LlmRequest, LlmResponse, ModelId, TokenUsage};
use polaris_core::{AgentNode, AgentRole, AgentStatus, ChatKind};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Capture(Mutex<Vec<String>>);
#[async_trait::async_trait]
impl LlmClient for Capture {
    async fn complete(
        &self,
        request: LlmRequest,
    ) -> std::result::Result<LlmResponse, crate::llm::LlmError> {
        let wire = serde_json::to_string(&request.response_input()).unwrap();
        self.0.lock().unwrap().push(wire);
        Ok(LlmResponse {
            text: r#"{"step":"reply","summary":"done"}"#.into(),
            replay: None,
            usage: TokenUsage::default(),
        })
    }
}
async fn ask(
    service: &Arc<MemoryService>,
    task: TaskId,
    role: AgentId,
    workspace: &std::path::Path,
    need: &str,
) -> String {
    let capture = Arc::new(Capture::default());
    let client = service.client(capture.clone(), task, AgentRole::Executor, role);
    let mut executor = crate::executor::Executor::new(
        client,
        ModelId::from("test"),
        workspace.to_owned(),
        need.into(),
        vec![],
    )
    .with_durable_context(service.store.clone(), task, role);
    executor.step().await.unwrap();
    let wire = capture.0.lock().unwrap().last().unwrap().clone();
    wire
}

#[tokio::test]
async fn child_forks_without_handoff_and_rechecks_files_and_revoked_sources_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("test.db");
    let store = Arc::new(Store::open(&db).await.unwrap());
    let service = MemoryService::new(store.clone(), dir.path().into());
    let mut settings = store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider = None;
    store.save_app_settings(&settings).await.unwrap();
    let ws = dir.path().to_str().unwrap();
    let task = store
        .queue_task("trace cache eviction".into(), ws, true)
        .await
        .unwrap();
    let parent = AgentId::new();
    let child = AgentId::new();
    let sibling = AgentId::new();
    let text = "chosen_by_project_config = true";
    std::fs::write(dir.path().join("policy.toml"), text).unwrap();
    let anchor = store
        .role_message(
            task,
            parent,
            vec![],
            ChatKind::Tool,
            "read file".into(),
            None,
        )
        .await
        .unwrap();
    remember_tool(
        &service,
        &anchor,
        Some(FileRead {
            path: "policy.toml".into(),
            digest: hash(text),
            offset: 0,
            bytes: text.len(),
            complete: true,
        }),
        vec![],
        "trace cache eviction",
    )
    .await
    .unwrap();
    for (id, title) in [
        (child, "trace cache eviction"),
        (sibling, "botanical specimen"),
    ] {
        store
            .put_agent(&AgentNode {
                id,
                task_id: task,
                parent_id: Some(parent),
                role: AgentRole::Executor,
                model_binding: None,
                title: title.into(),
                instruction: title.into(),
                verification: None,
                status: AgentStatus::Running,
                result: String::new(),
            })
            .await
            .unwrap();
    }
    assert!(
        ask(&service, task, child, dir.path(), "trace cache eviction")
            .await
            .contains(text)
    );
    assert!(
        !ask(&service, task, sibling, dir.path(), "botanical specimen")
            .await
            .contains(text)
    );
    // The same role appends work after its already acquired prefix, without
    // republishing the file in a second position on the Responses wire.
    let captured = Arc::new(Capture::default());
    let client = service.client(captured.clone(), task, AgentRole::Executor, child);
    let mut executor = crate::executor::Executor::new(
        client,
        ModelId::from("test"),
        dir.path().into(),
        "trace cache eviction".into(),
        vec![],
    )
    .with_durable_context(store.clone(), task, child);
    executor.step().await.unwrap();
    executor.step().await.unwrap();
    {
        let requests = captured.0.lock().unwrap();
        let first: Vec<serde_json::Value> = serde_json::from_str(&requests[0]).unwrap();
        let second: Vec<serde_json::Value> = serde_json::from_str(&requests[1]).unwrap();
        assert!(requests[0].contains(text));
        assert!(second.starts_with(&first));
        assert_eq!(requests[1].matches(text).count(), 1);
    }
    let reads: Vec<(String, String)> =
        sqlx::query_as("SELECT agent_id,node FROM acquisition_reads")
            .fetch_all(&store.pool)
            .await
            .unwrap();
    assert_eq!(reads, vec![(child.to_string(), anchor.id.to_string())]);
    let other = store
        .queue_task("trace cache eviction".into(), ws, true)
        .await
        .unwrap();
    let reopened = MemoryService::new(Arc::new(Store::open(&db).await.unwrap()), dir.path().into());
    assert!(ask(
        &reopened,
        other,
        AgentId::new(),
        dir.path(),
        "trace cache eviction"
    )
    .await
    .contains(text));
    std::fs::write(dir.path().join("policy.toml"), "changed").unwrap();
    assert!(!ask(
        &reopened,
        other,
        AgentId::new(),
        dir.path(),
        "trace cache eviction"
    )
    .await
    .contains(text));
    let historical = ask(
        &reopened,
        other,
        AgentId::new(),
        dir.path(),
        &format!("Trace cache eviction in polaris://conversation/{task}"),
    )
    .await;
    assert!(
        historical.contains("current_bytes_verified")
            && historical.contains(&anchor.id.to_string())
    );
    assert!(!historical.contains(text));
    std::fs::write(dir.path().join("policy.toml"), text).unwrap();
    store.set_memory_task_enabled(task, false).await.unwrap();
    assert!(!ask(
        &reopened,
        other,
        AgentId::new(),
        dir.path(),
        "trace cache eviction"
    )
    .await
    .contains(text));
}

#[tokio::test]
async fn history_reads_preserve_original_ranges_and_do_not_grant_a_private_origin() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("db")).await.unwrap());
    let service = MemoryService::new(store.clone(), dir.path().into());
    let ws = dir.path().to_str().unwrap();
    let task = store
        .queue_task("historical review".into(), ws, true)
        .await
        .unwrap();
    let role = AgentId::new();
    let origin = store
        .role_message(
            task,
            role,
            vec![],
            ChatKind::Tool,
            "before WITNESS after".into(),
            None,
        )
        .await
        .unwrap();
    let hidden = store
        .role_message(
            task,
            role,
            vec![AgentId::new()],
            ChatKind::Tool,
            "PRIVATE".into(),
            None,
        )
        .await
        .unwrap();
    let event = store
        .role_message(
            task,
            role,
            vec![],
            ChatKind::Tool,
            "read history".into(),
            None,
        )
        .await
        .unwrap();
    remember_tool(
        &service,
        &event,
        None,
        vec![
            (origin.id.to_string(), 7, 14),
            (hidden.id.to_string(), 0, 7),
        ],
        "historical review",
    )
    .await
    .unwrap();
    let other = store
        .queue_task("historical review".into(), ws, true)
        .await
        .unwrap();
    let wire = ask(
        &service,
        other,
        AgentId::new(),
        dir.path(),
        "historical review",
    )
    .await;
    assert!(wire.contains("WITNESS"));
    assert!(!wire.contains("before WITNESS after"));
    assert!(!wire.contains("PRIVATE"));
    sqlx::query("UPDATE chat_messages SET body=json_set(body,'$.private',json('true')) WHERE id=?")
        .bind(origin.id.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
    assert!(!ask(
        &service,
        other,
        AgentId::new(),
        dir.path(),
        "historical review"
    )
    .await
    .contains("WITNESS"));
}
