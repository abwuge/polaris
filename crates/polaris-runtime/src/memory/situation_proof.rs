use super::*;

async fn reader(s: &Scene) -> (TaskId, AgentId) {
    let t =
        s.m.store
            .queue_task("current".into(), s._temp.path().to_str().unwrap(), true)
            .await
            .unwrap();
    (t, s.m.store.agents(t).await.unwrap()[0].id)
}

async fn views(s: &Scene, records: &[MemoryRecord]) -> SourceViews {
    s.m.source_views(
        &EmbeddingSettings {
            provider: Some(LOCAL.into()),
            ..Default::default()
        },
        records,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn situation_public_delivery_is_last_redacted_paragraph_only_rechecked_live() {
    let s = Scene::new().await;
    let (task, actor) = reader(&s).await;
    let r = s
        .pair(
            "Do not forward this opening.\n\nThe previous instance is unchanged. token=fictional",
            "What about activation?",
        )
        .await;
    let v = views(&s, std::slice::from_ref(&r)).await;
    let rows = [&r];
    let read = || v.public_situations(&s.m.store, task, actor, &rows);
    let a = read().await.unwrap();
    assert_eq!(a.len(), 1);
    assert_eq!(a[&r.id].role, "historical_assistant");
    assert_eq!(
        a[&r.id].excerpt,
        "The previous instance is unchanged. [REDACTED]"
    );
    assert_ne!(a[&r.id].source_id, r.source_ids[0]);
    assert!(v
        .public_situations(&s.m.store, s.task, s.root, &rows)
        .await
        .unwrap()
        .is_empty());
    for disabled in [s.task, task] {
        s.m.store
            .set_memory_task_enabled(disabled, false)
            .await
            .unwrap();
        assert!(read().await.unwrap().is_empty());
        s.m.store
            .set_memory_task_enabled(disabled, true)
            .await
            .unwrap();
        assert_eq!(read().await.unwrap(), a);
    }
    let foreign =
        s.m.store
            .queue_task("foreign".into(), "/different/workspace", true)
            .await
            .unwrap();
    let agent = s.m.store.agents(foreign).await.unwrap()[0].id;
    assert!(v
        .public_situations(&s.m.store, foreign, agent, &rows)
        .await
        .unwrap()
        .is_empty());
    s.exec("UPDATE chat_messages SET private=1 WHERE kind='delivery'")
        .await;
    assert!(read().await.unwrap().is_empty());
    s.exec("UPDATE chat_messages SET private=0,body=json_set(body,'$.content','changed on the server') WHERE kind='delivery'").await;
    assert!(read().await.unwrap().is_empty());
}

#[tokio::test]
async fn situation_never_forwards_linked_replies_or_observation_passages() {
    let s = Scene::new().await;
    let (task, actor) = reader(&s).await;
    let origin = Uuid::new_v4();
    s.m.store
        .send_user_message(
            s.task,
            origin,
            "Public antecedent".into(),
            vec![s.root],
            false,
            None,
        )
        .await
        .unwrap();
    s.m.store
        .role_message(
            s.task,
            s.root,
            vec![],
            ChatKind::Reply,
            "Directed answer".into(),
            Some(origin),
        )
        .await
        .unwrap();
    let linked = s.correction("Revisit the previous decision.").await;
    let ev =
        s.m.store
            .memory_evidence(
                s.task,
                "tool_observation",
                r#"{"step":{"command":"do not forward"},"observation":"Zsecret."}"#,
            )
            .await
            .unwrap();
    let mut record = linked.clone();
    record.id = Uuid::new_v4().to_string();
    record.title = "outcome".into();
    record.content = "Observation recorded".into();
    record.source_ids = vec![ev.id.clone()];
    record.purpose = None;
    record.version = 0;
    record.locked = false;
    let ordinary =
        s.m.store
            .memory_commit(record, 0, "user", "outcome")
            .await
            .unwrap()
            .after;
    sqlx::query("INSERT INTO memory_claim_witnesses VALUES(?,?,1,7)")
        .bind(&ordinary.id)
        .bind(&ev.id)
        .execute(&s.m.store.pool)
        .await
        .unwrap();
    let records = [linked, ordinary];
    let v = views(&s, &records).await;
    assert_eq!(v.vectors.len(), 2, "both records are local search cues");
    assert!(v
        .public_situations(&s.m.store, task, actor, &records.iter().collect::<Vec<_>>())
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn situation_stale_link_is_not_authority_after_source_optout() {
    let s = Scene::new().await;
    let (task, actor) = reader(&s).await;
    let r = s.pair("Some public context", "Earlier practice").await;
    let previous = views(&s, std::slice::from_ref(&r)).await;
    let rows = [&r];
    assert_eq!(
        previous
            .public_situations(&s.m.store, task, actor, &rows)
            .await
            .unwrap()
            .len(),
        1
    );
    // Fault injection: user-side provenance invalidates, even if the
    // previously linked role delivery itself remains publicly readable.
    s.exec("UPDATE chat_messages SET private=1,body=json_set(body,'$.private',json('true')) WHERE sender_type='user'").await;
    let refreshed = views(&s, std::slice::from_ref(&r)).await;
    assert!(refreshed
        .public_situations(&s.m.store, task, actor, &rows)
        .await
        .unwrap()
        .is_empty());
    let stale = previous
        .public_situations(&s.m.store, task, actor, &rows)
        .await
        .unwrap();
    println!("stale situation links after source fault: {}", stale.len());
    assert!(stale.is_empty());
}
