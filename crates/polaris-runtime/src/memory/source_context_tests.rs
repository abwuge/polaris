use super::*;
use crate::Store;
use polaris_core::{AgentId, ChatKind, TaskId};
use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};
use std::sync::Mutex as StdMutex;
use uuid::Uuid;

#[derive(Default)]
struct LocalEncoder {
    passages: StdMutex<Vec<String>>,
    batches: StdMutex<Vec<usize>>,
    revoke: StdMutex<Option<(Arc<Store>,TaskId)>>,
}
#[async_trait::async_trait]
impl EmbeddingProvider for LocalEncoder {
    fn space(&self) -> String { "test-local-passages".into() }
    async fn guarantees_zero_tokens(&self) -> bool { true }
    async fn embed(&self, request: EmbeddingRequest) -> std::result::Result<EmbeddingBatch,String> {
        assert!(!request.query);
        self.batches.lock().unwrap().push(request.texts.len());
        let vectors=request.texts.iter().flat_map(|s| if s=="multi-window" {
            vec![vec![1.,0.],vec![0.,1.]]
        } else { vec![vec![3.,4.]] }).collect();
        self.passages.lock().unwrap().extend(request.texts);
        let revoke=self.revoke.lock().unwrap().take();
        if let Some((store,task))=revoke { store.set_memory_task_enabled(task,false).await.unwrap(); }
        Ok(EmbeddingBatch { vectors,tokens:0 })
    }
}

struct Scene {
    _temp: tempfile::TempDir,
    m: Arc<MemoryService>,
    task: TaskId,
    root: AgentId,
    encoder: Arc<LocalEncoder>,
}

impl Scene {
    async fn new() -> Self {
        let temp=tempfile::tempdir().unwrap();
        let store=Arc::new(Store::open(temp.path().join("test.sqlite")).await.unwrap());
        let task=store.queue_task("prepare".into(),temp.path().to_str().unwrap(),true).await.unwrap();
        let root=store.agents(task).await.unwrap()[0].id;
        let m=MemoryService::new(store,temp.path().to_path_buf());
        let encoder=Arc::new(LocalEncoder::default());
        m.embeddings.set_providers(BTreeMap::from([(LOCAL.to_owned(),encoder.clone() as Arc<dyn EmbeddingProvider>)]));
        Self { _temp:temp,m,task,root,encoder }
    }

    async fn pair(&self, text:&str, instruction:&str) -> MemoryRecord {
        self.m.store.role_message(self.task,self.root,vec![],ChatKind::Delivery,text.into(),None).await.unwrap();
        self.correction(instruction).await
    }

    async fn correction(&self, instruction:&str) -> MemoryRecord {
        let source=Uuid::new_v4();
        self.m.store.send_user_message(self.task,source,format!("Project correction: {instruction}"),vec![self.root],false,None).await.unwrap();
        self.m.store.memory_record(&format!("{}{source}",store::CHAT_CORRECTION_PREFIX)).await.unwrap()
    }

    async fn cues(&self, rows:&[MemoryRecord]) -> retrieval::Vectors {
        self.m.source_cue_vectors(&EmbeddingSettings{provider:Some(LOCAL.into()),..Default::default()},rows).await.unwrap()
    }

    fn calls(&self) -> usize { self.encoder.passages.lock().unwrap().len() }

    async fn exec(&self,query:&str) {
        sqlx::query(query).execute(&self.m.store.pool).await.unwrap();
    }
}

#[tokio::test]
async fn two_distinct_sources_are_search_only_and_share_an_inflight_vector() {
    let s=Scene::new().await;
    let a=s.pair("long unrelated paragraph\n\nThe audit failed: token=fictional","Keep the report local.").await;
    let b=s.pair("CSV header was missing.","Validate the columns.").await;
    let records=[a.clone(),b.clone()];
    let (first,next)=tokio::join!(s.cues(&records),s.cues(&records));
    assert_eq!(first,next);
    assert_eq!(first.len(),2);
    assert_eq!(s.calls(),2);
    assert_eq!(s.encoder.batches.lock().unwrap().as_slice(),[2]);
    let sent=s.encoder.passages.lock().unwrap().clone();
    assert!(sent.contains(&"The audit failed: token=fictional".into()));
    assert!(sent.contains(&"CSV header was missing.".into()));
    assert_eq!(s.m.store.memory_record(&a.id).await.unwrap().content,"Keep the report local.");
    assert_eq!(s.m.store.memory_source_ids(&b.id).await.unwrap(),b.source_ids);
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM memory_vectors").fetch_one(&s.m.store.pool).await.unwrap();
    assert_eq!(count,0);
    let remote=EmbeddingSettings{provider:Some("remote".into()),..Default::default()};
    assert!(s.m.source_cue_vectors(&remote,&records).await.unwrap().is_empty());
}

#[tokio::test]
async fn cached_views_cannot_outlive_visibility_or_provenance() {
    let s=Scene::new().await;
    let row=s.pair("observed A","Check the schema.").await;
    let rows=[row];
    assert_eq!(s.cues(&rows).await.len(),1);
    s.exec("UPDATE chat_messages SET body=json_set(body,'$.content','observed B') WHERE kind='delivery'").await;
    assert_eq!(s.cues(&rows).await.len(),1);
    assert_eq!(s.calls(),2);
    s.exec("UPDATE chat_messages SET private=1 WHERE kind='delivery'").await;
    assert!(s.cues(&rows).await.is_empty());
    s.exec("UPDATE chat_messages SET private=0 WHERE kind='delivery'").await;
    s.exec("UPDATE chat_messages SET body=json_set(body,'$.private',json('true')) WHERE kind='message'").await;
    assert!(s.cues(&rows).await.is_empty());
    s.exec("UPDATE chat_messages SET body=json_set(body,'$.private',json('false')) WHERE kind='message'").await;
    s.exec("UPDATE agent_nodes SET role='executor'").await;
    assert!(s.cues(&rows).await.is_empty());
    s.exec("UPDATE agent_nodes SET role='assistant'").await;
    s.exec("UPDATE memory_evidence SET content_hash='forged'").await;
    assert!(s.cues(&rows).await.is_empty());
    assert_eq!(s.calls(),2);
}

#[tokio::test]
async fn old_source_cannot_reattach_to_a_rewritten_claim_or_survive_opt_out() {
    let s=Scene::new().await;
    let a=s.pair("source","Keep the report local.").await;
    let rows=[a.clone()];
    *s.encoder.revoke.lock().unwrap()=Some((s.m.store.clone(),s.task));
    let settings=EmbeddingSettings{provider:Some(LOCAL.into()),..Default::default()};
    let views=s.m.source_views(Some(&settings),&rows,Some(TaskId::new())).await.unwrap();
    assert!(views.vectors.is_empty() && views.delivery_feedback.is_empty());
    assert!(s.cues(&rows).await.is_empty());
    s.m.store.set_memory_task_enabled(s.task,true).await.unwrap();
    assert_eq!(s.cues(&rows).await.len(),1);
    let mut update=a.clone();
    update.content="An unrelated rule.".into();
    let updated=s.m.store.memory_commit(update,a.version,"user","replace").await.unwrap().after;
    assert!(s.cues(&rows).await.is_empty());
    assert!(s.cues(&[updated]).await.is_empty());
    assert_eq!(s.calls(),2);
}

#[tokio::test]
async fn public_adjacency_never_skips_an_intervening_message_or_other_quote() {
    let s=Scene::new().await;
    s.m.store.role_message(s.task,s.root,vec![],ChatKind::Reply,"earlier reply".into(),None).await.unwrap();
    s.m.store.send_user_message(s.task,Uuid::new_v4(),"Different topic.".into(),vec![s.root],false,None).await.unwrap();
    let row=s.correction("Add the appendix.").await;
    assert!(s.cues(&[row]).await.is_empty());
    let other=s.pair("unrelated response","Use the table.").await;
    s.exec("UPDATE chat_messages SET body=json_set(body,'$.quote',json_object('source',json_object('type','goal'))) WHERE kind='message'").await;
    assert!(s.cues(&[other]).await.is_empty());
    assert_eq!(s.calls(),0);
}

#[tokio::test]
async fn ordinary_evidence_indexes_only_verified_utf8_witness_not_command_or_other_records() {
    let s=Scene::new().await;
    let mut r=s.pair("unrelated","Check all columns.").await;
    let evidence=s.m.store.memory_evidence(s.task,"tool_observation",
        r#"{"step":{"command":"fabricated result"},"observation":"甲列名缺失。乙"}"#).await.unwrap();
    r.id=Uuid::new_v4().to_string();
    r.title="Column incident".into();
    r.content="Import failed.".into();
    r.source_ids=vec![evidence.id.clone()];
    r.purpose=None;
    r.version=0;
    let r=s.m.store.memory_commit(r,0,"user","incident").await.unwrap().after;
    let rows=[r.clone()];
    assert!(s.cues(&rows).await.is_empty());
    sqlx::query("INSERT INTO memory_claim_witnesses VALUES(?,?,1,5)")
        .bind(&r.id).bind(&evidence.id).execute(&s.m.store.pool).await.unwrap();
    assert_eq!(s.cues(&rows).await.len(),1);
    assert_eq!(s.encoder.passages.lock().unwrap().as_slice(),["列名缺失"]);
    s.exec("UPDATE memory_claim_witnesses SET end_char=900").await;
    assert!(s.cues(&rows).await.is_empty());
    s.exec("UPDATE memory_claim_witnesses SET end_char=5").await;
    sqlx::query("INSERT INTO memory_blocked_sources VALUES(?)")
        .bind(hash(&format!("{}:{}",r.scope,evidence.content_hash))).execute(&s.m.store.pool).await.unwrap();
    assert!(s.cues(&rows).await.is_empty());
    assert_eq!(s.calls(),1);
}

#[tokio::test]
async fn missing_membership_disabled_and_other_scopes_are_not_source_cues() {
    let s=Scene::new().await;
    let a=s.pair("tested","Keep it.").await;
    let mut row=a.clone();
    row.scope="global".into();
    assert!(s.cues(&[row]).await.is_empty());
    let mut row=a.clone();
    row.valid_until=Some("2020-01-01T00:00:00Z".into());
    assert!(s.cues(&[row]).await.is_empty());
    s.exec("UPDATE tasks SET workspace='/another/project'").await;
    assert!(s.cues(std::slice::from_ref(&a)).await.is_empty());
    sqlx::query("UPDATE tasks SET workspace=?").bind(&a.scope).execute(&s.m.store.pool).await.unwrap();
    s.exec("DELETE FROM memory_sources").await;
    assert!(s.cues(&[a]).await.is_empty());
    assert_eq!(s.calls(),0);
}

#[tokio::test]
async fn an_unflagged_assistant_reply_to_a_private_dm_is_not_public_evidence() {
    let s=Scene::new().await;
    for private in [true,false] {
        let origin=Uuid::new_v4();
        s.m.store.submit_user_message(crate::chat::UserMessage{
            task:s.task,id:origin,content:"Check this.".into(),recipients:vec![s.root],
            broadcast:false,confirmation:None,private,quote:None,images:vec![],
            files: Vec::new(),
        }).await.unwrap();
        let reply=s.m.store.role_message(s.task,s.root,vec![],ChatKind::Reply,
            if private {"DM detail".into()} else {"Public explanation".into()},Some(origin)).await.unwrap();
        assert!(!reply.private);
        let row=s.correction("Use column labels.").await;
        assert_eq!(s.cues(&[row]).await.is_empty(),private);
    }
    assert_eq!(s.encoder.passages.lock().unwrap().as_slice(),["Public explanation"]);
}

#[tokio::test]
async fn flat_multi_window_batches_never_mix_evidence_across_records() {
    let s=Scene::new().await;
    let a=s.pair("multi-window","Check twice.").await;
    let b=s.pair("single-window","Use the filename.").await;
    let vectors=s.cues(&[a.clone(),b.clone()]).await;
    assert_eq!(s.encoder.batches.lock().unwrap().as_slice(),[2,1,1]);
    assert_eq!(vectors[&a.id],normalize(vec![1.,1.]).unwrap());
    assert_eq!(vectors[&b.id],vec![0.6,0.8]);
    assert_eq!(s.cues(&[a,b]).await,vectors);
    assert_eq!(s.encoder.batches.lock().unwrap().as_slice(),[2,1,1]);
}

#[tokio::test]
async fn alternating_eligible_sets_do_not_reencode_or_disclose_each_others_sources() {
    let s=Scene::new().await;
    let a=s.pair("Public event A","Use A when relevant.").await;
    let b=s.pair("Public event B","Use B when relevant.").await;
    let broad=[a.clone(),b.clone()];
    let narrow=[a.clone()];
    let both=s.cues(&broad).await;
    assert_eq!(both.len(),2);
    let one=s.cues(&narrow).await;
    assert_eq!(one.len(),1);
    assert!(!one.contains_key(&b.id));
    assert_eq!(s.cues(&broad).await,both);
    assert_eq!(s.calls(),2,"working-set alternation repeated an unchanged passage");
    s.m.store.tuning.send_modify(|t|t.query_cache_entries=0);
    assert_eq!(s.cues(&narrow).await,one);
    assert_eq!(s.m.source_cache.lock().await.len(),1);
}

#[path = "situation_proof.rs"]
mod situation_proof;

#[tokio::test]
async fn an_open_decision_page_revokes_its_old_public_antecedent_without_an_epoch_change() {
    use crate::llm::capacity::Room;
    let s=Scene::new().await;
    let row=s.pair("The receipt had not yet been checked.", "Verify the actual sample before reporting.").await;
    s.m.store.set_task_status(s.task,polaris_core::TaskStatus::Succeeded).await.unwrap();
    let project=s._temp.path().to_str().unwrap();
    let task=s.m.store.queue_task("verify sample".into(),project,true).await.unwrap();
    let agent=s.m.store.agents(task).await.unwrap()[0].id;
    let refs=[&row];
    let initial=SourceViews::recheck_disclosures(&s.m.store,task,agent,&refs).await.unwrap();
    assert_eq!(initial.len(),1);
    let current=crate::memory::decision::Current {agent};
    let page=current.prepare(&refs,&initial,Room::default()).unwrap();
    assert!(page.message.content.contains("The receipt had not yet been checked."));
    let mut cursor=crate::memory::decision::History::default();
    cursor.append(&mut crate::memory::tests::request(),Some(page));
    assert!(cursor.antecedents_authorized(&s.m.store,task,agent).await.unwrap());
    let epoch=s.m.recall_epoch(project).await.unwrap();
    s.exec("UPDATE chat_messages SET private=1 WHERE kind='delivery'").await;
    assert_eq!(s.m.recall_epoch(project).await.unwrap(),epoch);
    assert!(!cursor.antecedents_authorized(&s.m.store,task,agent).await.unwrap());
}
