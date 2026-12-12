use super::*;

#[tokio::test]
async fn provider_rejection_pages_one_long_source_without_losing_the_middle_on_restart() {
    #[derive(Default)]
    struct Window(Mutex<Vec<(usize, String)>>);
    #[async_trait::async_trait]
    impl LlmClient for Window {
        async fn complete(
            &self,
            request: LlmRequest,
        ) -> std::result::Result<LlmResponse, LlmError> {
            let payload: Value = serde_json::from_str(&request.messages[1].content).unwrap();
            let page = payload["evidence"][0]["content"].as_str().unwrap();
            if page.len() > 10500 {
                return Err(LlmError::ContextLength);
            }
            let offset = payload["first_source_offset_chars"].as_u64().unwrap() as usize;
            self.0.lock().unwrap().push((offset, page.into()));
            Ok(LlmResponse { tool_calls: vec![],
                replay: None,
                text: r#"{"changes":[]}"#.into(),
                usage: TokenUsage::default(),
            })
        }
    }
    let (dir, service, task) = setup().await;
    let source = format!(
        "{}中间的唯一限定{}末尾",
        "开头段".repeat(3300),
        "后半段".repeat(3300)
    );
    let evidence = service
        .store
        .memory_evidence(task, "tool_observation", &source)
        .await
        .unwrap();
    assert_eq!(evidence.content, source);
    assert!(!evidence.truncated);
    service.store.memory_enqueue(task).await.unwrap();
    let model = Arc::new(Window::default());
    assert!(service
        .process_next_job(Some((model.clone(), ModelId::new("limited"))))
        .await
        .unwrap());
    assert!(model.0.lock().unwrap().is_empty());
    let reopened = MemoryService::new(
        Arc::new(Store::open(dir.path().join("test.db")).await.unwrap()),
        dir.path().into(),
    );
    while reopened
        .process_next_job(Some((model.clone(), ModelId::new("limited"))))
        .await
        .unwrap()
    {}
    let read = model.0.lock().unwrap();
    let mut next = 0;
    let mut recovered = String::new();
    for (offset, page) in read.iter() {
        assert_eq!(*offset, next);
        next += page.chars().count();
        recovered.push_str(page);
    }
    assert!(read.len() > 1);
    assert_eq!(recovered, source);
}

#[tokio::test]
async fn parallel_claims_require_distinct_observed_passages_even_with_different_titles() {
    use super::reflection::{EvidenceProgress, MemoryPurpose};
    let (workspace, service, task) = setup().await;
    let project = workspace.path().to_str().unwrap();
    let encoded = json!({"step":{"step":"run","intent":"unverified success"},"observation":"首个条件下实际失败；不同条件下观测到另一结果；更改后边界已恢复"}).to_string();
    let source = service
        .store
        .memory_evidence(task, "tool_observation", &encoded)
        .await
        .unwrap();
    let proposal = |title: &str, quote: &str| MemoryProposal {
        action: "create".into(),
        purpose: Some(MemoryPurpose::CausalLesson),
        title: title.into(),
        content: title.into(),
        evidence_quote: quote.into(),
        consequence_quote: "更改后边界已恢复".into(),
        future_action: "下次单独检查相应条件".into(),
        confidence: 0.8,
        source_ids: vec![source.id.clone()],
        reason: "changes the next check".into(),
        ..Default::default()
    };
    let write =
        |p| service.commit_reflection(task, project, vec![p], &[], EvidenceProgress::Consumed(&[]));
    let (a, b) = tokio::join!(
        write(proposal("first spelling", "首个条件下实际失败")),
        write(proposal("paraphrase", "实际失败"))
    );
    a.unwrap();
    b.unwrap();
    write(proposal(
        "a genuinely distinct condition",
        "不同条件下观测到另一结果",
    ))
    .await
    .unwrap();
    write(proposal(
        "intention is not an observation",
        "unverified success",
    ))
    .await
    .unwrap();
    assert_eq!(
        service
            .store
            .memory_records(Some(project))
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn later_requests_do_not_revoke_feedback_on_an_earlier_receipt() {
    let (dir, service, task) = setup().await;
    let source = service
        .store
        .memory_evidence(task, "user_statement", "source")
        .await
        .unwrap();
    let memory = service
        .store
        .memory_commit(
            record(dir.path().to_str().unwrap(), source.id),
            0,
            "user",
            "fixture",
        )
        .await
        .unwrap()
        .after;
    let first = service
        .compose(task, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    sqlx::query("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4200)
                 INSERT INTO memory_usages(id,body) SELECT 'later-' || i, u.body FROM n JOIN memory_usages u ON u.id=?")
        .bind(&first.id).execute(&service.store.pool).await.unwrap();
    service
        .compose(task, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    service
        .store
        .memory_usage_feedback(&first.id, &memory.id, "inapplicable", "still attributable")
        .await
        .unwrap();
    let next = service
        .compose(task, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    assert!(next.packet.items.is_empty());
}

#[tokio::test]
async fn only_witnessed_events_become_facts_and_promotion_needs_independent_support() {
    use super::reflection::{EvidenceProgress, MemoryPurpose};
    let (ws, service, first) = setup().await;
    let project = ws.path().to_str().unwrap();
    let source = service
        .store
        .memory_evidence(
            first,
            "tool_observation",
            "measured old threshold; after the change the clipping ceased",
        )
        .await
        .unwrap();
    let mut proposal = MemoryProposal {
        action: "create".into(),
        purpose: Some(MemoryPurpose::CausalLesson),
        title: "Inspect clipping".into(),
        content: "Unsupported statement about a baseline that was never compared.".into(),
        evidence_quote: "measured old threshold".into(),
        future_action: "Compare both boundaries.".into(),
        confidence: 0.98,
        source_ids: vec![source.id.clone()],
        reason: "changes the verification".into(),
        ..Default::default()
    };
    let save = |task, proposal| {
        service.commit_reflection(
            task,
            project,
            vec![proposal],
            &[],
            EvidenceProgress::Consumed(&[]),
        )
    };
    save(first, proposal.clone()).await.unwrap();
    assert!(service
        .store
        .memory_records(Some(project))
        .await
        .unwrap()
        .is_empty());
    proposal.consequence_quote = "after the change the clipping ceased".into();
    save(first, proposal.clone()).await.unwrap();
    let initial = service
        .store
        .memory_records(Some(project))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(initial.status, "tentative");
    assert!(initial.inference && initial.content.contains("原始观察：measured old threshold"));
    assert!(initial
        .content
        .contains("待验证建议：Compare both boundaries."));
    assert!(!initial.content.contains("baseline that was never compared"));
    let second = task(&service, project).await;
    let corroboration = service
        .store
        .memory_evidence(
            second,
            "tool_observation",
            "measured old threshold; after the change the clipping ceased in the rerun",
        )
        .await
        .unwrap();
    proposal.action = "update".into();
    proposal.memory_id = initial.id.clone();
    proposal.expected_version = initial.version;
    proposal.source_ids = vec![corroboration.id];
    save(second, proposal).await.unwrap();
    let confirmed = service.store.memory_record(&initial.id).await.unwrap();
    assert_eq!(confirmed.status, "active");
    assert!(!confirmed.inference && confirmed.content.contains("独立任务支持的建议"));
}

#[tokio::test]
async fn vector_backfill_advances_then_revisits_edits_behind_the_cursor() {
    let (workspace, service, task) = setup().await;
    service.embeddings.set_providers(BTreeMap::from([(
        "test".into(),
        Arc::new(FixtureEmbedding) as Arc<dyn polaris_plugin_sdk::embedding::EmbeddingProvider>,
    )]));
    let settings = EmbeddingSettings { provider: Some("test".into()), ..Default::default() };
    let evidence = service.store.memory_evidence(task, "user_statement", "fixture").await.unwrap();
    let mut records = Vec::new();
    for _ in 0..3 {
        let row = record(workspace.path().to_str().unwrap(), evidence.id.clone());
        records.push(service.store.memory_commit(row, 0, "user", "fixture").await.unwrap().after);
    }

    assert!(service.index_one(&settings).await.unwrap());
    let mut first = records[0].clone();
    first.content = "a newer revision".into();
    service.store.memory_commit(first, 1, "user", "edit").await.unwrap();
    for i in [1, 2, 0] {
        assert!(service.index_one(&settings).await.unwrap());
        let id: String = sqlx::query_scalar("SELECT memory_id FROM memory_vectors ORDER BY rowid DESC LIMIT 1")
            .fetch_one(&service.store.pool).await.unwrap();
        assert_eq!(id, records[i].id);
    }
    assert!(!service.index_one(&settings).await.unwrap());
}
