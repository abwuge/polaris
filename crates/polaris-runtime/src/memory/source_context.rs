//! Additional local passage embeddings for candidate discovery only. A previous
//! assistant response is neither user testimony nor evidence about today's
//! state. Only a verified public antecedent can accompany a decision candidate.

use super::{embedding::normalize, hash, reflection::witnessed_text, retrieval, scope, store, valid, MemoryService};
use crate::store::Result;
use chrono::Utc;
use polaris_core::{EmbeddingSettings, MemoryEvidence, MemoryRecord};
use sqlx::Row;
use std::{collections::{BTreeMap, HashMap, HashSet}, sync::Arc};
use tokio::sync::{Mutex, OnceCell};

pub(super) const LOCAL: &str = "local-memory-embeddings";

// Existing evidence is either exact per-claim witness spans, or a user chat
// message. For the latter use only the immediately preceding public root
// response in that conversation, never a scan backwards past an intervening
// message, private exchange or unrelated tool step. A different quote wins
// over adjacency: without an exact link there is no implicit source view.
// Bind to the current revision. Sources accumulate across revisions, so
// don't reattach old context to a rewritten claim with different content.
const LINKS: &str = r#"
WITH linked AS (
  SELECT i.key AS idx, r.id AS memory_id, e.id AS src, e.kind, e.task_id, e.content_hash, e.body, t.workspace
  FROM json_each(?) AS i
  JOIN memory_records r ON r.id=json_extract(i.value,'$[0]')
    AND r.version=json_extract(i.value,'$[1]') AND r.scope=json_extract(i.value,'$[2]')
    AND r.status IN ('active','tentative','conflict') AND r.scope<>'global'
  JOIN memory_revisions first ON first.memory_id=r.id AND first.version=1
    AND json_extract(first.body,'$.record.content')=json_extract(r.body,'$.content')
  JOIN memory_sources s ON s.memory_id=r.id
  JOIN memory_evidence e ON e.id=s.source_id AND json_valid(e.body)
  JOIN tasks t ON t.id=e.task_id AND t.memory_enabled=1
  WHERE NOT EXISTS(SELECT 1 FROM task_archives a WHERE a.task_id=t.id AND a.temporary=1)
    AND NOT EXISTS(SELECT 1 FROM memory_sources other JOIN memory_evidence old ON old.id=other.source_id
      LEFT JOIN tasks origin ON origin.id=old.task_id WHERE other.memory_id=r.id AND
        (old.kind='assistant_private_chat_correction' OR origin.memory_enabled IS NOT 1))
    AND s.source_id IN (SELECT value FROM json_each(i.value,'$[3]'))
    AND (e.kind='project_chat_correction' OR (e.kind IN ('user_statement','tool_observation','acceptance_result')
      AND EXISTS(SELECT 1 FROM memory_claim_witnesses w WHERE w.memory_id=r.id AND w.source_id=e.id)))
)
SELECT l.*, p.id AS witness, p.kind AS response_kind, json_extract(u.body,'$.content') AS original,
  json_extract(p.body,'$.content') AS response,
  CASE WHEN p.reply_to IS NULL
    AND NOT EXISTS(SELECT 1 FROM chat_recipients actual WHERE actual.message_id=p.id)
    AND coalesce(json_type(p.body,'$.tool'),'null')='null'
    AND coalesce(json_type(p.body,'$.quote'),'null')='null'
    THEN p.seq END AS witness_seq, NULL AS start_char, NULL AS end_char
FROM linked l JOIN chat_messages u ON l.kind='project_chat_correction' AND u.id=l.src AND u.task_id=l.task_id
JOIN chat_messages p ON p.seq=(SELECT m.seq FROM chat_messages m
  WHERE m.task_id=u.task_id AND m.seq<u.seq ORDER BY m.seq DESC LIMIT 1)
JOIN agent_nodes a ON a.id=p.sender_role AND a.task_id=p.task_id AND a.role='assistant' AND a.parent_id IS NULL
JOIN chat_recipients c ON c.message_id=u.id AND c.role=a.id
WHERE u.sender_type='user' AND u.kind='message' AND u.private=0
  AND p.sender_type='role' AND p.kind IN ('reply','delivery') AND p.private=0 AND p.recipient_count=0
  AND json_valid(u.body) AND json_valid(p.body) AND json_valid(a.body)
  AND json_extract(u.body,'$.sender.type')='user' AND json_extract(u.body,'$.kind')='message'
  AND json_extract(u.body,'$.id')=u.id AND json_extract(u.body,'$.task_id')=l.task_id
  AND json_extract(u.body,'$.private')=0 AND a.id IN (SELECT value FROM json_each(u.body,'$.recipients'))
  AND (u.reply_to IS NULL OR u.reply_to=p.id)
  AND (json_extract(u.body,'$.reply_to') IS NULL OR json_extract(u.body,'$.reply_to')=p.id)
  AND (json_extract(u.body,'$.quote') IS NULL OR json_extract(u.body,'$.quote.source.message_id')=p.id)
  AND json_extract(p.body,'$.private')=0 AND json_array_length(p.body,'$.recipients')=0
  -- A reply row is not itself marked private when it answers a private DM.
  -- Require proof that the parent was public, or a public unlinked result.
  AND json_extract(p.body,'$.reply_to') IS p.reply_to
  AND ((p.reply_to IS NULL AND (p.kind='delivery' OR (a.status='succeeded'
          AND json_extract(a.body,'$.result')=json_extract(p.body,'$.content'))))
    OR EXISTS(SELECT 1 FROM chat_messages origin JOIN chat_recipients recipient
      ON recipient.message_id=origin.id AND recipient.role=a.id
      WHERE origin.id=p.reply_to AND origin.task_id=p.task_id AND origin.seq<p.seq
        AND origin.kind='message' AND origin.sender_type='user' AND origin.private=0
        AND json_valid(origin.body) AND json_extract(origin.body,'$.private')=0
        AND json_extract(origin.body,'$.sender.type')='user' AND json_extract(origin.body,'$.id')=origin.id
        AND json_extract(origin.body,'$.task_id')=p.task_id))
  AND json_extract(p.body,'$.id')=p.id AND json_extract(p.body,'$.task_id')=l.task_id
  AND json_extract(p.body,'$.kind')=p.kind AND json_extract(p.body,'$.sender.type')='role'
  AND json_extract(p.body,'$.sender.role')=a.id AND json_extract(a.body,'$.id')=a.id
  AND json_extract(a.body,'$.task_id')=l.task_id AND json_extract(a.body,'$.role')='assistant'
  AND json_type(a.body,'$.parent_id')='null'
UNION ALL
SELECT l.*, NULL, NULL, NULL, NULL, NULL, w.start_char, w.end_char
FROM linked l JOIN memory_claim_witnesses w ON w.source_id=l.src
  AND w.memory_id=l.memory_id
WHERE l.kind IN ('user_statement','tool_observation','acceptance_result')
ORDER BY idx,src,start_char,end_char
"#;

// Memory IDs map to temporary *vectors* only. Cache entries are never used as
// eligibility or provenance, and never affect the ordinary/explicit index.
type Slot = Arc<OnceCell<Vec<f32>>>;
pub(super) type Cache = Arc<Mutex<HashMap<String, (String, Slot)>>>;

#[derive(Clone, PartialEq, Eq)]
struct Antecedent {
    delivery: bool,
    owner: polaris_core::TaskId,
    id: String,
    seq: i64,
    digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Situation {
    #[serde(skip)]
    source_id: String,
    role: &'static str,
    excerpt: String,
}

#[derive(Default)]
pub(super) struct SourceViews {
    pub vectors: retrieval::Vectors,
    pub delivery_feedback: HashSet<String>,
    antecedents: HashMap<String, Antecedent>,
}

impl Situation {
    pub(super) fn disclosure_fingerprint(&self) -> String {
        hash(&format!("{}:{}",self.source_id,serde_json::to_string(self).unwrap()))
    }
}

struct Cue {
    revision: String,
    text: String,
    antecedent: Option<Antecedent>,
}

fn tail(text: &str) -> &str {
    text.trim().rsplit("\n\n").next().unwrap_or_default().trim()
}

impl crate::Store {
    async fn source_cues<'a>(&self, records: impl IntoIterator<Item=&'a MemoryRecord>) -> Result<HashMap<String, Cue>> {
        let records = records.into_iter().collect::<Vec<_>>();
        let now = Utc::now();
        let ids = records.iter().enumerate()
            .filter(|(_, r)| r.scope != "global" && !r.source_ids.is_empty() && valid(r, now).is_none())
            .map(|(i, r)| (i, (&r.id, r.version, &r.scope, &r.source_ids)))
            .collect::<BTreeMap<_, _>>();
        if ids.is_empty() { return Ok(HashMap::new()); }
        let ids = serde_json::to_string(&ids)?;
        let rows = sqlx::query(LINKS).bind(&ids).fetch_all(&self.pool).await?;
        if rows.is_empty() { return Ok(HashMap::new()); }
        let clean = |s: &str| s.to_owned();
        let mut pieces = BTreeMap::<usize,Vec<(String, String)>>::new();
        let mut keys = Vec::new();
        let mut antecedents = HashMap::new();
        for row in rows {
            let Ok(i) = row.try_get::<&str,_>("idx")?.parse::<usize>() else { continue };
            let Some(r) = records.get(i) else { continue };
            if scope(row.get("workspace")) != r.scope { continue; }
            let raw: &str = row.get("body");
            let Ok(e) = serde_json::from_str::<MemoryEvidence>(raw) else { continue };
            if e.id != row.get::<&str,_>("src") || e.task_id.to_string()!=row.get::<&str,_>("task_id")
                || e.kind != row.get::<&str,_>("kind") || e.content_hash != row.get::<&str,_>("content_hash")
                || e.truncated { continue; }
            let (witness, text) = if let Some(id) = row.try_get::<Option<&str>,_>("witness")? {
                let Some(user) = row.try_get::<Option<&str>,_>("original")? else { continue };
                let Some(response) = row.try_get::<Option<&str>,_>("response")? else { continue };
                let meta: serde_json::Value = serde_json::from_str(raw)?;
                if r.id.strip_prefix(store::CHAT_CORRECTION_PREFIX) != Some(e.id.as_str())
                    || meta["project"].as_str()!=Some(r.scope.as_str()) || e.content != clean(user)
                    || e.content_hash != hash(&format!("{}:{}",e.id,e.content)) { continue; }
                let response = clean(response);
                let digest = hash(&response);
                if let Some(seq)=row.get::<Option<i64>,_>("witness_seq") {
                    antecedents.insert(i, Antecedent { delivery:row.get::<&str,_>("response_kind")=="delivery", owner:e.task_id, id:id.into(), seq, digest:digest.clone() });
                }
                (format!("{id}:{digest}"), tail(&response).to_owned())
            } else {
                if e.content_hash != hash(&e.content)
                    || e.id != hash(&format!("{}:{}:{}",e.task_id,e.kind,e.content_hash)) { continue; }
                let Some(text) = witnessed_text(&e) else { continue };
                let (s,t): (i64,i64) = (row.get("start_char"),row.get("end_char"));
                if s < 0 || t <= s || t as usize > text.chars().count() { continue; }
                let passage = retrieval::passage(&text,s as usize,t as usize);
                (format!("{s}:{t}"), clean(&passage))
            };
            if text.trim().is_empty() { continue; }
            let blocked = hash(&format!("{}:{}",r.scope,e.content_hash));
            keys.push(blocked.clone());
            pieces.entry(i).or_default().push((format!("{blocked}:{}:{witness}",e.id),text));
        }
        let blocked: HashSet<String> = sqlx::query_scalar(
            "SELECT content_hash FROM memory_blocked_sources WHERE content_hash IN (SELECT value FROM json_each(?))"
        ).bind(serde_json::to_string(&keys)?).fetch_all(&self.pool).await?.into_iter().collect();
        let mut cues = HashMap::new();
        for (i, spans) in pieces {
            if spans.iter().any(|(k,_)| k.split_once(':').is_some_and(|(key,_)|blocked.contains(key))) { continue; }
            let r=&records[i];
            let revision = hash(&serde_json::to_string(&("source-cue-v1",&r.id,r.version,&r.scope,&spans))?);
            let text = spans.into_iter().map(|(_,s)|s).collect::<Vec<_>>().join("\n\n");
            cues.insert(r.id.clone(), Cue { revision, text, antecedent:antecedents.remove(&i) });
        }
        Ok(cues)
    }
}

impl MemoryService {
    /// Caller passes only records eligible for the current task and role.
    /// Never export additional source text to a remote embedding service.
    pub(super) async fn source_views(
        &self, settings: Option<&EmbeddingSettings>, records: &[MemoryRecord],
        delivery_task: Option<polaris_core::TaskId>,
    ) -> Result<SourceViews> {
        let local = settings.filter(|s| s.provider.as_deref() == Some(LOCAL) && self.embeddings.available(s));
        if local.is_none() && delivery_task.is_none() {
            return Ok(SourceViews::default());
        }
        // A public correction immediately following a root delivery is
        // feedback on that stage. Use the verified relationship for discovery
        // even offline. Without a local encoder no prior answer is disclosed.
        let cues = self.store.source_cues(records.iter().filter(|r|
            local.is_some() || r.id.starts_with(store::CHAT_CORRECTION_PREFIX)
        )).await?;
        let mut views = SourceViews::default();
        if let Some(task) = delivery_task {
            views.delivery_feedback = cues.iter().filter_map(|(id, cue)| {
                let link = cue.antecedent.as_ref()?;
                (link.delivery && link.owner != task).then(|| id.clone())
            }).collect();
        }
        let Some(settings) = local else { return Ok(views) };
        let space = self.embeddings.key(settings);
        let mut slots = {
            let mut cache = self.source_cache.lock().await;
            // Drop revoked links, but a narrower eligible set (another task
            // or role) must not repeatedly evict the other role's hot index.
            for r in records {
                if !cues.contains_key(&r.id) { cache.remove(&r.id); }
            }
            let slots = cues.iter().map(|(id,c)| {
                let key = format!("{space}:{}",c.revision);
                let entry = cache.entry(id.clone()).or_default();
                if entry.0 != key { *entry = (key,Slot::default()); }
                (id,entry.1.clone())
            }).collect::<Vec<_>>();
            // The cache policy bounds idle slots, never the number of
            // candidates. A cache hit still needs fresh source validation.
            let idle = self.store.tuning().query_cache_entries as usize;
            if cache.len() > cues.len().saturating_add(idle) {
                cache.retain(|id,_|cues.contains_key(id));
            }
            slots
        };
        // Identical concurrent requests rendezvous at the same first cold
        // slot. Never hold the shared index lock over an encoder call.
        slots.sort_by_key(|(id,_)|*id);
        let mut cold = false;
        for (i,(_,slot)) in slots.iter().enumerate() {
            if slot.get().is_some() { continue; }
            cold = true;
            let result = slot.get_or_try_init(||async {
                let pending = slots[i..].iter().filter(|(_,s)|s.get().is_none()).collect::<Vec<_>>();
                let text = pending.iter().map(|(id,_)|cues[*id].text.as_str()).collect::<Vec<_>>();
                let mut vectors = self.encode_source_views(settings,&space,&text).await?.into_iter();
                let first = vectors.next().ok_or(())?;
                for ((_,s),v) in pending.into_iter().skip(1).zip(vectors) {
                    let _=s.set(v);
                }
                Ok::<_,()>(first)
            }).await;
            if result.is_err() { break; }
        }
        let mut out: retrieval::Vectors = slots.into_iter().filter_map(|(id,slot)|
            slot.get().map(|v|(id.clone(),v.clone()))).collect();
        if cold {
            // A source can lose visibility while its local encoder is running.
            let live = self.store.source_cues(records).await?;
            out.retain(|id,_| live.get(id).is_some_and(|c| c.revision == cues[id].revision));
            views.delivery_feedback.retain(|id| live.get(id)
                .is_some_and(|c| c.antecedent == cues[id].antecedent));
        }
        if space != self.embeddings.key(settings) { out.clear(); }
        let antecedents = cues.into_iter()
            .filter_map(|(id,c)|out.contains_key(&id).then_some((id,c.antecedent?)))
            .collect();
        views.vectors = out;
        views.antecedents = antecedents;
        Ok(views)
    }

    #[cfg(test)]
    pub(super) async fn source_cue_vectors(
        &self, settings: &EmbeddingSettings, records: &[MemoryRecord],
    ) -> Result<retrieval::Vectors> {
        Ok(self.source_views(Some(settings),records,None).await?.vectors)
    }

    async fn encode_source_views(
        &self, settings:&EmbeddingSettings, space:&str, texts:&[&str],
    ) -> std::result::Result<Vec<Vec<f32>>,()> {
        let mut work=vec![texts];
        let mut out=Vec::with_capacity(texts.len());
        while let Some(group)=work.pop() {
            let input=group.iter().map(|s|s.to_string()).collect();
            let (chunks,tokens)=self.embeddings.embed_billed(settings,input,false).await.map_err(|_|())?;
            if tokens!=0 || self.embeddings.key(settings)!=space { return Err(()); }
            if chunks.len()==group.len() {
                out.extend(chunks);
            } else if group.len()==1 {
                let mut chunks=chunks.into_iter();
                let mut v=chunks.next().ok_or(())?;
                for chunk in chunks {
                    for (p,q) in v.iter_mut().zip(chunk) { *p+=q; }
                }
                out.push(normalize(v).map_err(|_|())?);
            } else {
                // The local encoder returns flat chunks without boundaries.
                // Retry separately instead of guessing which record is long.
                work.extend(group.rchunks(1));
            }
        }
        Ok(out)
    }
}

impl SourceViews {
    #[cfg(test)]
    pub(super) async fn recheck_disclosures(
        store: &crate::Store, task: polaris_core::TaskId, agent: polaris_core::AgentId, records: &[&MemoryRecord],
    ) -> Result<HashMap<String,Situation>> {
        let antecedents=store.source_cues(records.iter().copied()).await?.into_iter()
            .filter_map(|(id,c)|c.antecedent.map(|link|(id,link))).collect();
        Self {antecedents,..Default::default()}.public_situations(store,task,agent,records).await
    }

    pub(super) async fn public_situations(
        &self, store: &crate::Store, task: polaris_core::TaskId, agent: polaris_core::AgentId,
        candidates: &[&MemoryRecord],
    ) -> Result<HashMap<String, Situation>> {
        use crate::conversations::{ConversationAccess,ConversationAction,ConversationCursor,ConversationView};
        let access = ConversationAccess {store,current:task,agent,dispatch:None};
        // The old delivery may remain public while the correction connecting
        // it to this record loses consent. Revalidate only the proposed links;
        // no additional embeddings or arbitrary transcript reads are needed.
        let linked = candidates.iter().copied().filter(|r| self.antecedents.contains_key(&r.id));
        let live = store.source_cues(linked).await?;
        let mut out = HashMap::new();
        for record in candidates {
            let Some(link)=self.antecedents.get(&record.id) else { continue; };
            if live.get(&record.id).and_then(|cue|cue.antecedent.as_ref()) != Some(link) { continue; }
            if link.owner == task { continue; }
            // Use the same cross-task disclosure check as an exact original
            // observation, not the looser local-only embedding rule. In
            // particular a linked/directed reply never enters this packet.
            let action=ConversationAction::Read {task_id:link.owner,
                cursor:ConversationCursor {seq:link.seq,..Default::default()},
                view:ConversationView::Observation,include_activity:false };
            let view=access.execute_with_room(&action,usize::MAX).await?;
            let Some(row)=view["messages"].as_array().and_then(|rows|match rows.as_slice() {
                [row] if row["id"]==link.id => Some(row), _=>None,
            }) else { continue; };
            let Some(exact)=row["content"].as_str() else { continue; };
            let exact=store.redact(exact).await;
            if hash(&exact)!=link.digest || tail(&exact).is_empty() { continue; }
            out.insert(record.id.clone(),Situation{
                source_id:link.id.clone(),role:"historical_assistant",excerpt:tail(&exact).to_owned(),
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path="source_context_tests.rs"]
mod tests;
