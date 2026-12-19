//! The opposite edge of the review: opt out after lexical discovery began
//! but before the role request. No stale candidate should reach that role.
use super::*;
use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};

struct StopDuringQuery(Arc<Store>, TaskId);

#[async_trait::async_trait]
impl EmbeddingProvider for StopDuringQuery {
    fn space(&self) -> String {
        "snapshot-preflight".into()
    }
    async fn embed(&self, req: EmbeddingRequest) -> Result<EmbeddingBatch, String> {
        if req.query {
            self.0.set_memory_task_enabled(self.1, false).await.unwrap();
        }
        Ok(EmbeddingBatch {
            vectors: vec![vec![1., 0.]; req.texts.len()],
            tokens: if req.query { 11 } else { 0 },
        })
    }
}

#[tokio::test]
async fn decision_preflight_disable_before_actor() {
    let (tmp, main, active) = setup().await;
    let workspace = tmp.path().to_str().unwrap();
    let seed = task(&main, workspace).await;
    let ev = main
        .store
        .memory_evidence(seed, "tool_observation", "fixture")
        .await
        .unwrap();
    let mut item = record(workspace, ev.id);
    item.content = "orchid quartz revoked-before-review".into();
    item.title = "orchid quartz".into();
    item.paths.clear();
    main.store
        .memory_commit(item, 0, "user", "fixture")
        .await
        .unwrap();
    let lexical = main
        .compose(seed, AgentRole::Assistant, "orchid quartz")
        .await
        .unwrap();
    assert!(lexical
        .packet
        .items
        .iter()
        .any(|i| i.content.contains("revoked-before-review")));
    main.embeddings.set_providers(BTreeMap::from([(
        "preflight".into(),
        Arc::new(StopDuringQuery(main.store.clone(), active)) as Arc<dyn EmbeddingProvider>,
    )]));
    let mut settings = main.store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider = Some("preflight".into());
    main.store.save_app_settings(&settings).await.unwrap();
    while main.index_one(&settings.memory.embedding).await.unwrap() {}
    let service = main;
    let sink = Arc::new(Capture(Mutex::default()));
    let client = service.client(sink.clone(), active, AgentRole::Assistant, AgentId::new());
    let mut input = request();
    input.prompt_cache_key = Some("decision-preflight".into());
    input.messages[0].content = "orchid quartz".into();
    let frame = crate::acquisition::Frame {
        workspace: tmp.path().into(),
        need: "orchid quartz".into(),
        decision_topic: Some("orchid receipt".into()),
        decision_facts: Some("Verify status.".into()),
        ..Default::default()
    };
    let response = crate::acquisition::FRAME
        .scope(frame, client.complete(input))
        .await
        .unwrap();
    assert!(!service.store.memory_task_enabled(active).await.unwrap());
    let receipts = service
        .store
        .usage_history(Some(workspace), 10)
        .await
        .unwrap()
        .into_iter()
        .filter(|u| u.task_id == active)
        .collect::<Vec<_>>();
    let actor = sink.0.lock().unwrap();
    let wire = serde_json::to_string(&actor[0].response_input()).unwrap();
    assert_eq!(actor.len(), 1);
    assert_eq!(receipts.len(), 1);
    assert!(receipts[0].packet.items.is_empty());
    assert!(!wire.contains("revoked-before-review"));
    assert_eq!(response.usage.embedding_tokens, 11);
}

#[tokio::test]
async fn delivery_feedback_opt_out_during_query_does_not_fall_back_to_ordinary_recall() {
    let (tmp, service, active) = setup().await;
    let workspace = tmp.path().to_str().unwrap();
    let store = &service.store;
    let origin = store
        .queue_task("earlier work".into(), workspace, true)
        .await
        .unwrap();
    let root = store.agents(origin).await.unwrap()[0].id;
    let source = Uuid::new_v4();
    store
        .role_message(
            origin,
            root,
            vec![],
            ChatKind::Delivery,
            "Prior delivery".into(),
            None,
        )
        .await
        .unwrap();
    store
        .send_user_message(
            origin,
            source,
            "项目纠正：orchid quartz revoked-during-query".into(),
            vec![root],
            false,
            None,
        )
        .await
        .unwrap();
    store
        .set_task_status(origin, TaskStatus::Succeeded)
        .await
        .unwrap();

    service.embeddings.set_providers(BTreeMap::from([(
        "preflight".into(),
        Arc::new(StopDuringQuery(store.clone(), origin)) as Arc<dyn EmbeddingProvider>,
    )]));
    let mut settings = store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider = Some("preflight".into());
    store.save_app_settings(&settings).await.unwrap();
    while service.index_one(&settings.memory.embedding).await.unwrap() {}
    let sink = Arc::new(Capture(Mutex::default()));
    let client = service.client(sink.clone(), active, AgentRole::QualityGate, AgentId::new());
    let mut input = request();
    input.prompt_cache_key = Some("delivery-preflight".into());
    input.messages[0].content = "orchid quartz".into();
    let frame = crate::acquisition::Frame {
        workspace: tmp.path().into(),
        need: "orchid quartz".into(),
        delivery: true,
        ..Default::default()
    };
    let response = crate::acquisition::FRAME
        .scope(frame, client.complete(input))
        .await
        .unwrap();
    assert!(!store.memory_task_enabled(origin).await.unwrap());
    assert!(store.memory_task_enabled(active).await.unwrap());
    assert_eq!(response.usage.embedding_tokens, 11);
    let actor = sink.0.lock().unwrap();
    assert_eq!(actor.len(), 1);
    let wire = serde_json::to_string(&actor[0].response_input()).unwrap();
    assert!(!wire.contains("revoked-during-query") && !wire.contains(&source.to_string()));
}
