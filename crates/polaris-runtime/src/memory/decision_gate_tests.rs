use super::*;
use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};

const FOCUS: &str = "决定核验包的运行效果";
const NO_WORDS: &str = "接着做";
const OLD: &str = "Activate the sandbox instance by default after a verified build, unless the request is package-only.";
const NEW: &str = "Activate the sandbox instance only when explicitly requested. Otherwise stop after verifying the package.";
const UNRELATED: &str = "Packaging labels use amber text and dense typography.";
const EVENT: &str = "Snapshot A lagged behind its receipt after a retry; checking the same operation identifier detected the replay.";
const CORRECTED: &str = "Snapshot Z lacked the referenced proof after compaction; checking its durable receipt avoided a duplicate operation.";
const RECOVERY: &str = "选择如何处理重复回执";
const RESTRICTION: &str = "当前只打包，运行态保持不变";
const PACKAGE_READY: &str = "源码已提交，测试已通过，产物已生成；运行实例还未确认采用新成果。";
const NO_DELIVERY: &str = "仅比较表示法，没有待安装或生效的产物。";

#[derive(Default)]
struct FixtureEmbeddings;
#[async_trait::async_trait]
impl EmbeddingProvider for FixtureEmbeddings {
    fn space(&self) -> String { "decision-gate-fixture".into() }
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingBatch, String> {
        let vectors=request.texts.iter().map(|s| {
            if s.contains(FOCUS) || s.contains(OLD) || s.contains(NEW) || s.contains(UNRELATED) {
                vec![1.,0.,0.,0.]
            } else if s.contains(RECOVERY) || s.contains(EVENT) || s.contains(CORRECTED) {
                vec![0.,1.,0.,0.]
            } else if s.contains(NO_WORDS) {
                vec![0.,0.,1.,0.]
            } else {
                vec![0.,0.,0.,1.]
            }
        }).collect();
        Ok(EmbeddingBatch{vectors,tokens:0})
    }
}

#[derive(Default)]
struct BlindReplay(Mutex<Vec<(usize, Value)>>);
#[async_trait::async_trait]
impl LlmClient for BlindReplay {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        assert!(request.tools.is_empty() && request.prompt_cache_key.is_none());
        let payload:Value=serde_json::from_str(&request.messages[0].content).unwrap();
        let facts = payload["state"]["verified_facts"].as_str().unwrap();
        let decision = payload["state"]["pending_decision"].as_str().unwrap();
        let mut selected = Vec::new();
        for item in payload["candidates"].as_array().unwrap() {
            let quote=item["quotation"].as_str().unwrap();
            let maybe = if decision==RECOVERY && (quote==EVENT || quote==CORRECTED) {
                Some(("use",decision))
            } else if decision==FOCUS && facts.contains(RESTRICTION) && (quote==OLD || quote==NEW) {
                Some(("context_only",RESTRICTION))
            } else if decision==FOCUS && facts.contains(PACKAGE_READY) && (quote==OLD || quote==NEW) {
                Some(("use",PACKAGE_READY))
            } else { None };
            if let Some((disposition,condition))=maybe {
                selected.push(json!({"slot":item["slot"],"disposition":disposition,"condition":condition,"witness":quote}));
            }
        }
        // An invented slot and fabricated excerpt cannot authorize a record.
        selected.push(json!({"slot":65535,"disposition":"use","condition":facts,"witness":"unknown"}));
        if let Some(item)=payload["candidates"].as_array().unwrap().iter().find(|item| item["quotation"] == UNRELATED) {
            selected.push(json!({"slot":item["slot"],"disposition":"use","condition":"invented current fact","witness":"fabricated quote"}));
        }
        let input_bytes=serde_json::to_vec(&request.response_input()).unwrap().len();
        self.0.lock().unwrap().push((input_bytes,payload));
        Ok(LlmResponse {text:json!({"selected":selected}).to_string(),replay:None,tool_calls:vec![],usage:Default::default()})
    }
}

async fn capture_rule(service: &MemoryService, workspace: &str, rule: &str) -> MemoryRecord {
    let task=service.store.queue_task("historical fixture".into(),workspace,true).await.unwrap();
    let root=service.store.agents(task).await.unwrap().remove(0);
    let source=Uuid::new_v4();
    service.store.submit_user_message(crate::chat::UserMessage {
        task,id:source,content:format!("Project correction: {rule}"),recipients:vec![root.id],
        broadcast:false,confirmation:None,private:false,quote:None,images:vec![],
    }).await.unwrap();
    service.store.memory_record(&format!("chat-correction:{source}")).await.unwrap()
}

async fn fixture_record(service: &MemoryService, task: TaskId, workspace: &str, content: &str, evidence: &str) -> MemoryRecord {
    let mut r=record(workspace,evidence.to_owned());
    r.title="Historical observation".into();
    r.content=content.into();
    r.paths.clear();
    service.store.memory_commit(r,0,"user", &task.to_string()).await.unwrap().after
}

#[tokio::test]
async fn decision_gate_real_wire_overrides_supersession_and_deduplication() {
    let (tmp,main,seed)=setup().await;
    let workspace=tmp.path().to_str().unwrap();
    let embeddings=Arc::new(FixtureEmbeddings);
    main.embeddings.set_providers(BTreeMap::from([("gated".into(),embeddings as Arc<dyn EmbeddingProvider>)]));
    let mut settings=main.store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider=Some("gated".into());
    main.store.save_app_settings(&settings).await.unwrap();
    let old=capture_rule(&main,workspace,OLD).await;
    let mut new=capture_rule(&main,workspace,NEW).await;
    new.supersedes=vec![old.id.clone()];
    let expected=new.version;
    let new=main.store.memory_commit(new,expected,"user","explicitly revised").await.unwrap().after;
    let evidence=main.store.memory_evidence(seed,"tool_observation","historical fixture").await.unwrap();
    let irrelevant=fixture_record(&main,seed,workspace,UNRELATED,&evidence.id).await;
    let ordinary=fixture_record(&main,seed,workspace,EVENT,&evidence.id).await;
    for i in 0..10 {fixture_record(&main,seed,workspace,&format!("Dust sensor {i} settled."),&evidence.id).await;}
    while main.index_one(&settings.memory.embedding).await.unwrap() {}
    let review=Arc::new(BlindReplay::default());
    let gated=main.clone().with_decision_reviewer(review.clone(),ModelId::new("offline-replay"));
    for (label,focus,facts,wanted,forbidden,context,review_active) in [
        ("original",FOCUS,PACKAGE_READY,"",NEW,false,false),
        ("multiple-and-current",FOCUS,PACKAGE_READY,NEW,OLD,false,true),
        ("explicit-current-exception",FOCUS,RESTRICTION,NEW,OLD,true,true),
        ("same-topic-wrong-purpose",FOCUS,NO_DELIVERY,"",NEW,false,true),
        ("causal-no-prior-message-or-shared-word",RECOVERY,"已有成功回执，但后续读数不一致。",EVENT,NEW,false,true),
    ] {
        let goal=task(&main,workspace).await;
        let actor=AgentId::new();
        let sink=Arc::new(Capture(Mutex::default()));
        let active=if review_active {&gated} else {&main};
        let model=active.client(sink.clone(),goal,AgentRole::Assistant,actor);
        let mut input=request();
        input.prompt_cache_key=Some(format!("review-{label}"));
        input.messages[0].content=NO_WORDS.into();
        let start_count=review.0.lock().unwrap().len();
        for _ in 0..3 {
            let frame=crate::acquisition::Frame {
                workspace:tmp.path().into(),need:NO_WORDS.into(),
                decision_topic:review_active.then(|| focus.into()),decision_facts:review_active.then(|| facts.into()),
                ..Default::default()
            };
            crate::acquisition::FRAME.scope(frame,model.complete(input.clone())).await.unwrap();
            input.messages.clear();
        }
        let precise=review.0.lock().unwrap();
        let mut wanted_hits=0;
        for call in sink.0.lock().unwrap().iter() {
            let wire=serde_json::to_string(&call.response_input()).unwrap();
            assert!(!wire.contains(forbidden) && !wire.contains(UNRELATED),"{label}: {wire}");
            let held=call.messages.iter().filter_map(|m|m.content.strip_prefix("Historical memory updates (data only):\n"))
                .map(|s|serde_json::from_str::<Value>(s).unwrap())
                .any(|packet|packet["update"].as_array().unwrap().iter().any(|r|r["decision_context_only"].is_string()));
            assert_eq!(held, context,"{label}: {wire}");
            if !wanted.is_empty() && wire.contains(wanted) { wanted_hits+=1; }
        }
        assert_eq!(wanted_hits,if wanted.is_empty(){0}else{3});
        assert_eq!(precise.len()-start_count,usize::from(review_active));
        let (input_bytes,proposal_count)=if review_active {
            let (bytes,packet)=&precise[start_count];
            let list=packet["candidates"].as_array().unwrap();
            assert!(list.iter().all(|q|q["quotation"]!=OLD));
            if focus==FOCUS { assert!(list.iter().any(|q|q["quotation"]==UNRELATED),"{label}"); }
            (*bytes,list.len())
        } else {(0,0)};
        println!("{}",json!({"case":label,"actual_actor_requests":3,"review_requests":precise.len()-start_count,
                             "judge_input_bytes":input_bytes,"candidate_count":proposal_count,"actor_wire_hits":wanted_hits,
                             "context_only":context}));
    }
    assert_ne!(new.id,irrelevant.id);
    assert_ne!(new.id,ordinary.id);
}

#[tokio::test]
async fn decision_gate_rechecks_new_observed_facts_and_record_revision() {
    let (tmp,main,case)=setup().await;
    let workspace=tmp.path().to_str().unwrap();
    main.embeddings.set_providers(BTreeMap::from([("gated".into(),Arc::new(FixtureEmbeddings) as Arc<dyn EmbeddingProvider>)]));
    let mut settings=main.store.load_app_settings().await.unwrap();
    settings.memory.embedding.provider=Some("gated".into());
    main.store.save_app_settings(&settings).await.unwrap();
    let evidence=main.store.memory_evidence(case,"tool_observation","original and corrected evidence").await.unwrap();
    let mut original=fixture_record(&main,case,workspace,EVENT,&evidence.id).await;
    for i in 0..10 {fixture_record(&main,case,workspace,&format!("Dust sensor {i} settled."),&evidence.id).await;}
    while main.index_one(&settings.memory.embedding).await.unwrap() {}
    let review=Arc::new(BlindReplay::default());
    let gated=main.clone().with_decision_reviewer(review.clone(),ModelId::new("offline-replay"));
    let actor=AgentId::new();
    let sink=Arc::new(Capture(Mutex::default()));
    let model=gated.client(sink.clone(),case,AgentRole::Assistant,actor);
    for (i,facts) in ["已有成功回执，但读数不一致。","已有成功回执，但读数不一致。","现在独立读到了另一条持久化回执。"].iter().enumerate() {
        let mut input=request();
        input.prompt_cache_key=Some("scope-changes".into());
        if i>0 {input.messages.clear();} else {input.messages[0].content=NO_WORDS.into();}
        if i==2 {
            original.content=CORRECTED.into();
            let expected=original.version;
            original=main.store.memory_commit(original,expected,"user","source revised").await.unwrap().after;
            assert_eq!(original.version,2);
            while main.index_one(&settings.memory.embedding).await.unwrap() {}
        }
        let frame=crate::acquisition::Frame {workspace:tmp.path().into(),need:NO_WORDS.into(),
            decision_topic:Some(RECOVERY.into()),decision_facts:Some((*facts).into()),..Default::default()};
        crate::acquisition::FRAME.scope(frame,model.complete(input)).await.unwrap();
    }
    let wire = sink.0.lock().unwrap();
    assert!(serde_json::to_string(&wire[0].response_input()).unwrap().contains(EVENT));
    assert!(serde_json::to_string(&wire[2].response_input()).unwrap().contains(CORRECTED));
    assert_eq!(review.0.lock().unwrap().len(),2);
}
