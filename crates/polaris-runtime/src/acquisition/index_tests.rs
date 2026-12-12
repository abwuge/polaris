use super::*;
use polaris_core::ChatKind;
use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};
use std::sync::Arc;

fn observation(intent: &str) -> ToolAcquisition {
    ToolAcquisition {
        file: None,
        history: vec![],
        intent: intent.into(),
    }
}

#[tokio::test]
async fn only_committed_public_tool_data_produces_a_reference() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("history.db")).await.unwrap();
    let task = store
        .queue_task("audit".into(), "/test", true)
        .await
        .unwrap();
    let actor = AgentId::new();
    let content = "$ first\nsecond\nthird\n\nexit=0 stdout=ok stderr=";
    let receipt = store
        .role_message(task, actor, vec![], ChatKind::Tool, content.into(), None)
        .await
        .unwrap();
    let directed = store
        .role_message(
            task,
            actor,
            vec![AgentId::new()],
            ChatKind::Tool,
            content.into(),
            None,
        )
        .await
        .unwrap();
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM acquisitions")
            .fetch_one(&store.pool)
            .await
            .unwrap()
    };

    let mut tx = store.pool.begin().await.unwrap();
    remember_tool(&mut tx, &receipt, observation("rolled back"))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(count().await, 0);

    store.set_memory_task_enabled(task, false).await.unwrap();
    let mut tx = store.pool.begin().await.unwrap();
    remember_tool(&mut tx, &receipt, observation("disabled"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    store.set_memory_task_enabled(task, true).await.unwrap();
    assert_eq!(count().await, 0);

    let intent = "Verify the latest handoff.\nPreserve the result.";
    let mut tx = store.pool.begin().await.unwrap();
    remember_tool(&mut tx, &receipt, observation(intent))
        .await
        .unwrap();
    remember_tool(&mut tx, &directed, observation("private intent"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count().await, 1);
    let (topic, refs): (String, String) =
        sqlx::query_as("SELECT topic,sources FROM acquisitions WHERE anchor=?")
            .bind(receipt.id.to_string())
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(topic, intent);
    assert!(matches!(
        serde_json::from_str::<Vec<Source>>(&refs).unwrap().as_slice(),
        [Source::Message { id, digest, start: 0, end }]
            if id == &receipt.id.to_string() && *end == receipt.content.len() && digest == &hash(&receipt.content)
    ));
}

struct Encoder;

#[async_trait::async_trait]
impl EmbeddingProvider for Encoder {
    fn space(&self) -> String {
        "fixture".into()
    }

    async fn embed(
        &self,
        request: EmbeddingRequest,
    ) -> std::result::Result<EmbeddingBatch, String> {
        Ok(EmbeddingBatch {
            vectors: vec![vec![1.]; request.texts.len()],
            tokens: 0,
        })
    }
}

#[tokio::test]
async fn indexing_wraps_for_new_topics_without_repeating_shared_labels() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("history.db")).await.unwrap());
    let service = MemoryService::new(store.clone(), dir.path().into());
    service.embeddings.set_providers(BTreeMap::from([(
        "test".into(),
        Arc::new(Encoder) as Arc<dyn EmbeddingProvider>,
    )]));
    let settings = EmbeddingSettings {
        provider: Some("test".into()),
        ..Default::default()
    };
    let task = store
        .queue_task("audit".into(), "/test", true)
        .await
        .unwrap();
    let mut cursor = String::new();
    let source = Source::Memory {
        id: "witness".into(),
        version: 1,
    };
    for (topic, actor) in [("beta", "first"), ("beta", "second"), ("gamma", "first")] {
        save(
            &store.pool,
            task,
            actor,
            topic,
            std::slice::from_ref(&source),
            None,
        )
        .await
        .unwrap();
    }
    assert!(index_next(&service, &settings, &mut cursor).await.unwrap());
    assert_eq!(cursor, "beta");
    save(&store.pool, task, "first", "alpha", &[source], None)
        .await
        .unwrap();
    for expected in ["gamma", "alpha"] {
        assert!(index_next(&service, &settings, &mut cursor).await.unwrap());
        assert_eq!(cursor, expected);
    }
    assert!(!index_next(&service, &settings, &mut cursor).await.unwrap());
}
