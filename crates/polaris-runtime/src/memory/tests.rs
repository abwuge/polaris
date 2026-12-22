#[path = "adaptation_tests.rs"]
mod adaptation_tests;
#[path = "decision_tests.rs"]
mod decision_tests;
#[path = "decision_preflight_tests.rs"]
mod decision_preflight_tests;
#[path = "agent_context_tests.rs"]
mod agent_context_tests;
#[path = "agent_maintenance_tests.rs"]
mod agent_maintenance_tests;
#[path = "receipt_tests.rs"]
mod receipt_tests;
#[path = "tree_tests.rs"]
mod tree_tests;
use super::*;
use crate::llm::{ModelId, TokenUsage};
use std::sync::Mutex;

async fn setup() -> (tempfile::TempDir, Arc<MemoryService>, TaskId) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path().join("test.db")).await.unwrap());
    let mut settings = AppSettings::default();
    settings.memory.embedding.provider = None;
    store.save_app_settings(&settings).await.unwrap();
    let service = MemoryService::new(store, tmp.path().into());
    let task = task(&service, tmp.path().to_str().unwrap()).await;
    (tmp, service, task)
}
async fn task(m: &MemoryService, workspace: &str) -> TaskId {
    let goal = Goal {
        id: GoalId::new(),
        text: "验证 rust memory recall 经验".into(),
    };
    m.store.put_goal(&goal).await.unwrap();
    let id = TaskId::new();
    m.store
        .put_task(
            &TaskState {
                id,
                goal_id: goal.id,
                status: TaskStatus::Running,
            },
            workspace,
        )
        .await
        .unwrap();
    id
}
fn record(scope: &str, source: String) -> MemoryRecord {
    MemoryRecord {
        purpose: None, source_locator: None,
        id: Uuid::new_v4().to_string(),
        version: 0,
        scope: scope.into(),
        title: "rust memory recall 经验".into(),
        content: "情境：验证 Rust；做法：先 cargo check；结果：发现编译问题；限制：不替代验收。"
            .into(),
        status: "active".into(),
        confidence: 0.9,
        source_ids: vec![source],
        inference: false,
        scope_reason: "本工作区".into(),
        valid_from: None,
        valid_until: None,
        supersedes: vec![],
        roles: vec![],
        created_at: String::new(),
        updated_at: String::new(),
        paths: vec![MemoryPath {
            uri: format!("memory://{}", Uuid::new_v4()),
            disclosure: "rust memory recall".into(),
            priority: 90,
        }],
        related_ids: vec![],
    }
}

#[tokio::test]
async fn recall_limits_measure_serialized_characters_and_long_records_are_projected() {
    let (tmp, m, t) = setup().await;
    let evidence = m
        .store
        .memory_evidence(t, "tool_observation", "实际观察")
        .await
        .unwrap();
    let mut r = record(tmp.path().to_str().unwrap(), evidence.id);
    r.content = "中文\"换行\n".repeat(400);
    let stored = m
        .store
        .memory_commit(r, 0, "user", "长记录")
        .await
        .unwrap()
        .after;
    let full = m
        .compose(t, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    let item = &full.packet.items[0];
    assert!(stored.content.starts_with(&item.content));
    assert!(item.content.chars().count() <= 600);
    assert_eq!(item.content_total as usize, stored.content.chars().count());
    let mut settings = m.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = Some(800);
    m.store.save_app_settings(&settings).await.unwrap();
    let bounded = m
        .compose(t, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    assert_eq!(bounded.packet.items.len(), 1);
    let measured = serde_json::to_string(&bounded.packet.items[0])
        .unwrap()
        .chars()
        .count() as u32;
    assert_eq!(measured, bounded.packet.estimated_chars);
    assert!(measured <= 800);
    assert!(stored.content.starts_with(&bounded.packet.items[0].content));
    settings.memory.recall_max_chars = Some(0);
    m.store.save_app_settings(&settings).await.unwrap();
    assert!(m
        .compose(t, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap()
        .packet
        .items
        .is_empty());
}

struct DefaultReflection;
#[async_trait::async_trait]
impl LlmClient for DefaultReflection {
    async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        assert!(request.max_tokens.is_none());
        assert!(request.messages[1].content.contains("长证据尾部"));
        Ok(LlmResponse { tool_calls: vec![], replay: None,
            text: r#"{"changes":[]}"#.into(),
            usage: TokenUsage {
                input_tokens: 17,
                output_tokens: 3,
                ..TokenUsage::default()
            },
        })
    }
}
#[tokio::test]
async fn reflection_defaults_have_no_fabricated_token_limits_or_character_truncation() {
    let (_tmp, m, t) = setup().await;
    m.store
        .memory_evidence(
            t,
            "tool_observation",
            &format!("{}长证据尾部", "证据".repeat(3000)),
        )
        .await
        .unwrap();
    m.store.memory_enqueue(t).await.unwrap();
    assert!(m
        .process_next_job(Some((Arc::new(DefaultReflection), ModelId::from("mock"))))
        .await
        .unwrap());
    assert_eq!(
        m.snapshot(None, None).await.unwrap().jobs[0].tokens_used,
        20
    );
}
#[tokio::test]
async fn reflection_shrinks_only_the_uncommitted_tail_and_retries_from_its_original_offset() {
    #[derive(Default)]
    struct Pages(Mutex<Vec<(u64, String)>>);

    #[async_trait::async_trait]
    impl LlmClient for Pages {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let data: Value = serde_json::from_str(&request.messages[1].content).unwrap();
            let mut calls = self.0.lock().unwrap();
            calls.push((
                data["first_source_offset_chars"].as_u64().unwrap(),
                data["evidence"][0]["content"].as_str().unwrap().to_owned(),
            ));
            match calls.len() {
                2 => Err(LlmError::transient(crate::llm::TransientKind::Timeout)),
                3 => Err(LlmError::ContextLength),
                _ => Ok(LlmResponse {
                    text: r#"{"changes":[]}"#.into(),
                    usage: TokenUsage { input_tokens: 23, ..Default::default() },
                    tool_calls: vec![],
                    replay: None,
                }),
            }
        }
    }

    let (_dir, service, task) = setup().await;
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.tuning.reflection_page_kib = 4;
    settings.tuning.reflection_retries = 1;
    service.store.save_app_settings(&settings).await.unwrap();
    // The tail is much smaller than the configured page. Halving the ceiling
    // alone would send the same text again after both failures.
    let original = "观察🧭".repeat(470);
    service.store.memory_evidence(task, "user_statement", &original).await.unwrap();
    service.store.memory_enqueue(task).await.unwrap();
    let pages = Arc::new(Pages::default());
    let client = || Some((pages.clone() as Arc<dyn LlmClient>, ModelId::from("mock")));
    for _ in 0..2 {
        assert!(service.process_next_job(client()).await.unwrap());
    }
    let job = service.snapshot(None, None).await.unwrap().jobs.remove(0);
    assert_eq!(job.status, "pending");
    assert_eq!(job.attempts, 1);
    assert!(!service.process_next_job(client()).await.unwrap());
    sqlx::query("UPDATE memory_jobs SET next_run=unixepoch()-1 WHERE id=?")
        .bind(job.id).execute(&service.store.pool).await.unwrap();
    while service.process_next_job(client()).await.unwrap() {
        assert!(pages.0.lock().unwrap().len() < 20);
    }
    let calls = pages.0.lock().unwrap();
    assert!(calls[0].1.len() <= 4096);
    assert!(calls[1].0 > 0);
    for pair in calls[1..4].windows(2) {
        assert_eq!(pair[0].0, pair[1].0);
        assert!(pair[0].1.starts_with(&pair[1].1));
        assert!(pair[0].1.len() > pair[1].1.len());
    }
    let mut accepted = calls[0].1.clone();
    for (offset, part) in &calls[3..] {
        assert_eq!(*offset, accepted.chars().count() as u64);
        accepted.push_str(part);
    }
    assert_eq!(accepted, original);
}

#[tokio::test]
async fn reflection_reuses_static_prefix_without_replaying_processed_evidence() {
    let (workspace, m, task) = setup().await;
    #[derive(Clone, Default)]
    struct ReflectionCapture(Arc<Mutex<Vec<LlmRequest>>>);

    #[async_trait::async_trait]
    impl LlmClient for ReflectionCapture {
        fn execution_identity(&self) -> Option<u64> {
            Some(1)
        }

        fn execution_session(&self) -> Option<Arc<dyn LlmClient>> {
            Some(Arc::new(self.clone()))
        }

        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            self.0.lock().unwrap().push(request);
            Ok(LlmResponse { tool_calls: vec![], replay: None,
                text: r#"{"changes":[]}"#.into(),
                usage: TokenUsage {
                    input_tokens: 100,
                    output_tokens: 10,
                    cached_input_tokens: Some(0),
                    ..Default::default()
                },
            })
        }
    }

    let mut existing = record(workspace.path().to_str().unwrap(), String::new());
    existing.source_ids.clear();
    existing.content = format!("{}preserve the complete existing memory", "text ".repeat(1000));
    let existing = m.store.memory_commit(existing, 0, "user", "fixture").await.unwrap().after;

    let client = Arc::new(ReflectionCapture::default());
    for evidence in ["first observation", "follow-up observation"] {
        m.store.memory_evidence(task, "tool_observation", evidence).await.unwrap();
        m.store.memory_enqueue(task).await.unwrap();
        assert!(m.process_next_job(Some((client.clone(), ModelId::from("mock")))).await.unwrap());
    }
    let job = m.snapshot(None, None).await.unwrap().jobs.remove(0);
    assert_eq!(job.input_tokens, Some(100));
    assert_eq!(job.output_tokens, Some(10));
    assert_eq!(job.cached_input_tokens, Some(0));
    assert_eq!(job.unconfirmed_tokens, 0);
    let mut edited = existing.clone();
    edited.content = "The user replaced the original record.".into();
    m.store.memory_commit(edited, existing.version, "user", "fixture replacement").await.unwrap();
    m.store.memory_evidence(task, "tool_observation", "observation after edit").await.unwrap();
    m.store.memory_enqueue(task).await.unwrap();
    assert!(m.process_next_job(Some((client.clone(), ModelId::from("mock")))).await.unwrap());

    let captured = client.0.lock().unwrap();
    assert_eq!(captured[0].messages[0].content, captured[1].messages[0].content);
    assert_eq!(captured[0].prompt_cache_key, captured[1].prompt_cache_key);
    assert!(captured[0].prompt_cache_key.is_some());
    assert_eq!(captured[1].messages.len(), 2);
    assert!(!captured[1].messages[1].content.contains("first observation"));
    assert_eq!(captured[2].messages.len(), 2);
    assert!(!captured[2].messages[0].content.contains(&existing.content));
    assert!(!captured[2].messages[1].content.contains("first observation"));
    let common: serde_json::Value = serde_json::from_str(&captured[0].messages[0].content).unwrap();
    let first: serde_json::Value = serde_json::from_str(&captured[0].messages[1].content).unwrap();
    let second: serde_json::Value = serde_json::from_str(&captured[1].messages.last().unwrap().content).unwrap();
    assert_eq!(first["evidence"][0]["content"], "first observation");
    assert!(common.get("existing").is_none());
    assert_eq!(captured[0].messages[0].content, captured[2].messages[0].content);
    assert_eq!(first["existing"][0]["truncated"], true);
    assert!(existing.content.len() > first["existing"][0]["content"].as_str().unwrap().len());
    assert_eq!(second["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(second["evidence"][0]["content"], "follow-up observation");
}

#[tokio::test]
async fn versions_aliases_tombstones_and_restore_are_atomic() {
    let (tmp, m, t) = setup().await;
    let e = m
        .store
        .memory_evidence(
            t,
            "tool_observation",
            "cargo check failed, bearer secret-value",
        )
        .await
        .unwrap();
    assert!(e.content.contains("secret-value"));
    let mut r = record(tmp.path().to_str().unwrap(), e.id.clone());
    r.paths.push(MemoryPath {
        uri: "alias://rust".into(),
        disclosure: "rust".into(),
        priority: 80,
    });
    let created = m
        .store
        .memory_commit(r, 0, "agent", "检查经验")
        .await
        .unwrap();
    let mut r = created.after;
    let mut old = r.clone();
    r.content = "先修复依赖再 check".into();
    let v = r.version;
    r = m
        .store
        .memory_commit(r, v, "user", "纠错")
        .await
        .unwrap()
        .after;
    assert_eq!(
        m.store.memory_record("alias://rust").await.unwrap().content,
        r.content
    );
    old.content = "stale agent update".into();
    assert!(m
        .store
        .memory_commit(old, 1, "agent", "旧后台任务")
        .await
        .is_err());
    let mut child = record(tmp.path().to_str().unwrap(), e.id.clone());
    child.related_ids = vec![r.id.clone()];
    child.title = "佐证事件".into();
    child.content = "保留原始案例".into();
    child.paths.clear();
    let child = m
        .store
        .memory_commit(child, 0, "agent", "related memory binds ID")
        .await
        .unwrap()
        .after;
    let linked = m
        .compose_search_page(t, AgentRole::Executor, "rust memory recall", None)
        .await
        .unwrap();
    assert!(linked
        .packet
        .items
        .iter()
        .any(|i| i.memory_id == child.id && i.reason.contains("一跳关联")));
    let v = r.version;
    r.status = "deleted".into();
    r = m
        .store
        .memory_commit(r, v, "user", "删除")
        .await
        .unwrap()
        .after;
    let recreate = record(tmp.path().to_str().unwrap(), e.id);
    assert!(m
        .store
        .memory_commit(recreate, 0, "agent", "不能重建")
        .await
        .is_err());
    let u = m
        .compose(t, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    assert!(!u.packet.items.iter().any(|i| i.memory_id == r.id));
    let restored = m.store.memory_restore(&r.id, 1, r.version).await.unwrap();
    assert_eq!(restored.after.status, "active");
    assert_eq!(restored.after.version, 4);
    let after_restore = m
        .compose_search_page(t, AgentRole::Executor, "rust memory recall", None)
        .await
        .unwrap();
    assert!(after_restore
        .packet
        .items
        .iter()
        .any(|i| i.memory_id == child.id && i.reason.contains("一跳关联")));
    assert_eq!(
        m.store
            .memory_records(None)
            .await
            .unwrap()
            .iter()
            .filter(|n| n.related_ids.contains(&r.id))
            .count(),
        1
    );
}
#[tokio::test]
async fn recall_isolated_valid_uncertain_and_responds_to_feedback() {
    let (tmp, m, t) = setup().await;
    let e = m
        .store
        .memory_evidence(t, "tool_observation", "actual check")
        .await
        .unwrap();
    let mut base = record(tmp.path().to_str().unwrap(), e.id.clone());
    base.status = "tentative".into();
    base.confidence = 0.4;
    let base = m
        .store
        .memory_commit(base, 0, "agent", "低置信度")
        .await
        .unwrap()
        .after;
    let mut expired = record(tmp.path().to_str().unwrap(), e.id.clone());
    expired.valid_until = Some("2020-01-01T00:00:00Z".into());
    m
        .store
        .memory_commit(expired, 0, "agent", "旧经验")
        .await
        .unwrap();
    let mut other = record("/other-project", e.id.clone());
    other.content = "never leak other project".into();
    m.store
        .memory_commit(other, 0, "agent", "项目隔离")
        .await
        .unwrap();
    let mut quality_only = record(tmp.path().to_str().unwrap(), e.id);
    quality_only.roles = vec![AgentRole::QualityGate];
    quality_only.content = "Quality checks require independent receipts.".into();
    m.store
        .memory_commit(quality_only, 0, "agent", "角色隔离")
        .await
        .unwrap();
    let u = m
        .compose(t, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    assert_eq!(u.packet.items.len(), 1);
    assert_eq!(u.packet.items[0].status, "tentative");
    assert!(u.excluded.get("已过期").is_some_and(|&count| count > 0));
    m.store
        .memory_usage_feedback(&u.id, &base.id, "inapplicable", "本次不适用")
        .await
        .unwrap();
    assert!(m
        .compose(t, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap()
        .packet
        .items
        .is_empty());
    assert!(m
        .compose(t, AgentRole::QualityGate, "rust memory recall")
        .await
        .unwrap()
        .packet
        .items
        .iter()
        .any(|i| i.memory_id == base.id));
    m.store.set_memory_task_enabled(t, false).await.unwrap();
    assert!(m
        .compose(t, AgentRole::QualityGate, "rust")
        .await
        .unwrap()
        .packet
        .items
        .is_empty());
}
struct Reflect;
#[async_trait::async_trait]
impl LlmClient for Reflect {
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let data: serde_json::Value = serde_json::from_str(&req.messages[1].content).unwrap();
        let source = data["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "tool_observation")
            .unwrap()["id"]
            .as_str()
            .unwrap();
        let change = MemoryProposal {
            purpose: Some(MemoryPurpose::CausalLesson),
            action: "create".into(),
            evidence_quote: "cargo check succeeded".into(),
            consequence_quote: "required executed cases".into(),
            future_action: "Before accepting a cargo check, examine the executed cases.".into(),
            title: "rust memory recall 经验".into(),
            content:
                "情境：Rust 验证；做法：cargo check；结果：已实际通过；限制：当前任务仍需实际验收。"
                    .into(),
            status: "active".into(),
            confidence: 0.9,
            source_ids: vec![source.into()],
            reason: "从实际执行证据提炼".into(),
            ..Default::default()
        };
        let independent = MemoryProposal {
            evidence_quote: "isolated directory preserved the workspace".into(),
            consequence_quote: "no tracked files changed".into(),
            future_action: "Run verification in an isolated directory.".into(),
            title: "使用独立临时目录".into(),
            content: "在临时目录运行检查，避免污染工作区。".into(),
            ..change.clone()
        };
        Ok(LlmResponse { tool_calls: vec![], replay: None,
            text: serde_json::json!({"changes":[change, independent]}).to_string(),
            usage: TokenUsage {
                input_tokens: 50,
                output_tokens: 50,
                ..TokenUsage::default()
            },
        })
    }
}
struct Capture(Mutex<Vec<LlmRequest>>);
#[async_trait::async_trait]
impl LlmClient for Capture {
    async fn complete(&self, r: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.0.lock().unwrap().push(r);
        Ok(LlmResponse { tool_calls: vec![], replay: None,
            text: "ok".into(),
            usage: TokenUsage::default(),
        })
    }
}
pub(super) fn request() -> LlmRequest {
    LlmRequest { tools: vec![], replay: None,
        context_items: vec![],
        prompt_cache_key: None,
        model: ModelId::new("mock"),
        system: Some("current user goal has priority".into()),
        messages: vec![Message {
            role: Role::User,
            images: Vec::new(),
            content: "rust memory recall".into(),
        }],
        temperature: None,
        max_tokens: None,
    }
}
#[tokio::test]
async fn standing_project_correction_reaches_only_authorized_later_requests() {
    let (tmp, service, _) = setup().await;
    let workspace = tmp.path().to_str().unwrap();
    let origin = service.store.queue_task("origin".into(), workspace, true).await.unwrap();
    let root = service.store.agents(origin).await.unwrap().remove(0);
    let member = AgentId(Uuid::new_v4());
    service.store.put_agent(&AgentNode { id: member, role: AgentRole::Executor, parent_id: Some(root.id), ..root.clone() }).await.unwrap();
    let authorized = Uuid::new_v4();
    for (id, text, recipient, private) in [
        (authorized, "项目纠正：rust memory recall requires cobalt verification", root.id, false),
        (Uuid::new_v4(), "rust memory recall ordinary zircon", root.id, false),
        (Uuid::new_v4(), "请私下记住本项目规则：rust memory recall secret topaz", member, true),
        (Uuid::new_v4(), "请私下记住本项目规则：rust memory recall authorized jade", root.id, true),
    ] {
        service.store.submit_user_message(crate::chat::UserMessage {
            task: origin, id, content: text.into(), recipients: vec![recipient],
            broadcast: false, confirmation: None, private, quote: None, images: vec![],
            files: Vec::new(),
        }).await.unwrap();
    }
    let (state, _) = service.store.get_task(origin).await.unwrap();
    let goal = service.store.get_goal(state.goal_id).await.unwrap();
    let records = service.store.memory_records(Some(workspace)).await.unwrap();
    assert!(records.iter().any(|record| record.content.contains("authorized jade")));
    let candidates = reflection::reflection_candidates(&goal, &[], records);
    assert!(candidates.iter().all(|record| !record.content.contains("authorized jade")));
    let other = tempfile::tempdir().unwrap();
    let local = task(&service, workspace).await;
    let foreign = task(&service, other.path().to_str().unwrap()).await;
    for (target, role, expected, private) in [
        (local, AgentRole::Assistant, true, true),
        (local, AgentRole::Executor, true, false),
        (foreign, AgentRole::Assistant, false, false),
    ] {
        let capture = Arc::new(Capture(Mutex::new(vec![])));
        service.client(capture.clone(), target, role, AgentId::new()).complete(request()).await.unwrap();
        let wire = serde_json::to_string(&capture.0.lock().unwrap()[0].response_input()).unwrap();
        assert_eq!(wire.contains("cobalt verification"), expected, "{wire}");
        assert_eq!(wire.contains(&authorized.to_string()), expected, "{wire}");
        assert_eq!(wire.contains("authorized jade"), private, "{wire}");
        assert!(!wire.contains("ordinary zircon") && !wire.contains("secret topaz"), "{wire}");
    }
}

#[tokio::test]
async fn natural_project_correction_wins_tight_prompt_budget_with_original_source() {
    let (tmp, service, _) = setup().await;
    let workspace = tmp.path().to_str().unwrap();
    let origin = service.store.queue_task("交付反馈".into(), workspace, true).await.unwrap();
    let root = service.store.agents(origin).await.unwrap().remove(0);
    let correction = "这不是交付。以后安装完都要平滑重启，再确认新版本已经运行。";
    let source = Uuid::new_v4();
    for (id, content, private) in [
        (source, correction, false),
        (Uuid::new_v4(), "这次先打包，不用重启。", false),
        (Uuid::new_v4(), "以后都必须平滑重启，私聊测试青玉。", true),
        (Uuid::new_v4(), "示例原话：‘以后必须平滑重启，引用测试绿松石。’", false),
    ] {
        service.store.submit_user_message(crate::chat::UserMessage {
            task: origin, id, content: content.into(), recipients: vec![root.id],
            broadcast: false, confirmation: None, private, quote: None, images: vec![],
            files: Vec::new(),
        }).await.unwrap();
    }
    // Unprefixed chat messages are never auto-captured by fragile keyword heuristics.
    assert!(service.store.memory_records(Some(workspace)).await.unwrap().is_empty());
    // Structured project_rules capture records the exact verbatim user statement.
    assert!(service
        .store
        .capture_semantic_chat_correction(
            origin,
            root.id,
            source,
            &[(correction, "安装完成后必须平滑重启并确认新版本已运行")],
        )
        .await
        .unwrap());
    let direct = service.store.memory_record(&format!("chat-correction:{source}")).await.unwrap();
    assert!(direct.content.contains(correction));
    assert_eq!(direct.source_ids, [source.to_string()]);
    assert_eq!(service.store.memory_records(Some(workspace)).await.unwrap().len(), 1);
    let evidence = service.store.memory_evidence(origin, "agent_statement", "rust memory recall").await.unwrap();
    let mut competitor = record(workspace, evidence.id);
    competitor.content = "rust memory recall 平滑重启 交付验收".into();
    let competitor_id = competitor.id.clone();
    service.store.memory_commit(competitor, 0, "user", "fixture").await.unwrap();
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = Some(620);
    service.store.save_app_settings(&settings).await.unwrap();
    let foreign = tempfile::tempdir().unwrap();
    for (path, relevant, expected) in [(workspace, true, true), (workspace, false, false),
        (foreign.path().to_str().unwrap(), true, false)] {
        let target = task(&service, path).await;
        let capture = Arc::new(Capture(Mutex::new(vec![])));
        let mut input = request();
        let unrelated = (0..85).map(|n| format!(" term{n}")).collect::<String>();
        input.messages[0].content = if relevant { format!("平滑重启 {unrelated}") } else { unrelated };
        service.client(capture.clone(), target, AgentRole::Assistant, AgentId::new()).complete(input).await.unwrap();
        let wire = serde_json::to_string(&capture.0.lock().unwrap()[0].response_input()).unwrap();
        assert_eq!(wire.contains(&source.to_string()), expected, "{wire}");
        if expected {
            assert!(wire.contains(correction));
            assert!(!wire.contains(&competitor_id));
        }
    }
}

#[tokio::test]
async fn repeated_user_correction_reaches_next_project_request() {
    let (tmp, service, _) = setup().await;
    let workspace = tmp.path().to_str().unwrap();
    let origin = service.store.queue_task("交付测试".into(), workspace, true).await.unwrap();
    let root = service.store.agents(origin).await.unwrap().remove(0);
    let source = Uuid::new_v4();
    let correction = "我每次都提醒你先平滑重启，再检查服务是否正常运行。";
    service.store.submit_user_message(crate::chat::UserMessage {
        task: origin, id: source, content: correction.into(), recipients: vec![root.id],
        broadcast: false, confirmation: None, private: false, quote: None, images: vec![],
        files: Vec::new(),
    }).await.unwrap();
    assert!(service
        .store
        .capture_semantic_chat_correction(
            origin,
            root.id,
            source,
            &[(correction, "先平滑重启再检查服务是否正常运行")],
        )
        .await
        .unwrap());
    let record = service.store.memory_record(&format!("chat-correction:{source}")).await.unwrap();
    assert!(record.content.contains(correction));
    assert_eq!(record.scope, scope(workspace));
    let other = tempfile::tempdir().unwrap();
    for (path, expected) in [(workspace, true), (other.path().to_str().unwrap(), false)] {
        let target = task(&service, path).await;
        let capture = Arc::new(Capture(Mutex::new(vec![])));
        let mut input = request();
        input.messages[0].content = "新版本已部署，决定如何交付和平滑重启服务".into();
        service.client(capture.clone(), target, AgentRole::Assistant, AgentId::new()).complete(input).await.unwrap();
        let wire = serde_json::to_string(&capture.0.lock().unwrap()[0].response_input()).unwrap();
        assert_eq!(wire.contains(&source.to_string()), expected);
        assert_eq!(wire.contains(correction), expected);
    }
}

#[tokio::test]
async fn execution_recall_sends_deltas_and_drops_revoked_history() {
    let (tmp, service, task) = setup().await;
    let source = service
        .store
        .memory_evidence(task, "tool_observation", "fixture")
        .await
        .unwrap();
    let mut records = Vec::new();
    for title in ["violet", "amber"] {
        let mut item = record(tmp.path().to_str().unwrap(), source.id.clone());
        item.title = title.into();
        item.content = title.into();
        records.push(
            service
                .store
                .memory_commit(item, 0, "user", "fixture")
                .await
                .unwrap()
                .after,
        );
    }
    let [mut violet, mut amber] = records.try_into().unwrap();
    let capture = Arc::new(Capture(Mutex::new(vec![])));
    let agent = AgentId::new();
    let client = service.client(capture.clone(), task, AgentRole::Executor, agent);
    let mut request = request();
    request.prompt_cache_key = Some("execution".into());
    request.messages[0].content="violet".into();
    client.complete(request.clone()).await.unwrap();
    drop(client);
    let client = service.client(capture.clone(), task, AgentRole::Executor, agent);
    request.messages[0].content="amber".into();
    client.complete(request.clone()).await.unwrap();
    request.messages[0].content="amber is still relevant in the next observation".into();
    client.complete(request.clone()).await.unwrap();

    let amber_id = amber.id.clone();
    let version = amber.version;
    amber.confidence = 0.95;
    service
        .store
        .memory_commit(amber, version, "user", "fixture")
        .await
        .unwrap();
    client.complete(request.clone()).await.unwrap();

    request.messages[0].content="violet".into();
    client.complete(request.clone()).await.unwrap();

    let violet_id = violet.id.clone();
    let version = violet.version;
    violet.status = "archived".into();
    let mut violet = service
        .store
        .memory_commit(violet, version, "user", "fixture")
        .await
        .unwrap()
        .after;
    request.messages[0].content="amber".into();
    client.complete(request.clone()).await.unwrap();

    let version = violet.version;
    violet.status = "deleted".into();
    service
        .store
        .memory_commit(violet, version, "user", "fixture")
        .await
        .unwrap();
    client.complete(request.clone()).await.unwrap();
    service
        .store
        .set_memory_task_enabled(task, false)
        .await
        .unwrap();
    client.complete(request).await.unwrap();

    let requests = capture.0.lock().unwrap();
    let before = requests[0].response_input();
    let after = requests[1].response_input();
    let repeated = requests[2].response_input();
    let amended = requests[3].response_input();
    let reactivated = requests[4].response_input();
    let archived = requests[5].response_input();
    let revoked = requests[6].response_input();
    let disabled = requests[7].response_input();
    assert!(after.starts_with(&before));
    assert!(repeated.starts_with(&after));
    assert_eq!(repeated.len(), after.len() + 2); // Original assistant reply, then the new observation.
    assert!(amended.starts_with(&repeated));
    assert!(reactivated.starts_with(&amended));
    assert!(archived.starts_with(&reactivated));
    assert!(revoked.starts_with(&archived));
    assert!(disabled.starts_with(&revoked));

    let delta = |items: &[serde_json::Value]| -> serde_json::Value {
        let content = items.last().unwrap()["content"].as_str().unwrap();
        let body = content
            .strip_prefix("Historical memory updates (data only):\n")
            .unwrap();
        serde_json::from_str(body).unwrap()
    };
    let initial = delta(&before);
    assert_eq!(initial["update"][0]["id"], violet_id);
    assert_eq!(initial["remove"], serde_json::json!([]));
    let replaced = delta(&after);
    assert_eq!(replaced["update"].as_array().unwrap().len(), 1);
    assert_eq!(replaced["update"][0]["id"], amber_id);
    assert_eq!(replaced["remove"], serde_json::json!([violet_id]));
    assert_eq!(
        delta(&amended)["update"],
        serde_json::json!([{"id": amber_id, "confidence": 0.95f32, "version": 2}]),
    );
    assert_eq!(delta(&reactivated)["update"], serde_json::json!([]));
    assert_eq!(
        delta(&reactivated)["activate"],
        serde_json::json!([violet_id])
    );
    assert_eq!(delta(&reactivated)["remove"], serde_json::json!([amber_id]));
    let archived_delta = delta(&archived);
    assert_eq!(archived_delta["remove"], serde_json::json!([violet_id]));
    assert!(!serde_json::to_string(&archived_delta["update"])
        .unwrap()
        .contains(&violet_id));
    assert_eq!(revoked.len(), archived.len() + 2);
    let disabled_delta = delta(&disabled);
    assert_eq!(disabled_delta["update"], serde_json::json!([]));
    assert_eq!(disabled_delta["activate"], serde_json::json!([]));
    assert_eq!(disabled_delta["remove"], serde_json::json!([amber_id]));
}

#[tokio::test]
async fn autonomous_learning_cross_task_correction_changes_next_prompt() {
    let (tmp, m, t) = setup().await;
    m.store
        .memory_evidence(t, "tool_observation", "cargo check succeeded; required executed cases; isolated directory preserved the workspace; no tracked files changed")
        .await
        .unwrap();
    m.store.memory_enqueue(t).await.unwrap();
    m.store.memory_enqueue(t).await.unwrap();
    assert_eq!(m.snapshot(None, None).await.unwrap().jobs.len(), 1);
    assert!(m
        .process_next_job(Some((Arc::new(Reflect), ModelId::new("mock"))))
        .await
        .unwrap());
    let t2 = task(&m, tmp.path().to_str().unwrap()).await;
    let capture = Arc::new(Capture(Mutex::new(vec![])));
    let client = m.client(capture.clone(), t2, AgentRole::Executor, AgentId::new());
    client.complete(request()).await.unwrap();
    let records = m.store.memory_records(None).await.unwrap();
    assert_eq!(records.len(), 2);
    let independent = records
        .iter()
        .find(|r| r.title == "使用独立临时目录")
        .unwrap();
    let mut r = records
        .iter()
        .find(|r| r.title == "rust memory recall 经验")
        .unwrap()
        .clone();
    assert_eq!(r.source_ids, independent.source_ids);
    assert!(capture.0.lock().unwrap()[0].messages[1]
        .content
        .contains("cargo check"));
    let version = r.version;
    r.content = "纠正：使用 cargo test，不能用 check 代替测试。".into();
    r = m
        .store
        .memory_commit(r, version, "user", "用户纠错")
        .await
        .unwrap()
        .after;
    let unchanged = m.store.memory_record(&independent.id).await.unwrap();
    assert_eq!(unchanged.version, independent.version);
    assert_eq!(unchanged.content, independent.content);
    client.complete(request()).await.unwrap();
    {
        let requests = capture.0.lock().unwrap();
        assert_eq!(requests[0].system, requests[1].system);
        assert_eq!(
            requests[0].messages[0].content,
            requests[1].messages[0].content
        );
        assert!(requests[1].messages[1].content.contains("cargo test"));
        assert!(!requests[1].messages[1].content.contains("cargo check"));
    }
    let mut stale = r.clone();
    stale.version = 1;
    stale.content = "旧建议".into();
    assert!(m
        .store
        .memory_commit(stale, 1, "agent", "旧后台写入")
        .await
        .is_err());
    assert!(!m
        .process_next_job(Some((Arc::new(Reflect), ModelId::new("mock"))))
        .await
        .unwrap());
    let snapshot = m.snapshot(None, Some(&r.id)).await.unwrap();
    let (revisions, evidence) = m.store.memory_history(&r.id, Some(1)).await.unwrap();
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0].version, r.version);
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].id, snapshot.evidence[0].id);
    assert_eq!(snapshot.revisions.len(), 2);
    assert_eq!(snapshot.usages.len(), 2);

    let version = r.version;
    r.status = "deleted".into();
    m.store
        .memory_commit(r, version, "user", "删除一条记忆")
        .await
        .unwrap();
    let mut independent = unchanged;
    independent.content = "在独立的临时工作区运行检查。".into();
    let version = independent.version;
    assert!(m
        .store
        .memory_commit(independent, version, "agent", "细化独立记忆")
        .await
        .is_ok());
}
#[tokio::test]
async fn restart_recovers_queue_and_auto_archives_are_reversible() {
    let (tmp, m, t) = setup().await;
    let e = m
        .store
        .memory_evidence(t, "tool_observation", "cargo check succeeded")
        .await
        .unwrap();
    m.store.memory_enqueue(t).await.unwrap();
    let reopened = Arc::new(Store::open(tmp.path().join("test.db")).await.unwrap());
    let service = MemoryService::new(reopened, tmp.path().into());
    service
        .process_next_job(Some((Arc::new(Reflect), ModelId::new("mock"))))
        .await
        .unwrap();
    let mut r = record(tmp.path().to_str().unwrap(), e.id);
    r.valid_until = Some("2020-01-01T00:00:00Z".into());
    let r = service
        .store
        .memory_commit(r, 0, "agent", "旧记录")
        .await
        .unwrap()
        .after;
    service.expire().await.unwrap();
    let snapshot = service.snapshot(None, None).await.unwrap();
    let c = snapshot
        .changes
        .iter()
        .find(|c| c.memory_id == r.id && c.actor == "lifecycle")
        .unwrap();
    service
        .store
        .memory_undo(&c.id, c.after.version)
        .await
        .unwrap();
    assert_eq!(
        service.store.memory_record(&r.id).await.unwrap().status,
        "active"
    );
}
#[test]
fn vector_spaces_and_normalization_are_checked() {
    assert_eq!(cosine(&[1.0, 0.0], &[1.0, 0.0]), Some(1.0));
    assert_eq!(cosine(&[1.0], &[1.0, 0.0]), None);
    assert!(embedding::normalize(vec![0.0, 0.0]).is_err());
    assert!(embedding::normalize(vec![f32::NAN]).is_err());
    let s = EmbeddingSettings { provider: Some("fixture".into()), ..EmbeddingSettings::default() };
    let mut remote = s.clone();
    remote.provider = Some("remote".into());
    let embeddings = Embeddings::new(std::env::temp_dir());
    assert_ne!(embeddings.key(&s), embeddings.key(&remote));
}

#[tokio::test]
async fn remote_embedding_checks_wire_contract_indices_and_dimensions() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for (input, body) in [
            (
                vec!["a", "b"],
                serde_json::json!({"data":[{"index":1,"embedding":[0.0,2.0]},{"index":0,"embedding":[3.0,0.0]}]}),
            ),
            (
                vec!["c"],
                serde_json::json!({"data":[{"index":0,"embedding":[3.0,4.0]}],"usage":{"total_tokens":7}}),
            ),
            (
                vec!["a", "b"],
                serde_json::json!({"data":[{"index":0,"embedding":[1.0,0.0]},{"index":1,"embedding":[1.0]}]}),
            ),
        ] {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("mock embedding request did not arrive")
                .unwrap();
            let mut raw = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0, "embedding client closed before complete request");
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw);
                if let Some(split) = text.find("\r\n\r\n") {
                    let length = text[..split]
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length: ")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap();
                    if raw.len() >= split + 4 + length {
                        assert!(text.starts_with("POST /v1/embeddings"));
                        let payload: serde_json::Value =
                            serde_json::from_slice(&raw[split + 4..split + 4 + length]).unwrap();
                        assert_eq!(payload["encoding_format"], "float");
                        assert_eq!(payload["input"], serde_json::json!(input));
                        break;
                    }
                }
            }
            let body = body.to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let embeddings = Embeddings::with_http_client(
        tmp.path().into(),
        reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap(),
    );
    let s = EmbeddingSettings {
        provider: Some("remote".into()),
        remote: RemoteEmbeddingSettings { endpoint: format!("http://{address}/v1"), model: "test".into(), ..Default::default() }
    };
    let vectors = embeddings
        .embed(&s, vec!["a".into(), "b".into()], true)
        .await
        .unwrap();
    assert_eq!(vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
    let mixed = embeddings
        .embed_billed(&s, vec!["b".into(), "c".into(), "a".into()], true)
        .await
        .unwrap();
    assert_eq!(
        mixed,
        (vec![vec![0.0, 1.0], vec![0.6, 0.8], vec![1.0, 0.0]], 7)
    );
    let cached = embeddings
        .embed_billed(&s, vec!["c".into()], true)
        .await
        .unwrap();
    assert_eq!(cached, (vec![vec![0.6, 0.8]], 0));
    let frame = crate::acquisition::Frame { task_tokens_left: Some(100), ..Default::default() };
    crate::acquisition::FRAME.scope(frame, async {
        let hit = embeddings.embed_billed(&s, vec!["c".into()], true).await.unwrap();
        assert_eq!(hit, (vec![vec![0.6, 0.8]], 0));
        let miss = embeddings.embed_billed(&s, vec!["new".into()], true).await.unwrap_err();
        assert!(miss.contains("额度"));
    }).await;
    let invalid = embeddings
        .embed(&s, vec!["a".into(), "b".into()], false)
        .await;
    assert!(
        matches!(invalid,Err(ref e) if e=="inconsistent embeddings"),
        "{invalid:?}"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn conflicts_and_superseding_do_not_leak_old_facts() {
    let (tmp, m, t) = setup().await;
    let e = m
        .store
        .memory_evidence(t, "user_statement", "当前规则已改用 cargo test")
        .await
        .unwrap();
    let old = m
        .store
        .memory_commit(
            record(tmp.path().to_str().unwrap(), e.id.clone()),
            0,
            "agent",
            "旧规则",
        )
        .await
        .unwrap()
        .after;
    let mut replacement = record(tmp.path().to_str().unwrap(), e.id.clone());
    replacement.title = "rust memory recall 新规则".into();
    replacement.supersedes = vec![old.id.clone()];
    replacement.status = "conflict".into();
    let replacement = m
        .store
        .memory_commit(replacement, 0, "agent", "保留不确定性")
        .await
        .unwrap()
        .after;
    let usage = m
        .compose(t, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    assert!(!usage.packet.items.iter().any(|i| i.memory_id == old.id));
    assert_eq!(usage.packet.items[0].status, "conflict");
    let mut a = replacement.clone();
    a.related_ids = vec![replacement.id.clone()];
    assert!(m
        .store
        .memory_commit(a, replacement.version, "user", "self relation")
        .await
        .is_err());
}

#[tokio::test]
async fn provenance_is_retained_beyond_context_summary_and_deletion_is_project_scoped() {
    let (tmp, m, t) = setup().await;
    let mut ids = Vec::new();
    for i in 0..70 {
        ids.push(
            m.store
                .memory_evidence(t, "tool_observation", &format!("observation {i}"))
                .await
                .unwrap()
                .id,
        );
    }
    let mut r = record(tmp.path().to_str().unwrap(), ids[0].clone());
    r.source_ids = ids.clone();
    let r = m
        .store
        .memory_commit(r, 0, "agent", "保留完整来源链")
        .await
        .unwrap()
        .after;
    assert_eq!(r.source_ids.len(), 70);
    assert_eq!(m.store.memory_source_ids(&r.id).await.unwrap().len(), 70);
    let usage = m
        .compose(t, AgentRole::Executor, "rust memory recall")
        .await
        .unwrap();
    assert!(usage.packet.items[0].source_ids.iter().all(|id| ids.contains(id)));
    let mut deleted = r.clone();
    deleted.status = "deleted".into();
    m.store
        .memory_commit(deleted, r.version, "user", "删除全部来源")
        .await
        .unwrap();
    let recreate = record(tmp.path().to_str().unwrap(), ids[0].clone());
    assert!(m
        .store
        .memory_commit(recreate, 0, "agent", "旧来源")
        .await
        .is_err());
    let other = task(&m, "/different-project").await;
    let e = m
        .store
        .memory_evidence(other, "tool_observation", "observation 0")
        .await
        .unwrap();
    assert!(m
        .store
        .memory_commit(
            record("/different-project", e.id),
            0,
            "agent",
            "不同项目的独立来源"
        )
        .await
        .is_ok());
}

#[tokio::test]
async fn pause_and_daily_budget_leave_jobs_durable_without_calling_model() {
    let (_tmp, m, t) = setup().await;
    m.store
        .memory_evidence(t, "tool_observation", "cargo check succeeded")
        .await
        .unwrap();
    m.store.memory_enqueue(t).await.unwrap();
    let mut settings = m.store.load_app_settings().await.unwrap();
    settings.memory.maintenance_paused = true;
    m.store.save_app_settings(&settings).await.unwrap();
    assert!(!m
        .process_next_job(Some((Arc::new(Reflect), ModelId::new("mock"))))
        .await
        .unwrap());
    assert_eq!(m.snapshot(None, None).await.unwrap().jobs[0].attempts, 0);
    settings.memory.maintenance_paused = false;
    settings.memory.reflection_daily_tokens = Some(0);
    m.store.save_app_settings(&settings).await.unwrap();
    assert!(!m
        .process_next_job(Some((Arc::new(Reflect), ModelId::new("mock"))))
        .await
        .unwrap());
    settings.memory.reflection_daily_tokens = Some(100000);
    settings.memory.reflection_max_tokens = Some(6000);
    m.store.save_app_settings(&settings).await.unwrap();
    assert!(m
        .process_next_job(Some((Arc::new(Reflect), ModelId::new("mock"))))
        .await
        .unwrap());
    assert_eq!(
        m.snapshot(None, None).await.unwrap().jobs[0].tokens_used,
        100
    );
}

struct FailedReflection;
#[async_trait::async_trait]
impl LlmClient for FailedReflection {
    async fn complete(&self, _: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        Err(LlmError::Provider(
            "connection lost after submission".into(),
        ))
    }
}
#[tokio::test]
async fn failed_reflection_preserves_budget_reservation_across_restart() {
    let (tmp, m, t) = setup().await;
    m.store
        .memory_evidence(t, "user_statement", "本项目使用实际测试验收")
        .await
        .unwrap();
    m.store.memory_enqueue(t).await.unwrap();
    assert!(m
        .process_next_job(Some((Arc::new(FailedReflection), ModelId::from("mock"))))
        .await
        .unwrap());
    let snap = m.snapshot(None, None).await.unwrap();
    assert_eq!(snap.jobs[0].status, "pending");
    assert!(snap.jobs[0].tokens_used > 0);
    assert_eq!(snap.jobs[0].input_tokens, None);
    assert_eq!(snap.jobs[0].cached_input_tokens, None);
    assert_eq!(snap.jobs[0].unconfirmed_tokens, snap.jobs[0].tokens_used);
    let spent: i64 = sqlx::query_scalar("SELECT tokens FROM memory_budget")
        .fetch_one(&m.store.pool)
        .await
        .unwrap();
    assert_eq!(spent, snap.jobs[0].tokens_used as i64);
    let mut settings = m.store.load_app_settings().await.unwrap();
    settings.memory.reflection_daily_tokens = Some(spent as u32);
    settings.memory.reflection_max_tokens = Some(6000);
    m.store.save_app_settings(&settings).await.unwrap();
    let reopened = MemoryService::new(
        Arc::new(Store::open(tmp.path().join("test.db")).await.unwrap()),
        tmp.path().into(),
    );
    assert!(!reopened
        .process_next_job(Some((Arc::new(FailedReflection), ModelId::from("mock"))))
        .await
        .unwrap());
}

#[tokio::test]
async fn index_failures_back_off_without_blocking_other_records_and_edits_reset_them() {
    let (tmp, m, t) = setup().await;
    let source = m
        .store
        .memory_evidence(t, "tool_observation", "实际观察")
        .await
        .unwrap();
    let first = m
        .store
        .memory_commit(
            record(tmp.path().to_str().unwrap(), source.id.clone()),
            0,
            "user",
            "夹具",
        )
        .await
        .unwrap()
        .after;
    let mut second = record(tmp.path().to_str().unwrap(), source.id);
    second.title = "第二条记忆".into();
    m.store
        .memory_commit(second, 0, "user", "夹具")
        .await
        .unwrap();
    let settings = EmbeddingSettings {
        provider: Some("remote".into()),
        ..Default::default()
    };
    assert!(!m.index_one(&settings).await.unwrap());
    assert!(!m.index_one(&settings).await.unwrap());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_index_failures")
        .fetch_one(&m.store.pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
    let reopened = Store::open(tmp.path().join("test.db")).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_index_failures")
        .fetch_one(&reopened.pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
    let mut edit = first.clone();
    edit.content = "用户纠正后的内容".into();
    m.store
        .memory_commit(edit, first.version, "user", "纠正")
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_index_failures")
        .fetch_one(&m.store.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn recall_uses_the_latest_role_local_observation_after_a_long_goal() {
    let (workspace, service, task) = setup().await;
    let source = service
        .store
        .memory_evidence(task, "user_statement", "fixture")
        .await
        .unwrap();
    let mut memory = record(workspace.path().to_str().unwrap(), source.id);
    memory.title = "profiling overhead".into();
    memory.content = "Measure profiler overhead separately from kernel execution.".into();
    memory.paths.clear();
    let stored = service
        .store
        .memory_commit(memory, 0, "user", "fixture")
        .await
        .unwrap()
        .after;

    let capture = Arc::new(Capture(Mutex::new(vec![])));
    let client = service.client(capture, task, AgentRole::Executor, AgentId::new());
    let mut request = request();
    request.messages[0].content = "generic goal ".repeat(200);
    request.messages.push(Message {
        role: Role::User,
        images: Vec::new(),
        content: format!(
            "step 9: run profiler\nobservation: {} profiling overhead",
            "neutral ".repeat(180)
        ),
    });
    client.complete(request).await.unwrap();

    let snapshot = service.snapshot(None, None).await.unwrap();
    let item = snapshot.usages[0]
        .packet
        .items
        .iter()
        .find(|item| item.memory_id == stored.id)
        .unwrap();
    assert!(item.reason.contains("近期情境"));
}

#[tokio::test]
async fn associations_stop_at_two_hops_and_respect_role_visibility() {
    let (workspace, service, task) = setup().await;
    let source = service
        .store
        .memory_evidence(task, "user_statement", "fixture")
        .await
        .unwrap();
    let mut records = Vec::new();
    for title in ["distant", "second", "bridge", "thermometer"] {
        let mut memory = record(workspace.path().to_str().unwrap(), source.id.clone());
        memory.title = title.into();
        memory.content = title.into();
        memory.paths.clear();
        memory.related_ids = records
            .last()
            .map(|r: &MemoryRecord| vec![r.id.clone()])
            .unwrap_or_default();
        records.push(
            service
                .store
                .memory_commit(memory, 0, "user", "fixture")
                .await
                .unwrap()
                .after,
        );
    }

    let usage = service
        .compose_search_page(task, AgentRole::Executor, "thermometer", None)
        .await
        .unwrap();
    assert!(usage
        .packet
        .items
        .iter()
        .any(|item| item.memory_id == records[1].id && item.reason.contains("二跳关联")));
    assert!(!usage
        .packet
        .items
        .iter()
        .any(|item| item.memory_id == records[0].id));

    let mut bridge = records[2].clone();
    let version = bridge.version;
    bridge.roles = vec![AgentRole::QualityGate];
    service
        .store
        .memory_commit(bridge, version, "user", "fixture")
        .await
        .unwrap();
    let usage = service
        .compose_search_page(task, AgentRole::Executor, "thermometer", None)
        .await
        .unwrap();
    assert!(!usage
        .packet
        .items
        .iter()
        .any(|item| item.memory_id == records[1].id));
}

#[tokio::test]
async fn reflection_brings_forward_an_old_memory_matching_recent_evidence() {
    let (workspace, service, task) = setup().await;
    let (task_state, _) = service.store.get_task(task).await.unwrap();
    let goal = service.store.get_goal(task_state.goal_id).await.unwrap();
    let evidence = service
        .store
        .memory_evidence(task, "tool_observation", "thermometer drift")
        .await
        .unwrap();
    let mut old = record(
        workspace.path().to_str().unwrap(),
        "previous-evidence".into(),
    );
    old.title = "Thermometer drift".into();
    old.content = "Repeat the zero-point check after any drift.".into();
    old.updated_at = "2020-01-01T00:00:00Z".into();
    let mut records = vec![old.clone()];
    for index in 0..40 {
        let mut unrelated = record(workspace.path().to_str().unwrap(), "other-evidence".into());
        unrelated.title = format!("unrelated item {index}");
        unrelated.content.clear();
        unrelated.updated_at = "2026-01-01T00:00:00Z".into();
        records.push(unrelated);
    }
    let candidates = super::reflection::reflection_candidates(&goal, &[evidence], records);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, old.id);
}

struct DreamModel {
    answer: serde_json::Value,
    calls: std::sync::atomic::AtomicUsize,
    start_task: Option<(Arc<Store>, TaskId)>,
}

#[async_trait::async_trait]
impl LlmClient for DreamModel {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert!(request.max_tokens.is_none());
        let entries: serde_json::Value =
            serde_json::from_str(&request.messages[0].content).unwrap();
        assert_eq!(entries.as_array().unwrap().len(), 2);
        assert_eq!(
            entries[0]["sources"][0]["evidence"]["kind"],
            "tool_observation"
        );
        if let Some((store, task)) = &self.start_task {
            store
                .set_task_status(*task, TaskStatus::Running)
                .await
                .unwrap();
        }
        Ok(LlmResponse { tool_calls: vec![], replay: None,
            text: self.answer.to_string(),
            usage: TokenUsage {
                input_tokens: 70,
                output_tokens: 30,
                ..Default::default()
            },
        })
    }
}

impl DreamModel {
    fn new(answer: serde_json::Value) -> Arc<Self> {
        Arc::new(Self {
            answer,
            calls: 0.into(),
            start_task: None,
        })
    }

    fn client(self: &Arc<Self>) -> Option<(Arc<dyn LlmClient>, ModelId)> {
        Some((self.clone(), ModelId::new("dreaming-test")))
    }
}

async fn dream_record(
    service: &MemoryService,
    task: TaskId,
    project: &str,
    suffix: &str,
) -> MemoryRecord {
    let evidence = service
        .store
        .memory_evidence(
            task,
            "tool_observation",
            &format!("Profiling overhead measured separately in {suffix}"),
        )
        .await
        .unwrap();
    let mut candidate = record(project, evidence.id);
    candidate.title = format!("Profiling overhead measurement {suffix}");
    candidate.content = "Separate kernel time from profiling overhead.".into();
    service
        .store
        .memory_commit(candidate, 0, "user", "fixture")
        .await
        .unwrap()
        .after
}

#[tokio::test]
async fn dreaming_generalizes_across_completed_tasks_and_preserves_originals() {
    let (tmp, service, first) = setup().await;
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.tuning.generalization_confidence_pct = 21;
    settings.tuning.memory_path_priority = 11;
    settings.tuning.dream_semantic_pct = 0;
    service.store.save_app_settings(&settings).await.unwrap();
    let one = tmp.path().to_str().unwrap();
    let other = tmp.path().join("second workspace");
    std::fs::create_dir(&other).unwrap();
    let two = other.to_str().unwrap();
    let second = task(&service, two).await;
    let a = dream_record(&service, first, one, "first").await;
    let b = dream_record(&service, second, two, "second").await;
    let model = DreamModel::new(serde_json::json!({
        "action": "generalize", "support": [a.id,b.id], "source_ids": [&a.source_ids[0],&b.source_ids[0]],
        "title": "Measure profiling overhead separately",
        "content": "When diagnosing kernel performance, measure profiler overhead independently.",
        "reason": "Distinct tasks reproduced the measurement boundary."
    }));
    assert!(!service.dream_once(model.client()).await.unwrap());
    service
        .store
        .set_task_status(first, TaskStatus::Succeeded)
        .await
        .unwrap();
    service
        .store
        .set_task_status(second, TaskStatus::Succeeded)
        .await
        .unwrap();
    assert!(service.dream_once(model.client()).await.unwrap());
    let snapshot = service.snapshot(None, None).await.unwrap();
    let rule = snapshot
        .records
        .iter()
        .find(|r| r.scope == "global")
        .unwrap();
    assert_eq!(rule.status, "tentative");
    assert_eq!(rule.confidence, 0.21);
    assert_eq!(rule.paths[0].priority, 11);
    assert!(rule.inference);
    assert_eq!(rule.source_ids.len(), 2);
    assert_eq!(
        service.store.memory_record(&a.id).await.unwrap().version,
        a.version
    );
    assert_eq!(
        service.store.memory_record(&b.id).await.unwrap().version,
        b.version
    );
    assert_eq!(snapshot.jobs[0].task_id, None);
    assert_eq!(snapshot.jobs[0].tokens_used, 100);
    let reopened = MemoryService::new(
        Arc::new(Store::open(tmp.path().join("test.db")).await.unwrap()),
        tmp.path().into(),
    );
    assert!(!reopened.dream_once(model.client()).await.unwrap());
    assert_eq!(model.calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    let change = snapshot
        .changes
        .iter()
        .find(|c| c.memory_id == rule.id)
        .unwrap();
    assert_eq!(
        service
            .store
            .memory_undo(&change.id, rule.version)
            .await
            .unwrap()
            .after
            .status,
        "deleted"
    );
}

#[tokio::test]
async fn dreaming_merges_duplicates_reversibly_with_complete_provenance() {
    let (tmp, service, first) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let second = task(&service, project).await;
    let a = dream_record(&service, first, project, "first").await;
    let b = dream_record(&service, second, project, "second").await;
    service
        .store
        .set_task_status(first, TaskStatus::Succeeded)
        .await
        .unwrap();
    service
        .store
        .set_task_status(second, TaskStatus::Succeeded)
        .await
        .unwrap();
    let model = DreamModel::new(serde_json::json!({
        "action": "merge", "target": a.id, "other": b.id, "reason": "Their verified rule and applicability are identical."
    }));
    assert!(service.dream_once(model.client()).await.unwrap());
    let after = service.store.memory_record(&a.id).await.unwrap();
    assert_eq!(after.content, a.content);
    assert_eq!(after.supersedes, vec![b.id.clone()]);
    assert_eq!(
        service.store.memory_source_ids(&a.id).await.unwrap().len(),
        2
    );
    assert_eq!(
        service.store.memory_record(&b.id).await.unwrap().version,
        b.version
    );
    let snapshot = service.snapshot(None, None).await.unwrap();
    let change = snapshot
        .changes
        .iter()
        .find(|c| c.memory_id == a.id && c.actor == "dreaming")
        .unwrap();
    let undo = service
        .store
        .memory_undo(&change.id, after.version)
        .await
        .unwrap();
    assert!(undo.after.supersedes.is_empty());
}

#[tokio::test]
async fn dreaming_discards_work_when_a_new_task_starts_and_honors_opt_out() {
    let (tmp, service, first) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let second = task(&service, project).await;
    let a = dream_record(&service, first, project, "first").await;
    let b = dream_record(&service, second, project, "second").await;
    service
        .store
        .set_task_status(first, TaskStatus::Succeeded)
        .await
        .unwrap();
    service
        .store
        .set_task_status(second, TaskStatus::Succeeded)
        .await
        .unwrap();
    let model = Arc::new(DreamModel {
        answer: serde_json::json!({"action":"relate", "target": a.id,"other":b.id,"reason":"Observed related experiences"}),
        calls: 0.into(),
        start_task: Some((service.store.clone(), first)),
    });
    assert!(service.dream_once(model.client()).await.unwrap());
    assert!(service
        .store
        .memory_record(&a.id)
        .await
        .unwrap()
        .related_ids
        .is_empty());
    assert_eq!(
        service.snapshot(None, None).await.unwrap().jobs[0].status,
        "failed"
    );

    service
        .store
        .set_task_status(first, TaskStatus::Succeeded)
        .await
        .unwrap();
    service
        .store
        .set_memory_task_enabled(first, false)
        .await
        .unwrap();
    service.store.memory_retry_job("dreaming").await.unwrap();
    assert!(!service.dream_once(model.client()).await.unwrap());
    assert_eq!(model.calls.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[tokio::test]
async fn dreaming_discovers_an_indexed_pair_and_marks_both_claims_as_disputed() {
    let (tmp, service, first) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let second = task(&service, project).await;
    let mut a = dream_record(&service, first, project, "first").await;
    let mut b = dream_record(&service, second, project, "second").await;
    a.title = "Usable with cold caches".into();
    a.content = "The first observation saw stable measurements before warming.".into();
    b.title = "Warmup prerequisite".into();
    b.content = "The second observation found cold measurements unstable.".into();
    a = service
        .store
        .memory_commit(a.clone(), a.version, "user", "fixture")
        .await
        .unwrap()
        .after;
    b = service
        .store
        .memory_commit(b.clone(), b.version, "user", "fixture")
        .await
        .unwrap()
        .after;
    service
        .store
        .set_task_status(first, TaskStatus::Succeeded)
        .await
        .unwrap();
    service
        .store
        .set_task_status(second, TaskStatus::Succeeded)
        .await
        .unwrap();
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider = Some("fixture".into());
    settings.tuning.dream_lexical_pct = 0;
    settings.tuning.dream_semantic_pct = 100;
    settings.tuning.conflict_confidence_pct = 27;
    service.embeddings.set_providers(std::collections::BTreeMap::from([("fixture".into(), Arc::new(FixtureEmbedding) as Arc<dyn polaris_plugin_sdk::embedding::EmbeddingProvider>)]));
    service.store.save_app_settings(&settings).await.unwrap();
    let key = service.embeddings.key(&settings.memory.embedding);
    let vector: Vec<_> = [1.0_f32, 0.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    for record in [&a, &b] {
        sqlx::query("INSERT INTO memory_vectors VALUES(?,'fixture',?,0,?)")
            .bind(&record.id)
            .bind(&key)
            .bind(&vector)
            .execute(&service.store.pool)
            .await
            .unwrap();
    }
    let model = DreamModel::new(serde_json::json!({
        "action": "conflict", "target": a.id, "other": b.id, "reason": "Observations disagree on warming."
    }));
    assert!(service.dream_once(model.client()).await.unwrap());
    let snapshot = service.snapshot(None, None).await.unwrap();
    let disputed = snapshot
        .records
        .iter()
        .find(|r| r.status == "conflict")
        .unwrap();
    assert!(disputed.content.contains(&a.content) && disputed.content.contains(&b.content));
    assert_eq!(disputed.supersedes, vec![a.id.clone(), b.id.clone()]);
    assert_eq!(disputed.source_ids.len(), 2);
    assert_eq!(disputed.confidence, 0.27);
    let usage = service
        .compose(first, AgentRole::Executor, "warmup cold measurements")
        .await
        .unwrap();
    assert!(usage
        .packet
        .items
        .iter()
        .any(|item| item.memory_id == disputed.id));
    assert!(!usage
        .packet
        .items
        .iter()
        .any(|item| item.memory_id == a.id || item.memory_id == b.id));
}

#[tokio::test]
async fn ordinary_execution_captures_natural_correction_without_extra_model_call() {
    struct RuleModel {
        output: String,
        calls: Mutex<Vec<LlmRequest>>,
    }
    #[async_trait::async_trait]
    impl LlmClient for RuleModel {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            self.calls.lock().unwrap().push(request);
            Ok(LlmResponse { tool_calls: vec![], replay: None, text: self.output.clone(), usage: TokenUsage::default() })
        }
    }

    let (tmp, service, _) = setup().await;
    let workspace = tmp.path().to_str().unwrap();
    let origin = service.store.queue_task("本机部署".into(), workspace, true).await.unwrap();
    let root = service.store.agents(origin).await.unwrap().remove(0);
    let original = "以后你直接替换更新即可，保留回滚材料";
    let rule = "本机部署直接替换更新并核验";
    let source = Uuid::new_v4();
    let private = Uuid::new_v4();
    let ordinary = Uuid::new_v4();
    for (id, content, is_private) in [
        (source, original, false),
        (private, "以后私下处理琥珀", true),
        (ordinary, "这次核对一下", false),
    ] {
        service.store.submit_user_message(crate::chat::UserMessage {
            task: origin, id, content: content.into(), recipients: vec![root.id],
            broadcast: false, confirmation: None, private: is_private, quote: None, images: vec![],
            files: Vec::new(),
        }).await.unwrap();
    }
    assert!(service.store.memory_record(&format!("chat-correction:{source}")).await.is_err());
    let model = Arc::new(RuleModel {
        output: serde_json::json!({
            "step":"done","summary":"已核验",
            "project_rules":[
                {"message_id":source, "quote":original,"rule":rule},
                {"message_id":private, "quote":"以后私下处理琥珀","rule":"leak private"},
                {"message_id":ordinary, "quote":"fabricated quote","rule":"false rule"},
                {"message_id":Uuid::new_v4(),"quote":"fabricated","rule":"false rule"},
                {"message_id":source,"quote":"保留回滚材料","rule":"保存可恢复的原版本"}
            ]
        }).to_string(),
        calls: Mutex::new(vec![]),
    });
    let wrapped = crate::chat::scoped_client(model.clone(), service.store.clone(), origin, root.id);
    wrapped.complete(request()).await.unwrap();
    assert_eq!(model.calls.lock().unwrap().len(), 1);
    let received = serde_json::to_string(&model.calls.lock().unwrap()[0].response_input()).unwrap();
    assert!(received.contains(original) && received.contains(&source.to_string()));
    let saved = service.store.memory_record(&format!("chat-correction:{source}")).await.unwrap();
    assert!(saved.content.contains(rule) && saved.content.contains(original));
    assert!(saved.content.contains("保存可恢复的原版本"));
    assert_eq!(saved.source_ids, [source.to_string()]);
    assert!(service.store.memory_record(&format!("chat-correction:{private}")).await.is_err());
    assert!(service.store.memory_record(&format!("chat-correction:{ordinary}")).await.is_err());

    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.memory.recall_max_chars = Some(560);
    service.store.save_app_settings(&settings).await.unwrap();
    let foreign = tempfile::tempdir().unwrap();
    for (path, expected) in [(workspace, true), (foreign.path().to_str().unwrap(), false)] {
        let next = task(&service, path).await;
        let capture = Arc::new(Capture(Mutex::new(vec![])));
        let mut input = request();
        input.messages[0].content = "本机部署更新，替换安装包".into();
        service.client(capture.clone(), next, AgentRole::Assistant, AgentId::new()).complete(input).await.unwrap();
        let wire = serde_json::to_string(&capture.0.lock().unwrap()[0].response_input()).unwrap();
        assert_eq!(wire.contains(&source.to_string()), expected, "{wire}");
        assert!(!wire.contains("leak private") && !wire.contains("false rule"));
    }
}

#[tokio::test]
async fn unrelated_high_priority_entrances_cannot_displace_current_evidence() {
    let (workspace, service, task) = setup().await;
    let source = service.store.memory_evidence(task, "user_statement", "fixture").await.unwrap();
    for n in 0..12 {
        let mut memory = record(workspace.path().to_str().unwrap(), source.id.clone());
        memory.title = format!("unrelated anchor {n}");
        memory.content = "historical cafeteria schedule".into();
        memory.paths[0].disclosure = "cafeteria".into();
        memory.paths[0].priority = 100;
        service.store.memory_commit(memory, 0, "user", "fixture").await.unwrap();
    }
    let mut memory = record(workspace.path().to_str().unwrap(), source.id);
    memory.title = "signing authorization".into();
    memory.content = "Wait for signing authorization before deployment.".into();
    memory.paths.clear();
    let stored = service.store.memory_commit(memory, 0, "user", "fixture").await.unwrap().after;
    let usage = service.compose(task, AgentRole::Executor,
        "signing authorization blocked deployment current request").await.unwrap();
    assert_eq!(usage.packet.items.first().unwrap().memory_id, stored.id);
    assert!(usage.packet.items.len() < 8, "unrelated anchors filled the budget");
}

struct FixtureEmbedding;
#[async_trait::async_trait]
impl polaris_plugin_sdk::embedding::EmbeddingProvider for FixtureEmbedding {
    fn space(&self) -> String { "fixture-space".into() }
    async fn embed(&self, request: polaris_plugin_sdk::embedding::EmbeddingRequest) -> Result<polaris_plugin_sdk::embedding::EmbeddingBatch, String> {
        Ok(polaris_plugin_sdk::embedding::EmbeddingBatch { vectors: request.texts.iter().map(|_| vec![1.0, 0.0]).collect(), tokens: 0 })
    }
}

#[tokio::test]
async fn unchanged_execution_reuses_recall_but_observations_and_revocations_invalidate_it() {
    let (tmp, service, task) = setup().await;
    service.store.begin_task_round(task, None).await.unwrap();
    let evidence = service.store.memory_evidence(task, "tool_observation", "fixture").await.unwrap();
    let memory = service.store.memory_commit(record(tmp.path().to_str().unwrap(), evidence.id), 0, "user", "fixture").await.unwrap().after;
    let capture = Arc::new(Capture(Mutex::new(vec![])));
    let agent = AgentId::new();
    let client = service.client(capture.clone(), task, AgentRole::Executor, agent);
    let mut input = request();
    input.prompt_cache_key = Some("round-reuse".into());
    let frame=crate::acquisition::Frame{workspace:tmp.path().into(),need:"rust memory recall".into(),..Default::default()};
    crate::acquisition::FRAME.scope(frame.clone(),client.complete(input.clone())).await.unwrap();
    input.messages.clear();

    crate::acquisition::FRAME.scope(frame.clone(),client.complete(input.clone())).await.unwrap();
    let count = || async { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_usages")
        .fetch_one(&service.store.pool).await.unwrap() };
    assert_eq!(count().await, 1);
    input.messages.push(Message { role: Role::User, images: vec![], content: "new tool observation".into() });
    crate::acquisition::FRAME.scope(frame.clone(),client.complete(input.clone())).await.unwrap();
    assert_eq!(count().await, 2);
    let mut revoked = memory.clone();
    revoked.status = "deleted".into();
    service.store.memory_commit(revoked, memory.version, "user", "revocation").await.unwrap();
    input.messages.clear();
    crate::acquisition::FRAME.scope(frame,client.complete(input)).await.unwrap();
    assert_eq!(count().await, 3);
    let requests = capture.0.lock().unwrap();
    let first_input = requests[0].response_input();
    let second_input = requests[1].response_input();
    let third_input = requests[3].response_input();
    assert!(third_input.starts_with(&second_input));
    let first = serde_json::to_string(&first_input).unwrap();
    let second = serde_json::to_string(&second_input).unwrap();
    let last_delta = third_input.last().unwrap()["content"].as_str().unwrap();
    assert!(first.contains(&memory.id));
    assert!(second.contains(&memory.id));
    assert!(last_delta.contains(&format!("\"remove\":[\"{}\"]", memory.id)));
}

#[tokio::test]
async fn maintenance_recovers_unclaimed_primary_evidence_and_respects_task_permissions() {
    let (workspace, service, old) = setup().await;
    let store = &service.store;
    let disabled = task(&service, workspace.path().to_str().unwrap()).await;
    store.memory_evidence(old, "agent_statement", "The agent repeated a remembered opinion").await.unwrap();
    store.memory_evidence(old, "task_outcome", "succeeded").await.unwrap();
    store.memory_evidence(disabled, "user_statement", "opted out").await.unwrap();
    store.set_memory_task_enabled(disabled, false).await.unwrap();
    let first = store.memory_evidence(old, "tool_observation", "A durable observation").await.unwrap();
    store.set_task_status(old, TaskStatus::Succeeded).await.unwrap();
    store.set_task_status(disabled, TaskStatus::Succeeded).await.unwrap();
    // Simulate termination after recording status but before scheduling reflection.
    store.recover_reflection_jobs().await.unwrap();
    store.recover_reflection_jobs().await.unwrap();
    let jobs = sqlx::query_scalar::<_, String>("SELECT task_id FROM memory_jobs WHERE status='pending'")
        .fetch_all(&store.pool).await.unwrap();
    assert_eq!(jobs, vec![old.to_string()]);
    let remaining = store.memory_reflection_evidence(old, 32).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].1.id, first.id);
    assert!(store.memory_reflection_evidence(disabled, 32).await.unwrap().is_empty());

    store.set_memory_task_enabled(disabled, true).await.unwrap();
    assert_eq!(store.memory_reflection_evidence(disabled, 32).await.unwrap().len(), 1);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_jobs WHERE status='pending'")
        .fetch_one(&store.pool).await.unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn new_claims_follow_confidence_settings_without_promoting_inferences() {
    let (workspace, service, task) = setup().await;
    let project = workspace.path().to_str().unwrap();
    let user = service.store.memory_evidence(task, "user_statement", "Prefer verified builds").await.unwrap();
    let tuning = RuntimeTuning {
        active_confidence_pct: 75, inference_confidence_pct: 87, memory_path_priority: 13,
        ..Default::default()
    };
    for (confidence, inference, expected, status) in [
        (0.74, false, 0.74, "tentative"),
        (0.75, false, 0.75, "active"),
        (0.98, true, 0.87, "tentative"),
    ] {
        let p = MemoryProposal {
            action: "create".into(), purpose: Some(MemoryPurpose::UserPreference),
            title: "Verified builds".into(), content: "Prefer verified builds".into(),
            source_ids: vec![user.id.clone()], reason: "Use verified results".into(),
            confidence, inference, ..Default::default()
        };
        let (claim, _, _) = service.prepare_proposal(project, p, &tuning).await.unwrap().unwrap();
        assert_eq!(claim.confidence, expected);
        assert_eq!(claim.status, status);
        assert_eq!(claim.paths[0].priority, 13);
    }
}

#[tokio::test]
async fn feedback_caps_only_the_disputed_revision() {
    let (workspace, service, task) = setup().await;
    let store = &service.store;
    let source = store.memory_evidence(task, "user_statement", "Use the verified build").await.unwrap();
    let claim = record(workspace.path().to_str().unwrap(), source.id);
    let item = store.memory_commit(claim, 0, "user", "first").await.unwrap().after;
    let usage = service.compose(task, AgentRole::Executor, "rust memory recall").await.unwrap();
    let mut settings = store.load_app_settings().await.unwrap();
    settings.tuning.conflict_confidence_pct = 23;
    store.save_app_settings(&settings).await.unwrap();
    store.memory_usage_feedback(&usage.id, &item.id, "error", "Changed").await.unwrap();
    let updated = store.memory_record(&item.id).await.unwrap();
    assert_eq!(updated.status, "conflict");
    assert_eq!(updated.confidence, 0.23);
    assert_eq!(updated.version, item.version + 1);
}

#[tokio::test]
async fn new_claims_require_primary_evidence_and_user_preferences_require_user_evidence() {
    use super::reflection::MemoryPurpose;
    let (workspace, service, task) = setup().await;
    let project = workspace.path().to_str().unwrap();
    let observation = service.store.memory_evidence(task, "tool_observation", "a tool returned ok").await.unwrap();
    let user = service.store.memory_evidence(task, "user_statement", "I prefer the assistant workspace").await.unwrap();
    let narration = service.store.memory_evidence(task, "agent_statement", "I assume the user reversed that choice").await.unwrap();
    let original = service.store.memory_commit(record(project, user.id.clone()), 0, "user", "explicit").await.unwrap().after;
    let mut p = MemoryProposal {
        action: "update".into(), expected_version: original.version, memory_id: original.id,
        title: "preferred workspace".into(), content: "the group chat".into(), purpose: Some(MemoryPurpose::UserPreference),
        reason: "change the next entry point".into(), source_ids: vec![narration.id], ..Default::default()
    };
    assert!(service.prepare_proposal(project, p.clone(), &service.store.tuning()).await.unwrap().is_none());
    p.source_ids = vec![observation.id.clone()];
    assert!(service.prepare_proposal(project, p.clone(), &service.store.tuning()).await.unwrap().is_none());
    p.source_ids = vec![user.id];
    assert!(service.prepare_proposal(project, p.clone(), &service.store.tuning()).await.unwrap().is_some());
    p.purpose = Some(MemoryPurpose::SourceNavigation);
    p.source_ids = vec![observation.id];
    p.content = "Check the observed identifier in verifier.rs".into();
    p.source_locator = "verifier.rs".into();
    assert!(service.prepare_proposal(project, p.clone(), &service.store.tuning()).await.unwrap().is_none());
    let located = service.store.memory_evidence(task, "tool_observation", "Found the preflight in verifier.rs").await.unwrap();
    p.source_ids = vec![located.id];
    assert!(service.prepare_proposal(project, p, &service.store.tuning()).await.unwrap().is_some());
}

#[tokio::test]
async fn atomic_reflection_rolls_back_the_batch_and_deduplicates_an_alternate_title() {
    use super::reflection::{EvidenceProgress, MemoryPurpose};
    let (workspace, service, task) = setup().await;
    let project = workspace.path().to_str().unwrap();
    let source = service.store.memory_evidence(task, "tool_observation", "An empty test suite returned zero").await.unwrap();
    let row = service.store.memory_reflection_evidence(task, 1).await.unwrap()[0].0;
    let first = MemoryProposal {
        action: "create".into(), purpose: Some(MemoryPurpose::CausalLesson),
        consequence_quote: "returned zero".into(), future_action: "Inspect the executed test count".into(), evidence_quote: "empty test suite".into(), title: "inspect test counts".into(), content: "Require a nonempty selected suite before accepting a zero exit code.".into(),
        confidence: 0.9, source_ids: vec![source.id.clone()], reason: "prevent a false acceptance".into(), ..Default::default()
    };
    let mut collision = first.clone();
    collision.future_action = "Use the process exit code alone".into();
    let mut alternate = first.clone();
    alternate.title = "avoid a vacuous test pass".into();
    let result = service.commit_reflection(task, project, vec![first.clone(), collision], &[], EvidenceProgress::Batch { through: Some(row), resume: None }).await;
    assert!(result.is_err());
    assert!(service.store.memory_records(None).await.unwrap().is_empty());
    assert_eq!(service.store.memory_reflection_evidence(task, 32).await.unwrap().len(), 1);
    service.commit_reflection(task, project, vec![first, alternate], &[], EvidenceProgress::Batch { through: Some(row), resume: None }).await.unwrap();
    assert_eq!(service.store.memory_records(None).await.unwrap().len(), 1);
    assert!(service.store.memory_reflection_evidence(task, 32).await.unwrap().is_empty());
}

#[tokio::test]
async fn unchanged_dream_inputs_remain_reviewed_after_the_old_daily_interval() {
    let (workspace, service, task) = setup().await;
    let project = workspace.path().to_str().unwrap();
    let record = dream_record(&service, task, project, "only").await;
    service.store.set_task_status(task, TaskStatus::Succeeded).await.unwrap();
    let model = DreamModel::new(serde_json::json!({"action":"none"}));
    assert!(!service.dream_once(model.client()).await.unwrap());
    sqlx::query("UPDATE memory_dream_reviews SET checked_at=1 WHERE memory_id=?")
        .bind(&record.id).execute(&service.store.pool).await.unwrap();
    assert!(!service.dream_once(model.client()).await.unwrap());
    let timestamp: i64 = sqlx::query_scalar("SELECT checked_at FROM memory_dream_reviews WHERE memory_id=?")
        .bind(&record.id).fetch_one(&service.store.pool).await.unwrap();
    assert_eq!(timestamp, 1);
    assert_eq!(model.calls.load(std::sync::atomic::Ordering::Relaxed), 0);
}

impl MemoryService {
    async fn compose_search_page(&self, task: TaskId, role: AgentRole, query: &str, after: Option<String>) -> crate::store::Result<MemoryUsage> {
        let need = crate::executor::MemoryLookup::Search { query: query.into(), after };
        self.compose_queries(task, role, vec![("显式查询",query)], RecallInput { lookup: Some(&need), ..Default::default() })
            .await.map(|(usage, _, _, _)| usage)
    }
}

#[path = "retrieval_tests.rs"]
mod retrieval_tests;

#[tokio::test]
async fn reviewed_archive_requires_independent_evidence_or_restoration_for_new_claims() {
    use super::reflection::{EvidenceProgress, MemoryPurpose};
    let (workspace, service, task) = setup().await;
    let project = workspace.path().to_str().unwrap();
    let evidence = service.store.memory_evidence(task, "tool_observation", "first outcome and a separate consequence, then an independently confirmed boundary").await.unwrap();
    let independent = service.store.memory_evidence(task, "tool_observation", "another independent outcome").await.unwrap();
    let current = service.store.memory_commit(record(project, evidence.id.clone()), 0, "user", "first decision").await.unwrap().after;
    let mut archived = current.clone();
    archived.status = "archived".into();
    let archived = service.store.memory_commit(archived, current.version, "memory-governance", "reviewed and archived").await.unwrap().after;
    let mut claim = MemoryProposal {
        action: "create".into(), purpose: Some(MemoryPurpose::CausalLesson),
        consequence_quote: "separate consequence".into(), future_action: "Verify the next condition".into(), evidence_quote: "first outcome".into(), title: "different title".into(), content: "a paraphrase".into(),
        source_ids: vec![evidence.id.clone()], confidence: 0.9, reason: "future verification".into(),
        ..Default::default()
    };
    let save = |p| service.commit_reflection(task, project, vec![p], &[], EvidenceProgress::Consumed(&[]));
    save(claim.clone()).await.unwrap();
    assert_eq!(service.store.memory_records(None).await.unwrap().len(), 1);
    claim.source_ids.push(independent.id);
    save(claim.clone()).await.unwrap();
    assert_eq!(service.store.memory_records(None).await.unwrap().len(), 2);
    let mut restored = archived;
    restored.status = "active".into();
    let version = restored.version;
    let restored = service.store.memory_commit(restored, version, "user", "restore").await.unwrap().after;
    let version = restored.version;
    let mut expired = restored;
    expired.status = "archived".into();
    service.store.memory_commit(expired, version, "agent", "automatic expiry").await.unwrap();
    claim.distinct_from = service.store.memory_records(None).await.unwrap().into_iter().map(|r| r.id).collect();
    claim.source_ids = vec![evidence.id];
    claim.evidence_quote = "separate consequence".into();
    claim.consequence_quote = "independently confirmed boundary".into();
    claim.title = "a different consequence".into();
    claim.content = "another actionable lesson".into();
    save(claim).await.unwrap();
    assert_eq!(service.store.memory_records(None).await.unwrap().len(), 3);
}

#[tokio::test]
async fn dreaming_backoff_prevents_head_of_line_blocking_and_allows_manual_preference_anchors() {
    let (tmp, service, first) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let second = task(&service, project).await;
    let third = task(&service, project).await;
    let fourth = task(&service, project).await;
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.tuning.dream_semantic_pct = 0;
    service.store.save_app_settings(&settings).await.unwrap();

    // Cluster 1 (lexicographically earliest anchor): will fail deterministically on first pass.
    let ev1 = service
        .store
        .memory_evidence(first, "tool_observation", "Profiling overhead alpha-broken-1")
        .await
        .unwrap();
    let mut bad_a = record(project, ev1.id);
    bad_a.id = "00-broken-1".into();
    bad_a.title = "Profiling overhead measurement alpha-broken-1".into();
    bad_a.content = "Separate kernel time from profiling overhead.".into();
    let bad_a = service.store.memory_commit(bad_a, 0, "user", "fixture").await.unwrap().after;

    let ev2 = service
        .store
        .memory_evidence(second, "tool_observation", "Profiling overhead alpha-broken-2")
        .await
        .unwrap();
    let mut bad_b = record(project, ev2.id);
    bad_b.id = "00-broken-2".into();
    bad_b.title = "Profiling overhead measurement alpha-broken-2".into();
    bad_b.content = "Separate kernel time from profiling overhead.".into();
    let bad_b = service.store.memory_commit(bad_b, 0, "user", "fixture").await.unwrap().after;

    // Cluster 2 (healthy pair with different topic words): must not be blocked by 00-broken-1.
    let ev3 = service
        .store
        .memory_evidence(third, "tool_observation", "Zeta deploy checklist alpha")
        .await
        .unwrap();
    let mut good_a = record(project, ev3.id);
    good_a.id = "50-healthy-1".into();
    good_a.title = "Zeta deploy checklist alpha".into();
    good_a.content = "Zeta deploy checklist alpha must run smoke checks.".into();
    let good_a = service.store.memory_commit(good_a, 0, "user", "fixture").await.unwrap().after;

    let ev4 = service
        .store
        .memory_evidence(fourth, "tool_observation", "Zeta deploy checklist beta")
        .await
        .unwrap();
    let mut good_b = record(project, ev4.id);
    good_b.id = "50-healthy-2".into();
    good_b.title = "Zeta deploy checklist beta".into();
    good_b.content = "Zeta deploy checklist beta must run smoke checks.".into();
    let good_b = service.store.memory_commit(good_b, 0, "user", "fixture").await.unwrap().after;

    // Also create a manual user_preference without memory_sources to verify anchor eligibility.
    let manual_pref_1 = service
        .store
        .memory_commit(
            MemoryRecord {
                id: "zz-manual-pref-1".into(),
                version: 0,
                scope: scope(project),
                title: "Manual Rust formatting preference".into(),
                content: "Always run rustfmt on workspace Rust crates before commit.".into(),
                status: "active".into(),
                confidence: 1.0,
                source_ids: vec![],
                inference: false,
                scope_reason: "manual".into(),
                valid_from: None,
                valid_until: None,
                supersedes: vec![],
                roles: vec![],
                created_at: String::new(),
                updated_at: String::new(),
                paths: vec![],
                related_ids: vec![],
                purpose: Some(MemoryPurpose::UserPreference),
                source_locator: None,
            },
            0,
            "user",
            "manual preference",
        )
        .await
        .unwrap()
        .after;
    let _manual_pref_2 = service
        .store
        .memory_commit(
            MemoryRecord {
                id: "zz-manual-pref-2".into(),
                version: 0,
                scope: scope(project),
                title: "Manual Rust formatting follow-up".into(),
                content: "Always run rustfmt on workspace Rust crates before pushing.".into(),
                status: "active".into(),
                confidence: 1.0,
                source_ids: vec![],
                inference: false,
                scope_reason: "manual".into(),
                valid_from: None,
                valid_until: None,
                supersedes: vec![],
                roles: vec![],
                created_at: String::new(),
                updated_at: String::new(),
                paths: vec![],
                related_ids: vec![],
                purpose: Some(MemoryPurpose::UserPreference),
                source_locator: None,
            },
            0,
            "user",
            "manual preference 2",
        )
        .await
        .unwrap()
        .after;

    for tid in [first, second, third, fourth] {
        service
            .store
            .set_task_status(tid, TaskStatus::Succeeded)
            .await
            .unwrap();
    }

    // Fail on bad_a/bad_b cluster, succeed (noop) on all others.
    struct SelectiveDreamModel {
        fail_id: String,
        seen_anchors: std::sync::Mutex<Vec<String>>,
    }
    #[async_trait::async_trait]
    impl LlmClient for SelectiveDreamModel {
        async fn complete(&self, req: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
            let prompt = req.messages.last().map(|m| m.content.as_str()).unwrap_or("");
            self.seen_anchors.lock().unwrap().push(prompt.to_owned());
            if prompt.contains(&self.fail_id) {
                return Err(LlmError::Parse("deterministic schema failure".into()));
            }
            Ok(LlmResponse {
                text: r#"{"action":"none","reason":"ok"}"#.into(),
                usage: TokenUsage::default(),
                replay: None,
                tool_calls: Vec::new(),
            })
        }
    }

    let fail_anchor = std::cmp::min(bad_a.id.clone(), bad_b.id.clone());
    let model = Arc::new(SelectiveDreamModel {
        fail_id: fail_anchor.clone(),
        seen_anchors: std::sync::Mutex::new(Vec::new()),
    });
    let client: Option<(Arc<dyn LlmClient>, ModelId)> =
        Some((model.clone(), ModelId::new("dream-test")));

    // Pass 1: hits the failing cluster, records anchor-level failure & backoff,
    // and leaves global next_run ready for other healthy anchors.
    assert!(service.dream_once(client.clone()).await.unwrap());
    let failures: i64 = sqlx::query_scalar(
        "SELECT failures FROM memory_dream_anchor_failures WHERE memory_id=?",
    )
    .bind(&fail_anchor)
    .fetch_one(&service.store.pool)
    .await
    .unwrap();
    assert_eq!(failures, 1);

    // Subsequent passes immediately advance to healthy anchors AND manual user_preference anchors
    // without being head-of-line blocked by fail_anchor.
    for _ in 0..6 {
        let _ = service.dream_once(client.clone()).await.unwrap();
    }
    let prompts = model.seen_anchors.lock().unwrap().clone();
    assert!(
        prompts.iter().any(|p| p.contains(&good_a.id) || p.contains(&good_b.id)),
        "expected healthy cluster to be processed despite failing anchor"
    );
    assert!(
        prompts.iter().any(|p| p.contains(&manual_pref_1.id)),
        "expected source-less manual user_preference to be eligible as dream anchor"
    );
}

#[tokio::test]
async fn dreaming_continues_polling_top_k_unreviewed_peers_before_sealing_anchor() {
    let (tmp, service, t1) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let t2 = task(&service, project).await;
    let t3 = task(&service, project).await;
    let mut settings = service.store.load_app_settings().await.unwrap();
    settings.tuning.dream_semantic_pct = 0;
    service.store.save_app_settings(&settings).await.unwrap();

    let a = dream_record(&service, t1, project, "peer-a").await;
    let b = dream_record(&service, t2, project, "peer-b").await;
    let c = dream_record(&service, t3, project, "peer-c").await;
    for tid in [t1, t2, t3] {
        service
            .store
            .set_task_status(tid, TaskStatus::Succeeded)
            .await
            .unwrap();
    }

    let mut ids = [a.id.clone(), b.id.clone(), c.id.clone()];
    ids.sort();
    let anchor_id = ids[0].clone();

    // Model always returns noop with continue_review omitted (false).
    let model = Arc::new(DreamModel {
        answer: serde_json::json!({"action":"none","reason":"distinct details"}),
        calls: 0.into(),
        start_task: None,
    });

    // Pass 1 reviews (anchor, peer_1): anchor must NOT be sealed yet because peer_2 is unreviewed.
    assert!(service.dream_once(model.client()).await.unwrap());
    let sealed_after_first: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_dream_reviews WHERE memory_id=?)",
    )
    .bind(&anchor_id)
    .fetch_one(&service.store.pool)
    .await
    .unwrap();
    assert!(
        !sealed_after_first,
        "anchor must not be sealed after reviewing only Top-1 peer"
    );

    // Pass 2 reviews (anchor, peer_2): now all Top-K peers for anchor are reviewed, so anchor seals.
    assert!(service.dream_once(model.client()).await.unwrap());
    let sealed_after_second: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_dream_reviews WHERE memory_id=?)",
    )
    .bind(&anchor_id)
    .fetch_one(&service.store.pool)
    .await
    .unwrap();
    assert!(
        sealed_after_second,
        "anchor should be sealed after exhausting Top-K unreviewed peers"
    );
}

#[tokio::test]
async fn capture_semantic_chat_correction_upgrades_coarse_match_merges_rules_and_keeps_summary_under_budget() {
    let (tmp, service, _) = setup().await;
    let project = tmp.path().to_str().unwrap();
    let tid = service
        .store
        .queue_task("验证规则升级与合并".into(), project, true)
        .await
        .unwrap();
    let root = service.store.agents(tid).await.unwrap()[0].id;
    let msg_id = Uuid::new_v4();
    let text = "以后每次提交前必须运行 cargo test，而且不要修改 crates/polaris-server 目录下的代码。";
    service
        .store
        .submit_user_message(crate::chat::UserMessage {
            task: tid,
            id: msg_id,
            content: text.into(),
            recipients: vec![root],
            broadcast: false,
            confirmation: None,
            private: false,
            quote: None,
            images: vec![],
            files: vec![],
        })
        .await
        .unwrap();

    // Unprefixed natural text is not auto-captured by fragile keyword heuristics.
    let rec_id = format!("chat-correction:{msg_id}");
    assert!(service.store.memory_record(&rec_id).await.is_err());

    // 1. First structured capture creates chat-correction:{msg_id} at version 1.
    let created = service
        .store
        .capture_semantic_chat_correction(
            tid,
            root,
            msg_id,
            &[("必须运行 cargo test", "Run cargo test before every commit")],
        )
        .await
        .unwrap();
    assert!(created);
    let after_first = service.store.memory_record(&rec_id).await.unwrap();
    assert_eq!(after_first.version, 1);
    assert!(after_first.title.contains("Run cargo test before every commit"));
    assert!(after_first.content.contains("Retrieval description: Run cargo test before every commit"));

    // 2. Second semantic capture on the SAME source message merges the second rule instead of dropping it.
    let merged = service
        .store
        .capture_semantic_chat_correction(
            tid,
            root,
            msg_id,
            &[(
                "不要修改 crates/polaris-server 目录下的代码",
                "Do not edit files under crates/polaris-server",
            )],
        )
        .await
        .unwrap();
    assert!(merged);
    let after_second = service.store.memory_record(&rec_id).await.unwrap();
    assert_eq!(after_second.version, 2);
    assert!(after_second.content.contains("Run cargo test before every commit"));
    assert!(after_second.content.contains("Do not edit files under crates/polaris-server"));

    // Replaying the same rule is idempotent.
    assert!(!service
        .store
        .capture_semantic_chat_correction(
            tid,
            root,
            msg_id,
            &[("必须运行 cargo test", "Run cargo test before every commit")],
        )
        .await
        .unwrap());

    // 3. Budget trimming keeps a non-empty summary for chat-correction:* instead of clearing to empty shell.
    let content_text = "Original user wording: ".to_owned() + &"Rule details ".repeat(40);
    let content_total = content_text.chars().count() as u32;
    let mut packet = ContextPacket {
        scope: after_second.scope.clone(),
        role: AgentRole::Executor,
        items: vec![ContextItem {
            memory_id: rec_id.clone(),
            version: after_second.version,
            title: after_second.title.clone(),
            content: content_text,
            content_start: 0,
            content_total,
            confidence: 1.0,
            status: "active".into(),
            source_ids: vec![msg_id.to_string()],
            purpose: "user_preference".into(),
            reason: "standing rule".into(),
        }],
        estimated_chars: 600,
    };
    let full = packet_message(&packet).unwrap();
    let tight = Room {
        bytes: (full.len() - 200) as u32,
        chars: (full.chars().count() - 200) as u32,
    };
    RecallProjection::Packet.fit(&mut packet, tight).unwrap();
    assert_eq!(packet.items.len(), 1);
    assert!(
        !packet.items[0].content.is_empty(),
        "tight budget should keep a shortened summary instead of an empty shell"
    );
    assert!(packet.items[0].content.starts_with("Original user wording:"));
    assert!(packet.items[0].content.len() < content_total as usize);
}

#[path = "maintenance_tests.rs"]
mod maintenance_tests;

#[path = "quality_tests.rs"]
mod quality_tests;

#[path = "ordinary_read_tests.rs"]
mod ordinary_read_tests;
