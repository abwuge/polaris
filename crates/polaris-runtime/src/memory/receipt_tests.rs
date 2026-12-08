use super::*;

#[tokio::test]
async fn receipt_restores_the_exact_utf8_range_after_source_revision_and_restart() {
    let (dir, service, task) = setup().await;
    let store = &service.store;
    let source = store
        .memory_evidence(task, "user_statement", "direct test evidence")
        .await
        .unwrap();
    let mut candidate = record(dir.path().to_str().unwrap(), source.id);
    candidate.content = "α 同段 β 同段 γ 原文独有标志".into();
    let original = store
        .memory_commit(candidate, 0, "user", "version one")
        .await
        .unwrap()
        .after;
    let mut usage = service
        .compose(task, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    usage.id = uuid::Uuid::new_v4().to_string();
    let item = &mut usage.packet.items[0];
    item.content = "同段".into();
    item.content_start = 7;
    assert_eq!(
        original.content.chars().skip(7).take(2).collect::<String>(),
        item.content
    );
    usage.excluded.insert("test reason".into(), 478);
    store.memory_save_usage(&usage).await.unwrap();
    let stored: String = sqlx::query_scalar("SELECT body FROM memory_usages WHERE id=?")
        .bind(&usage.id)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert!(!stored.contains("原文独有标志") && !stored.contains("同段"));
    let mut newer = original;
    newer.content = "replacement".into();
    let version = newer.version;
    store
        .memory_commit(newer, version, "user", "changed since selection")
        .await
        .unwrap();
    store
        .memory_usage_feedback(
            &usage.id,
            &usage.packet.items[0].memory_id,
            "error",
            "old version",
        )
        .await
        .unwrap();
    let unchanged = store
        .memory_record(&usage.packet.items[0].memory_id)
        .await
        .unwrap();
    assert_eq!(unchanged.content, "replacement");
    assert_eq!(unchanged.status, "active");
    assert_eq!(unchanged.version, version + 1);
    let reopened = Store::open(dir.path().join("test.db")).await.unwrap();
    let history = reopened
        .usage_history(Some(dir.path().to_str().unwrap()))
        .await
        .unwrap();
    let restored = history.iter().find(|u| u.id == usage.id).unwrap();
    assert_eq!(
        serde_json::to_value(restored).unwrap(),
        serde_json::to_value(usage).unwrap()
    );
    assert!(reopened
        .usage_history(Some("/another-project"))
        .await
        .unwrap()
        .is_empty());
}
