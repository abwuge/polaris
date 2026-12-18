//! Exercise the role pipeline and actual provider dispatch with local stubs.
use super::*;
use crate::{
    acquisition,
    llm::{self, CompactResponse, Message, ReplayHistory, Role, TokenUsage, TransientKind},
};
use polaris_core::{ChatKind, ContextSettings, EmbeddingSettings, MemoryRecord};
use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};
use serde_json::json;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};
use uuid::Uuid;

const MEMORY: &str = "orchid quartz use the stored release receipt";
const SITUATION: &str = "previous installation still held the marigold instance";
const FRONTIER: &str = "Decide how to verify the orchid quartz release";
const PAGE: &str = "Current historical candidate page";
const ANCHOR: &str = "prepare a disk and record baseline juniper";

struct LocalEmbedding;
#[async_trait::async_trait]
impl EmbeddingProvider for LocalEmbedding {
    fn space(&self) -> String {
        "guard-local-test".into()
    }
    async fn guarantees_zero_tokens(&self) -> bool {
        true
    }
    async fn embed(&self, req: EmbeddingRequest) -> Result<EmbeddingBatch, String> {
        eprintln!(
            "fixture embedding query={} n={}",
            req.query,
            req.texts.len()
        );
        Ok(EmbeddingBatch {
            vectors: req.texts.iter().map(|_| vec![1., 0.]).collect(),
            tokens: 0,
        })
    }
}

struct Scene {
    home: tempfile::TempDir,
    store: Arc<Store>,
    memory: Arc<MemoryService>,
    task: TaskId,
    actor: AgentId,
    prior: MemoryRecord,
    antecedent: Uuid,
}
impl Scene {
    async fn new(cues: bool) -> Self {
        let home = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(home.path().join("state.sqlite")).await.unwrap());
        let workspace = home.path().to_str().unwrap();
        let past = store
            .queue_task("previous assignment".into(), workspace, true)
            .await
            .unwrap();
        let root = store.agents(past).await.unwrap()[0].id;
        let antecedent = store
            .role_message(
                past,
                root,
                vec![],
                ChatKind::Delivery,
                format!("Past delivery.\n\n{SITUATION}"),
                None,
            )
            .await
            .unwrap()
            .id;
        let correction = Uuid::new_v4();
        store
            .send_user_message(
                past,
                correction,
                format!("Project correction: {MEMORY}"),
                vec![root],
                false,
                None,
            )
            .await
            .unwrap();
        let prior = store
            .memory_record(&format!("chat-correction:{correction}"))
            .await
            .unwrap();
        store
            .set_task_status(past, polaris_core::TaskStatus::Succeeded)
            .await
            .unwrap();
        let task = store
            .queue_task("current assignment".into(), workspace, true)
            .await
            .unwrap();
        let actor = store.agents(task).await.unwrap()[0].id;
        let memory = MemoryService::new(store.clone(), home.path().into());
        let mut settings = store.load_app_settings().await.unwrap();
        settings.memory.enabled = true;
        settings.memory.embedding = EmbeddingSettings {
            provider: cues.then(|| "local-memory-embeddings".into()),
            ..Default::default()
        };
        settings.tuning.max_retries = 1;
        store.save_app_settings(&settings).await.unwrap();
        if cues {
            memory.embeddings.set_providers(BTreeMap::from([(
                "local-memory-embeddings".into(),
                Arc::new(LocalEmbedding) as Arc<dyn EmbeddingProvider>,
            )]));
            // No actual provider uses these vectors; regular lexical matching makes the fixture deterministic.
        }
        Self {
            home,
            store,
            memory,
            task,
            actor,
            prior,
            antecedent,
        }
    }
    fn client(&self, provider: Arc<Capture>) -> Arc<dyn LlmClient> {
        TurnPipeline::role(
            provider,
            self.store.clone(),
            self.task,
            AgentRole::Assistant,
            self.actor,
            Some(self.memory.clone()),
            None,
            None,
        )
    }
    fn discovery(&self) -> acquisition::Frame {
        acquisition::Frame {
            workspace: self.home.path().into(),
            need: FRONTIER.into(),
            decision_topic: Some("Pending release validation for orchid quartz".into()),
            decision_facts: Some(
                "The build receipt passed; effective installation is unknown.".into(),
            ),
            ..Default::default()
        }
    }
}
fn request(text: &str) -> LlmRequest {
    LlmRequest {
        model: ModelId::new("guard-test"),
        prompt_cache_key: Some("guard-context".into()),
        tools: vec![],
        replay: None,
        context_items: vec![],
        system: Some("Current authority governs.".into()),
        messages: vec![Message {
            role: Role::User,
            content: text.into(),
            images: vec![],
        }],
        temperature: None,
        max_tokens: None,
    }
}

enum Fault {
    RetryAfterDeletion(Box<MemoryRecord>),
    Compact(Option<Uuid>),
}
struct Capture {
    fault: Fault,
    store: Arc<Store>,
    model: Mutex<Vec<Vec<serde_json::Value>>>,
    compaction_old: AtomicUsize,
}
impl Capture {
    async fn hide(&self, id: Uuid) {
        sqlx::query("UPDATE chat_messages SET private=1,body=json_set(body,'$.private',json('true')) WHERE id=?")
            .bind(id.to_string()).execute(&self.store.pool).await.unwrap();
    }

    fn new(store: Arc<Store>, fault: Fault) -> Arc<Self> {
        Arc::new(Self {
            fault,
            store,
            model: Mutex::default(),
            compaction_old: AtomicUsize::new(0),
        })
    }
}
#[async_trait::async_trait]
impl LlmClient for Capture {
    fn uses_remote_compaction(&self, _model: &ModelId) -> bool {
        matches!(self.fault, Fault::Compact(_))
    }
    async fn compact(&self, req: LlmRequest) -> Result<CompactResponse, LlmError> {
        let Fault::Compact(hide) = self.fault else {
            panic!("not configured")
        };
        let old = req.replay.as_ref().unwrap();
        let wire = serde_json::to_string(&old.input).unwrap();
        assert!(
            wire.contains(SITUATION) && wire.contains(PAGE),
            "missing authorised historical context: {wire}"
        );
        self.compaction_old.fetch_add(1, Ordering::SeqCst);
        if let Some(id) = hide {
            self.hide(id).await;
        }
        Ok(CompactResponse {
            output: vec![json!({"type":"compaction","encrypted_content":"opaque-compacted-guard"})],
            usage: TokenUsage {
                input_tokens: 11,
                output_tokens: 7,
                ..Default::default()
            },
        })
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let mut input = req
            .replay
            .as_ref()
            .map(|r| r.input.clone())
            .unwrap_or_default();
        input.extend(req.response_input());
        let round = {
            let mut sent = self.model.lock().unwrap();
            let n = sent.len();
            sent.push(input.clone());
            n
        };
        if round == 1 {
            if let Fault::RetryAfterDeletion(original) = &self.fault {
                assert!(serde_json::to_string(&input).unwrap().contains(MEMORY));
                let mut deleted = original.as_ref().clone();
                deleted.status = "deleted".into();
                self.store
                    .memory_commit(
                        deleted,
                        original.version,
                        "user",
                        "fixture revoked during outage",
                    )
                    .await
                    .unwrap();
                return Err(LlmError::Transient {
                    kind: TransientKind::Connection,
                    retry_after: Some(std::time::Duration::ZERO),
                    detail: None,
                });
            }
        }
        let sent_len = input.len();
        input.push(json!({"role":"assistant","content":"confirmed reply"}));
        Ok(LlmResponse {
            text: "confirmed reply".into(),
            tool_calls: vec![],
            usage: TokenUsage {
                input_tokens: 81,
                output_tokens: 9,
                ..Default::default()
            },
            replay: Some(ReplayHistory {
                scope: "mock".into(),
                parameters: json!({"model":"guard-test"}),
                input,
                sent_len,
            }),
        })
    }
}

#[tokio::test]
async fn direct_send_retry_does_not_resend_newly_revoked_candidate() {
    let s = Scene::new(false).await;
    let provider = Capture::new(
        s.store.clone(),
        Fault::RetryAfterDeletion(Box::new(s.prior.clone())),
    );
    let role = s.client(provider.clone());
    role.complete(request(ANCHOR)).await.unwrap();
    acquisition::FRAME
        .scope(s.discovery(), role.complete(request(FRONTIER)))
        .await
        .unwrap();
    let calls = provider.model.lock().unwrap();
    assert_eq!(
        calls.len(),
        3,
        "one admitted attempt and one newly enriched safe send"
    );
    let initial = serde_json::to_string(&calls[0]).unwrap();
    let initial_retry = serde_json::to_string(&calls[1]).unwrap();
    let safe = serde_json::to_string(&calls[2]).unwrap();
    assert!(!initial.contains(PAGE));
    assert!(initial_retry.contains(MEMORY));
    println!(
        "direct_send retry: sent={} repeated_revoked={} preserved_prefix={}",
        calls.len(),
        safe.contains(MEMORY),
        calls[2].starts_with(&calls[0])
    );
    assert!(!safe.contains(MEMORY));
    assert!(
        calls[2].starts_with(&calls[0]),
        "unrelated authorized prefix changed"
    );
    assert_eq!(provider.compaction_old.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn direct_send_after_compaction_revalidates_prior_antecedent() {
    let s = Scene::new(true).await;
    let provider = Capture::new(s.store.clone(), Fault::Compact(Some(s.antecedent)));
    let client = s.client(provider.clone());
    acquisition::FRAME
        .scope(s.discovery(), client.complete(request(FRONTIER)))
        .await
        .unwrap();
    let settings = ContextSettings {
        enabled: true,
        trigger_bytes: Some(1),
        ..Default::default()
    };
    let (result, usage, compacted) = llm::durable::complete_window(
        &settings,
        None,
        Uuid::new_v4(),
        acquisition::FRAME.scope(
            s.discovery(),
            client.complete(request("Recheck the available evidence.")),
        ),
    )
    .await;
    result.unwrap();
    assert!(compacted);
    assert_eq!((usage.input_tokens, usage.output_tokens), (11, 7));
    let calls = provider.model.lock().unwrap();
    assert_eq!(
        calls.len(),
        2,
        "stale compacted representation reached the provider"
    );
    assert_eq!(provider.compaction_old.load(Ordering::SeqCst), 1);
    let old = serde_json::to_string(&calls[0]).unwrap();
    let safe = serde_json::to_string(&calls[1]).unwrap();
    assert!(old.contains(SITUATION) && old.contains(PAGE));
    println!(
        "direct_send compaction: sent={} revoked_replayed={} opaque_replayed={}",
        calls.len(),
        safe.contains(SITUATION),
        safe.contains("opaque-compacted-guard")
    );
    assert!(!safe.contains(SITUATION) && !safe.contains("opaque-compacted-guard"));
    assert!(
        safe.contains("Authorization changed"),
        "real source revocation did not open an authorized fresh window"
    );
}

#[tokio::test]
async fn direct_send_keeps_source_proof_across_successful_compaction() {
    let s = Scene::new(true).await;
    let provider = Capture::new(s.store.clone(), Fault::Compact(None));
    let client = s.client(provider.clone());
    acquisition::FRAME
        .scope(s.discovery(), client.complete(request(FRONTIER)))
        .await
        .unwrap();
    let settings = ContextSettings {
        enabled: true,
        trigger_bytes: Some(1),
        ..Default::default()
    };
    let (result, _, compacted) = llm::durable::complete_window(
        &settings,
        None,
        Uuid::new_v4(),
        client.complete(request("Continue after compacting.")),
    )
    .await;
    result.unwrap();
    assert!(compacted);
    {
        let calls = provider.model.lock().unwrap();
        assert!(serde_json::to_string(&calls[1])
            .unwrap()
            .contains("opaque-compacted-guard"));
    }
    let cursor: serde_json::Value = s
        .store
        .context_state(s.task, s.actor, "memory:guard-context")
        .await
        .unwrap()
        .unwrap();
    assert!(MemoryEnricher::has_decision_disclosure(&cursor));
    provider.hide(s.antecedent).await;
    client
        .complete(request("A new check after permission was withdrawn."))
        .await
        .unwrap();
    let calls = provider.model.lock().unwrap();
    let safe = serde_json::to_string(&calls[2]).unwrap();
    println!("direct_send compaction_accepted: stored_disclosure_proof=true replayed_after_revocation={}",safe.contains("opaque-compacted-guard"));
    assert!(!safe.contains(SITUATION) && !safe.contains("opaque-compacted-guard"));
    assert!(safe.contains("Authorization changed"));
}
