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
        .usage_history(Some(dir.path().to_str().unwrap()),-1)
        .await
        .unwrap();
    let restored = history.iter().find(|u| u.id == usage.id).unwrap();
    assert_eq!(
        serde_json::to_value(restored).unwrap(),
        serde_json::to_value(usage).unwrap()
    );
    assert!(reopened
        .usage_history(Some("/another-project"),-1)
        .await
        .unwrap()
        .is_empty());
}

fn budget_item(id: &str, content: &str) -> ContextItem {
    ContextItem {
        memory_id: id.into(),
        version: 1,
        title: id.into(),
        content: content.into(),
        content_start: 0,
        content_total: content.chars().count() as u32,
        confidence: 1.0,
        status: "active".into(),
        source_ids: Vec::new(),
        purpose: "test".into(),
        reason: "test".into(),
    }
}

#[test]
fn lowering_wire_budget_rebases_an_unchanged_selection() {
    let retired = budget_item("first", &"前次已退场的材料".repeat(80));
    let kept = budget_item("second", "继续使用的材料");
    let project = |history: &mut RecallHistory, item: ContextItem, budget| {
        let mut req = request();
        history.apply(
            &mut req,
            vec![item],
            HistoryValidation::default(),
            None,
            budget,
        );
        req
    };

    let mut history = RecallHistory::default();
    project(&mut history, retired.clone(), 6000);
    let before = project(&mut history, kept.clone(), 6000);
    assert!(before
        .messages
        .iter()
        .any(|m| m.content.contains(&retired.content)));
    assert!(before
        .messages
        .iter()
        .any(|m| m.content.contains(&kept.content)));

    let mut fresh = RecallHistory::default();
    project(&mut fresh, kept.clone(), 6000);
    let budget = fresh.prompt.added_chars() as u32;
    assert!(history.prompt.added_chars() > budget as usize);
    let after = project(&mut history, kept.clone(), budget);
    assert_eq!(history.prompt.added_chars(), budget as usize);
    assert!(after
        .messages
        .iter()
        .any(|m| m.content.contains(&kept.content)));
    assert!(after
        .messages
        .iter()
        .all(|m| !m.content.contains(&retired.content)));
}

#[test]
fn sub_envelope_budgets_do_not_publish_navigation_or_phantom_records() {
    let cases = [
        HistoryValidation {
            search_cursor: Some(None),
            ..Default::default()
        },
        HistoryValidation {
            unavailable_read: true,
            ..Default::default()
        },
    ];
    for validation in cases {
        let mut history = RecallHistory::default();
        let mut req = request();
        history.apply(&mut req, vec![], validation, None, 1);
        assert_eq!(history.prompt.added_chars(), 0);
        assert_eq!(req.messages.len(), 1);
    }
    let mut history = RecallHistory::default();
    let mut req = request();
    history.apply(
        &mut req,
        vec![budget_item("id", "材料")],
        HistoryValidation::default(),
        None,
        1,
    );
    assert!(history.active.is_empty() && history.known.is_empty());
    assert_eq!(req.messages.len(), 1);
}

#[tokio::test]
async fn incompatible_memory_projection_is_rebuilt_for_the_same_stream() {
    let (dir, service, task) = setup().await;
    let store = &service.store;
    let source = store
        .memory_evidence(task, "user_statement", "test")
        .await
        .unwrap();
    let saved = store
        .memory_commit(
            record(dir.path().to_str().unwrap(), source.id),
            0,
            "user",
            "test",
        )
        .await
        .unwrap()
        .after;
    let agent = AgentId::new();
    let stream = "memory:projection-upgrade";
    let mut old = serde_json::to_value(RecallHistory::default()).unwrap();
    old["active"] = json!(["obsolete active entry"]);
    store
        .put_context_state(task, agent, stream, &old)
        .await
        .unwrap();
    let capture = Arc::new(Capture(Mutex::default()));
    let client = service.client(capture.clone(), task, AgentRole::Executor, agent);
    let mut req = request();
    req.prompt_cache_key = Some("projection-upgrade".into());
    client.complete(req).await.unwrap();
    let rebuilt: RecallHistory = store
        .context_state(task, agent, stream)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rebuilt.active.len(), 1);
    assert_eq!(rebuilt.active[0].id, saved.id);
    let wire = serde_json::to_string(&capture.0.lock().unwrap()[0].response_input()).unwrap();
    assert!(wire.contains(&saved.id) && !wire.contains("obsolete active entry"));
}
