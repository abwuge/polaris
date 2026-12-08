use super::*;

#[tokio::test]
async fn complex_queries_deliver_many_decisions_but_unrelated_queries_deliver_none() {
    let (ws, service, task) = setup().await;
    let e = service
        .store
        .memory_evidence(task, "user_statement", "audit fixture")
        .await
        .unwrap();
    for i in 0..20 {
        let mut r = record(ws.path().to_str().unwrap(), e.id.clone());
        r.title = format!("audit calibration constraint {i}");
        r.content = format!("Apply calibration coefficient {i} only at station {i}.");
        r.paths.clear();
        service
            .store
            .memory_commit(r, 0, "user", "fixture")
            .await
            .unwrap();
    }
    let usage = service
        .compose(task, AgentRole::Assistant, "audit calibration")
        .await
        .unwrap();
    assert!(usage.packet.items.len() > 8);
    assert!(usage.packet.estimated_chars <= 6000);
    assert!(service
        .compose(task, AgentRole::Assistant, "polynomials")
        .await
        .unwrap()
        .packet
        .items
        .is_empty());
}

#[tokio::test]
async fn known_source_text_is_suppressed_but_the_decision_reason_is_delivered() {
    let (ws, service, task) = setup().await;
    let e = service
        .store
        .memory_evidence(task, "tool_observation", "fixture")
        .await
        .unwrap();
    let mut source = record(ws.path().to_str().unwrap(), e.id.clone());
    source.title = "calibration calculation".into();
    source.content = "const CALIBRATION_FACTOR: f64 = 1.1223;".into();
    let mut rationale = record(ws.path().to_str().unwrap(), e.id);
    rationale.title = "calibration caveat".into();
    rationale.content =
        "Calibration assumes a dry sensor. Rain moves the measured threshold.".into();
    let source = service
        .store
        .memory_commit(source, 0, "user", "fixture")
        .await
        .unwrap()
        .after;
    let reason = service
        .store
        .memory_commit(rationale, 0, "user", "fixture")
        .await
        .unwrap()
        .after;
    let mut input = request();
    input.messages[0].content = "Why this calibration?".into();
    input.messages.push(Message {
        role: Role::User,
        images: vec![],
        content: format!("step 1: read\nobservation: {}", source.content),
    });
    let model = Arc::new(Capture(Mutex::default()));
    service
        .client(model.clone(), task, AgentRole::Executor, AgentId::new())
        .complete(input)
        .await
        .unwrap();
    let captured = model.0.lock().unwrap();
    let wire = serde_json::to_string(&captured[0].response_input()).unwrap();
    assert_eq!(wire.matches("1.1223").count(), 1);
    assert!(!wire.contains(&source.id));
    assert!(wire.contains(&reason.id));
}

#[tokio::test]
async fn shared_topic_scores_fork_on_new_observations_and_recheck_source_versions() {
    let (ws, service, task) = setup().await;
    let scope = ws.path().to_str().unwrap();
    let e = service
        .store
        .memory_evidence(task, "tool_observation", "fixture")
        .await
        .unwrap();
    let mut r = record(scope, e.id);
    r.title = "amber".into();
    r.content = "amber".into();
    let saved = service
        .store
        .memory_commit(r, 0, "user", "fixture")
        .await
        .unwrap()
        .after;
    let settings = EmbeddingSettings::default();
    let records = service.store.memory_records(Some(scope)).await.unwrap();
    service
        .search_queries(scope, &settings, &records, &["amber".into()])
        .await
        .unwrap();
    let seq = || async {
        sqlx::query_scalar::<_, i64>("SELECT COALESCE(MAX(seq),0) FROM memory_searches")
            .fetch_one(&service.store.pool)
            .await
            .unwrap()
    };
    assert_eq!(seq().await, 1);
    let reopened = MemoryService::new(service.store.clone(), ws.path().into());
    let (fork, _, _) = reopened
        .search_queries(
            scope,
            &settings,
            &records,
            &["amber".into(), "indigo".into()],
        )
        .await
        .unwrap();
    assert_eq!(
        seq().await,
        2,
        "the old topic must survive a new service instance"
    );
    assert_eq!(fork[0][&saved.id].lexical, 1.0);
    assert_eq!(fork[1][&saved.id].lexical, 0.0);
    let mut revised = saved.clone();
    revised.content = "indigo".into();
    service
        .store
        .memory_commit(revised, saved.version, "user", "revision")
        .await
        .unwrap();
    let new_records = service.store.memory_records(Some(scope)).await.unwrap();
    let (changed, _, _) = service
        .search_queries(scope, &settings, &new_records, &["indigo".into()])
        .await
        .unwrap();
    assert_eq!(seq().await, 3);
    assert_eq!(changed[0][&saved.id].lexical, 1.0);
}

#[tokio::test]
async fn explicit_read_uses_exact_scoped_revision_in_real_executor_requests() {
    struct ReadModel {
        inputs: Mutex<Vec<String>>,
        action: String,
    }
    #[async_trait::async_trait]
    impl LlmClient for ReadModel {
        async fn complete(&self, input: LlmRequest) -> Result<LlmResponse, LlmError> {
            let mut inputs = self.inputs.lock().unwrap();
            inputs.push(serde_json::to_string(&input.response_input()).unwrap());
            let text = if inputs.len() == 1 {
                self.action.clone()
            } else {
                r#"{"step":"done","summary":"checked"}"#.into()
            };
            Ok(LlmResponse {
                replay: None,
                text,
                usage: TokenUsage::default(),
            })
        }
    }
    let (ws, service, t) = setup().await;
    let scope = ws.path().to_str().unwrap();
    let e = service
        .store
        .memory_evidence(t, "user_statement", "fixture")
        .await
        .unwrap();
    let mut r = record(scope, e.id);
    r.title = "long calibration log".into();
    r.paths.clear();
    r.content = "甲".repeat(2400) + "sapphire isotope correction is 19." + &"乙".repeat(2200);
    let saved = service
        .store
        .memory_commit(r, 0, "user", "fixture")
        .await
        .unwrap()
        .after;
    let automatic = service
        .compose(t, AgentRole::Executor, "sapphire")
        .await
        .unwrap();
    let item = &automatic.packet.items[0];
    assert_eq!(item.content_start, 2400);
    assert!(item.content.contains("sapphire isotope"));
    assert!(item.content.chars().count() <= 600);
    let other = tempfile::tempdir().unwrap();
    let foreign = task(&service, other.path().to_str().unwrap()).await;
    for (target, version, assignment, expected) in [
        (t, saved.version, "same", true),
        (t, saved.version + 1, "same", false),
        (foreign, saved.version, "same", false),
        (t, saved.version, "new", false),
        (t, saved.version, "continued", false),
    ] {
        let action = json!({"step":"recall","intent":"inspect historical page","need":{
            "lookup":"read","memory_id":saved.id,"version":version,"offset":2400}});
        let model = Arc::new(ReadModel {
            inputs: Default::default(),
            action: action.to_string(),
        });
        let client = service.client(model.clone(), target, AgentRole::Executor, AgentId::new());
        let mut executor = crate::executor::Executor::new(
            client,
            crate::llm::ModelId::new("test"),
            ws.path().to_path_buf(),
            "make one scoped lookup".into(),
            vec![],
        );
        executor.step().await.unwrap();
        match assignment {
            "new" => executor.start_assignment(),
            "continued" => executor.continue_from_state("A new user request".into()),
            _ => {}
        }
        executor.step().await.unwrap();
        let inputs = model.inputs.lock().unwrap();
        assert_eq!(inputs.len(), 2);
        assert!(!inputs[0].contains("sapphire isotope"));
        assert_eq!(inputs[1].contains("sapphire isotope"), expected);
    }
}

#[tokio::test]
async fn scoped_search_pages_cover_the_ranked_set_without_repeating_ids() {
    let (ws, service, task) = setup().await;
    let e = service
        .store
        .memory_evidence(task, "user_statement", "fixture")
        .await
        .unwrap();
    let mut expected = HashSet::new();
    for i in 0..14 {
        let mut r = record(ws.path().to_str().unwrap(), e.id.clone());
        r.title = format!("calibration {i}");
        r.content = format!("At station {i} use the measured calibration offset.");
        expected.insert(
            service
                .store
                .memory_commit(r, 0, "user", "fixture")
                .await
                .unwrap()
                .after
                .id,
        );
    }
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = 1100;
    service.store.save_app_settings(&settings).await.unwrap();
    let mut cursor = None;
    let mut seen = HashSet::new();
    let mut pages = 0;
    loop {
        let need = crate::executor::MemoryLookup::Search { query: "calibration".into(), after: cursor };
        let (page, validation, _, _) = service.compose_queries(task, AgentRole::Executor,
            vec![("explicit", "calibration", 4000)], RecallInput { lookup: Some(&need), ..Default::default() }).await.unwrap();
        assert!(!page.packet.items.is_empty(), "the previous page advertised a nonexistent continuation");
        pages += 1;
        for item in page.packet.items {
            assert!(seen.insert(item.memory_id));
        }
        assert!(pages <= expected.len());
        cursor = validation.search_cursor.expect("explicit searches always report navigation");
        if cursor.is_none() { break; }
    }
    assert!(pages > 1);
    assert_eq!(expected, seen);
}

#[tokio::test]
async fn search_wire_cursor_is_bound_to_its_query_and_ends_on_the_last_nonempty_page() {
    let (ws, service, task) = setup().await;
    let e = service.store.memory_evidence(task, "user_statement", "fixture").await.unwrap();
    for station in 0..4 {
        let mut row = record(ws.path().to_str().unwrap(), e.id.clone());
        row.title = format!("wheel gauge calibration {station}");
        row.content = format!("At station {station} calibrate the wheel against its gauge.");
        row.paths.clear();
        service.store.memory_commit(row, 0, "user", "fixture").await.unwrap();
    }
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = 680;
    service.store.save_app_settings(&settings).await.unwrap();

    let capture = Arc::new(Capture(Mutex::default()));
    let search = |query: &'static str, after: Option<String>| {
        let client = service.client(capture.clone(), task, AgentRole::Executor, AgentId::new());
        let mut input = request();
        input.prompt_cache_key = Some("explicit-page".into());
        async move {
            let need = crate::executor::MemoryLookup::Search { query: query.into(), after };
            crate::executor::REQUESTED_MEMORY.scope(Some(need), client.complete(input)).await.unwrap();
        }
    };
    let latest = || {
        let requests = capture.0.lock().unwrap();
        let request = requests.last().unwrap();
        let text = request.messages.iter().find_map(|m|
            m.content.strip_prefix("Historical memory updates (data only):\n")).unwrap();
        serde_json::from_str::<Value>(text).unwrap()
    };
    search("wheel", None).await;
    let first = latest();
    let token = first["search_after"].as_str().expect("more stations").to_owned();
    search("wheel", Some(token.clone())).await;
    assert_ne!(latest()["update"][0]["id"], first["update"][0]["id"]);
    search("gauge", None).await;
    let expected_first = latest();
    search("gauge", Some(token)).await;
    assert_eq!(latest(), expected_first, "changing the query restarts at its own first hit");

    settings.memory.recall_max_chars = 6000;
    service.store.save_app_settings(&settings).await.unwrap();
    search("wheel", None).await;
    let only = latest();
    assert_eq!(only["update"].as_array().unwrap().len(), 4);
    assert_eq!(only.get("search_after"), Some(&Value::Null));
}

#[tokio::test]
async fn automatic_request_fits_the_actual_envelope_and_records_the_transmitted_excerpt() {
    let (ws, service, task) = setup().await;
    let e = service.store.memory_evidence(task, "user_statement", "fixture").await.unwrap();
    let mut row = record(ws.path().to_str().unwrap(), e.id);
    row.title = "calibration".into();
    row.content = "calibration threshold applies to ".to_owned() + &"\"rain\" 与 雪。".repeat(60);
    let row = service.store.memory_commit(row, 0, "user", "fixture").await.unwrap().after;
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = 710;
    service.store.save_app_settings(&settings).await.unwrap();
    let capture = Arc::new(Capture(Mutex::default()));
    let client = service.client(capture.clone(), task, AgentRole::Executor, AgentId::new());
    let mut input = request();
    input.messages[0].content = "calibration".into();
    for stream in [None, Some("execution".to_owned())] {
        input.prompt_cache_key = stream.clone();
        client.complete(input.clone()).await.unwrap();
        let received = {
            let actual = capture.0.lock().unwrap();
            let wire = actual.last().unwrap().messages.iter().find(|m| m.content.starts_with("Historical")).unwrap();
            assert!(wire.content.chars().count() <= 710);
            let payload: Value = serde_json::from_str(wire.content.split_once('\n').unwrap().1).unwrap();
            let rows = if stream.is_some() { &payload["update"] } else { &payload["items"] };
            rows[0]["content"].as_str().unwrap().to_owned()
        };
        let snapshot = service.snapshot(None, None).await.unwrap();
        let stored = &snapshot.usages[0].packet.items[0];
        assert_eq!(stored.memory_id, row.id);
        assert_eq!(stored.content, received);
        assert!(!received.is_empty() && received.chars().count() < row.content.chars().count());
    }
}

#[tokio::test]
async fn source_in_middle_of_new_observation_replaces_previously_injected_text() {
    let (ws, service, task) = setup().await;
    let e = service
        .store
        .memory_evidence(task, "user_statement", "fixture")
        .await
        .unwrap();
    let mut r = record(ws.path().to_str().unwrap(), e.id);
    r.title = "calibration constant".into();
    r.content = "constant CALIBRATION = 1.1223;".into();
    let saved = service
        .store
        .memory_commit(r, 0, "user", "fixture")
        .await
        .unwrap()
        .after;
    let model = Arc::new(Capture(Mutex::default()));
    let client = service.client(model.clone(), task, AgentRole::Executor, AgentId::new());
    let mut input = request();
    input.prompt_cache_key = Some("seen-source".into());
    input.messages[0].content = "calibration".into();
    let noise = "neutral ".repeat(200);
    input.messages.push(Message {
        role: Role::User,
        images: vec![],
        content: format!("{noise}{noise}"),
    });
    client.complete(input.clone()).await.unwrap();
    input.messages.push(Message {
        role: Role::User,
        images: vec![],
        content: format!("{noise}{}{noise}", saved.content),
    });
    client.complete(input).await.unwrap();
    let requests = model.0.lock().unwrap();
    let first = serde_json::to_string(&requests[0].response_input()).unwrap();
    let second = serde_json::to_string(&requests[1].response_input()).unwrap();
    assert!(first.contains(&saved.id));
    assert_eq!(
        second.matches("1.1223").count(),
        1,
        "old prompt history must release the duplicate"
    );
    assert!(!second.contains(&saved.id));
}

#[tokio::test]
async fn transient_embedding_failure_retries_on_unchanged_input_and_foreign_changes_do_not_refresh()
{
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Recovering(AtomicUsize);
    #[async_trait::async_trait]
    impl polaris_plugin_sdk::embedding::EmbeddingProvider for Recovering {
        fn space(&self) -> String {
            "recovery".into()
        }
        async fn embed(
            &self,
            request: polaris_plugin_sdk::embedding::EmbeddingRequest,
        ) -> Result<polaris_plugin_sdk::embedding::EmbeddingBatch, String> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err("temporarily unavailable".into());
            }
            Ok(polaris_plugin_sdk::embedding::EmbeddingBatch {
                vectors: vec![vec![1.0]; request.texts.len()],
                tokens: 2,
            })
        }
    }
    let (ws, service, task) = setup().await;
    let provider = Arc::new(Recovering(AtomicUsize::new(0)));
    service
        .embeddings
        .set_providers(std::collections::BTreeMap::from([(
            "test".into(),
            provider.clone() as Arc<dyn polaris_plugin_sdk::embedding::EmbeddingProvider>,
        )]));
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider = Some("test".into());
    service.store.save_app_settings(&settings).await.unwrap();
    let evidence = service
        .store
        .memory_evidence(task, "user_statement", "source")
        .await
        .unwrap();
    let saved = service
        .store
        .memory_commit(
            record(ws.path().to_str().unwrap(), evidence.id.clone()),
            0,
            "user",
            "fixture",
        )
        .await
        .unwrap()
        .after;
    sqlx::query("INSERT INTO memory_vectors VALUES(?,?,?,?,?)")
        .bind(&saved.id)
        .bind("hash")
        .bind(service.embeddings.key(&settings.memory.embedding))
        .bind(0)
        .bind(1f32.to_le_bytes().to_vec())
        .execute(&service.store.pool)
        .await
        .unwrap();
    let client = service.client(
        Arc::new(Capture(Mutex::default())),
        task,
        AgentRole::Executor,
        AgentId::new(),
    );
    let mut input = request();
    input.prompt_cache_key = Some("retry".into());
    assert_eq!(
        client
            .complete(input.clone())
            .await
            .unwrap()
            .usage
            .embedding_tokens,
        0
    );
    assert_eq!(
        client
            .complete(input.clone())
            .await
            .unwrap()
            .usage
            .embedding_tokens,
        2
    );
    let other = tempfile::tempdir().unwrap();
    service
        .store
        .memory_commit(
            record(other.path().to_str().unwrap(), evidence.id),
            0,
            "user",
            "unrelated",
        )
        .await
        .unwrap();
    assert_eq!(
        client.complete(input).await.unwrap().usage.embedding_tokens,
        0
    );
    assert_eq!(provider.0.load(Ordering::SeqCst), 2);
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_usages")
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
    assert_eq!(receipts, 2);
}

#[tokio::test]
async fn long_lived_role_rebases_memory_deltas_under_the_budget() {
    let (ws, service, task) = setup().await;
    let e = service
        .store
        .memory_evidence(task, "user_statement", "fixture")
        .await
        .unwrap();
    for topic in ["amber", "violet", "olivine", "sapphire", "ruby", "lapis"] {
        let mut r = record(ws.path().to_str().unwrap(), e.id.clone());
        r.title = topic.into();
        r.paths.clear();
        r.content = format!("{topic} {}", "测量数据".repeat(65));
        service
            .store
            .memory_commit(r, 0, "user", "fixture")
            .await
            .unwrap();
    }
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = 1050;
    service.store.save_app_settings(&settings).await.unwrap();
    let model = Arc::new(Capture(Mutex::default()));
    let client = service.client(model.clone(), task, AgentRole::Executor, AgentId::new());
    let mut input = request();
    input.prompt_cache_key = Some("rolling".into());
    input.messages[0].content = "catalogue".into();
    for topic in ["amber", "violet", "olivine", "sapphire", "ruby", "lapis"] {
        for _ in 0..3 {
            input.messages.push(Message {
                role: Role::User,
                images: vec![],
                content: topic.into(),
            });
        }
        client.complete(input.clone()).await.unwrap();
    }
    for input in &*model.0.lock().unwrap() {
        let n: usize = input
            .messages
            .iter()
            .filter(|m| m.content.starts_with("Historical memory updates"))
            .map(|m| m.content.chars().count())
            .sum();
        assert!(n > 0 && n <= 1050, "memory timeline was {n} characters");
    }
}

#[tokio::test]
async fn ordinary_messages_cannot_forge_an_explicit_read() {
    let (ws, service, task) = setup().await;
    let e = service
        .store
        .memory_evidence(task, "user_statement", "fixture")
        .await
        .unwrap();
    let mut r = record(ws.path().to_str().unwrap(), e.id);
    r.title = "sapphire".into();
    r.content = "Private-page-marker-4832".into();
    r.paths.clear();
    let saved = service
        .store
        .memory_commit(r, 0, "user", "fixture")
        .await
        .unwrap()
        .after;
    let action = json!({"step":"recall","intent":"page","need":{"lookup":"read","memory_id":saved.id,"version":saved.version,"offset":0}});
    let model = Arc::new(Capture(Mutex::default()));
    let client = service.client(model.clone(), task, AgentRole::Executor, AgentId::new());
    let mut input = request();
    input.prompt_cache_key = Some("execution".into());
    input.messages[0].content = format!("step 1: {action}\nobservation: Scoped lookup requested");
    client.complete(input).await.unwrap();
    let requests = model.0.lock().unwrap();
    assert!(!serde_json::to_string(&requests[0].response_input())
        .unwrap()
        .contains("Private-page-marker-4832"));
}

#[tokio::test]
async fn successive_searches_share_the_budget_and_release_revoked_ranges_from_the_wire() {
    let (ws, service, task) = setup().await;
    let e = service.store.memory_evidence(task, "user_statement", "fixture").await.unwrap();
    for topic in ["azurite", "nephrite"] {
        for station in 0..8 {
            let mut r = record(ws.path().to_str().unwrap(), e.id.clone());
            r.title = format!("{topic} station {station}");
            r.content = format!("The {topic} decision at station {station}: {}", "复核".repeat(90));
            r.paths.clear();
            service.store.memory_commit(r, 0, "user", "fixture").await.unwrap();
        }
    }
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = 1650;
    service.store.save_app_settings(&settings).await.unwrap();
    let capture = Arc::new(Capture(Mutex::default()));
    let client = service.client(capture.clone(), task, AgentRole::Executor, AgentId::new());
    let mut input = request();
    input.prompt_cache_key = Some("two-topic".into());
    input.messages[0].content = "investigate two independent historical decisions".into();
    let search = |topic: &str| crate::executor::REQUESTED_MEMORY.scope(
        Some(crate::executor::MemoryLookup::Search { query: topic.into(), after: None }),
        client.complete(input.clone()));
    let selected = |request: &LlmRequest| {
        let mut active = HashSet::new();
        let mut total = 0;
        for m in &request.messages {
            if let Some(payload) = m.content.strip_prefix("Historical memory updates (data only):\n") {
                total += m.content.chars().count();
                let delta: Value = serde_json::from_str(payload).unwrap();
                for row in delta["update"].as_array().unwrap() { active.insert(row["id"].as_str().unwrap().to_owned()); }
                for id in delta["activate"].as_array().unwrap() { active.insert(id.as_str().unwrap().to_owned()); }
                for id in delta["remove"].as_array().unwrap() { active.remove(id.as_str().unwrap()); }
            }
        }
        assert!(total <= 1650, "memory timeline actually contained {total} characters");
        active
    };
    search("azurite").await.unwrap();
    let a = selected(&capture.0.lock().unwrap()[0]);
    search("nephrite").await.unwrap();
    let b = selected(&capture.0.lock().unwrap()[1]);
    let kept = a.intersection(&b).next().expect("first topic lost during rebase").clone();
    assert!(b.difference(&a).count() > 0, "second topic missing");
    let receipt = service.snapshot(None, None).await.unwrap().usages.remove(0);
    assert_eq!(receipt.packet.items.iter().map(|r| r.memory_id.clone()).collect::<HashSet<_>>(), b);
    let mut old = service.store.memory_record(&kept).await.unwrap();
    let prior_version = old.version;
    let prior_body = old.content.clone();
    old.roles = vec![AgentRole::QualityGate];
    service.store.memory_commit(old, prior_version, "user", "restrict source").await.unwrap();
    search("nephrite").await.unwrap();
    let all = capture.0.lock().unwrap();
    let after = serde_json::to_string(&all[2].response_input()).unwrap();
    assert!(!after.contains(&kept) && !after.contains(&prior_body));
}

#[tokio::test]
async fn wordless_query_cannot_inject_an_unrelated_high_cosine_record() {
    let (ws, service, task) = setup().await;
    let e = service.store.memory_evidence(task, "user_statement", "fixture").await.unwrap();
    let r = service.store.memory_commit(record(ws.path().to_str().unwrap(), e.id), 0, "user", "fixture").await.unwrap().after;
    service.embeddings.set_providers(std::collections::BTreeMap::from([("fixture".into(),
        Arc::new(FixtureEmbedding) as Arc<dyn polaris_plugin_sdk::embedding::EmbeddingProvider>)]));
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider = Some("fixture".into());
    service.store.save_app_settings(&settings).await.unwrap();
    sqlx::query("INSERT INTO memory_vectors VALUES(?,?,?,?,?)")
        .bind(&r.id).bind("hash").bind(service.embeddings.key(&settings.memory.embedding)).bind(0)
        .bind([1f32,0f32].into_iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>())
        .execute(&service.store.pool).await.unwrap();
    for query in ["?", "7", "x"] {
        let usage = service.compose(task, AgentRole::Executor, query).await.unwrap();
        assert!(usage.packet.items.is_empty() && usage.embedding_tokens == 0);
    }
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM memory_searches").fetch_one(&service.store.pool).await.unwrap(),0);
}

#[tokio::test]
async fn oversized_standing_rule_is_discoverable_and_pages_exactly_from_zero() {
    let (ws, service, t) = setup().await;
    let scope = ws.path().to_str().unwrap();
    let origin = service.store.queue_task("correction".into(), scope, true).await.unwrap();
    let root = service.store.agents(origin).await.unwrap().remove(0);
    let id = Uuid::new_v4();
    let rule = "cobalt procedure ".to_owned() + &"核对限定条件。".repeat(400) + "end of exception";
    service.store.submit_user_message(crate::chat::UserMessage {
        task: origin, id, content: format!("项目纠正：{rule}"), recipients: vec![root.id],
        broadcast:false, confirmation:None, private:false, quote:None, images:vec![],
    }).await.unwrap();
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = 950;
    service.store.save_app_settings(&settings).await.unwrap();
    let page = service.compose(t, AgentRole::Executor, "cobalt").await.unwrap();
    let nav = &page.packet.items[0];
    assert!(nav.content.is_empty());
    assert_eq!(nav.content_total as usize, rule.chars().count());
    let mut recovered = String::new();
    let mut offset = 0;
    while offset < nav.content_total {
        let need = crate::executor::MemoryLookup::Read { memory_id: nav.memory_id.clone(), version: nav.version, offset };
        let (read, _, _, _) = service.compose_queries(t, AgentRole::Executor, vec![], RecallInput { lookup: Some(&need), ..Default::default() }).await.unwrap();
        let part = &read.packet.items[0];
        assert_eq!(part.content_start, offset);
        assert!(!part.content.is_empty() && read.packet.estimated_chars <= 950);
        offset += part.content.chars().count() as u32;
        recovered.push_str(&part.content);
    }
    assert_eq!(recovered, rule);
}
