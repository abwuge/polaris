use super::*;
use crate::llm::{LlmClient, LlmRequest, LlmResponse, ModelId, TokenUsage};
use polaris_core::{AgentNode, AgentRole, AgentStatus, ChatKind};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Capture(Mutex<Vec<String>>, Option<String>);
#[async_trait::async_trait]
impl LlmClient for Capture {
    async fn complete(
        &self,
        request: LlmRequest,
    ) -> std::result::Result<LlmResponse, crate::llm::LlmError> {
        let wire = serde_json::to_string(&request.response_input()).unwrap();
        let mut captured = self.0.lock().unwrap();
        let text = if captured.is_empty() {
            self.1.as_ref().map(|need| serde_json::json!({"step":"recall","intent":"read relevant historical evidence","need":{"lookup":"search","query":need,"after":null}}).to_string())
        } else {
            None
        };
        captured.push(wire);
        Ok(LlmResponse { tool_calls: vec![],
            text: text.unwrap_or_else(|| r#"{"step":"reply","summary":"done"}"#.into()),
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
    let capture = Arc::new(Capture(Mutex::default(), Some(need.into())));
    let client = service.client(capture.clone(), task, AgentRole::Executor, role);
    let mut executor = crate::executor::Executor::new(
        client,
        ModelId::from("test"),
        workspace.to_owned(),
        need.into(),
        vec![],
    )
    .with_durable_context(service.store.clone(), task, role);
    if executor.restore_context().await.unwrap() {
        executor.continue_from_state(need.to_owned());
        executor.set_assignment_need(need.to_owned());
    }
    executor.step().await.unwrap();
    executor.step().await.unwrap();
    let wire = capture.0.lock().unwrap().last().unwrap().clone();
    wire
}

#[tokio::test]
async fn one_discovery_records_only_existing_nodes_at_the_exact_message_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("test.db")).await.unwrap();
    let task = store.queue_task("review".into(), ".", true).await.unwrap();
    let agent = AgentId::new();
    let messages = [
        evidence_message(serde_json::json!({"text":"line\n\"quoted\""})),
        evidence_message(serde_json::json!({"output":"原文".repeat(8192)})),
    ];
    let expected = messages.iter().fold(String::new(), |chain, message|
        hash(&format!("{chain}{}", serde_json::to_string(message).unwrap())));
    let anchor = source_anchor(&messages);
    assert_eq!(anchor, expected);
    for node in ["one", "two"] {
        sqlx::query("INSERT INTO acquisitions(id,task_id,agent_id,topic,sources) VALUES(?,?,?,'review','[]')")
            .bind(node).bind(task.to_string()).bind(agent.to_string()).execute(&store.pool).await.unwrap();
    }
    record_reads(&store, task, agent, &["one", "two", "one", "missing"], &anchor, None).await.unwrap();
    let rows: Vec<(String,String)> = sqlx::query_as("SELECT node,prompt_anchor FROM acquisition_reads ORDER BY node")
        .fetch_all(&store.pool).await.unwrap();
    assert_eq!(rows, vec![("one".into(), expected.clone()), ("two".into(), expected)]);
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
    let mut tx = store.pool.begin().await.unwrap();
    remember_tool(
        &mut tx,
        &anchor,
        ToolAcquisition {
            file: Some(FileRead {
                path: "policy.toml".into(),
                digest: hash(text),
                offset: 0,
                bytes: text.len(),
                complete: true,
            }),
            history: vec![],
            intent: "trace cache eviction".into(),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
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
                wait_reason: None,
                wait_target: None,
                result: String::new(),
            })
            .await
            .unwrap();
    }
    // The ordinary first request has no speculative original, even for an
    // exact match in its ancestor. The deliberate lookup below opens it.
    let ordinary = Arc::new(Capture::default());
    let mut ordinary_executor = crate::executor::Executor::new(
        service.client(ordinary.clone(), task, AgentRole::Executor, child),
        ModelId::from("test"), dir.path().to_owned(), "trace cache eviction in policy.toml".into(), vec![],
    );
    ordinary_executor.inherit_activity(vec![]);
    ordinary_executor.step().await.unwrap();
    let wire = ordinary.0.lock().unwrap()[0].clone();
    assert!(wire.contains("ancestor_activity_id") && wire.contains(&anchor.id.to_string()));
    assert!(!wire.contains(text));

    let passive_reads: i64 = sqlx::query_scalar("SELECT count(*) FROM acquisition_reads")
        .fetch_one(&store.pool).await.unwrap();
    assert_eq!(passive_reads, 0);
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
    // Repeated deliberate lookups keep one copy per request, rather than
    // adding multiple copies for the same authorized origin.
    let wire = ask(&service, task, child, dir.path(), "trace cache eviction").await;
    assert_eq!(wire.matches(text).count(), 1);
    let reads: Vec<(String, String)> =
        sqlx::query_as("SELECT agent_id,node FROM acquisition_reads")
            .fetch_all(&store.pool)
            .await
            .unwrap();
    assert_eq!(reads, vec![(child.to_string(), anchor.id.to_string())]);
    let labeled: i64 = sqlx::query_scalar("SELECT count(*) FROM acquisition_reads WHERE topic!=''")
        .fetch_one(&store.pool).await.unwrap();
    assert_eq!(labeled, 1, "Only the deliberate public lookup registers a shared query alias");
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
    let mut tx = store.pool.begin().await.unwrap();
    remember_tool(
        &mut tx,
        &event,
        ToolAcquisition {
            file: None,
            history: vec![
                (origin.id.to_string(), 7, 14),
                (hidden.id.to_string(), 0, 7),
            ],
            intent: "historical review".into(),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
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
    sqlx::query("UPDATE chat_messages SET private=1, body=json_set(body,'$.private',json('true')) WHERE id=?")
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

#[tokio::test]
async fn followup_compares_older_sources_only_with_full_authorized_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("test.db")).await.unwrap();
    let workspace = dir.path().to_str().unwrap();
    let task = store
        .queue_task("check migration".into(), workspace, true)
        .await
        .unwrap();
    let source_task = store
        .queue_task("inspect server".into(), workspace, true)
        .await
        .unwrap();
    let agent = AgentId::new();
    let colleague = AgentId::new();
    let earlier = store
        .role_message(
            source_task,
            colleague,
            vec![],
            ChatKind::Tool,
            "server was healthy; witness code M483".into(),
            None,
        )
        .await
        .unwrap();
    let delivery = store
        .role_message(
            task,
            agent,
            vec![],
            ChatKind::Delivery,
            "The server retained its process and its health check passed.".into(),
            None,
        )
        .await
        .unwrap();
    let fresh = store
        .role_message(
            source_task,
            colleague,
            vec![],
            ChatKind::Tool,
            "server witness now reports a different process".into(),
            None,
        )
        .await
        .unwrap();
    let request = |body: String| {
        crate::roles::message_request(
            &ModelId::from("test"),
            "",
            None,
            vec![Message {
                role: Role::User,
                images: vec![],
                content: body,
            }],
        )
    };
    let partial = request("The server retained its process".into());
    assert!(store
        .delivered_in_request(task, agent, &partial)
        .await
        .unwrap()
        .is_none());
    let full =
        request(serde_json::json!({"id":delivery.id,"content":delivery.content}).to_string());
    assert!(store
        .delivered_in_request(task, colleague, &full)
        .await
        .unwrap()
        .is_none());
    let delivered = store
        .delivered_in_request(task, agent, &full)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivered.id, delivery.id);

    let known = Acquired::default();
    let need = "did the server retain its process";
    let project = |msg: ChatMessage, topic: &'static str, need: String, seen: bool| {
        let store = &store;
        let workspace = dir.path();
        let delivered = &delivered;
        let known = &known;
        async move {
            let node = Node {
                id: msg.id.to_string(),
                owner: msg.task_id.to_string(),
                same_original_question: false,
                topic: topic.into(),
                sources: vec![],
                vector: vec![],
                public: true,
            };
            let source = Source::Message {
                id: msg.id.to_string(),
                digest: hash(&msg.content),
                start: 0,
                end: msg.content.len(),
            };
            let coverage = seen.then(|| AnswerCoverage::new(&need, delivered));
            project_source(
                &Projection {
                    store,
                    task,
                    workspace,
                    need: &need,
                    known,
                    covered: coverage.as_ref(),
                },
                &node,
                &source,
                crate::llm::capacity::Room::default(),
            )
            .await
            .unwrap()
            .is_some()
        }
    };
    assert!(!project(earlier.clone(), "inspect server", need.into(), true).await);
    assert!(project(earlier.clone(), "inspect server", need.into(), false).await);
    assert!(project(fresh, "inspect server", need.into(), true).await);
    // Explicitly named sources, corroborating details absent from the answer,
    // and matches which need semantic disambiguation remain independently readable.
    assert!(
        project(
            earlier.clone(),
            "inspect server",
            format!("{need} {}", earlier.id),
            true
        )
        .await
    );
    assert!(
        project(
            earlier.clone(),
            "inspect server",
            "server witness M483".into(),
            true
        )
        .await
    );
    assert!(project(earlier, "audit socket ownership", need.into(), true).await);
}

#[tokio::test]
async fn orchestration_notices_guide_the_model_without_becoming_the_acquisition_need() {
    struct InspectDemand;
    #[async_trait::async_trait]
    impl LlmClient for InspectDemand {
        async fn complete(&self, req: LlmRequest) -> std::result::Result<LlmResponse,crate::llm::LlmError> {
            let wire=serde_json::to_string(&req.response_input()).unwrap();
            assert!(wire.contains("Inspect the failed batch receipt"));
            FRAME.with(|f| {
                assert_eq!(f.need,"Verify the long press gesture");
                assert_eq!(f.background_need.as_deref(),Some("Implement the per-model frontend control"));
            });
            Ok(LlmResponse{ tool_calls: vec![], text:r#"{"step":"reply","summary":"checked"}"#.into(),replay:None,usage:Default::default() })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut executor = crate::executor::Executor::new(Arc::new(InspectDemand), ModelId::from("test"),
        dir.path().to_owned(), "Implement the per-model frontend control".into(), vec![]);
    executor.set_assignment_need("Verify the long press gesture".into());
    executor.inject_intervention("Inspect the failed batch receipt before deciding what to do".into());
    executor.step().await.unwrap();
}


#[tokio::test]
async fn delivered_shared_evidence_survives_query_change_restart_and_native_compaction_until_revoked() {
    use crate::llm::{durable, native_fixture::NativeFixture};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shared-prefix.db");
    let store = Arc::new(Store::open(&db).await.unwrap());
    let ws = dir.path().to_str().unwrap();
    let owner = store.queue_task("investigate shared evidence".into(), ws, true).await.unwrap();
    let task = store.queue_task("use shared evidence".into(), ws, true).await.unwrap();
    let agent = AgentId::new();
    let original = "original shared evidence UNIQUE_WIRE_MARKER\n".repeat(128);
    let source = store.role_message(owner, AgentId::new(), vec![], ChatKind::Tool,
        original, None).await.unwrap();
    let mut settings = store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider = None;
    store.save_app_settings(&settings).await.unwrap();
    let provider = Arc::new(NativeFixture::default());
    let service = MemoryService::new(store.clone(), dir.path().into());
    let client = service.enrich(durable::scoped(provider.clone(), store.clone(), task, agent),
        task, AgentRole::Executor, agent, None);
    let mut req = crate::roles::message_request(&ModelId::from("gpt-test"), "fixed system",
        Some("shared-prefix".into()), vec![Message {role:Role::User, images:vec![],content:"use evidence".into()}]);
    FRAME.scope(Frame { workspace:dir.path().into(), need:"use shared evidence".into(),
        nominated:vec![source.id], ..Default::default() }, client.complete(req.clone())).await.unwrap();
    let first = provider.windows.lock().unwrap()[0].clone();
    assert!(serde_json::to_string(&first.input).unwrap().contains("UNIQUE_WIRE_MARKER"));
    drop(client);
    drop(service);
    drop(store);

    let store = Arc::new(Store::open(&db).await.unwrap());
    settings.memory.recall_max_chars = Some(0);
    store.save_app_settings(&settings).await.unwrap();
    let service = MemoryService::new(store.clone(), dir.path().into());
    let client = service.enrich(durable::scoped(provider.clone(), store.clone(), task, agent),
        task, AgentRole::Executor, agent, None);
    let frame = Frame { workspace:dir.path().into(), need:"different question".into(), ..Default::default() };
    req.messages=vec![Message {role:Role::User,images:vec![],content:"different question".into()}];
    FRAME.scope(frame.clone(),client.complete(req.clone())).await.unwrap();
    let second = provider.windows.lock().unwrap()[1].clone();
    assert!(second.input.starts_with(&first.input));
    assert_eq!(provider.requests.lock().unwrap()[1].replay.as_ref(),Some(&first));

    req.messages=vec![Message {role:Role::User,images:vec![],content:"continue after compaction".into()}];
    let compact = polaris_core::ContextSettings {enabled:true,trigger_bytes:Some(1),..Default::default()};
    let (result,_,_) = FRAME.scope(frame.clone(),durable::complete_window(&compact,None,uuid::Uuid::new_v4(),client.complete(req.clone()))).await;
    result.unwrap();
    let third = provider.windows.lock().unwrap()[2].clone();
    assert_eq!(provider.compactions.lock().unwrap()[0].replay.as_ref(),Some(&second));
    assert_eq!(third.input[0]["encrypted_content"],"provider fixture compacted");
    assert_eq!(third.input[0]["retained_field"],true);

    store.set_memory_task_enabled(owner,false).await.unwrap();
    req.messages=vec![Message {role:Role::User,images:vec![],content:"after revocation".into()}];
    FRAME.scope(frame,client.complete(req)).await.unwrap();
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests[3].replay.as_ref(), Some(&third));
}

#[tokio::test]
async fn bearer_code_snippet_in_historical_message_survives_json_envelope_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("bearer.db")).await.unwrap());
    let workspace = dir.path().to_str().unwrap();
    let service = MemoryService::new(store.clone(), dir.path().into());
    let mut settings = store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider = None;
    store.save_app_settings(&settings).await.unwrap();

    let owner = store.queue_task("inspect auth code".into(), workspace, true).await.unwrap();
    let owner_agent = store.agents(owner).await.unwrap()[0].id;
    let code = "let bearer = value.strip_prefix(\"Bearer \");\nfn check(token: &str) -> bool { !token.is_empty() }";
    let msg = store
        .role_message(owner, owner_agent, vec![], polaris_core::ChatKind::Tool, code.into(), None)
        .await
        .unwrap();
    let mut conn = store.pool.acquire().await.unwrap();
    remember_tool(
        &mut conn,
        &msg,
        ToolAcquisition {
            file: None,
            history: vec![],
            intent: "读取 bearer token 校验代码".into(),
        },
    )
    .await
    .unwrap();
    drop(conn);

    let task = store.queue_task("inspect auth code".into(), workspace, true).await.unwrap();
    let agent = store.agents(task).await.unwrap()[0].id;
    let request = LlmRequest {
        model: ModelId::new("test"),
        system: None,
        messages: vec![Message { role: Role::User, images: vec![], content: "读取 bearer token 校验代码".into() }],
        tools: vec![],
        replay: None,
        context_items: vec![],
        prompt_cache_key: Some("k".into()),
        temperature: None,
        max_tokens: None,
    };
    let acquired = FRAME
        .scope(
            Frame {
                workspace: dir.path().into(),
                need: "读取 bearer token 校验代码".into(),
                ..Default::default()
            },
            prepare(
                &service,
                PrepareContext {
                    task,
                    agent,
                    goal_id: store.get_task(task).await.unwrap().0.goal_id,
                    workspace,
                    settings: &settings.memory,
                    enabled: true,
                    cache: &DemandCache::default(),
                    previous: &[],
                },
                &request,
                Some(&MemoryLookup::Search {
                    query: "读取 bearer token 校验代码".into(),
                    after: None,
                }),
                crate::llm::capacity::Room {
                    bytes: 64 * 1024,
                    chars: 16 * 1024,
                },
            ),
        )
        .await
        .unwrap();
    assert!(!acquired.sources.is_empty());
    assert!(acquired.sources[0].message.content.contains(r#"strip_prefix(\"Bearer \")"#));
    assert!(
        sources_authorized(&service, task, &acquired.sources, &settings.memory)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn history_policy_invalidates_only_requested_topic_selection() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
    let workspace = dir.path().to_str().unwrap();
    let service = MemoryService::new(store.clone(), dir.path().into());
    let mut settings = store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider = None;
    store.save_app_settings(&settings).await.unwrap();
    let owner = store.queue_task("review".into(), workspace, true).await.unwrap();
    let task = store.queue_task("investigate".into(), workspace, true).await.unwrap();
    let agent = AgentId::new();
    for (id, label) in [
        ("first", "clock sensor drift recovery chart"),
        ("second", "photodiode bias reset"),
        ("third", "voltage limit"),
    ] {
        let refs = [Source::Memory { id: id.to_owned(), version: 1 }];
        sqlx::query("INSERT INTO acquisitions(id,task_id,agent_id,topic,sources) VALUES(?,?,?,?,?)")
            .bind(id).bind(owner.to_string()).bind(agent.to_string()).bind(label)
            .bind(serde_json::to_string(&refs).unwrap()).execute(&store.pool).await.unwrap();
    }
    let cache = DemandCache::default();
    let req = crate::roles::message_request(&ModelId::from("test"), "fixed system", None, vec![]);
    let lookup = MemoryLookup::Search {
        query: "clock sensor dataset sample order".into(), after: None,
    };
    let search = || prepare(&service, PrepareContext {
        task, agent, workspace, goal_id: Default::default(), settings: &settings.memory,
        enabled: true, cache: &cache, previous: &[],
    }, &req, Some(&lookup), Default::default());
    assert!(search().await.unwrap().memory_versions.is_empty());
    assert!(cache.0.lock().unwrap().is_some());
    // A 2/5 match changes at exactly 40%. An unrelated memory threshold
    // must not broaden a historical observation search or replace its cache.
    settings.tuning.recall_coverage_pct = 1;
    store.save_app_settings(&settings).await.unwrap();
    assert!(search().await.unwrap().memory_versions.is_empty());
    settings.tuning.history_coverage_pct = 40;
    store.save_app_settings(&settings).await.unwrap();
    let hits = search().await.unwrap().memory_versions;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits.get("first"), Some(&1));
    settings.tuning.history_coverage_pct = 41;
    store.save_app_settings(&settings).await.unwrap();
    assert!(search().await.unwrap().memory_versions.is_empty());
}
