//! Comprehensive regression and A/B benchmark tests for Route A:
//! - M1: Observable recall receipts (candidates, agent/turn/model/protocol/connection,
//!   provider-reported `observed_cached_tokens`, cross-session vs in-session co-occurrence)
//! - M2: Self-growing logical context tree (reference-only nodes, prefix promotion,
//!   branch growth/split/merge, low-value demotion, stability hysteresis, exact
//!   subtree invalidation, privacy/scope/role/disabled isolation, associative links)
//! - M3: Physical cache slot routing (decoupled from logical tree, cross-model isolation,
//!   observed-only hit accounting), independent lightweight router model (summary-only
//!   payload, called only on ambiguous branches), cross-task native prefix forking,
//!   and flat-vs-tree workload benchmark.

use super::*;
use crate::llm::durable::SharedWindow;
use crate::llm::{LlmClient, LlmError, LlmRequest, LlmResponse, Message, ModelId, ReplayHistory, Role, TokenUsage};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

struct ObservingProvider {
    protocol: &'static str,
    identity: u64,
    requests: Mutex<Vec<LlmRequest>>,
    responses: Mutex<Vec<TokenUsage>>,
}

impl ObservingProvider {
    fn new(protocol: &'static str, identity: u64, usages: Vec<TokenUsage>) -> Arc<Self> {
        Arc::new(Self {
            protocol,
            identity,
            requests: Mutex::default(),
            responses: Mutex::new(usages),
        })
    }

    fn captured(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LlmClient for ObservingProvider {
    fn provider_protocol(&self) -> Option<&str> {
        Some(self.protocol)
    }

    fn execution_identity(&self) -> Option<u64> {
        Some(self.identity)
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(request);
        let mut queue = self.responses.lock().unwrap();
        let usage = if queue.is_empty() {
            TokenUsage {
                input_tokens: 500,
                output_tokens: 60,
                cached_input_tokens: None,
                embedding_tokens: 0,
            }
        } else {
            queue.remove(0)
        };
        Ok(LlmResponse {
            tool_calls: Vec::new(),
            replay: None,
            text: "ok".into(),
            usage,
        })
    }
}

struct SpyRouter {
    calls: AtomicUsize,
    prompts: Mutex<Vec<String>>,
    reply: String,
    usage: TokenUsage,
}

impl SpyRouter {
    fn new(reply: impl Into<String>, usage: TokenUsage) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            prompts: Mutex::default(),
            reply: reply.into(),
            usage,
        })
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LlmClient for SpyRouter {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let body = request
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.prompts.lock().unwrap().push(body);
        Ok(LlmResponse {
            tool_calls: Vec::new(),
            replay: None,
            text: self.reply.clone(),
            usage: self.usage,
        })
    }
}

struct NativePrefixProvider {
    requests: Mutex<Vec<LlmRequest>>,
}

impl NativePrefixProvider {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::default(),
        })
    }

    fn captured(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LlmClient for NativePrefixProvider {
    fn provider_protocol(&self) -> Option<&str> {
        Some("responses")
    }

    fn execution_identity(&self) -> Option<u64> {
        Some(4242)
    }

    fn supports_native_tools(&self) -> bool {
        true
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(request.clone());
        let mut input = request
            .replay
            .as_ref()
            .map(|r| r.input.clone())
            .unwrap_or_default();
        input.extend(request.response_input());
        let sent_len = input.len();
        input.push(json!({"role":"assistant","content":"ack"}));
        let cached = if request.replay.is_some() {
            Some(900)
        } else {
            Some(0)
        };
        Ok(LlmResponse {
            tool_calls: Vec::new(),
            replay: Some(ReplayHistory {
                scope: "responses-v1".into(),
                parameters: json!({
                    "model": request.model.id,
                    "prompt_cache_key": request.prompt_cache_key,
                }),
                input,
                sent_len,
            }),
            text: "ack".into(),
            usage: TokenUsage {
                input_tokens: 1200,
                output_tokens: 80,
                cached_input_tokens: cached,
                embedding_tokens: 0,
            },
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn commit_memory(
    service: &MemoryService,
    task_id: TaskId,
    workspace: &str,
    title: &str,
    content: &str,
    purpose: MemoryPurpose,
    roles: Vec<AgentRole>,
    related_ids: Vec<String>,
) -> MemoryRecord {
    let ev = service
        .store
        .memory_evidence(task_id, "user_statement", content)
        .await
        .unwrap();
    let mut rec = record(workspace, ev.id);
    rec.title = title.into();
    rec.content = content.into();
    rec.purpose = Some(purpose);
    rec.roles = roles;
    rec.related_ids = related_ids;
    rec.paths = vec![MemoryPath {
        uri: format!("memory://{}", rec.id),
        disclosure: title.into(),
        priority: 90,
    }];
    service
        .store
        .memory_commit(rec, 0, "user", "test fixture")
        .await
        .unwrap()
        .after
}

fn make_request(model: &str, cache_key: &str, prompt: &str) -> LlmRequest {
    LlmRequest {
        tools: Vec::new(),
        replay: None,
        context_items: Vec::new(),
        prompt_cache_key: Some(cache_key.into()),
        model: ModelId::new(model),
        system: Some("Polaris system base prompt".into()),
        messages: vec![Message {
            role: Role::User,
            content: prompt.into(),
            images: Vec::new(),
        }],
        temperature: Some(0.0),
        max_tokens: Some(256),
    }
}

#[tokio::test]
async fn m1_receipt_records_candidates_metadata_and_settles_observed_cached_tokens() {
    let (dir, service, t1) = setup().await;
    let ws = dir.path().to_str().unwrap();
    let m1 = commit_memory(
        &service,
        t1,
        ws,
        "Rust build command preference",
        "Always run cargo check --workspace before final delivery in this Rust repository. UNIQUE_SECRET_MARKER_A",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;
    let _m2 = commit_memory(
        &service,
        t1,
        ws,
        "Frontend CSS theme notes",
        "Use quiet neutral color tokens in Svelte components.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;

    let provider = ObservingProvider::new(
        "responses",
        9901,
        vec![
            TokenUsage {
                input_tokens: 1200,
                output_tokens: 80,
                cached_input_tokens: Some(850),
                embedding_tokens: 0,
            },
            TokenUsage {
                input_tokens: 1400,
                output_tokens: 90,
                cached_input_tokens: None,
                embedding_tokens: 0,
            },
        ],
    );
    let agent = AgentId::new();
    let client = service.client(provider.clone(), t1, AgentRole::Executor, agent);

    // Turn 1: provider reports cached_input_tokens = Some(850).
    let req1 = make_request("gpt-5.4", "exec-m1-1", "Run cargo check for this Rust repository");
    let _ = client.complete(req1).await.unwrap();

    // Turn 2: provider omits cached_input_tokens (None) -> must NOT fabricate a hit.
    let req2 = make_request("gpt-5.4", "exec-m1-2", "Inspect Svelte CSS theme tokens");
    let _ = client.complete(req2).await.unwrap();

    let usages = service.store.usage_history(Some(ws), 10).await.unwrap();
    assert_eq!(usages.len(), 2);
    // Ordered newest-first in usage_history.
    let u2 = &usages[0];
    let u1 = &usages[1];

    assert_eq!(u1.agent_id, Some(agent));
    assert_eq!(u1.turn_index, Some(0));
    assert_eq!(u1.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(u1.provider_protocol.as_deref(), Some("responses"));
    assert!(u1.connection_key.is_some());
    assert!(u1.trigger.is_some());
    assert_eq!(u1.observed_input_tokens, Some(1200));
    assert_eq!(u1.observed_cached_tokens, Some(850));
    assert!(u1.candidates.iter().any(|c| c.memory_id == m1.id && c.selected));

    assert_eq!(u2.observed_input_tokens, Some(1400));
    assert_eq!(u2.observed_cached_tokens, None);

    // Raw stored JSON must never duplicate memory body text.
    let stored: String = sqlx::query_scalar("SELECT body FROM memory_usages WHERE id = ?")
        .bind(&u1.id)
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
    assert!(!stored.contains("UNIQUE_SECRET_MARKER_A"));
}

#[tokio::test]
async fn m1_cooccurrence_distinguishes_in_session_repeats_from_cross_session_reuse() {
    let (dir, service, t1) = setup().await;
    let ws = dir.path().to_str().unwrap();
    let noisy = commit_memory(
        &service,
        t1,
        ws,
        "Single-session noisy note",
        "Noisy note repeated many times in one debugging session about widget_alpha.",
        MemoryPurpose::SourceNavigation,
        vec![],
        vec![],
    )
    .await;
    let shared_a = commit_memory(
        &service,
        t1,
        ws,
        "Project testing convention",
        "Run cargo test --locked for backend validation across tasks.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;
    let shared_b = commit_memory(
        &service,
        t1,
        ws,
        "SQLite transaction rule",
        "Use BEGIN IMMEDIATE transactions for SQLite writes across tasks.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;

    // Task 1: repeat `noisy` 5 times inside the SAME (task, agent) session.
    let agent_a = AgentId::new();
    for turn in 0..5 {
        let mut usage = service
            .compose(t1, AgentRole::Executor, "widget_alpha debugging")
            .await
            .unwrap();
        usage.id = Uuid::new_v4().to_string();
        usage.agent_id = Some(agent_a);
        usage.turn_index = Some(turn);
        service.store.memory_save_usage(&usage).await.unwrap();
    }

    // Tasks 2, 3, 4: each recalls `shared_a` and `shared_b` once across 3 distinct tasks.
    for _ in 0..3 {
        let tid = task(&service, ws).await;
        let mut usage = service
            .compose(
                tid,
                AgentRole::Executor,
                "cargo test --locked SQLite BEGIN IMMEDIATE validation",
            )
            .await
            .unwrap();
        assert!(usage.packet.items.iter().any(|i| i.memory_id == shared_a.id));
        assert!(usage.packet.items.iter().any(|i| i.memory_id == shared_b.id));
        usage.agent_id = Some(AgentId::new());
        // Already saved by compose, update agent_id via a fresh distinct task check:
        let _ = usage;
    }

    let report = service.analyze_recall_cooccurrence(Some(ws)).await.unwrap();
    let noisy_stats = report
        .per_memory
        .iter()
        .find(|m| m.memory_id == noisy.id)
        .expect("noisy memory tracked");
    assert_eq!(noisy_stats.cross_session_tasks, 1);
    assert!(noisy_stats.in_session_repeats >= 4);
    assert_eq!(noisy_stats.effective_score, 0.0);

    let shared_a_stats = report
        .per_memory
        .iter()
        .find(|m| m.memory_id == shared_a.id)
        .expect("shared_a tracked");
    assert_eq!(shared_a_stats.cross_session_tasks, 3);
    assert!(shared_a_stats.effective_score > 0.0);

    // Only cross-session memories enter `common_prefixes`, NEVER single-session repeats!
    assert_eq!(report.common_prefixes.len(), 1);
    let prefix = &report.common_prefixes[0].memory_ids;
    assert!(prefix.contains(&shared_a.id));
    assert!(prefix.contains(&shared_b.id));
    assert!(!prefix.contains(&noisy.id));
}

#[tokio::test]
async fn m2_self_growing_tree_promotes_common_prefix_grows_branches_and_navigates_on_subsequent_tasks() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();

    let pref = commit_memory(
        &service,
        seed_task,
        ws,
        "Workspace Rust convention",
        "Always keep Polaris Rust code warning-free with clippy -D warnings.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;
    let arch = commit_memory(
        &service,
        seed_task,
        ws,
        "Append-only window invariant",
        "Never rewrite committed prompt prefixes inside a running Polaris session.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let linked_secret = commit_memory(
        &service,
        seed_task,
        ws,
        "OAuth PKCE verifier detail",
        "PKCE code verifier must be S256 hashed during token exchange.",
        MemoryPurpose::CausalLesson,
        vec![],
        vec![],
    )
    .await;
    let auth_mem = commit_memory(
        &service,
        seed_task,
        ws,
        "OAuth login flow architecture",
        "OAuth sign-in stores credentials in private files outside SQLite.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![linked_secret.id.clone()],
    )
    .await;
    let _db_mem = commit_memory(
        &service,
        seed_task,
        ws,
        "SQLite WAL tuning rule",
        "SQLite uses WAL mode and BEGIN IMMEDIATE for concurrent writers.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let novel_mem = commit_memory(
        &service,
        seed_task,
        ws,
        "WebSocket reconnect backoff",
        "WebSocket transport uses exponential jitter backoff when reconnecting.",
        MemoryPurpose::CausalLesson,
        vec![],
        vec![],
    )
    .await;

    // Simulate 4 historical tasks:
    // - All 4 recall `pref` + `arch` (common prefix)
    // - 2 tasks also recall `auth_mem` (auth branch)
    // - 2 tasks also recall `db_mem` (db branch)
    for query in [
        "Workspace Rust clippy warnings append-only prompt OAuth sign-in credentials",
        "Workspace Rust clippy warnings append-only prompt OAuth login flow",
        "Workspace Rust clippy warnings append-only prompt SQLite WAL concurrent writers",
        "Workspace Rust clippy warnings append-only prompt SQLite WAL tuning",
    ] {
        let tid = task(&service, ws).await;
        let u = service.compose(tid, AgentRole::Executor, query).await.unwrap();
        assert!(u.packet.items.iter().any(|i| i.memory_id == pref.id));
        assert!(u.packet.items.iter().any(|i| i.memory_id == arch.id));
    }

    // Evolve tree asynchronously (as dream_once does in idle maintenance).
    let outcome = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert!(outcome.promoted_prefixes >= 1);
    assert!(outcome.created_or_updated_branches >= 2);

    let nodes = service.store.context_tree_nodes(Some(ws), false).await.unwrap();
    let root = nodes.iter().find(|n| n.parent_id.is_none()).expect("root prefix node");
    let root_ref_ids: Vec<&str> = root.refs.iter().map(|r| r.memory_id.as_str()).collect();
    assert_eq!(root_ref_ids, vec![pref.id.as_str(), arch.id.as_str()]);

    // Child branches must reference ONLY delta memories (zero parent duplication).
    let branches: Vec<&ContextTreeNode> = nodes.iter().filter(|n| n.parent_id.is_some()).collect();
    assert!(branches.len() >= 2);
    for b in &branches {
        for r in &b.refs {
            assert!(!root_ref_ids.contains(&r.memory_id.as_str()));
        }
    }

    // Re-running evolution without membership changes keeps nav_summary untouched (no recursive drift).
    let summary_before = root.nav_summary.clone();
    let _ = service.evolve_context_tree(Some(ws)).await.unwrap();
    let nodes_after = service.store.context_tree_nodes(Some(ws), false).await.unwrap();
    let root_after = nodes_after.iter().find(|n| n.id == root.id).unwrap();
    assert_eq!(root_after.nav_summary, summary_before);

    // Subsequent task #5 on OAuth topic: tree-first navigation + canonical prefix order + 1-hop link!
    let t5 = task(&service, ws).await;
    let u5 = service
        .compose(t5, AgentRole::Executor, "Fix OAuth login flow credentials issue")
        .await
        .unwrap();
    assert_eq!(u5.decision_source.as_deref(), Some("tree_deterministic"));
    assert!(!u5.tree_path.is_empty());
    assert_eq!(u5.tree_path[0], root.id);
    // Common prefix memories appear first in exact canonical order.
    let item_ids: Vec<&str> = u5.packet.items.iter().map(|i| i.memory_id.as_str()).collect();
    assert_eq!(item_ids[0], pref.id);
    assert_eq!(item_ids[1], arch.id);
    assert!(item_ids.contains(&auth_mem.id.as_str()));
    // 1-hop linked memory (`linked_secret`) is activated via semantic association graph!
    assert!(item_ids.contains(&linked_secret.id.as_str()));

    // Subsequent task #6 on a novel topic (WebSocket reconnect): falls back to supplemental retrieval
    // and records the newly discovered memory in `dynamic_additions`!
    let t6 = task(&service, ws).await;
    let u6 = service
        .compose(t6, AgentRole::Executor, "Fix WebSocket reconnect exponential jitter backoff")
        .await
        .unwrap();
    assert!(u6.packet.items.iter().any(|i| i.memory_id == novel_mem.id));
    assert!(u6.dynamic_additions.contains(&novel_mem.id));
}

#[tokio::test]
async fn m2_exact_subtree_invalidation_preserves_unrelated_branches_and_enforces_isolation() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();

    let shared = commit_memory(
        &service,
        seed_task,
        ws,
        "Shared project rule",
        "Shared rule across all modules in Polaris runtime.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;
    let branch_a = commit_memory(
        &service,
        seed_task,
        ws,
        "Billing invoice ledger",
        "Billing invoices reconcile daily against settlement ledger.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let branch_b = commit_memory(
        &service,
        seed_task,
        ws,
        "Audio waveform renderer",
        "Waveform canvas renders stereo PCM samples at 60fps.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let qa_only = commit_memory(
        &service,
        seed_task,
        ws,
        "QA review checklist",
        "QualityGate verifies required checks and open_evidence before approval.",
        MemoryPurpose::UserPreference,
        vec![AgentRole::QualityGate],
        vec![],
    )
    .await;

    for (role, query) in [
        (AgentRole::Executor, "Shared rule Billing invoices settlement ledger"),
        (AgentRole::Executor, "Shared rule Billing invoice daily ledger"),
        (AgentRole::Executor, "Shared rule Audio waveform stereo PCM"),
        (AgentRole::Executor, "Shared rule Audio waveform canvas 60fps"),
        (AgentRole::QualityGate, "Shared rule QualityGate open_evidence checklist"),
        (AgentRole::QualityGate, "Shared rule QualityGate approval checklist"),
    ] {
        let tid = task(&service, ws).await;
        let _ = service.compose(tid, role, query).await.unwrap();
    }
    service.evolve_context_tree(Some(ws)).await.unwrap();

    let nodes = service.store.context_tree_nodes(Some(ws), false).await.unwrap();
    let root = nodes.iter().find(|n| n.parent_id.is_none()).unwrap();
    let node_a = nodes
        .iter()
        .find(|n| n.refs.iter().any(|r| r.memory_id == branch_a.id))
        .expect("branch A node");
    let node_b = nodes
        .iter()
        .find(|n| n.refs.iter().any(|r| r.memory_id == branch_b.id))
        .expect("branch B node");
    let node_qa = nodes
        .iter()
        .find(|n| n.refs.iter().any(|r| r.memory_id == qa_only.id))
        .expect("QA role branch");
    assert_eq!(node_qa.role, Some(AgentRole::QualityGate));

    // Attach physical cache slots to both branch A and branch B.
    let domain_a = PhysicalCacheDomain {
        scope: crate::util::scope(ws),
        node_id: Some(node_a.id.clone()),
        prefix_hash: node_a.prefix_hash.clone(),
        provider_protocol: "responses".into(),
        auth_domain: "auth-1".into(),
        model: "gpt-5.4".into(),
        config_hash: "cfg-1".into(),
    };
    let domain_b = PhysicalCacheDomain {
        scope: crate::util::scope(ws),
        node_id: Some(node_b.id.clone()),
        prefix_hash: node_b.prefix_hash.clone(),
        provider_protocol: "responses".into(),
        auth_domain: "auth-1".into(),
        model: "gpt-5.4".into(),
        config_hash: "cfg-1".into(),
    };
    let slot_a = service.store.resolve_cache_slot(&domain_a).await.unwrap().unwrap();
    let slot_b = service.store.resolve_cache_slot(&domain_b).await.unwrap().unwrap();
    assert!(slot_a.valid && slot_b.valid);

    // Mutate `branch_a` to v2 -> ONLY node_a and slot_a become invalid!
    // Root and sibling node_b + slot_b MUST remain valid!
    let mut updated_a = branch_a.clone();
    updated_a.content = "Billing invoices reconcile hourly in v2.".into();
    let v1 = updated_a.version;
    service
        .store
        .memory_commit(updated_a, v1, "user", "billing schedule changed")
        .await
        .unwrap();

    let all_nodes = service.store.context_tree_nodes(Some(ws), true).await.unwrap();
    assert!(all_nodes.iter().find(|n| n.id == root.id).unwrap().valid);
    assert!(all_nodes.iter().find(|n| n.id == node_b.id).unwrap().valid);
    assert!(!all_nodes.iter().find(|n| n.id == node_a.id).unwrap().valid);

    assert!(!service.store.get_cache_slot(&slot_a.slot_key).await.unwrap().unwrap().valid);
    assert!(service.store.get_cache_slot(&slot_b.slot_key).await.unwrap().unwrap().valid);

    // Role isolation: Executor must NEVER activate QualityGate's role branch!
    let t_exec = task(&service, ws).await;
    let u_exec = service
        .compose(t_exec, AgentRole::Executor, "QualityGate open_evidence checklist")
        .await
        .unwrap();
    assert!(!u_exec.tree_path.contains(&node_qa.id));
    assert!(!u_exec.packet.items.iter().any(|i| i.memory_id == qa_only.id));

    // Workspace isolation: a different workspace must NOT see this project's tree nodes.
    let other_ws = dir.path().join("other-project");
    std::fs::create_dir_all(&other_ws).unwrap();
    let t_other = task(&service, other_ws.to_str().unwrap()).await;
    let u_other = service
        .compose(t_other, AgentRole::Executor, "Shared rule Audio waveform stereo PCM")
        .await
        .unwrap();
    assert!(u_other.tree_path.is_empty());
    assert!(u_other.packet.items.is_empty());

    // Disabled memory: must return zero items and zero tree path.
    let t_off = task(&service, ws).await;
    service.store.set_memory_task_enabled(t_off, false).await.unwrap();
    let u_off = service
        .compose(t_off, AgentRole::Executor, "Shared rule Audio waveform stereo PCM")
        .await
        .unwrap();
    assert!(u_off.tree_path.is_empty());
    assert!(u_off.packet.items.is_empty());

    // Low-value demotion via negative feedback without deleting the underlying memory record.
    let t_fb1 = task(&service, ws).await;
    let u_fb1 = service
        .compose(t_fb1, AgentRole::Executor, "Audio waveform stereo PCM")
        .await
        .unwrap();
    let t_fb2 = task(&service, ws).await;
    let u_fb2 = service
        .compose(t_fb2, AgentRole::Executor, "Audio waveform stereo PCM")
        .await
        .unwrap();
    service
        .store
        .memory_usage_feedback(&u_fb1.id, &branch_b.id, "inapplicable", "not relevant 1")
        .await
        .unwrap();
    service
        .store
        .memory_usage_feedback(&u_fb2.id, &branch_b.id, "inapplicable", "not relevant 2")
        .await
        .unwrap();
    let evo = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert!(evo.demoted_nodes >= 1);
    let after_demote = service.store.context_tree_nodes(Some(ws), true).await.unwrap();
    assert_eq!(
        after_demote.iter().find(|n| n.id == node_b.id).unwrap().status,
        "demoted"
    );
    // Underlying memory record remains intact.
    assert_eq!(service.store.memory_record(&branch_b.id).await.unwrap().status, "active");

    // Superseding `shared` invalidates root immediately.
    let mut replacement = record(
        ws,
        service
            .store
            .memory_evidence(seed_task, "user_statement", "Updated shared rule")
            .await
            .unwrap()
            .id,
    );
    replacement.title = "Updated shared project rule".into();
    replacement.content = "Updated shared rule replacing the previous convention.".into();
    replacement.supersedes = vec![shared.id.clone()];
    service
        .store
        .memory_commit(replacement, 0, "user", "supersede shared")
        .await
        .unwrap();
    let after_sup = service.store.context_tree_nodes(Some(ws), true).await.unwrap();
    assert!(!after_sup.iter().find(|n| n.id == root.id).unwrap().valid);
}

#[tokio::test]
async fn m3_independent_router_model_only_called_for_ambiguous_branches_with_summary_only_payload() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();

    let alpha = commit_memory(
        &service,
        seed_task,
        ws,
        "Deployment pipeline blue environment",
        "Blue deployment cluster uses region us-east. BODY_SECRET_ALPHA_DO_NOT_SEND_TO_ROUTER",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let beta = commit_memory(
        &service,
        seed_task,
        ws,
        "Deployment pipeline green environment",
        "Green deployment cluster uses region eu-west. BODY_SECRET_BETA_DO_NOT_SEND_TO_ROUTER",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;

    // Seed two competing sibling branches under the same scope root.
    let scope_str = crate::util::scope(ws);
    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let root_p = Store::upsert_tree_node_tx(
        &mut tx,
        "root:test",
        None,
        &scope_str,
        tree::KIND_ROOT,
        None,
        "Project Root",
        "Project Root",
        &[],
        None,
        0,
        0,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    Store::upsert_tree_node_tx(
        &mut tx,
        "branch:blue",
        Some("root:test"),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "Deployment pipeline blue",
        "Deployment pipeline blue environment",
        &[(alpha.id.clone(), alpha.version)],
        Some(&root_p),
        1,
        1,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    Store::upsert_tree_node_tx(
        &mut tx,
        "branch:green",
        Some("root:test"),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "Deployment pipeline green",
        "Deployment pipeline green environment",
        &[(beta.id.clone(), beta.version)],
        Some(&root_p),
        1,
        2,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Inject spy lightweight router returning `branch:green` + one hallucinated ID that MUST be filtered out.
    let spy = SpyRouter::new(
        r#"{"selected_node_ids":["branch:green","branch:invented-hallucination"],"explore_flat":false,"reason":"green selected"}"#,
        TokenUsage {
            input_tokens: 90,
            output_tokens: 24,
            cached_input_tokens: None,
            embedding_tokens: 0,
        },
    );
    service
        .set_router_override(spy.clone(), ModelId::new("router-mini"))
        .await;

    // Case 1: Clear deterministic match ("blue environment") -> router MUST NOT be called!
    let t_clear = task(&service, ws).await;
    let u_clear = service
        .compose(t_clear, AgentRole::Executor, "Deployment pipeline blue environment")
        .await
        .unwrap();
    assert_eq!(spy.call_count(), 0);
    assert_eq!(u_clear.decision_source.as_deref(), Some("tree_deterministic"));
    assert!(u_clear.tree_path.contains(&"branch:blue".to_owned()));

    // Case 2: Ambiguous query ("Deployment pipeline environment") -> equal scores on blue & green -> router IS called!
    let t_ambig = task(&service, ws).await;
    let u_ambig = service
        .compose(t_ambig, AgentRole::Executor, "Deployment pipeline environment")
        .await
        .unwrap();
    assert_eq!(spy.call_count(), 1);
    assert_eq!(u_ambig.decision_source.as_deref(), Some("tree_router_model"));
    assert_eq!(u_ambig.tree_path, vec!["branch:green".to_owned()]);
    assert!(u_ambig.packet.items.iter().any(|i| i.memory_id == beta.id));
    assert!(!u_ambig.packet.items.iter().any(|i| i.memory_id == alpha.id));

    // Verify router received ONLY compact summaries, NEVER raw memory body contents!
    let prompts = spy.prompts();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("branch:blue"));
    assert!(prompts[0].contains("branch:green"));
    assert!(!prompts[0].contains("BODY_SECRET_ALPHA_DO_NOT_SEND_TO_ROUTER"));
    assert!(!prompts[0].contains("BODY_SECRET_BETA_DO_NOT_SEND_TO_ROUTER"));

    // Case 3: Router returns only hallucinated IDs (0 valid new branches) with explore_flat: false.
    // Navigation must fall back to deterministic branch selection AND force explore_flat = true.
    let empty_spy = SpyRouter::new(
        r#"{"selected_node_ids":["branch:nonexistent"],"explore_flat":false,"reason":"hallucinated"}"#,
        TokenUsage {
            input_tokens: 40,
            output_tokens: 12,
            cached_input_tokens: None,
            embedding_tokens: 0,
        },
    );
    service
        .set_router_override(empty_spy.clone(), ModelId::new("router-mini"))
        .await;
    let settings = MemorySettings::default();
    let live_records = std::collections::HashMap::from([
        (alpha.id.as_str(), &alpha),
        (beta.id.as_str(), &beta),
    ]);
    let plan = service
        .navigate_context_tree(
            &scope_str,
            AgentRole::Executor,
            &[("goal", "Deployment pipeline environment")],
            &live_records,
            &settings,
        )
        .await
        .unwrap();
    assert_eq!(empty_spy.call_count(), 1);
    assert_eq!(plan.decision_source, Some("tree_deterministic"));
    assert!(plan.explore_flat);
    assert_eq!(plan.router_tokens, 52);
    assert!(!plan.tree_path.is_empty());

    service.clear_router_override().await;
}

#[tokio::test]
async fn m3_physical_cache_slots_share_within_domain_isolate_across_models_and_track_observed_hits_only() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();

    let pref = commit_memory(
        &service,
        seed_task,
        ws,
        "Project Rust verification rule",
        "Run cargo test --workspace --locked before delivery.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;

    // Seed cross-session history across 2 tasks and evolve tree.
    for _ in 0..2 {
        let tid = task(&service, ws).await;
        let _ = service
            .compose(tid, AgentRole::Executor, "cargo test --workspace --locked verification")
            .await
            .unwrap();
    }
    service.evolve_context_tree(Some(ws)).await.unwrap();

    // Task A & Task B: SAME provider protocol, auth identity, model, tools, system prompt.
    let provider_a = ObservingProvider::new(
        "responses",
        7001,
        vec![TokenUsage {
            input_tokens: 1500,
            output_tokens: 100,
            cached_input_tokens: Some(0), // Cold write
            embedding_tokens: 0,
        }],
    );
    let provider_b = ObservingProvider::new(
        "responses",
        7001,
        vec![TokenUsage {
            input_tokens: 1520,
            output_tokens: 95,
            cached_input_tokens: Some(1100), // Real provider-reported cross-session cache hit!
            embedding_tokens: 0,
        }],
    );
    let provider_c_no_cache_metric = ObservingProvider::new(
        "responses",
        7001,
        vec![TokenUsage {
            input_tokens: 1510,
            output_tokens: 80,
            cached_input_tokens: None, // Omitted by provider -> must NOT count as a hit!
            embedding_tokens: 0,
        }],
    );
    // Task D: DIFFERENT model on the SAME logical tree!
    let provider_d_other_model = ObservingProvider::new(
        "anthropic",
        7001,
        vec![TokenUsage {
            input_tokens: 1500,
            output_tokens: 90,
            cached_input_tokens: Some(0),
            embedding_tokens: 0,
        }],
    );

    let ta = task(&service, ws).await;
    let tb = task(&service, ws).await;
    let tc = task(&service, ws).await;
    let td = task(&service, ws).await;

    let ca = service.client(provider_a.clone(), ta, AgentRole::Executor, AgentId::new());
    let cb = service.client(provider_b.clone(), tb, AgentRole::Executor, AgentId::new());
    let cc = service.client(provider_c_no_cache_metric.clone(), tc, AgentRole::Executor, AgentId::new());
    let cd = service.client(provider_d_other_model.clone(), td, AgentRole::Executor, AgentId::new());

    ca.complete(make_request("gpt-5.4", "exec-a", "Run cargo test verification"))
        .await
        .unwrap();
    cb.complete(make_request("gpt-5.4", "exec-b", "Run cargo test verification"))
        .await
        .unwrap();
    cc.complete(make_request("gpt-5.4", "exec-c", "Run cargo test verification"))
        .await
        .unwrap();
    cd.complete(make_request("claude-sonnet-4", "exec-d", "Run cargo test verification"))
        .await
        .unwrap();

    let key_a = provider_a.captured()[0].prompt_cache_key.clone().unwrap();
    let key_b = provider_b.captured()[0].prompt_cache_key.clone().unwrap();
    let key_c = provider_c_no_cache_metric.captured()[0].prompt_cache_key.clone().unwrap();
    let key_d = provider_d_other_model.captured()[0].prompt_cache_key.clone().unwrap();

    // Same physical domain + exact logical prefix -> identical cross-session prompt_cache_key!
    assert!(key_a.starts_with("polaris:ctx:"));
    assert_eq!(key_a, key_b);
    assert_eq!(key_a, key_c);
    // Different provider/model -> strictly distinct physical prompt_cache_key!
    assert!(key_d.starts_with("polaris:ctx:"));
    assert_ne!(key_a, key_d);

    let slots = service.store.list_cache_slots(Some(ws), true).await.unwrap();
    let gpt_slot = slots.iter().find(|s| s.model == "gpt-5.4").unwrap();
    assert_eq!(gpt_slot.requests, 3);
    // Only Task B had provider-reported cached_input_tokens > 0!
    assert_eq!(gpt_slot.observed_hits, 1);
    assert_eq!(gpt_slot.total_cached_tokens, 1100);

    let claude_slot = slots.iter().find(|s| s.model == "claude-sonnet-4").unwrap();
    assert_eq!(claude_slot.requests, 1);
    assert_eq!(claude_slot.observed_hits, 0);
    // Both slots share the same logical prefix_hash while keeping physical KV domains separate!
    assert_eq!(gpt_slot.prefix_hash, claude_slot.prefix_hash);

    // Mutate `pref` -> ALL physical slots backed by its prefix immediately invalidate!
    let mut edited = pref.clone();
    edited.content = "Run cargo nextest before delivery.".into();
    let old_ver = edited.version;
    service
        .store
        .memory_commit(edited, old_ver, "user", "updated test runner")
        .await
        .unwrap();
    assert!(service.store.list_cache_slots(Some(ws), true).await.unwrap().is_empty());
}

#[tokio::test]
async fn m3_cross_task_native_fork_inherits_replay_and_rejects_invalidated_prefix() {
    let (dir, service, task1) = setup().await;
    let ws = dir.path().to_str().unwrap();

    let mem = commit_memory(
        &service,
        task1,
        ws,
        "Shared architecture summary",
        "Polaris uses SQLite durable windows for native replay.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    for _ in 0..2 {
        let tid = task(&service, ws).await;
        let _ = service
            .compose(tid, AgentRole::Executor, "Polaris SQLite durable windows")
            .await
            .unwrap();
    }
    service.evolve_context_tree(Some(ws)).await.unwrap();
    let root = service
        .store
        .context_tree_nodes(Some(ws), false)
        .await
        .unwrap()
        .into_iter()
        .find(|n| n.parent_id.is_none())
        .unwrap();

    // Task 1 commits a warm native prefix in a SharedWindow.
    let scout_agent = AgentId::new();
    let shared = SharedWindow::new(scout_agent);
    let provider = NativePrefixProvider::new();
    let transport1 = crate::llm::durable::scoped(
        provider.clone(),
        service.store.clone(),
        task1,
        scout_agent,
    );
    let (res1, _, _) = crate::llm::durable::complete_window(
        &ContextSettings::default(),
        None,
        Uuid::new_v4(),
        transport1.complete(make_request(
            "gpt-5.4",
            &shared.cache_key(),
            "Read shared workspace architecture docs",
        )),
    )
    .await;
    res1.unwrap();

    let committed_ver = shared
        .committed_version(&service.store, task1)
        .await
        .unwrap()
        .expect("committed shared version");
    let domain = PhysicalCacheDomain {
        scope: crate::util::scope(ws),
        node_id: Some(root.id.clone()),
        prefix_hash: root.prefix_hash.clone(),
        provider_protocol: "responses".into(),
        auth_domain: tree::cache::auth_domain_from_identity(Some("responses"), Some(4242)),
        model: "gpt-5.4".into(),
        config_hash: "cfg-native".into(),
    };
    service
        .store
        .register_warm_fork_checkpoint(
            &domain,
            task1,
            scout_agent,
            &format!("model:{}", shared.cache_key()),
            committed_ver,
        )
        .await
        .unwrap()
        .expect("checkpoint registered");

    // Task 2 forks natively across tasks from Task 1's warm checkpoint!
    let task2 = task(&service, ws).await;
    let worker2 = AgentId::new();
    let forked = service
        .try_fork_warm_prefix(&domain, task2, worker2, "worker2-local-stream")
        .await
        .unwrap()
        .expect("warm checkpoint found and forked");

    let transport2 = crate::llm::durable::scoped(
        provider.clone(),
        service.store.clone(),
        task2,
        worker2,
    );
    let (res2, _, _) = crate::llm::durable::complete_window(
        &ContextSettings::default(),
        None,
        Uuid::new_v4(),
        transport2.complete(make_request(
            "gpt-5.4",
            "worker2-local-stream",
            "Now implement feature B on top of shared understanding",
        )),
    )
    .await;
    let res2 = res2.unwrap();
    assert_eq!(res2.usage.cached_input_tokens, Some(900));

    let reqs = provider.captured();
    assert_eq!(reqs.len(), 2);
    // Task 2 inherited Task 1's committed ReplayHistory and stable physical cache key!
    let inherited = reqs[1].replay.as_ref().expect("inherited native replay");
    assert!(inherited
        .input
        .iter()
        .any(|item| item.to_string().contains("Read shared workspace architecture docs")));
    assert_eq!(
        reqs[1].prompt_cache_key.as_deref(),
        Some(forked.prompt_cache_key.as_str())
    );

    // Mutate the memory -> prefix_hash invalidates -> Task 3 CANNOT fork the stale checkpoint!
    let mut changed = mem.clone();
    changed.content = "Polaris v2 architecture change.".into();
    let v = changed.version;
    service
        .store
        .memory_commit(changed, v, "user", "invalidate fork prefix")
        .await
        .unwrap();

    let task3 = task(&service, ws).await;
    let worker3 = AgentId::new();
    assert!(service
        .try_fork_warm_prefix(&domain, task3, worker3, "worker3-stream")
        .await
        .unwrap()
        .is_none());
    let direct_err = shared
        .fork_from_task(
            &service.store,
            task1,
            task3,
            worker3,
            "worker3-direct",
            Some(root.prefix_hash.clone()),
        )
        .await;
    assert!(direct_err.is_err());
}

#[tokio::test]
async fn m3_real_workload_benchmark_flat_vs_tree_navigation_and_cache_accounting() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();

    // Populate a realistic 16-memory workspace corpus:
    // - 2 standing project conventions/decisions (shared prefix)
    // - 2 auth topic memories
    // - 2 storage topic memories
    // - 10 unrelated domain memories (noise for flat scan)
    let standing_pref = commit_memory(
        &service,
        seed_task,
        ws,
        "Rust workspace test command",
        "Verify workspace changes with cargo test --workspace --locked.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;
    let standing_arch = commit_memory(
        &service,
        seed_task,
        ws,
        "Protocol TypeScript generation",
        "Regenerate TypeScript bindings with cargo run --locked -p polaris-protocol --bin generate-ts.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let auth_rule = commit_memory(
        &service,
        seed_task,
        ws,
        "OAuth token refresh handling",
        "Refresh OAuth access tokens atomically with single-flight lock.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let storage_rule = commit_memory(
        &service,
        seed_task,
        ws,
        "SQLite compaction durability",
        "Commit SQLite compaction output and cursor updates in one transaction.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    for i in 0..10 {
        commit_memory(
            &service,
            seed_task,
            ws,
            &format!("Subsystem note {i}"),
            &format!("Subsystem {i} manages telemetry chart rendering detail_{i}."),
            MemoryPurpose::SourceNavigation,
            vec![],
            vec![],
        )
        .await;
    }

    // Phase 1 (Flat Baseline): 4 tasks with flat recall (cold per-agent cache keys).
    let flat_provider = ObservingProvider::new(
        "responses",
        5555,
        vec![
            TokenUsage { input_tokens: 2000, output_tokens: 120, cached_input_tokens: Some(0), embedding_tokens: 0 },
            TokenUsage { input_tokens: 2000, output_tokens: 120, cached_input_tokens: Some(0), embedding_tokens: 0 },
            TokenUsage { input_tokens: 2000, output_tokens: 120, cached_input_tokens: Some(0), embedding_tokens: 0 },
            TokenUsage { input_tokens: 2000, output_tokens: 120, cached_input_tokens: Some(0), embedding_tokens: 0 },
        ],
    );
    let workload = [
        "Run cargo test --workspace --locked and regenerate TypeScript bindings for OAuth token refresh",
        "Run cargo test --workspace --locked and regenerate TypeScript bindings for OAuth single-flight lock",
        "Run cargo test --workspace --locked and regenerate TypeScript bindings for SQLite compaction transaction",
        "Run cargo test --workspace --locked and regenerate TypeScript bindings for SQLite compaction durability",
    ];
    let mut flat_candidates_scanned = 0usize;
    let mut flat_gold_hits = 0usize;
    for (idx, prompt) in workload.iter().enumerate() {
        let tid = task(&service, ws).await;
        let client = service.client(flat_provider.clone(), tid, AgentRole::Executor, AgentId::new());
        client
            .complete(make_request("gpt-5.4", &format!("flat-{idx}"), prompt))
            .await
            .unwrap();
        let latest = &service.store.usage_history(Some(ws), 1).await.unwrap()[0];
        assert_eq!(latest.decision_source.as_deref(), Some("flat"));
        flat_candidates_scanned += latest.candidates.len();
        if latest.packet.items.iter().any(|i| i.memory_id == standing_pref.id)
            && latest.packet.items.iter().any(|i| i.memory_id == standing_arch.id)
        {
            flat_gold_hits += 1;
        }
    }
    assert_eq!(flat_gold_hits, 4);
    let flat_keys: HashSet<String> = flat_provider
        .captured()
        .into_iter()
        .filter_map(|r| r.prompt_cache_key)
        .collect();
    assert_eq!(flat_keys.len(), 4, "flat cold per-agent keys never share across tasks");

    // Phase 2 (Evolve logical context tree from Phase 1 history).
    let evo = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert!(evo.promoted_prefixes >= 1);
    assert!(evo.created_or_updated_branches >= 2);

    // Phase 3 (Tree + Physical Cache Routing): run 4 equivalent subsequent tasks.
    let tree_provider = ObservingProvider::new(
        "responses",
        5555,
        vec![
            TokenUsage { input_tokens: 2000, output_tokens: 115, cached_input_tokens: Some(0), embedding_tokens: 0 },
            TokenUsage { input_tokens: 2000, output_tokens: 115, cached_input_tokens: Some(1450), embedding_tokens: 0 },
            TokenUsage { input_tokens: 2000, output_tokens: 115, cached_input_tokens: Some(1450), embedding_tokens: 0 },
            TokenUsage { input_tokens: 2000, output_tokens: 115, cached_input_tokens: Some(1450), embedding_tokens: 0 },
        ],
    );
    let tree_queries = [
        ("OAuth token refresh handling", auth_rule.id.as_str()),
        ("OAuth token refresh handling", auth_rule.id.as_str()),
        ("SQLite compaction durability", storage_rule.id.as_str()),
        ("SQLite compaction durability", storage_rule.id.as_str()),
    ];
    let mut tree_candidates_scanned = 0usize;
    let mut tree_gold_hits = 0usize;
    for (idx, (prompt, expected_branch_mem)) in tree_queries.iter().enumerate() {
        let tid = task(&service, ws).await;
        let client = service.client(tree_provider.clone(), tid, AgentRole::Executor, AgentId::new());
        client
            .complete(make_request("gpt-5.4", &format!("tree-{idx}"), prompt))
            .await
            .unwrap();
        let latest = &service.store.usage_history(Some(ws), 1).await.unwrap()[0];
        assert_eq!(latest.decision_source.as_deref(), Some("tree_deterministic"));
        tree_candidates_scanned += latest.candidates.len();
        let ids: HashSet<&str> = latest
            .packet
            .items
            .iter()
            .map(|i| i.memory_id.as_str())
            .collect();
        if ids.contains(standing_pref.id.as_str())
            && ids.contains(standing_arch.id.as_str())
            && ids.contains(*expected_branch_mem)
        {
            tree_gold_hits += 1;
        }
    }

    // Quality preserved (100% gold recall including standing prefix even when prompt didn't repeat prefix keywords!).
    assert_eq!(tree_gold_hits, 4);
    // Tree navigation narrows candidate evaluation instead of scanning all 14 corpus records per turn!
    assert!(
        tree_candidates_scanned < flat_candidates_scanned,
        "tree scanned {tree_candidates_scanned} vs flat {flat_candidates_scanned}"
    );
    // Physical cache keys converged to reusable topic-branch slots (2 distinct keys across 4 tasks instead of 4 cold keys).
    let tree_keys: HashSet<String> = tree_provider
        .captured()
        .into_iter()
        .filter_map(|r| r.prompt_cache_key)
        .collect();
    assert!(tree_keys.len() <= 2);
    assert!(tree_keys.iter().all(|k| k.starts_with("polaris:ctx:")));

    // Co-occurrence analytics reports real observed cache metrics separately from flat requests.
    let report = service.analyze_recall_cooccurrence(Some(ws)).await.unwrap();
    assert_eq!(report.observed_cache.tree_routed_receipts, 4);
    assert_eq!(report.observed_cache.flat_receipts, 4);
    assert_eq!(report.observed_cache.receipts_with_observed_hits, 3);
    assert_eq!(report.observed_cache.total_observed_cached_tokens, 4350);
}

#[tokio::test]
async fn hardening_1_stale_node_excluded_from_verified_path_forces_flat_and_checks_role_structure() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();
    let scope_str = crate::util::scope(ws);
    let settings = service.store.load_app_settings().await.unwrap().memory;

    // --- Sub-case A: clean root + partially stale branch (1 valid ref + 1 stale ref) ---
    let root_mem = commit_memory(
        &service,
        seed_task,
        ws,
        "Workspace root convention",
        "Always keep deterministic workspace builds.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;
    let branch_valid = commit_memory(
        &service,
        seed_task,
        ws,
        "OAuth token rotation rule",
        "Rotate OAuth tokens with atomic lock.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let branch_stale = commit_memory(
        &service,
        seed_task,
        ws,
        "OAuth token expiry window",
        "OAuth token expiry window is 15 minutes.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    // Bump version on branch_stale so v1 reference becomes stale.
    let mut bumped = branch_stale.clone();
    bumped.content = "OAuth token expiry window is 5 minutes.".into();
    let branch_stale_v2 = service
        .store
        .memory_commit(bumped, branch_stale.version, "user", "bump version")
        .await
        .unwrap()
        .after;

    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let root_p = Store::upsert_tree_node_tx(
        &mut tx,
        "root:h1",
        None,
        &scope_str,
        tree::KIND_PREFIX,
        None,
        "Workspace Root",
        "Workspace root convention",
        &[(root_mem.id.clone(), root_mem.version)],
        None,
        0,
        0,
        3,
        3.0,
        "active",
    )
    .await
    .unwrap();
    let _branch_p = Store::upsert_tree_node_tx(
        &mut tx,
        "branch:h1_partial",
        Some("root:h1"),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "OAuth token rotation",
        "OAuth token rotation rule; OAuth token expiry window",
        &[
            (branch_valid.id.clone(), branch_valid.version),
            (branch_stale.id.clone(), branch_stale.version), // stale v1!
        ],
        Some(&root_p),
        1,
        1,
        3,
        3.0,
        "active",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let live_map: HashMap<&str, &MemoryRecord> = [
        (root_mem.id.as_str(), &root_mem),
        (branch_valid.id.as_str(), &branch_valid),
        (branch_stale_v2.id.as_str(), &branch_stale_v2),
    ]
    .into_iter()
    .collect();
    let plan = service
        .navigate_context_tree(
            &scope_str,
            AgentRole::Executor,
            &[("query", "OAuth token rotation rule expiry window")],
            &live_map,
            &settings,
        )
        .await
        .unwrap();

    // Remaining valid refs still degrade gracefully into ordered_memories.
    let mem_ids: Vec<&str> = plan
        .ordered_memories
        .iter()
        .map(|(id, _, _)| id.as_str())
        .collect();
    assert!(mem_ids.contains(&root_mem.id.as_str()));
    assert!(mem_ids.contains(&branch_valid.id.as_str()));
    assert!(!mem_ids.contains(&branch_stale.id.as_str()));
    // Stale branch MUST NOT enter verified_path or become primary_node_id / prefix_hash.
    assert_eq!(plan.tree_path, vec!["root:h1".to_owned()]);
    assert_eq!(plan.primary_node_id.as_deref(), Some("root:h1"));
    assert_eq!(plan.prefix_hash.as_deref(), Some(root_p.as_str()));
    // Any stale node forces explore_flat = true even on high-confidence lexical hit.
    assert!(plan.explore_flat);

    let nodes = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap();
    assert!(nodes.iter().find(|n| n.id == "root:h1").unwrap().valid);
    assert!(!nodes.iter().find(|n| n.id == "branch:h1_partial").unwrap().valid);

    // --- Sub-case B: partially stale root must not route cache or record hit on root/descendant ---
    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let bad_root_p = Store::upsert_tree_node_tx(
        &mut tx,
        "root:h1",
        None,
        &scope_str,
        tree::KIND_PREFIX,
        None,
        "Workspace Root",
        "Workspace root convention; OAuth token expiry window",
        &[
            (root_mem.id.clone(), root_mem.version),
            (branch_stale.id.clone(), branch_stale.version), // stale v1 on root!
        ],
        None,
        0,
        0,
        3,
        3.0,
        "active",
    )
    .await
    .unwrap();
    Store::upsert_tree_node_tx(
        &mut tx,
        "branch:h1_clean_child",
        Some("root:h1"),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "OAuth token rotation",
        "OAuth token rotation rule",
        &[(branch_valid.id.clone(), branch_valid.version)],
        Some(&bad_root_p),
        1,
        1,
        3,
        3.0,
        "active",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let hits_before = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap()
        .iter()
        .find(|n| n.id == "root:h1")
        .unwrap()
        .cross_session_hits;

    let provider = ObservingProvider::new(
        "responses",
        7001,
        vec![TokenUsage {
            input_tokens: 400,
            output_tokens: 40,
            cached_input_tokens: Some(0),
            embedding_tokens: 0,
        }],
    );
    let t_run = task(&service, ws).await;
    let client = service.client(provider.clone(), t_run, AgentRole::Executor, AgentId::new());
    client
        .complete(make_request(
            "gpt-5.4",
            "cold-fallback-key",
            "OAuth token rotation rule",
        ))
        .await
        .unwrap();
    let captured = provider.captured();
    assert_eq!(
        captured[0].prompt_cache_key.as_deref(),
        Some("cold-fallback-key"),
        "stale root/prefix must never route to a physical polaris:ctx:* cache slot"
    );
    let after_nodes = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap();
    let r_node = after_nodes.iter().find(|n| n.id == "root:h1").unwrap();
    assert!(!r_node.valid);
    assert_eq!(
        r_node.cross_session_hits, hits_before,
        "stale node must not record tree hit"
    );
    assert!(!after_nodes
        .iter()
        .find(|n| n.id == "branch:h1_clean_child")
        .unwrap()
        .valid);

    // --- Sub-case C: structural role validation (role=None with role-restricted mem, and role=Some(Executor) with Assistant mem) ---
    let exec_only = commit_memory(
        &service,
        seed_task,
        ws,
        "Executor sandbox policy",
        "Executor uses isolated build directory.",
        MemoryPurpose::DesignDecision,
        vec![AgentRole::Executor],
        vec![],
    )
    .await;
    let assistant_only = commit_memory(
        &service,
        seed_task,
        ws,
        "Assistant reply formatting",
        "Assistant uses concise summary bullets.",
        MemoryPurpose::UserPreference,
        vec![AgentRole::Assistant],
        vec![],
    )
    .await;
    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let role_root_p = Store::upsert_tree_node_tx(
        &mut tx,
        "root:h1_role_check",
        None,
        &scope_str,
        tree::KIND_PREFIX,
        None, // role-agnostic node!
        "Shared Prefix",
        "Executor sandbox policy",
        &[(exec_only.id.clone(), exec_only.version)], // role-restricted mem inside role=None node!
        None,
        0,
        0,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    Store::upsert_tree_node_tx(
        &mut tx,
        "branch:h1_role_mismatch",
        Some("root:h1_role_check"),
        &scope_str,
        tree::KIND_ROLE_BRANCH,
        Some(AgentRole::Executor),
        "Executor Branch",
        "Assistant reply formatting",
        &[(assistant_only.id.clone(), assistant_only.version)], // Assistant mem inside Executor node!
        Some(&role_root_p),
        1,
        1,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let role_live: HashMap<&str, &MemoryRecord> = [
        (exec_only.id.as_str(), &exec_only),
        (assistant_only.id.as_str(), &assistant_only),
    ]
    .into_iter()
    .collect();
    let role_plan = service
        .navigate_context_tree(
            &scope_str,
            AgentRole::Executor,
            &[("query", "Executor sandbox policy Assistant reply formatting")],
            &role_live,
            &settings,
        )
        .await
        .unwrap();
    assert!(role_plan.tree_path.is_empty());
    assert!(role_plan.primary_node_id.is_none());
    assert!(role_plan.explore_flat);
    let post_role = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap();
    assert!(!post_role.iter().find(|n| n.id == "root:h1_role_check").unwrap().valid);
    assert!(!post_role.iter().find(|n| n.id == "branch:h1_role_mismatch").unwrap().valid);
}

#[tokio::test]
async fn hardening_2_eligibility_blocks_expired_superseded_cross_scope_and_role_oscillation() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();
    let scope_str = crate::util::scope(ws);
    let other_dir = tempfile::tempdir().unwrap();
    let other_ws = other_dir.path().to_str().unwrap();

    let m_ok = commit_memory(
        &service,
        seed_task,
        ws,
        "Shared valid workspace invariant",
        "Run cargo test --locked for Rust changes.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;

    // 1. Expired active memory.
    let ev_exp = service
        .store
        .memory_evidence(seed_task, "user_statement", "Temporary freeze rule")
        .await
        .unwrap();
    let mut rec_exp = record(ws, ev_exp.id);
    rec_exp.title = "Temporary freeze rule".into();
    rec_exp.content = "Freeze deployments until yesterday.".into();
    rec_exp.valid_until = Some("2020-01-01T00:00:00Z".into());
    let m_expired = service
        .store
        .memory_commit(rec_exp, 0, "user", "expired fixture")
        .await
        .unwrap()
        .after;

    // 2. Superseded active memory.
    let m_old = commit_memory(
        &service,
        seed_task,
        ws,
        "Legacy lint command",
        "Run legacy-lint.sh before commit.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let ev_new = service
        .store
        .memory_evidence(seed_task, "user_statement", "New lint command")
        .await
        .unwrap();
    let mut rec_new = record(ws, ev_new.id);
    rec_new.title = "Modern clippy command".into();
    rec_new.content = "Run cargo clippy --workspace --all-targets -- -D warnings.".into();
    rec_new.supersedes = vec![m_old.id.clone()];
    let _m_replacement = service
        .store
        .memory_commit(rec_new, 0, "user", "supersede old lint")
        .await
        .unwrap()
        .after;

    // 3. Cross-scope memory (belongs to other_ws).
    let other_task = task(&service, other_ws).await;
    let m_foreign = commit_memory(
        &service,
        other_task,
        other_ws,
        "Foreign repo rule",
        "Foreign repo uses bazel build.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;

    // 4. Role-restricted memory.
    let m_exec_only = commit_memory(
        &service,
        seed_task,
        ws,
        "Executor build cache tip",
        "Reuse incremental target dir in executor runs.",
        MemoryPurpose::DesignDecision,
        vec![AgentRole::Executor],
        vec![],
    )
    .await;

    // Record cross-session usage receipts referencing all of these memories across 3 tasks.
    for _ in 0..3 {
        let tid = task(&service, ws).await;
        let items: Vec<ContextItem> = [&m_ok, &m_expired, &m_old, &m_foreign, &m_exec_only]
            .iter()
            .map(|m| ContextItem {
                memory_id: m.id.clone(),
                version: m.version,
                title: m.title.clone(),
                content: m.content.clone(),
                content_start: 0,
                content_total: m.content.chars().count() as u32,
                confidence: m.confidence,
                status: m.status.clone(),
                source_ids: m.source_ids.clone(),
                purpose: "Executor: Some(DesignDecision)".into(),
                reason: "fixture".into(),
            })
            .collect();
        let usage = MemoryUsage {
            id: Uuid::new_v4().to_string(),
            task_id: tid,
            agent_id: Some(AgentId::new()),
            turn_index: Some(0),
            trigger: Some("initial".into()),
            model: Some("gpt-5.4".into()),
            provider_protocol: Some("responses".into()),
            connection_key: None,
            prompt_cache_key: None,
            decision_source: Some("flat".into()),
            tree_path: vec![],
            dynamic_additions: vec![],
            candidates: vec![],
            observed_input_tokens: None,
            observed_cached_tokens: None,
            packet: ContextPacket {
                scope: scope_str.clone(),
                role: AgentRole::Executor,
                items,
                estimated_chars: 200,
            },
            embedding_tokens: 0,
            excluded: Default::default(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        service.store.memory_save_usage(&usage).await.unwrap();
    }

    // Seed an invalidated role-agnostic node holding all 5 refs.
    let root_id = format!("root:{}", &crate::util::hash(&scope_str)[..16]);
    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    Store::upsert_tree_node_tx(
        &mut tx,
        &root_id,
        None,
        &scope_str,
        tree::KIND_PREFIX,
        None,
        "Project Root",
        "stale summary",
        &[
            (m_ok.id.clone(), m_ok.version),
            (m_expired.id.clone(), m_expired.version),
            (m_old.id.clone(), m_old.version),
            (m_foreign.id.clone(), m_foreign.version),
            (m_exec_only.id.clone(), m_exec_only.version),
        ],
        None,
        0,
        0,
        3,
        3.0,
        "active",
    )
    .await
    .unwrap();
    sqlx::query("UPDATE context_tree_nodes SET valid = 0 WHERE id = ?")
        .bind(&root_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // Analytics must exclude expired, superseded, foreign-scope, and role-restricted from shared prefix.
    let report = service.analyze_recall_cooccurrence(Some(ws)).await.unwrap();
    let prefix = report
        .common_prefixes
        .iter()
        .find(|c| c.scope == scope_str)
        .expect("common prefix for valid memory");
    assert_eq!(prefix.memory_ids, vec![m_ok.id.clone()]);
    assert!(report.branch_clusters.iter().all(|c| {
        !c.memory_ids.contains(&m_expired.id)
            && !c.memory_ids.contains(&m_old.id)
            && !c.memory_ids.contains(&m_foreign.id)
    }));

    // Evolution repairs root to contain ONLY `m_ok` and stays stable across navigation & next evolution (no oscillation!).
    let evo1 = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert!(evo1.repaired_nodes >= 1);
    let nodes = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap();
    let root = nodes.iter().find(|n| n.id == root_id).unwrap();
    assert!(root.valid);
    assert_eq!(
        root.refs.iter().map(|r| r.memory_id.as_str()).collect::<Vec<_>>(),
        vec![m_ok.id.as_str()]
    );

    // Navigate as Executor: must stay valid and NOT trigger invalidation.
    let settings = service.store.load_app_settings().await.unwrap().memory;
    let live: HashMap<&str, &MemoryRecord> = [
        (m_ok.id.as_str(), &m_ok),
        (m_exec_only.id.as_str(), &m_exec_only),
    ]
    .into_iter()
    .collect();
    let plan = service
        .navigate_context_tree(
            &scope_str,
            AgentRole::Executor,
            &[("query", "Shared valid workspace invariant")],
            &live,
            &settings,
        )
        .await
        .unwrap();
    assert!(plan.tree_path.contains(&root_id));
    let nodes_after_nav = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap();
    assert!(nodes_after_nav.iter().find(|n| n.id == root_id).unwrap().valid);

    // Second evolution must NOT re-repair (0 oscillation).
    let evo2 = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert_eq!(evo2.repaired_nodes, 0);
}

#[tokio::test]
async fn hardening_3_evolution_tx_snapshot_parent_cascade_sibling_merge_and_demotion_safety() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();
    let scope_str = crate::util::scope(ws);
    let root_id = format!("root:{}", &crate::util::hash(&scope_str)[..16]);

    let m_s1 = commit_memory(
        &service,
        seed_task,
        ws,
        "Shared invariant Alpha",
        "Shared invariant Alpha details.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;
    let m_s2 = commit_memory(
        &service,
        seed_task,
        ws,
        "Shared invariant Beta",
        "Shared invariant Beta details.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let m_extra = commit_memory(
        &service,
        seed_task,
        ws,
        "Standalone topic Gamma",
        "Standalone topic Gamma details.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;

    // --- Part A0: repair_invalid_nodes updates snapshot inside the same tx so Step 2 sees post-repair root ---
    let mut m_s1_v2 = m_s1.clone();
    m_s1_v2.content = "Shared invariant Alpha details v2.".into();
    let m_s1_v2 = service
        .store
        .memory_commit(m_s1_v2, m_s1.version, "user", "bump alpha to v2")
        .await
        .unwrap()
        .after;
    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    Store::upsert_tree_node_tx(
        &mut tx,
        &root_id,
        None,
        &scope_str,
        tree::KIND_PREFIX,
        None,
        "Project Root",
        "Project Root: Shared invariant Alpha",
        &[(m_s1.id.clone(), m_s1.version)], // stale v1!
        None,
        0,
        0,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    sqlx::query("UPDATE context_tree_nodes SET valid = 0 WHERE id = ?")
        .bind(&root_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let evo_repair = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert!(evo_repair.repaired_nodes >= 1);
    assert_eq!(
        evo_repair.promoted_prefixes, 0,
        "Step 2 should see the post-repair valid root from load_scope_nodes_tx instead of re-promoting"
    );
    let m_s1 = m_s1_v2;

    // --- Part A: root prefix promotion cascades to existing active child branches not in branch_clusters ---
    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let old_root_p = Store::upsert_tree_node_tx(
        &mut tx,
        &root_id,
        None,
        &scope_str,
        tree::KIND_PREFIX,
        None,
        "Project Root",
        "Project Root: Shared invariant Alpha",
        &[(m_s1.id.clone(), m_s1.version)],
        None,
        0,
        0,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    let old_partial_p = Store::upsert_tree_node_tx(
        &mut tx,
        "branch:partial_cascade",
        Some(&root_id),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "Partial Cascade",
        "Partial Cascade: Shared invariant Beta; Standalone topic Gamma",
        &[
            (m_s2.id.clone(), m_s2.version),
            (m_extra.id.clone(), m_extra.version),
        ],
        Some(&old_root_p),
        1,
        1,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    let old_absorbed_p = Store::upsert_tree_node_tx(
        &mut tx,
        "branch:absorbed_cascade",
        Some(&root_id),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "Absorbed Cascade",
        "Absorbed Cascade: Shared invariant Beta",
        &[(m_s2.id.clone(), m_s2.version)],
        Some(&old_root_p),
        1,
        2,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Register valid physical cache slots on both branches' old prefixes.
    let partial_domain = PhysicalCacheDomain {
        scope: scope_str.clone(),
        node_id: Some("branch:partial_cascade".into()),
        prefix_hash: old_partial_p.clone(),
        provider_protocol: "responses".into(),
        auth_domain: "auth:test".into(),
        model: "gpt-5.4".into(),
        config_hash: "cfg:1".into(),
    };
    let absorbed_domain = PhysicalCacheDomain {
        scope: scope_str.clone(),
        node_id: Some("branch:absorbed_cascade".into()),
        prefix_hash: old_absorbed_p.clone(),
        provider_protocol: "responses".into(),
        auth_domain: "auth:test".into(),
        model: "gpt-5.4".into(),
        config_hash: "cfg:1".into(),
    };
    let slot_partial = service
        .store
        .resolve_cache_slot(&partial_domain)
        .await
        .unwrap()
        .unwrap();
    let slot_absorbed = service
        .store
        .resolve_cache_slot(&absorbed_domain)
        .await
        .unwrap()
        .unwrap();

    // Record 3 tasks where both m_s1 and m_s2 appear so Step 2 promotes m_s2 into root!
    for _ in 0..3 {
        let tid = task(&service, ws).await;
        let items: Vec<ContextItem> = [&m_s1, &m_s2]
            .iter()
            .map(|m| ContextItem {
                memory_id: m.id.clone(),
                version: m.version,
                title: m.title.clone(),
                content: m.content.clone(),
                content_start: 0,
                content_total: m.content.chars().count() as u32,
                confidence: m.confidence,
                status: m.status.clone(),
                source_ids: m.source_ids.clone(),
                purpose: "Executor: Some(DesignDecision)".into(),
                reason: "fixture".into(),
            })
            .collect();
        let usage = MemoryUsage {
            id: Uuid::new_v4().to_string(),
            task_id: tid,
            agent_id: Some(AgentId::new()),
            turn_index: Some(0),
            trigger: Some("initial".into()),
            model: Some("gpt-5.4".into()),
            provider_protocol: Some("responses".into()),
            connection_key: None,
            prompt_cache_key: None,
            decision_source: Some("flat".into()),
            tree_path: vec![],
            dynamic_additions: vec![],
            candidates: vec![],
            observed_input_tokens: None,
            observed_cached_tokens: None,
            packet: ContextPacket {
                scope: scope_str.clone(),
                role: AgentRole::Executor,
                items,
                estimated_chars: 120,
            },
            embedding_tokens: 0,
            excluded: Default::default(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        service.store.memory_save_usage(&usage).await.unwrap();
    }

    let evo = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert!(evo.promoted_prefixes >= 1);

    let nodes = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap();
    let new_root = nodes.iter().find(|n| n.id == root_id).unwrap();
    assert_ne!(new_root.prefix_hash, old_root_p);
    assert_eq!(new_root.refs.len(), 2);

    // Partial branch: deduplicated m_s2, recomputed prefix_hash from new_root, refreshed nav_summary, invalidated old slot!
    let partial = nodes.iter().find(|n| n.id == "branch:partial_cascade").unwrap();
    assert_eq!(
        partial.refs.iter().map(|r| r.memory_id.as_str()).collect::<Vec<_>>(),
        vec![m_extra.id.as_str()]
    );
    let expected_partial_p = tree::compute_prefix_hash(
        &scope_str,
        None,
        Some(&new_root.prefix_hash),
        &partial.membership_hash,
    );
    assert_eq!(partial.prefix_hash, expected_partial_p);
    assert_ne!(partial.prefix_hash, old_partial_p);
    assert!(!partial.nav_summary.contains("Shared invariant Beta"));
    assert!(partial.nav_summary.contains("Standalone topic Gamma"));
    assert!(!service
        .store
        .get_cache_slot(&slot_partial.slot_key)
        .await
        .unwrap()
        .unwrap()
        .valid);

    // Absorbed branch: archived and slot invalidated!
    assert!(nodes.iter().all(|n| n.id != "branch:absorbed_cascade"));
    let absorbed_status: (String, i64) = sqlx::query_as(
        "SELECT status, valid FROM context_tree_nodes WHERE id = 'branch:absorbed_cascade'",
    )
    .fetch_one(&service.store.pool)
    .await
    .unwrap();
    assert_eq!(absorbed_status, ("archived".to_owned(), 0));
    assert!(!service
        .store
        .get_cache_slot(&slot_absorbed.slot_key)
        .await
        .unwrap()
        .unwrap()
        .valid);

    // --- Part B: merge_duplicate_siblings reparents subtree + recomputes prefix_hash + invalidates slots ---
    let mut ms = Vec::new();
    for i in 0..7 {
        ms.push(
            commit_memory(
                &service,
                seed_task,
                ws,
                &format!("Merge item {i}"),
                &format!("Merge item {i} body."),
                MemoryPurpose::DesignDecision,
                vec![],
                vec![],
            )
            .await,
        );
    }
    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let keeper_p = Store::upsert_tree_node_tx(
        &mut tx,
        "branch:merge_keeper",
        Some(&root_id),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "Keeper Branch",
        "Keeper",
        &[
            (ms[0].id.clone(), ms[0].version),
            (ms[1].id.clone(), ms[1].version),
            (ms[2].id.clone(), ms[2].version),
            (ms[3].id.clone(), ms[3].version),
        ],
        Some(&new_root.prefix_hash),
        1,
        10,
        5,
        8.0, // higher stability -> keeper
        "active",
    )
    .await
    .unwrap();
    let dup_p = Store::upsert_tree_node_tx(
        &mut tx,
        "branch:merge_dup",
        Some(&root_id),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "Duplicate Branch",
        "Duplicate",
        &[
            (ms[0].id.clone(), ms[0].version),
            (ms[1].id.clone(), ms[1].version),
            (ms[2].id.clone(), ms[2].version),
            (ms[3].id.clone(), ms[3].version),
            (ms[4].id.clone(), ms[4].version), // 4/5 = 0.80 overlap, distinct prefix_hash!
        ],
        Some(&new_root.prefix_hash),
        1,
        11,
        2,
        2.0, // lower stability -> archived into keeper
        "active",
    )
    .await
    .unwrap();
    let old_child_p = Store::upsert_tree_node_tx(
        &mut tx,
        "branch:merge_child",
        Some("branch:merge_dup"),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "Reparented Child",
        "Child",
        &[(ms[5].id.clone(), ms[5].version)],
        Some(&dup_p),
        2,
        1,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    let old_grand_p = Store::upsert_tree_node_tx(
        &mut tx,
        "branch:merge_grandchild",
        Some("branch:merge_child"),
        &scope_str,
        tree::KIND_TOPIC_BRANCH,
        None,
        "Reparented Grandchild",
        "Grandchild",
        &[(ms[6].id.clone(), ms[6].version)],
        Some(&old_child_p),
        3,
        1,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let child_slot = service
        .store
        .resolve_cache_slot(&PhysicalCacheDomain {
            scope: scope_str.clone(),
            node_id: Some("branch:merge_child".into()),
            prefix_hash: old_child_p.clone(),
            provider_protocol: "responses".into(),
            auth_domain: "auth:test".into(),
            model: "gpt-5.4".into(),
            config_hash: "cfg:merge".into(),
        })
        .await
        .unwrap()
        .unwrap();
    let grand_slot = service
        .store
        .resolve_cache_slot(&PhysicalCacheDomain {
            scope: scope_str.clone(),
            node_id: Some("branch:merge_grandchild".into()),
            prefix_hash: old_grand_p.clone(),
            provider_protocol: "responses".into(),
            auth_domain: "auth:test".into(),
            model: "gpt-5.4".into(),
            config_hash: "cfg:merge".into(),
        })
        .await
        .unwrap()
        .unwrap();

    let evo_merge = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert!(evo_merge.merged_branches >= 1);

    let after_merge = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap();
    let child = after_merge
        .iter()
        .find(|n| n.id == "branch:merge_child")
        .unwrap();
    let grand = after_merge
        .iter()
        .find(|n| n.id == "branch:merge_grandchild")
        .unwrap();
    assert_eq!(child.parent_id.as_deref(), Some("branch:merge_keeper"));
    let expected_child_p = tree::compute_prefix_hash(
        &scope_str,
        None,
        Some(&keeper_p),
        &child.membership_hash,
    );
    assert_eq!(child.prefix_hash, expected_child_p);
    assert_ne!(child.prefix_hash, old_child_p);
    let expected_grand_p = tree::compute_prefix_hash(
        &scope_str,
        None,
        Some(&expected_child_p),
        &grand.membership_hash,
    );
    assert_eq!(grand.prefix_hash, expected_grand_p);
    assert_ne!(grand.prefix_hash, old_grand_p);
    assert!(!service
        .store
        .get_cache_slot(&child_slot.slot_key)
        .await
        .unwrap()
        .unwrap()
        .valid);
    assert!(!service
        .store
        .get_cache_slot(&grand_slot.slot_key)
        .await
        .unwrap()
        .unwrap()
        .valid);

    // --- Part C: demote_low_value_nodes protects kind='prefix' root & cascades valid=0 + slot invalidation ---
    // Give both the prefix root and `branch:merge_keeper` high negative feedback.
    sqlx::query(
        "UPDATE context_tree_nodes SET negative_feedback = 5, positive_feedback = 0
         WHERE id IN (?, 'branch:merge_keeper')",
    )
    .bind(&root_id)
    .execute(&service.store.pool)
    .await
    .unwrap();
    let keeper_slot = service
        .store
        .resolve_cache_slot(&PhysicalCacheDomain {
            scope: scope_str.clone(),
            node_id: Some("branch:merge_keeper".into()),
            prefix_hash: keeper_p.clone(),
            provider_protocol: "responses".into(),
            auth_domain: "auth:test".into(),
            model: "gpt-5.4".into(),
            config_hash: "cfg:demote".into(),
        })
        .await
        .unwrap()
        .unwrap();
    let child_new_slot = service
        .store
        .resolve_cache_slot(&PhysicalCacheDomain {
            scope: scope_str.clone(),
            node_id: Some("branch:merge_child".into()),
            prefix_hash: expected_child_p.clone(),
            provider_protocol: "responses".into(),
            auth_domain: "auth:test".into(),
            model: "gpt-5.4".into(),
            config_hash: "cfg:demote".into(),
        })
        .await
        .unwrap()
        .unwrap();

    let evo_demote = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert!(evo_demote.demoted_nodes >= 3); // keeper + child + grandchild

    let after_demote = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap();
    // Root with kind='prefix' (parent_id IS NULL) MUST remain active & valid!
    let root_after = after_demote.iter().find(|n| n.id == root_id).unwrap();
    assert_eq!(root_after.kind, tree::KIND_PREFIX);
    assert_eq!(root_after.status, "active");
    assert!(root_after.valid);

    // Demoted branch and all its descendants must be status='demoted' AND valid=false.
    for nid in [
        "branch:merge_keeper",
        "branch:merge_child",
        "branch:merge_grandchild",
    ] {
        let n = after_demote.iter().find(|n| n.id == nid).unwrap();
        assert_eq!(n.status, "demoted", "{nid} should be demoted");
        assert!(!n.valid, "{nid} should be marked valid=0");
    }
    assert!(!service
        .store
        .get_cache_slot(&keeper_slot.slot_key)
        .await
        .unwrap()
        .unwrap()
        .valid);
    assert!(!service
        .store
        .get_cache_slot(&child_new_slot.slot_key)
        .await
        .unwrap()
        .unwrap()
        .valid);

    // Next evolution cycle must NOT flip demoted nodes back to valid=1.
    let evo_next = service.evolve_context_tree(Some(ws)).await.unwrap();
    assert_eq!(evo_next.repaired_nodes, 0);
    let after_next = service
        .store
        .context_tree_nodes(Some(ws), true)
        .await
        .unwrap();
    assert!(!after_next
        .iter()
        .find(|n| n.id == "branch:merge_keeper")
        .unwrap()
        .valid);
}

#[tokio::test]
async fn hardening_4_memory_usage_feedback_counts_do_not_drift_on_edits_or_flips() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();
    let scope_str = crate::util::scope(ws);

    let mem = commit_memory(
        &service,
        seed_task,
        ws,
        "Feedback stability rule",
        "Use atomic commits when updating feedback counters.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;

    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    Store::upsert_tree_node_tx(
        &mut tx,
        "branch:fb_drift",
        None,
        &scope_str,
        tree::KIND_PREFIX,
        None,
        "Feedback Root",
        "Feedback stability rule",
        &[(mem.id.clone(), mem.version)],
        None,
        0,
        0,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let usage_id = Uuid::new_v4().to_string();
    let usage = MemoryUsage {
        id: usage_id.clone(),
        task_id: seed_task,
        agent_id: Some(AgentId::new()),
        turn_index: Some(0),
        trigger: Some("initial".into()),
        model: Some("gpt-5.4".into()),
        provider_protocol: Some("responses".into()),
        connection_key: None,
        prompt_cache_key: None,
        decision_source: Some("tree_deterministic".into()),
        tree_path: vec!["branch:fb_drift".into()],
        dynamic_additions: vec![],
        candidates: vec![],
        observed_input_tokens: None,
        observed_cached_tokens: None,
        packet: ContextPacket {
            scope: scope_str.clone(),
            role: AgentRole::Executor,
            items: vec![ContextItem {
                memory_id: mem.id.clone(),
                version: mem.version,
                title: mem.title.clone(),
                content: mem.content.clone(),
                content_start: 0,
                content_total: mem.content.chars().count() as u32,
                confidence: mem.confidence,
                status: mem.status.clone(),
                source_ids: mem.source_ids.clone(),
                purpose: "Executor: Some(DesignDecision)".into(),
                reason: "fixture".into(),
            }],
            estimated_chars: 100,
        },
        embedding_tokens: 0,
        excluded: Default::default(),
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    service.store.memory_save_usage(&usage).await.unwrap();

    let counts = || async {
        let nodes = service
            .store
            .context_tree_nodes(Some(ws), true)
            .await
            .unwrap();
        let n = nodes.iter().find(|n| n.id == "branch:fb_drift").unwrap();
        (n.positive_feedback, n.negative_feedback)
    };

    // 1. First positive submission -> (1, 0)
    service
        .store
        .memory_usage_feedback(&usage_id, &mem.id, "correct", "note 1")
        .await
        .unwrap();
    assert_eq!(counts().await, (1, 0));

    // 2. Editing note in the same positive bucket -> still (1, 0)
    service
        .store
        .memory_usage_feedback(&usage_id, &mem.id, "correct", "edited note 2")
        .await
        .unwrap();
    assert_eq!(counts().await, (1, 0));

    // 3. Flip positive -> negative ("inapplicable") -> (0, 1)
    service
        .store
        .memory_usage_feedback(&usage_id, &mem.id, "inapplicable", "not applicable")
        .await
        .unwrap();
    assert_eq!(counts().await, (0, 1));

    // 4. Switch within negative bucket ("inapplicable" -> "error") -> still (0, 1)
    service
        .store
        .memory_usage_feedback(&usage_id, &mem.id, "error", "actually wrong")
        .await
        .unwrap();
    assert_eq!(counts().await, (0, 1));

    // 5. Flip negative -> positive ("correct") -> (1, 0)
    service
        .store
        .memory_usage_feedback(&usage_id, &mem.id, "correct", "reconfirmed")
        .await
        .unwrap();
    assert_eq!(counts().await, (1, 0));
}

#[tokio::test]
async fn hardening_5_prefix_hash_valid_fails_closed_for_unknown_or_deleted_hashes() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();
    let scope_str = crate::util::scope(ws);

    // Completely unknown hash must fail closed (false).
    assert!(!service
        .store
        .prefix_hash_valid("unknown-nonexistent-prefix-hash")
        .await
        .unwrap());

    // Ad-hoc warm cache slot (node_id = None): valid while slot exists with valid=1, false once deleted.
    let adhoc_hash = "adhoc-warm-prefix-hash-001";
    let adhoc_domain = PhysicalCacheDomain {
        scope: scope_str.clone(),
        node_id: None,
        prefix_hash: adhoc_hash.into(),
        provider_protocol: "responses".into(),
        auth_domain: "auth:adhoc".into(),
        model: "gpt-5.4".into(),
        config_hash: "cfg:adhoc".into(),
    };
    let slot = service
        .store
        .resolve_cache_slot(&adhoc_domain)
        .await
        .unwrap()
        .unwrap();
    assert!(service.store.prefix_hash_valid(adhoc_hash).await.unwrap());

    sqlx::query("DELETE FROM context_cache_slots WHERE slot_key = ?")
        .bind(&slot.slot_key)
        .execute(&service.store.pool)
        .await
        .unwrap();
    assert!(!service.store.prefix_hash_valid(adhoc_hash).await.unwrap());

    // Deleted logical tree node hash must also fail closed (false).
    let mem = commit_memory(
        &service,
        seed_task,
        ws,
        "Fork prefix rule",
        "Prefix hash must exist to allow fork.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let node_hash = Store::upsert_tree_node_tx(
        &mut tx,
        "root:h5_fork",
        None,
        &scope_str,
        tree::KIND_PREFIX,
        None,
        "Fork Root",
        "Fork prefix rule",
        &[(mem.id.clone(), mem.version)],
        None,
        0,
        0,
        2,
        2.0,
        "active",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(service.store.prefix_hash_valid(&node_hash).await.unwrap());

    sqlx::query("DELETE FROM context_tree_nodes WHERE id = 'root:h5_fork'")
        .execute(&service.store.pool)
        .await
        .unwrap();
    assert!(!service.store.prefix_hash_valid(&node_hash).await.unwrap());

    // Cross-task SharedWindow::fork_from_task rejects unknown prefix hashes.
    let provider = NativePrefixProvider::new();
    let owner = AgentId::new();
    let shared = SharedWindow::new(owner);
    let t1 = crate::llm::durable::scoped(provider.clone(), service.store.clone(), seed_task, owner);
    let (res, _, _) = crate::llm::durable::complete_window(
        &ContextSettings::default(),
        None,
        Uuid::new_v4(),
        t1.complete(make_request("gpt-5.4", &shared.cache_key(), "seed window")),
    )
    .await;
    res.unwrap();
    let target_task = task(&service, ws).await;
    let err = shared
        .fork_from_task(
            &service.store,
            seed_task,
            target_task,
            AgentId::new(),
            "target-stream",
            Some("unknown-nonexistent-prefix-hash".into()),
        )
        .await;
    assert!(err.is_err());
}

#[tokio::test]
async fn hardening_6_direct_user_correction_not_evicted_by_large_tree_prefix_while_preserving_prefix_order() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();
    let scope_str = crate::util::scope(ws);

    // Create 3 large standing prefix memories (~360 chars each) so together they exceed tight budget.
    let mut prefix_mems = Vec::new();
    for (idx, tag) in ["alpha", "beta", "gamma"].iter().enumerate() {
        let body = format!(
            "Prefix convention {tag}: follow workspace deployment checklist section {idx} {}.",
            "detail_padding_segment_".repeat(12)
        );
        prefix_mems.push(
            commit_memory(
                &service,
                seed_task,
                ws,
                &format!("Prefix convention {tag}"),
                &body,
                MemoryPurpose::UserPreference,
                vec![],
                vec![],
            )
            .await,
        );
    }

    // Seed a valid canonical prefix tree node containing all 3 large prefix memories.
    let mut tx = service.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    Store::upsert_tree_node_tx(
        &mut tx,
        "root:h6_large_prefix",
        None,
        &scope_str,
        tree::KIND_PREFIX,
        None,
        "Large Project Prefix",
        "Prefix convention alpha; Prefix convention beta; Prefix convention gamma",
        &prefix_mems
            .iter()
            .map(|m| (m.id.clone(), m.version))
            .collect::<Vec<_>>(),
        None,
        0,
        0,
        4,
        5.0,
        "active",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Register a real authorized standing user correction via submit_user_message.
    let origin = service
        .store
        .queue_task("部署规则纠正".into(), ws, true)
        .await
        .unwrap();
    let root_agent = service.store.agents(origin).await.unwrap().remove(0);
    let corr_msg_id = Uuid::new_v4();
    let corr_text = "Project correction: 每次交付部署前必须核对回滚镜像并验证签名";
    service
        .store
        .submit_user_message(crate::chat::UserMessage {
            task: origin,
            id: corr_msg_id,
            content: corr_text.into(),
            recipients: vec![root_agent.id],
            broadcast: false,
            confirmation: None,
            private: false,
            quote: None,
            images: vec![],
            files: Vec::new(),
        })
        .await
        .unwrap();
    let corr_mem_id = format!("chat-correction:{corr_msg_id}");
    let corr_rec = service.store.memory_record(&corr_mem_id).await.unwrap();
    assert!(corr_rec.content.contains("回滚镜像"));

    // Configure a tight recall budget: enough for 1+ prefix item AND the direct correction,
    // but too small for all 3 large prefix items + correction (without protection, the 3 prefix
    // items would consume the entire budget and evict the correction!).
    let mut app_settings = service.store.load_app_settings().await.unwrap();
    app_settings.memory.recall_max_chars = Some(1100);
    service.store.save_app_settings(&app_settings).await.unwrap();

    let next_task = task(&service, ws).await;
    let provider = ObservingProvider::new(
        "responses",
        8008,
        vec![TokenUsage {
            input_tokens: 900,
            output_tokens: 50,
            cached_input_tokens: Some(0),
            embedding_tokens: 0,
        }],
    );
    let client = service.client(provider.clone(), next_task, AgentRole::Assistant, AgentId::new());
    client
        .complete(make_request(
            "gpt-5.4",
            "h6-budget-key",
            "准备交付部署，检查回滚镜像、签名与 deployment checklist",
        ))
        .await
        .unwrap();

    let latest = &service.store.usage_history(Some(ws), 1).await.unwrap()[0];
    let item_ids: Vec<&str> = latest
        .packet
        .items
        .iter()
        .map(|i| i.memory_id.as_str())
        .collect();
    let corr_pos = item_ids
        .iter()
        .position(|&id| id == corr_mem_id)
        .expect("direct user correction must not be evicted by large tree prefix");
    let corr_item = &latest.packet.items[corr_pos];
    assert!(
        corr_item.content.contains("回滚镜像"),
        "direct user correction content must remain intact, got: {:?}",
        corr_item
    );

    // Canonical tree prefix items that were admitted MUST remain ahead of the correction
    // and in their exact relative canonical order.
    let prefix_positions: Vec<(usize, usize)> = prefix_mems
        .iter()
        .enumerate()
        .filter_map(|(p_idx, m)| {
            item_ids
                .iter()
                .position(|&id| id == m.id)
                .map(|pos| (p_idx, pos))
        })
        .collect();
    assert!(
        !prefix_positions.is_empty(),
        "at least the leading canonical tree prefix item should still be included"
    );
    assert!(
        prefix_positions.len() < prefix_mems.len(),
        "tight budget must genuinely trim trailing tree prefix items rather than fitting everything"
    );
    for (_, pos) in &prefix_positions {
        assert!(
            *pos < corr_pos,
            "canonical tree prefix must stay before direct correction for KV-cache prefix stability: {item_ids:?}"
        );
    }
    for pair in prefix_positions.windows(2) {
        assert!(pair[0].1 < pair[1].1, "canonical prefix order must be preserved");
    }

    // Verify the actual serialized request sent to the model carries the correction text.
    let wire = serde_json::to_string(&provider.captured()[0].response_input()).unwrap();
    assert!(wire.contains("回滚镜像"), "actual model request must include the direct correction");
}

#[tokio::test]
async fn high_confidence_tree_branch_preserves_relevant_global_user_preference_without_noise() {
    let (dir, service, seed_task) = setup().await;
    let ws = dir.path().to_str().unwrap();

    // Seed a mature project branch that achieves a high-confidence deterministic match
    // (top_score >= 0.65 -> explore_flat = false).
    let branch_mem = commit_memory(
        &service,
        seed_task,
        ws,
        "Quantum cache scheduler architecture",
        "Quantum cache scheduler keeps deterministic shard queues across retries.",
        MemoryPurpose::DesignDecision,
        vec![],
        vec![],
    )
    .await;
    for _ in 0..3 {
        let t = task(&service, ws).await;
        let _ = service
            .compose(t, AgentRole::Executor, "Quantum cache scheduler architecture")
            .await
            .unwrap();
    }
    let _ = service.evolve_context_tree(Some(ws)).await.unwrap();
    let nodes = service.store.context_tree_nodes(Some(ws), false).await.unwrap();
    assert!(
        nodes.iter().any(|n| n.refs.iter().any(|r| r.memory_id == branch_mem.id)),
        "expected project tree node containing branch_mem"
    );

    // Add a fresh active global UserPreference that is NOT yet in any context tree node.
    let global_pref = commit_memory(
        &service,
        seed_task,
        "global",
        "Git commit message format rules",
        "Use `type: short description` starting with a lowercase verb and no trailing period.",
        MemoryPurpose::UserPreference,
        vec![],
        vec![],
    )
    .await;

    // 1. Query hitting both the high-confidence project branch AND the global preference topic:
    //    the global UserPreference must NOT be dropped by !explore_flat tree narrowing.
    let t_hit = task(&service, ws).await;
    let u_hit = service
        .compose(
            t_hit,
            AgentRole::Executor,
            "Quantum cache scheduler architecture git commit",
        )
        .await
        .unwrap();
    assert!(
        !u_hit.tree_path.is_empty(),
        "expected tree navigation to engage for the mature project branch"
    );
    assert!(
        u_hit.packet.items.iter().any(|i| i.memory_id == global_pref.id),
        "relevant active global UserPreference must be recalled even under high-confidence tree narrowing, got: {:?}",
        u_hit.packet.items.iter().map(|i| &i.title).collect::<Vec<_>>()
    );

    // 2. Unrelated query hitting only the high-confidence project branch:
    //    the global UserPreference must NOT pollute unrelated queries.
    let t_miss = task(&service, ws).await;
    let u_miss = service
        .compose(
            t_miss,
            AgentRole::Executor,
            "Quantum cache scheduler architecture",
        )
        .await
        .unwrap();
    assert!(
        !u_miss.packet.items.iter().any(|i| i.memory_id == global_pref.id),
        "unrelated query must not falsely recall global commit preference"
    );
}

