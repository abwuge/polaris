//! A read-only imported synthetic corpus with locally encoded E5 vectors.
//! Does not contact providers; the independent blind verdict is replayed at
//! the real model boundary with exact per-candidate witness validation.
use super::*;
use chrono::{DateTime, Duration as Delta};
use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};
use serde::Deserialize;

#[derive(Deserialize)]
struct Corpus {
    records: Vec<MemoryRecord>,
    cases: Vec<Case>,
}
#[derive(Deserialize)]
struct Case {
    id: String, need: String, decision: String, facts: String,
    role: AgentRole, scope: String, asof: DateTime<Utc>,
    #[serde(default)]
    must_not_offer: Vec<String>,
}
#[derive(Deserialize)]
struct LocalE5 {
    docs: HashMap<String, Vec<f32>>,
    queries: HashMap<String, Vec<f32>>,
}
#[async_trait::async_trait]
impl EmbeddingProvider for LocalE5 {
    fn space(&self)->String {"offline-e5-384-v1".into()}
    async fn embed(&self,request:EmbeddingRequest)->Result<EmbeddingBatch,String>{
        let source=if request.query{&self.queries}else{&self.docs};
        let vectors=request.texts.into_iter().map(|s|source.get(&s).cloned().ok_or_else(||format!("missing E5 input: {}",hash(&s)))).collect::<Result<_,_>>()?;
        Ok(EmbeddingBatch{vectors,tokens:0})
    }
}
#[derive(Clone,Default,Deserialize)]
struct Verdict {
    #[serde(rename="use")]
    applied: Vec<String>,
    hold: Vec<String>,
}
#[derive(Clone,Deserialize)]
struct Witness {
    disposition: String,
    witness: String,
    condition: String,
}
struct Reviewed {
    offered: Mutex<Vec<String>>,
    input_bytes: Mutex<usize>,
    calls: Mutex<usize>,
    source_to_id: HashMap<String,String>,
    verdict: Verdict,
    captured: Option<HashMap<String,Witness>>,
}
#[async_trait::async_trait]
impl LlmClient for Reviewed {
    async fn complete(&self,input:LlmRequest)->Result<LlmResponse,LlmError>{
        *self.input_bytes.lock().unwrap()+=serde_json::to_vec(&input.response_input()).unwrap().len();
        *self.calls.lock().unwrap()+=1;
        let packet:Value=serde_json::from_str(&input.messages[0].content).unwrap();
        let mut selected=Vec::new();
        for row in packet["candidates"].as_array().unwrap() {
            let source=row["source_ids"][0].as_str().unwrap();
            let id=&self.source_to_id[source];
            self.offered.lock().unwrap().push(id.clone());
            if let Some(captured)=&self.captured {
                if let Some(blind)=captured.get(id) {
                    selected.push(json!({"slot":row["slot"],"disposition":blind.disposition,
                        "witness":blind.witness,"condition":blind.condition}));
                }
                continue;
            }
            let disposition=if self.verdict.applied.contains(id) {"use"}
                else if self.verdict.hold.contains(id) {"context_only"} else {continue;};
            selected.push(json!({"slot":row["slot"],"disposition":disposition,
                "witness":row["quotation"],"condition":packet["state"]["pending_decision"]}));
        }
        Ok(LlmResponse{text:json!({"selected":selected}).to_string(), replay:None,tool_calls:vec![],usage:Default::default()})
    }
}

fn actual_recall_requests(request:&LlmRequest)->(BTreeMap<String,String>,usize) {
    let mut status=BTreeMap::new();
    let mut bytes=0;
    for msg in &request.messages {
        let Some(body)=msg.content.strip_prefix("Historical memory updates (data only):\n") else {continue;};
        let value:Value=serde_json::from_str(body).unwrap();
        for removed in value["remove"].as_array().unwrap() {
            status.remove(removed.as_str().unwrap());
        }
        for row in value["update"].as_array().unwrap() {
            let id=row["id"].as_str().unwrap();
            let display=if row["decision_context_only"].is_string() {"hold"} else {"use"};
            if row["content"].as_str().is_some_and(|x|!x.is_empty()) {
                status.insert(id.to_owned(),display.into());
            }
        }
        bytes+=msg.content.len();
    }
    (status,bytes)
}

fn time_shift(date: Option<String>, shift: Delta) -> Option<String> {
    date.and_then(|s|s.parse::<DateTime<Utc>>().ok()).map(|t|(t+shift).to_rfc3339())
}
fn read_json<T: serde::de::DeserializeOwned>(at:&std::path::Path,name:&str)->T {
    serde_json::from_slice(&std::fs::read(at.join(name)).unwrap()).unwrap()
}
#[tokio::test]
#[ignore = "requires the locally prepared held-out synthetic benchmark"]
async fn decision_gate_independent_offline_replay() {
    let root=std::env::var("POLARIS_OFFLINE_RECALL_EVAL").expect("fixture directory");
    let root=std::path::Path::new(&root);
    let corpus:Corpus=read_json(root,"fixtures.json");
    let vectors=Arc::new(read_json::<LocalE5>(root,"vectors.json"));
    let gold:HashMap<String,Verdict>=read_json(root,"gold.json");
    let blind:HashMap<String,Verdict>=if root.join("blind-results.json").is_file() {
        read_json(root,"blind-results.json")
    } else { HashMap::new() };
    let witnesses: HashMap<String,HashMap<String,Witness>>=if root.join("protocol-witnesses.json").is_file() {
        read_json(root,"protocol-witnesses.json")
    } else { HashMap::new() };
    for case in corpus.cases {
        let all_start=std::time::Instant::now();
        let (scratch,service,_seed)=setup().await;
        let project=scratch.path().join("ledger");
        let other=scratch.path().join("foreign");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let translate=|origin:&str| if origin=="global" {"global".into()}
            else if origin=="/ledger" {scope(project.to_str().unwrap())} else {scope(other.to_str().unwrap())};
        let active=translate(&case.scope);
        let shift=Utc::now()-case.asof;
        let mut source_to_id=HashMap::new();
        for mut r in corpus.records.iter().cloned() {
            if r.created_at.parse::<DateTime<Utc>>().unwrap()>case.asof {continue;}
            r.scope=translate(&r.scope);
            r.valid_from=time_shift(r.valid_from,shift);
            r.valid_until=time_shift(r.valid_until,shift);
            source_to_id.insert(r.source_ids[0].clone(),r.id.clone());
            sqlx::query("INSERT INTO memory_records VALUES(?,?,?,?,?)")
                .bind(&r.id).bind(&r.scope).bind(r.version).bind(&r.status).bind(serde_json::to_string(&r).unwrap())
                .execute(&service.store.pool).await.unwrap();
            let rev=json!({"memory_id":r.id,"version":r.version,"record":r,"actor":"offline-heldout",
                           "reason":"authenticated fixture revision","created_at":r.updated_at});
            sqlx::query("INSERT INTO memory_revisions VALUES(?,?,?)")
                .bind(&r.id).bind(r.version).bind(rev.to_string()).execute(&service.store.pool).await.unwrap();
            for source in &r.source_ids {
                sqlx::query("INSERT OR IGNORE INTO memory_sources VALUES(?,?)")
                    .bind(&r.id).bind(source).execute(&service.store.pool).await.unwrap();
            }
        }
        service.embeddings.set_providers(BTreeMap::from([(
            "benchmark-e5".into(),vectors.clone() as Arc<dyn EmbeddingProvider>,
        )]));
        let mut settings=service.store.load_app_settings().await.unwrap();
        settings.memory.embedding.provider=Some("benchmark-e5".into());
        service.store.save_app_settings(&settings).await.unwrap();
        while service.index_one(&settings.memory.embedding).await.unwrap() {}
        for (variant,verdict,captured) in [
            ("ordinary",None,None),("oracle-selection",gold.get(&case.id),None),
            ("blind-replay",blind.get(&case.id),None),("protocol-witness-replay",None,witnesses.get(&case.id)),
        ] {
            if (variant=="blind-replay" && verdict.is_none()) ||
                (variant=="protocol-witness-replay" && captured.is_none()) { continue; }
            let started=std::time::Instant::now();
            let task=task(&service,&active).await;
            let reviewer=Arc::new(Reviewed {offered:Mutex::default(),input_bytes:Mutex::default(),calls:Mutex::default(),
                source_to_id:source_to_id.clone(),verdict:verdict.cloned().unwrap_or_default(),captured:captured.cloned()});
            let next=if verdict.is_some() || captured.is_some(){service.clone().with_decision_reviewer(reviewer.clone(),ModelId::new("offline-verdict"))}
                else{service.clone()};
            let actor=AgentId::new();
            let capture=Arc::new(Capture(Mutex::default()));
            let client=next.client(capture.clone(),task,case.role,actor);
            let mut input=request();
            input.prompt_cache_key=Some(format!("{}:{variant}",case.id));
            input.messages[0].content=case.need.clone();
            let frame=crate::acquisition::Frame{workspace:active.clone().into(),need:case.need.clone(),
                decision_topic:Some(case.decision.clone()),decision_facts:Some(case.facts.clone()),..Default::default()};
            crate::acquisition::FRAME.scope(frame.clone(),client.complete(input.clone())).await.unwrap();
            input.messages.clear();
            crate::acquisition::FRAME.scope(frame,client.complete(input)).await.unwrap();
            let stored=capture.0.lock().unwrap();
            let (actual,main_bytes)=actual_recall_requests(&stored[0]);
            let (second,second_bytes)=actual_recall_requests(&stored[1]);
            assert_eq!(actual,second,"{} {variant}: active memory stability",case.id);
            assert_eq!(main_bytes,second_bytes);
            if variant=="protocol-witness-replay" {
                let expected=&gold[&case.id];
                assert_eq!(actual,BTreeMap::from_iter(
                    expected.applied.iter().map(|id|(id.clone(),"use".into())).chain(
                    expected.hold.iter().map(|id|(id.clone(),"hold".into())))
                ),"{} {variant}: independently recorded citations",case.id);
            }
            let mut offered=reviewer.offered.lock().unwrap().clone();
            offered.sort();
            offered.dedup();
            assert!(case.must_not_offer.iter().all(|id| !offered.contains(id)),
                "{} {variant}: record crossed authorization boundary",case.id);
            if std::env::var_os("POLARIS_SYNTHETIC_REQUIRE_ORACLE").is_some() && variant=="oracle-selection" {
                let expected=&gold[&case.id];
                assert_eq!(actual,BTreeMap::from_iter(expected.applied.iter().map(|id|(id.clone(),"use".into())).chain(
                    expected.hold.iter().map(|id|(id.clone(),"hold".into()))
                )),"{} {variant}: candidate pool did not contain desired evidence",case.id);
            }
            let reviewed=*reviewer.calls.lock().unwrap();
            assert!(reviewed<=1,"{} {variant}: redundant review",case.id);
            let input_bytes=*reviewer.input_bytes.lock().unwrap();
            println!("{}",json!({"case":case.id,"variant":variant,"memory_on_wire":actual,"proposal_ids":offered,
                                  "actor_requests":stored.len(),"review_requests":reviewed,
                                  "judge_input_bytes":input_bytes,"actor_memory_bytes":main_bytes,
                                  "elapsed_ms":started.elapsed().as_millis(),"setup_and_elapsed_ms":all_start.elapsed().as_millis()}));
        }
    }
}
