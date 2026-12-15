use super::*;

#[tokio::test]
async fn provider_rejection_pages_one_long_source_without_losing_the_middle_on_restart() {
    #[derive(Default)]
    struct Window(Mutex<Vec<(usize, String)>>, std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl LlmClient for Window {
        async fn complete(
            &self,
            request: LlmRequest,
        ) -> std::result::Result<LlmResponse, LlmError> {
            let payload: Value = serde_json::from_str(&request.messages[1].content).unwrap();
            let page = payload["evidence"][0]["content"].as_str().unwrap();
            assert!(!request.system.as_deref().unwrap().contains("open_evidence"));
            if page.len() > 10500 {
                self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    // Only the two initial overflows (32 and 16 KiB) should be rejected;
    // quick acknowledgements are not permission to exceed a known ceiling.
    assert_eq!(model.1.load(std::sync::atomic::Ordering::Relaxed), 2);
    let limits: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_reflection_context")
        .fetch_one(&reopened.store.pool).await.unwrap();
    assert_eq!(limits, 0);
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

#[tokio::test]
async fn reflection_can_open_a_selected_original_and_ground_a_quote_in_the_middle() {
    #[derive(Default)]
    struct Reader(Mutex<Vec<LlmRequest>>);
    #[async_trait::async_trait]
    impl LlmClient for Reader {
        async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            let mut calls = self.0.lock().unwrap();
            let data: Value = serde_json::from_str(&request.messages[1].content).unwrap();
            let source = &data["evidence"][0];
            let id = &source["id"];
            assert_eq!(source["excerpted"], true);
            let instructions = request.system.as_deref().unwrap();
            assert!(instructions.contains(r#"{"open_evidence":["source ID"]}"#));
            assert!(!instructions.contains("open_evidence tool"));
            assert_eq!(source["step"]["file"], "src/lookup.rs");
            assert!(!source["content"].as_str().unwrap().contains("unique_branch"));
            let answer = if calls.is_empty() {
                json!({"open_evidence":[id]})
            } else {
                assert_eq!(calls.len(), 1);
                assert!(request.response_input().starts_with(&calls[0].response_input()));
                let opened: Value = serde_json::from_str(&request.messages.last().unwrap().content).unwrap();
                let original = &opened["opened_evidence"][0];
                assert_eq!(original["id"], *id);
                assert!(original["content"].as_str().unwrap().contains("unique_branch"));
                json!({"changes":[{
                    "action":"create", "purpose":"source_navigation", "source_ids":[id],
                    "title":"Find the branch", "content":"Inspect unique_branch for this lookup.",
                    "confidence":0.9, "reason":"Avoid another search", "source_locator":"unique_branch",
                    "evidence_quote":"fn unique_branch()"
                }]})
            };
            calls.push(request);
            Ok(LlmResponse { tool_calls: vec![], replay: None, text: answer.to_string(), usage: TokenUsage::default() })
        }
    }

    let (_dir, service, task) = setup().await;
    let text = format!("{}\nfn unique_branch() {{}}\n{}", "前文\n".repeat(2000), "后文\n".repeat(2000));
    let observation = json!({"step":{"step":"read","file":"src/lookup.rs"},"observation":text}).to_string();
    let source = service.store.memory_evidence(task, "tool_observation", &observation).await.unwrap();
    service.store.memory_enqueue(task).await.unwrap();
    let reader = Arc::new(Reader::default());
    service.process_next_job(Some((reader.clone(), ModelId::new("reader")))).await.unwrap();
    assert_eq!(reader.0.lock().unwrap().len(), 2);
    let records = service.snapshot(None, None).await.unwrap().records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].source_ids, [source.id]);
    assert_eq!(service.store.memory_task_evidence(task).await.unwrap()[0].content, observation);
    assert!(service.store.memory_reflection_evidence(task, 1).await.unwrap().is_empty());
}

#[tokio::test]
async fn reflection_highlights_revisited_lines_without_accepting_them_as_independent_proof() {
    #[derive(Default)]
    struct Capture(Mutex<Vec<LlmRequest>>);
    #[async_trait::async_trait]
    impl LlmClient for Capture {
        async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            self.0.lock().unwrap().push(request);
            Ok(LlmResponse { tool_calls: vec![], replay: None,
                text: json!({"changes":[]}).to_string(), usage: TokenUsage::default() })
        }
    }
    let (_dir, service, task) = setup().await;
    let key = r#"let cache_key = format!("pane-{ordinal}");"#;
    let large = format!("{}\n{}\n{}", "前文\n".repeat(4000), key, "尾部\n".repeat(4000));
    for (command, output) in [("cat panes.rs", large.as_str()), ("rg 'pane-{ordinal}'", key)] {
        let observation = json!({"step":{"step":"run","command":command},"observation":output});
        service.store.memory_evidence(task, "tool_observation", &observation.to_string()).await.unwrap();
    }
    service.store.memory_enqueue(task).await.unwrap();
    let reader = Arc::new(Capture::default());
    service.process_next_job(Some((reader.clone(), ModelId::new("reader")))).await.unwrap();
    assert!(service.snapshot(None, None).await.unwrap().records.is_empty());
    let calls = reader.0.lock().unwrap();
    let data: Value = serde_json::from_str(&calls[0].messages[1].content).unwrap();
    assert!(data["evidence"][0]["content"].as_str().unwrap().contains(key));
    assert!(calls[0].messages[1].content.len() < large.len() / 4);
}
