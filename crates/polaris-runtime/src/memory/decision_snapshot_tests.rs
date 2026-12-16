//! A stale review cannot fall back to stale ordinary retrieval. The control
//! first proves that ordinary lexical recall on its own can return both items.
//! No external model, wall-clock race or mock Store; revoke within the provider.
use super::*;

const STALE: &str = "obsolete-violet-payload";
const FRESH: &str = "replacement-indigo-payload";
const KEEP: &str = "allowed-umber-payload";
const ANCHOR: &str = "prior-authorized-window";
const NEED: &str = "orchid quartz saffron ledger";
const TOPIC: &str = "Compare the latest ledger to the orchid receipt";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    DisableTask,
    DisableApp,
    RevokeRole,
    Delete,
    Revise,
}

struct MutatingReviewer {
    store: Arc<Store>,
    task: TaskId,
    old: MemoryRecord,
    change: Change,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl LlmClient for MutatingReviewer {
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        assert_eq!(
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
            0,
            "do not buy another review on retry"
        );
        let packet: Value = serde_json::from_str(&req.messages[0].content).unwrap();
        let candidates = packet["candidates"].as_array().unwrap();
        assert!(candidates
            .iter()
            .any(|r| r["quotation"] == self.old.content));
        let mut item = self.old.clone();
        match self.change {
            Change::DisableTask => self
                .store
                .set_memory_task_enabled(self.task, false)
                .await
                .unwrap(),
            Change::DisableApp => {
                let mut settings = self.store.load_app_settings().await.unwrap();
                settings.memory.enabled = false;
                self.store.save_app_settings(&settings).await.unwrap();
            }
            change => {
                match change {
                    Change::RevokeRole => item.roles = vec![AgentRole::Executor],
                    Change::Delete => item.status = "deleted".into(),
                    Change::Revise => item.content = format!("orchid quartz {FRESH}"),
                    _ => unreachable!(),
                }
                self.store
                    .memory_commit(item, self.old.version, "user", "during decision review")
                    .await
                    .unwrap();
            }
        }
        // Correctly formed selections for the *old* snapshot must not resurrect it.
        let selected: Vec<_> = candidates.iter().map(|r| json!({
            "slot":r["slot"], "witness":r["quotation"], "condition":TOPIC, "disposition":"use"
        })).collect();
        Ok(LlmResponse {
            text: json!({"selected":selected}).to_string(),
            replay: None,
            tool_calls: vec![],
            usage: TokenUsage {
                input_tokens: 37,
                output_tokens: 5,
                ..Default::default()
            },
        })
    }
}

async fn run(change: Change) {
    let (tmp, main, seed) = setup().await;
    let workspace = tmp.path().to_str().unwrap();
    let active = task(&main, workspace).await;
    let mut stored = Vec::new();
    for (title, marker) in [
        ("orchid quartz", STALE),
        ("saffron ledger", KEEP),
        ("glacierpiano", ANCHOR),
    ] {
        let content = format!("{title} {marker}");
        let evidence = main
            .store
            .memory_evidence(seed, "tool_observation", &content)
            .await
            .unwrap();
        let mut r = record(workspace, evidence.id);
        r.title = title.into();
        r.content = content;
        r.paths.clear();
        stored.push(
            main.store
                .memory_commit(r, 0, "user", "fixture")
                .await
                .unwrap()
                .after,
        );
    }
    let baseline = main
        .compose(seed, AgentRole::Assistant, NEED)
        .await
        .unwrap();
    for marker in [STALE, KEEP] {
        assert!(
            baseline
                .packet
                .items
                .iter()
                .any(|i| i.content.contains(marker)),
            "lexical control lacks {marker}"
        );
    }
    let reviewer = Arc::new(MutatingReviewer {
        store: main.store.clone(),
        task: active,
        old: stored[0].clone(),
        change,
        calls: Default::default(),
    });
    let gated =
        main.with_decision_reviewer(reviewer.clone(), ModelId::new("offline-revocation-control"));
    let sink = Arc::new(Capture(Mutex::default()));
    let client = gated.client(sink.clone(), active, AgentRole::Assistant, AgentId::new());
    let mut input = request();
    input.prompt_cache_key = Some("decision-snapshot".into());
    let disable = matches!(change, Change::DisableTask | Change::DisableApp);
    if !disable {
        input.messages[0].content = "glacierpiano".into();
        client.complete(input.clone()).await.unwrap();
    }
    input.messages[0].content = NEED.into();
    let frame = crate::acquisition::Frame {
        workspace: tmp.path().into(),
        need: NEED.into(),
        decision_topic: Some(TOPIC.into()),
        decision_facts: Some("New evidence is available.".into()),
        ..Default::default()
    };
    let response = crate::acquisition::FRAME
        .scope(frame, client.complete(input))
        .await
        .unwrap();
    let receipts = gated
        .store
        .usage_history(Some(workspace), 10)
        .await
        .unwrap()
        .into_iter()
        .filter(|u| u.task_id == active)
        .collect::<Vec<_>>();
    let sent = sink.0.lock().unwrap();
    let current = sent.last().unwrap().response_input();
    let wire = serde_json::to_string(&current).unwrap();
    let used = |marker: &str| {
        receipts
            .iter()
            .any(|u| u.packet.items.iter().any(|i| i.content.contains(marker)))
    };
    println!("decision_snapshot {change:?} actor_old={} usage_old={} valid={} revised={} receipts={} actor_calls={} judge_input={}",
        wire.contains(STALE),used(STALE),wire.contains(KEEP),wire.contains(FRESH),receipts.len(),sent.len(),response.usage.input_tokens);
    assert_eq!(reviewer.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        (response.usage.input_tokens, response.usage.output_tokens),
        (37, 5),
        "discard the stale result, not incurred usage"
    );
    assert_eq!(sent.len(), if disable { 1 } else { 2 });
    assert_eq!(
        receipts.len(),
        sent.len(),
        "discarded snapshot emitted a receipt"
    );
    assert!(!wire.contains(STALE) && !used(STALE));
    assert!(!receipts
        .iter()
        .flat_map(|u| u.packet.items.iter())
        .any(|i| i.memory_id == stored[0].id && i.version == 1));
    assert_eq!((wire.contains(KEEP), used(KEEP)), (!disable, !disable));
    let updated = change == Change::Revise;
    assert_eq!((wire.contains(FRESH), used(FRESH)), (updated, updated));
    if disable {
        assert!(receipts[0].packet.items.is_empty());
    } else {
        let prefix = sent[0].response_input();
        assert!(serde_json::to_string(&prefix).unwrap().contains(ANCHOR));
        assert!(
            current.starts_with(&prefix),
            "unrelated authorized prefix was rewritten"
        );
    }
}

#[tokio::test]
async fn decision_snapshot_disabled_task() {
    run(Change::DisableTask).await;
}
#[tokio::test]
async fn decision_snapshot_disabled_app() {
    run(Change::DisableApp).await;
}
#[tokio::test]
async fn decision_snapshot_lost_role() {
    run(Change::RevokeRole).await;
}
#[tokio::test]
async fn decision_snapshot_deleted_record() {
    run(Change::Delete).await;
}
#[tokio::test]
async fn decision_snapshot_corrected_record() {
    run(Change::Revise).await;
}
