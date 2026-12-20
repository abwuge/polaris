use super::*;

#[test]
fn batch_reflection_keeps_each_sources_best_distinct_substring_score() {
    let groups = ["", "缓存未命中 cache", "cache 缓存", "api_v2 cache cache",
                  "🦀 user evidence 测试", "TaskNode node"];
    let examples = ["cached 缓存未", "命中", "NodeNodeNode", "CACHE", "不相关",
                    "prefixApi v2", "USER 显示测试", "", "任务 TaskNode"];
    for width in 0..=groups.len() {
        let queries: Vec<_> = groups[..width].iter().map(|query| query_words(query)).collect();
        for len in [0, 1, examples.len()] {
            let texts = examples[..len].iter().map(|s| s.to_string());
            let expected: Vec<_> = texts.clone().map(|text| {
                let text = text.to_lowercase();
                queries.iter().map(|q| lexical_score(q, &text)).fold(0.0, f32::max)
            }).collect();
            assert_eq!(retrieval::reflection_scores(queries.clone(), texts), expected);
        }
    }
}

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
    assert!(usage.packet.estimated_chars > 6000, "an unconstrained broad retrieval can exceed the old default");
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
async fn search_forks_by_current_need_and_revision_without_persisting_corpus_scores() {
    let (ws, service, task) = setup().await;
    let e = service.store.memory_evidence(task, "tool_observation", "fixture").await.unwrap();
    let mut r = record(ws.path().to_str().unwrap(), e.id);
    r.title = "amber".into();
    r.content = "amber".into();
    let old = service.store.memory_commit(r, 0, "user", "fixture").await.unwrap().after;
    let settings = EmbeddingSettings::default();
    let policy = retrieval::Policy::from(&service.store.tuning());
    let queries = ["amber", "indigo"].map(|text| retrieval::Query::new("test", text.into()));
    let (fork, _, _, _) = service.search_queries(&settings, std::slice::from_ref(&old), &queries, false, &policy, &HashMap::new()).await.unwrap();
    assert_eq!(fork[0][0].lexical, 1.0);
    assert_eq!(fork[1][0].lexical, 0.0);
    let mut edit = old.clone();
    edit.content = "indigo".into();
    let revised = service.store.memory_commit(edit, old.version, "user", "revision").await.unwrap().after;
    let (changed, _, _, _) = service.search_queries(&settings, std::slice::from_ref(&revised), &queries[1..], false, &policy, &HashMap::new()).await.unwrap();
    assert_eq!(changed[0][0].lexical, 1.0);
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM sqlite_schema WHERE name='memory_searches'")
        .fetch_one(&service.store.pool).await.unwrap(),0);
}

#[tokio::test]
async fn recall_matches_overlapping_terms_without_counting_embedded_ascii() {
    let (_ws, service, _) = setup().await;
    let mut r = record("test", "source".into());
    r.title = "Trust".into();
    r.content = "Start.\n检索设置 and trust".into();
    let mut other = r.clone();
    other.id = "second".into();
    other.content = "Rust Rust Rust".into();
    let records = [r, other];
    let policy = retrieval::Policy::from(&service.store.tuning());
    let queries = [retrieval::Query::new("test", "rust 检索设置".into())];
    for slice in [&records[..1], &records[..]] {
        for explicit in [false, true] {
            let (found, _, _, _) = service
                .search_queries(&EmbeddingSettings::default(), slice, &queries, explicit, &policy, &HashMap::new())
                .await
                .unwrap();
            let best = &found[0][0];
            let hits: Vec<_> = queries[0].matched(best).collect();
            assert_eq!(hits.contains(&"rust"), explicit);
            assert_eq!(
                hits.len(),
                query_words("检索设置").len() + usize::from(explicit)
            );
            assert_eq!(
                retrieval::passage(&records[0].content, best.start, best.end),
                "检索设置 and trust"
            );
            if slice.len() > 1 {
                assert_eq!(
                    queries[0].matched(&found[0][1]).collect::<Vec<_>>(),
                    ["rust"]
                );
            }
        }
    }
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
            Ok(LlmResponse { tool_calls: vec![],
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
            "new" => executor.start_assignment().await.unwrap(),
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
    settings.memory.recall_max_chars = Some(1100);
    service.store.save_app_settings(&settings).await.unwrap();
    let mut cursor = None;
    let mut seen = HashSet::new();
    let mut pages = 0;
    loop {
        let need = crate::executor::MemoryLookup::Search { query: "calibration".into(), after: cursor };
        let (page, validation, _, _) = service.compose_queries(task, AgentRole::Executor,
            vec![("explicit", "calibration")], RecallInput { lookup: Some(&need), ..Default::default() }).await.unwrap();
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
    settings.memory.recall_max_chars = Some(680);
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

    settings.memory.recall_max_chars = Some(6000);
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
    settings.memory.recall_max_chars = Some(710);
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
async fn source_in_middle_of_new_observation_preserves_previously_delivered_text() {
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
        2,
        "the previously delivered memory and the new observation are both original history"
    );
    assert!(second.contains(&saved.id));
    assert!(requests[1].response_input().starts_with(&requests[0].response_input()));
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
    for room in [Room { bytes: 0, chars: 700 }, Room { bytes: 700, chars: 0 }] {
        let (usage, _, _, _) = service.compose_queries(
            task, AgentRole::Executor, vec![("query", "rust memory recall")],
            RecallInput { room, ..Default::default() },
        ).await.unwrap();
        assert!(usage.packet.items.is_empty());
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    }
    let client = service.client(
        Arc::new(Capture(Mutex::default())),
        task,
        AgentRole::Executor,
        AgentId::new(),
    );
    let mut input = request();
    input.prompt_cache_key = Some("retry".into());
    let frame=crate::acquisition::Frame{workspace:ws.path().into(),need:"rust memory recall".into(),..Default::default()};
    assert_eq!(
        crate::acquisition::FRAME.scope(frame.clone(),client.complete(input.clone()))
            .await
            .unwrap()
            .usage
            .embedding_tokens,
        0
    );
    input.messages.clear();
    assert_eq!(
        crate::acquisition::FRAME.scope(frame.clone(),client.complete(input.clone()))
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
        crate::acquisition::FRAME.scope(frame,client.complete(input)).await.unwrap().usage.embedding_tokens,
        0
    );
    assert_eq!(provider.0.load(Ordering::SeqCst), 2);
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_usages")
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
    assert_eq!(receipts, 4);
}

#[tokio::test]
async fn long_lived_role_appends_memory_deltas_under_the_new_material_budget() {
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
    settings.memory.recall_max_chars = Some(1050);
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
    let requests = model.0.lock().unwrap();
    let mut prior = Vec::new();
    let mut previous_memory_chars = 0;
    for input in &*requests {
        let current = input.response_input();
        assert!(current.starts_with(&prior));
        let memory_chars: usize = input.messages.iter()
            .filter(|m| m.content.starts_with("Historical memory updates"))
            .map(|m| m.content.chars().count()).sum();
        assert!(memory_chars - previous_memory_chars <= 1050);
        previous_memory_chars = memory_chars;
        prior = current;
    }
    assert!(previous_memory_chars > 1050, "historical memory was still evicted");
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
    settings.memory.recall_max_chars = Some(1650);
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
        assert!(total > 0);
        active
    };
    search("azurite").await.unwrap();
    let a = selected(&capture.0.lock().unwrap()[0]);
    search("nephrite").await.unwrap();
    let b = selected(&capture.0.lock().unwrap()[1]);
    {
        let calls = capture.0.lock().unwrap();
        assert!(calls[1].response_input().starts_with(&calls[0].response_input()));
    }
    let kept = a.intersection(&b).next().expect("first topic lost during rebase").clone();
    assert!(b.difference(&a).count() > 0, "second topic missing");
    let receipt = service.snapshot(None, None).await.unwrap().usages.remove(0);
    assert_eq!(receipt.packet.items.iter().map(|r| r.memory_id.clone()).collect::<HashSet<_>>(), b);
    let mut old = service.store.memory_record(&kept).await.unwrap();
    let prior_version = old.version;
    old.roles = vec![AgentRole::QualityGate];
    service.store.memory_commit(old, prior_version, "user", "restrict source").await.unwrap();
    search("nephrite").await.unwrap();
    let all = capture.0.lock().unwrap();
    assert!(all[2].response_input().starts_with(&all[1].response_input()));
    let active_after = selected(&all[2]);
    assert!(!active_after.contains(&kept));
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
        files: Vec::new(),
    }).await.unwrap();
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = Some(950);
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

#[test]
fn context_room_uses_model_input_output_actual_prefix_and_user_ceiling_independently() {
    let mut req = request();
    req.messages[0].content = "请检查并说明。".repeat(20);
    req.max_tokens = Some(460);
    let occupied=ObservedContext::base_bytes(&req);
    let limit=Some(ModelLimits{ context:Some(occupied+510),input:None,output:Some(1000) });
    let capacity=Room::for_request(&req,limit,None,None);
    assert_eq!(capacity.bytes,50);
    assert!(!capacity.covers(&"测".repeat(18)));
    let independent=Room::for_request(&req,Some(ModelLimits{context:None,input:Some(occupied+90),output:Some(1200)}),Some(7),None);
    assert_eq!((independent.bytes,independent.chars),(90,7));
    let sample=ObservedContext{model:req.model.id.clone(),system_hash:hash(req.system.as_deref().unwrap_or_default()),
        base_bytes:occupied,input_tokens:111,output_tokens:27,accepted_total:None,rejected_total:None,context_rejections:0};
    let measured=Room::for_request(&req,limit,None,Some(&sample));
    let mut suffix=req.clone();suffix.system=None;
    assert_eq!(measured.bytes,(occupied+50-111-27).saturating_sub(ObservedContext::base_bytes(&suffix)));
    assert_eq!(Room::for_request(&req,None,None,None).chars,u32::MAX);
}

#[tokio::test]
async fn verified_source_supplies_navigation_but_its_independent_cause_and_user_rule_remain() {
    let (ws,service,task)=setup().await;
    let source=service.store.memory_evidence(task,"tool_observation","fixture").await.unwrap();
    let mut navigation=record(ws.path().to_str().unwrap(),source.id.clone());
    navigation.title="sapphire calibration implementation".into();
    navigation.content="Calibration is implemented in instruments/gauge.rs.".into();
    navigation.purpose=Some(MemoryPurpose::SourceNavigation);
    navigation.source_locator=Some("instruments/gauge.rs".into());
    let mut rationale=navigation.clone();
    rationale.id=Uuid::new_v4().to_string(); rationale.paths.clear();
    rationale.title="sapphire calibration failure mechanism".into();
    rationale.content="Calibration drifts during rain because water shifts the reference impedance.".into();
    rationale.purpose=Some(MemoryPurpose::CausalLesson); rationale.source_locator=None;
    let mut rule=rationale.clone(); rule.id=Uuid::new_v4().to_string(); rule.paths.clear();
    rule.purpose=Some(MemoryPurpose::UserPreference);
    rule.title="sapphire calibration review preference".into(); rule.content="When reporting calibration give the reference temperature.".into();
    let nav=service.store.memory_commit(navigation,0,"user","fixture").await.unwrap().after;
    let why=service.store.memory_commit(rationale,0,"user","fixture").await.unwrap().after;
    let pref=service.store.memory_commit(rule,0,"user","fixture").await.unwrap().after;
    let mut acquired=crate::acquisition::Acquired::default();
    Arc::make_mut(&mut acquired.known_source_ids).insert(source.id);
    let (selection,_,_,_)=service.compose_queries(task,AgentRole::Executor,vec![("need","sapphire calibration")],
        RecallInput{ acquired:Some(&acquired),projection:Some(RecallProjection::Packet),..Default::default() }).await.unwrap();
    let ids:HashSet<_>=selection.packet.items.iter().map(|r| &r.memory_id).collect();
    assert!(!ids.contains(&nav.id));
    assert!(ids.contains(&why.id) && ids.contains(&pref.id));
}

#[test]
fn a_provider_output_maximum_does_not_consume_the_whole_window_for_short_replies() {
    let mut req=request();
    req.max_tokens=None;
    let measured=crate::llm::capacity::ObservedContext {
        model:req.model.id.clone(), system_hash:crate::util::hash(req.system.as_deref().unwrap_or_default()),
        base_bytes:crate::llm::capacity::ObservedContext::base_bytes(&req),
        input_tokens:200, output_tokens:20,..Default::default()
    };
    let limits=polaris_core::ModelLimits{context:Some(1000),input:Some(1000),output:Some(1000)};
    let available=crate::llm::capacity::Room::for_request(&req,Some(limits),None,Some(&measured));
    let mut suffix=req.clone();suffix.system=None;
    let new_bytes=crate::llm::capacity::ObservedContext::base_bytes(&suffix);
    assert_eq!(available.bytes,760-new_bytes);
    req.max_tokens=Some(700);
    assert_eq!(crate::llm::capacity::Room::for_request(&req,Some(limits),None,Some(&measured)).bytes,80u32.saturating_sub(new_bytes));
}

#[tokio::test]
async fn an_unknown_model_rejecting_optional_evidence_receives_the_original_request() {
    struct CapacityBoundary(Mutex<Vec<LlmRequest>>);
    #[async_trait::async_trait]
    impl LlmClient for CapacityBoundary {
        async fn complete(&self, req:LlmRequest)->Result<LlmResponse,LlmError>{
            let mut seen=self.0.lock().unwrap();
            seen.push(req);
            if seen.len()==1 {return Err(LlmError::ContextLength);}
            Ok(LlmResponse{ tool_calls: vec![],text:"ok".into(),usage:Default::default(),replay:None})
        }
    }
    let (ws,service,task)=setup().await;
    let source=service.store.memory_evidence(task,"user_statement","fixture").await.unwrap();
    service.store.memory_commit(record(ws.path().to_str().unwrap(),source.id),0,"user","fixture").await.unwrap();
    let model=Arc::new(CapacityBoundary(Mutex::default()));
    let client=service.client(model.clone(),task,AgentRole::Executor,AgentId::new());
    let mut req=request();
    req.messages[0].content="rust memory recall".into();
    client.complete(req).await.unwrap();
    let calls=model.0.lock().unwrap();
    assert_eq!(calls.len(),2);
    assert!(calls[0].messages.iter().any(|m|m.content.starts_with("Historical context")));
    assert_eq!(calls[1].messages.len(),1);
    assert_eq!(calls[1].messages[0].content,"rust memory recall");
}

#[tokio::test]
async fn provider_pressure_preserves_useful_evidence_and_the_next_prefix_avoids_rejected_size() {
    struct Limited { calls:Mutex<Vec<usize>> }
    #[async_trait::async_trait]
    impl LlmClient for Limited {
        async fn complete(&self, req:LlmRequest)->Result<LlmResponse,LlmError>{
            let material=req.messages.iter().filter_map(|m| m.content.strip_prefix("Historical memory updates (data only):\n"))
                .map(|text|serde_json::from_str::<Value>(text).unwrap()["update"].as_array().unwrap().len()).sum::<usize>();
            self.calls.lock().unwrap().push(material);
            if material>2 {return Err(LlmError::ContextLength);}
            Ok(LlmResponse{ tool_calls: vec![],text:"ok".into(),usage:TokenUsage{input_tokens:148,output_tokens:21,..Default::default()},replay:None})
        }
    }
    let (ws,service,task)=setup().await;
    for topic in ["sapphire","nephrite","azurite","quartz","ruby","amber"] {
        let e=service.store.memory_evidence(task,"user_statement",topic).await.unwrap();
        let mut row=record(ws.path().to_str().unwrap(),e.id);
        row.title=topic.into();row.content=format!("The {topic} decision requires an independent thermal check.");
        row.purpose=Some(MemoryPurpose::CausalLesson);row.paths.clear();
        service.store.memory_commit(row,0,"user","fixture").await.unwrap();
    }
    let instance=AgentId::new();
    let model=Arc::new(Limited {calls:Mutex::default()});
    let client=service.client(model.clone(),task,AgentRole::Executor,instance);
    let mut req=request();
    req.messages[0].content="sapphire nephrite azurite quartz ruby amber".into();
    req.prompt_cache_key=Some("pressure".into());
    // Each row is distinct, and an explicit search requests all eligible decisions.
    let need=crate::executor::MemoryLookup::Search{query:req.messages[0].content.clone(),after:None};
    crate::executor::REQUESTED_MEMORY.scope(Some(need.clone()),client.complete(req.clone())).await.unwrap();
    let calls=model.calls.lock().unwrap().clone();
    assert!(calls.first().unwrap()> &2 && matches!(calls.last(),Some(1|2)), "{calls:?}");
    crate::executor::REQUESTED_MEMORY.scope(Some(need),client.complete(req)).await.unwrap();
    let next=model.calls.lock().unwrap().clone();
    assert_eq!(next.len(),calls.len()+1,"same prefix retried a size already rejected: {next:?}");
    let state:RecallHistory=service.store.context_state(task,instance,"memory:pressure").await.unwrap().unwrap();
    assert!(state.optional_limit.is_some());
}

#[tokio::test]
async fn a_relevant_user_preference_precedes_shared_tool_text_in_one_envelope() {
    let (ws,service,task)=setup().await;
    let e=service.store.memory_evidence(task,"user_statement","fixture").await.unwrap();
    let mut row=record(ws.path().to_str().unwrap(),e.id);
    row.title="calibration preference".into();
    row.content="For calibration use the original certificate.".into();
    row.purpose=Some(MemoryPurpose::UserPreference);
    let live=service.store.memory_commit(row,0,"user","fixture").await.unwrap().after;
    let mut acquired=crate::acquisition::Acquired::default();
    acquired.sources.push(crate::acquisition::AcquiredSource {
        node_id:"public-result".into(),directory_entry:false,file_read:None,source_ids:BTreeSet::from(["message-1".into()]),
        files:Default::default(), message:Message { role:Role::User,images:vec![],content:"x".repeat(680) },
    });
    let room=Room::from(850);
    let (usage,validation,_,_)=service.compose_queries(task,AgentRole::Executor,vec![("need","calibration")],
        RecallInput{room, acquired:Some(&acquired), projection:Some(RecallProjection::Updates), ..Default::default()}).await.unwrap();
    assert_eq!(usage.packet.items[0].memory_id,live.id);
    assert!(validation.source_indices.is_empty());
}

#[tokio::test]
async fn different_provenance_alone_cannot_fill_a_satisfied_need() {
    let (ws, service, task) = setup().await;
    for index in 0..12 {
        let evidence = service.store.memory_evidence(task, "tool_observation", &format!("run {index}")).await.unwrap();
        let mut item = record(ws.path().to_str().unwrap(), evidence.id);
        item.title = format!("thermometer drift observation {index}");
        item.content = format!("Thermometer drift was detected in trial {index} at sensor {index}.");
        item.purpose = Some(MemoryPurpose::CausalLesson);
        item.paths.clear();
        service.store.memory_commit(item, 0, "user", "measured drift").await.unwrap();
    }
    let capture = Arc::new(Capture(Mutex::default()));
    let mut request = request();
    request.messages[0].content = "thermometer drift".into();
    service.client(capture.clone(),task,AgentRole::Executor,AgentId::new()).complete(request).await.unwrap();
    let calls = capture.0.lock().unwrap();
    let output = calls[0].messages.last().unwrap().content.split_once('\n').unwrap().1;
    let payload: Value = serde_json::from_str(output).unwrap();
    assert_eq!(payload["items"].as_array().unwrap().len(),1);
}

#[tokio::test]
async fn exact_reads_only_open_relevant_rows_and_still_check_supersession() {
    let (workspace, service, task) = setup().await;
    let store = &service.store;
    let project = workspace.path().to_str().unwrap();
    let evidence = store.memory_evidence(task, "user_statement", "fixture").await.unwrap();
    let original = store.memory_commit(record(project, evidence.id.clone()), 0, "user", "fixture").await.unwrap().after;
    let lookup = crate::executor::MemoryLookup::Read {
        memory_id: original.id.clone(),
        version: original.version,
        offset: 0,
    };
    let read = || service.compose_queries(
        task, AgentRole::Executor, Vec::new(),
        RecallInput { lookup: Some(&lookup), ..Default::default() },
    );

    // A same-scope malformed but unrelated record must never be decoded.
    sqlx::query("INSERT INTO memory_records VALUES ('other', ?, 1, 'active', '{}')")
        .bind(&original.scope).execute(&store.pool).await.unwrap();
    assert_eq!(read().await.unwrap().0.packet.items[0].memory_id, original.id);
    let mut replacement = record(project, evidence.id);
    replacement.supersedes.push(original.id);
    replacement.roles = vec![AgentRole::QualityGate];
    let mut current = store.memory_commit(replacement, 0, "user", "fixture").await.unwrap().after;
    assert_eq!(read().await.unwrap().0.packet.items.len(), 1);
    current.roles.clear();
    store.memory_commit(current, 1, "user", "fixture").await.unwrap();
    let (usage, validation, _, _) = read().await.unwrap();
    assert!(usage.packet.items.is_empty());
    assert!(validation.unavailable_read);
}

#[tokio::test]
async fn ranking_limits_apply_to_the_next_query_without_changing_memory() {
    let (workspace, service, task) = setup().await;
    let source = service.store.memory_evidence(task, "user_statement", "fixture").await.unwrap();
    let mut r = record(workspace.path().to_str().unwrap(), source.id);
    r.confidence = 0.5;
    r.paths.clear();
    service.store.memory_commit(r, 0, "user", "fixture").await.unwrap();
    let recall = || service.compose(task, AgentRole::Assistant, "rust memory recall");
    assert_eq!(recall().await.unwrap().packet.items.len(), 1);
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.tuning.recall_min_pct = 100;
    service.store.save_app_settings(&settings).await.unwrap();
    assert!(recall().await.unwrap().packet.items.is_empty());
    settings.tuning.recall_confidence_pct = 0;
    service.store.save_app_settings(&settings).await.unwrap();
    assert_eq!(recall().await.unwrap().packet.items.len(), 1);
}

#[test]
fn duplicate_policy_cannot_suppress_distinct_numeric_conditions() {
    let mut a = record("fixture", "source".into());
    let mut b = record("fixture", "source".into());
    a.content = "sensor must stay dry".into();
    b.content = "sensor must stay dry indoors".into();
    let mut t = RuntimeTuning::default();
    let same = |t: &RuntimeTuning| retrieval::same_claim(&a, &b, &HashMap::new(), &retrieval::Policy::from(t));
    assert!(!same(&t));
    t.recall_duplicate_pct = 80;
    assert!(same(&t));
    t.recall_duplicate_pct = 1;
    b.content.push_str(" below 20 degrees");
    assert!(!retrieval::same_claim(&a, &b, &HashMap::new(), &retrieval::Policy::from(&t)));
}

#[tokio::test]
async fn recall_revision_tracks_changes_to_global_and_project_evidence() {
    let (workspace, service, task) = setup().await;
    let project = scope(workspace.path().to_str().unwrap());
    let enricher = MemoryEnricher::new(service.clone(), task, AgentRole::Executor, AgentId::new());
    let settings = service.store.load_app_settings().await.unwrap();
    let stamp = || enricher.recall_revision("model", &settings, &project, Room::default(), "need", (None, false));
    let initial = stamp().await.unwrap();
    let mut changed = settings.clone();
    changed.tuning.client_write_secs += 1;
    assert_eq!(initial, enricher.recall_revision("model", &changed, &project, Room::default(), "need", (None, false)).await.unwrap());
    changed.tuning.recall_min_pct += 1;
    assert_ne!(initial, enricher.recall_revision("model", &changed, &project, Room::default(), "need", (None, false)).await.unwrap());
    let source = service.store.memory_evidence(task, "user_statement", "fixture").await.unwrap();
    let stored = service.store.memory_commit(record("global", source.id), 0, "user", "fixture").await.unwrap().after;
    let created = stamp().await.unwrap();
    assert_ne!(created, initial);

    let receipt = service.compose(task, AgentRole::Executor, "rust memory recall").await.unwrap();
    assert_eq!(stamp().await.unwrap(), created);
    service.store.memory_usage_feedback(&receipt.id, &stored.id, "inapplicable", "").await.unwrap();
    let feedback = stamp().await.unwrap();
    assert_ne!(feedback, created);

    service.embeddings.set_providers(BTreeMap::from([(
        "fixture".into(), Arc::new(FixtureEmbedding) as Arc<dyn polaris_plugin_sdk::embedding::EmbeddingProvider>,
    )]));
    let embedding = EmbeddingSettings { provider: Some("fixture".into()), ..Default::default() };
    assert!(service.index_one(&embedding).await.unwrap());
    let indexed = stamp().await.unwrap();
    assert_ne!(indexed, feedback);

    let mut moved = stored;
    moved.scope = tempfile::tempdir().unwrap().path().to_string_lossy().into_owned();
    service.store.memory_commit(moved, 1, "user", "move").await.unwrap();
    assert_ne!(stamp().await.unwrap(), indexed);
}

#[tokio::test]
async fn global_recall_requires_a_topic_but_explicit_search_can_find_incidental_terms() {
    let (_workspace, service, task) = setup().await;
    let source = service.store.memory_evidence(task, "user_statement", "test condition").await.unwrap();
    let mut records = Vec::new();
    for (title, content) in [
        ("FetchBox handles browser events", "A browser may miss events when FetchBox owns downloads."),
        ("Scientific production completion evidence", "After interruption verify production samples and completion records."),
        ("GridPool 并行作业和机器数", "批处理任务应核对物理机器数和完成记录。"),
        ("测试验证与物理分析样本", "小样本的验证结果不能代替物理分析。"),
    ] {
        let mut item = record("global", source.id.clone());
        item.purpose = Some(MemoryPurpose::CausalLesson);
        item.title = title.into();
        item.content = content.into();
        item.paths[0].disclosure = "events".into();
        item.paths[0].priority = 100;
        records.push(service.store.memory_commit(item, 0, "user", "fixture").await.unwrap().after.id);
    }
    let assignment = "在组件展示已完成任务的质检记录，核对用户所需的验证结果。session.events includes event id, checks and evidence fields.";
    let auto = service.compose(task, AgentRole::Executor, assignment).await.unwrap();
    assert!(auto.packet.items.is_empty(), "{:?}", auto.packet.items);
    for (index, topic) in ["处理FetchBox下载", "scientific production", "核对GridPool并行作业","物理分析样本"].iter().enumerate() {
        let usage = service.compose(task, AgentRole::QualityGate, topic).await.unwrap();
        assert!(usage.packet.items.iter().any(|i| i.memory_id == records[index]), "{topic}");
    }
    let query = "events";
    let lookup = crate::executor::MemoryLookup::Search { query: query.into(), after: None };
    let (usage, _, _, _) = service.compose_queries(task, AgentRole::Executor, vec![("explicit", query)],
        RecallInput { lookup: Some(&lookup), ..Default::default() }).await.unwrap();
    assert!(usage.packet.items.iter().any(|i| i.memory_id == records[0]));
}

#[tokio::test]
async fn short_field_names_do_not_match_inside_other_ascii_words() {
    let (workspace, service, task) = setup().await;
    let source = service.store.memory_evidence(task, "user_statement", "fact").await.unwrap();
    let mut item = record(workspace.path().to_str().unwrap(), source.id);
    item.title = "Validation evidence".into();
    item.content = "A valid measurement".into();
    item.paths.clear();
    service.store.memory_commit(item, 0, "user", "fixture").await.unwrap();
    assert!(service.compose(task, AgentRole::Executor, "id").await.unwrap().packet.items.is_empty());
}
