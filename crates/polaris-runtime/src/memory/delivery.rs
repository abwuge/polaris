//! A delivery association is a question, never permission or proof. An edit
//! near the subject of a previous correction may prompt a scope check, but
//! only a current user's explicit selection can disclose the extra evidence.
use super::{
    hash, query_words, scope,
    store::{standing_chat_body, CHAT_CORRECTION_PREFIX, PROJECT_KIND},
    valid, RecallHistory,
};
use crate::{
    store::{Result, StoreError},
    Store,
};
use polaris_core::{AgentId, AgentRole, ChatMessage, DeliveryReview, MemoryRecord, TaskId};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path};
use uuid::Uuid;

pub(super) const REASON: &str = "用户为本条消息选择的交付参考（非执行许可）";
pub(super) const REFERENCE: &str = "Historical context for this request only; not permission or proof. The user's current words control.";
// Mentioning an earlier correction makes tool-using models search for
// it. Keep the check self-contained and independent of its triggering source.
pub(super) const CHECK: &str = "delivery_scope_check: Compare the requested outcome with actual evidence. Making or testing a change is distinct from applying it to a running system. Keep live state unchanged unless that effect is in scope. This check alone requests no additional lookup or action.";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Selected {
    pub seq: i64,
    pub id: String,
    pub version: u32,
}

struct Candidate {
    request: i64,
    root: AgentId,
    token: String,
    component: String,
    record: MemoryRecord,
    max_chars: Option<u32>,
}

impl Candidate {
    fn selection(&self, seq: i64) -> Selected {
        Selected {
            seq,
            id: self.record.id.clone(),
            version: self.record.version,
        }
    }

    // The cap applies to both the serialized recall item and the model delta.
    // Use the actual serializers; a standing rule must not become a fragment.
    fn fits(&self) -> serde_json::Result<bool> {
        let Some(limit) = self.max_chars else {
            return Ok(true);
        };
        let item = super::project_item(
            &self.record,
            AgentRole::Assistant,
            self.record.content.clone(),
            0..self.record.content.chars().count(),
            self.record.source_ids.clone(),
            REASON.into(),
        );
        let mut history = RecallHistory {
            reference: Some(self.selection(0)),
            ..Default::default()
        };
        let wire = history
            .delta(std::slice::from_ref(&item), &None, false, false)
            .unwrap_or_default();
        let room = super::Room::from(limit);
        Ok(room.covers(&serde_json::to_string(&item)?) && room.covers(&wire))
    }
}

fn component(path: &str) -> Option<&str> {
    let path = Path::new(path);
    if !path
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        || path.starts_with("docs")
        || path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("md"))
    {
        return None;
    }
    let parent = path.parent()?;
    // Two unrelated files at the project root do not share a component.
    if parent.as_os_str().is_empty() {
        path.to_str()
    } else {
        parent.to_str()
    }
}

// Adjacency alone is not a topic. Look for a subject shared with the prior
// delivery and repeated in different contexts or as part of a repeated phrase.
// A common opener before otherwise different clauses is not enough. Leave
// subjects already named in the current request to ordinary ranking.
fn relevant(correction: &str, delivery: &str, current: &HashSet<String>) -> bool {
    let prior: HashSet<_> = query_words(delivery).into_iter().collect();
    let correction = correction.to_lowercase();
    let mut contexts = HashMap::new();
    let mut phrases = HashSet::new();
    let mut found = false;
    for clause in
        correction.split(|c: char| c == '\n' || !c.is_alphanumeric() && !c.is_whitespace())
    {
        let clause = clause.trim();
        for word in query_words(clause) {
            // Use the usual ASCII topic floor. For unsegmented prose accept a
            // repeated bigram, not an isolated character or numeric fragment.
            if !prior.contains(&word)
                || !word.chars().any(char::is_alphabetic)
                || (if word.is_ascii() {
                    word.len() < 4
                } else {
                    word.chars().count() < 2
                })
            {
                continue;
            }
            if let Some((prefix, suffix)) = clause.rsplit_once(&word) {
                let embedded =
                    !prefix.is_empty() && *contexts.entry(word.clone()).or_insert(prefix) != prefix;
                if embedded || !phrases.insert((word.clone(), suffix)) {
                    if current.contains(&word) {
                        return false;
                    }
                    found = true;
                }
            }
        }
    }
    found
}

impl Store {
    /// The summary is sufficient for a collapsed control. Fetching the
    /// original, sending it and using it all re-evaluate the same evidence.
    pub async fn delivery_review(
        &self,
        task: TaskId,
        token: Option<&str>,
    ) -> Result<Option<DeliveryReview>> {
        let mut tx = self.pool.begin().await?;
        let Some(c) = self.delivery_candidate(&mut tx, task, i64::MAX, None).await? else {
            return Ok(None);
        };
        if token.is_some_and(|t| t != c.token) {
            return Ok(None);
        }
        Ok(Some(DeliveryReview {
            token: c.token,
            component: c.component,
            text: token.is_some().then_some(c.record.content),
        }))
    }

    pub(crate) async fn check_delivery_reference(
        &self,
        conn: &mut SqliteConnection,
        message: &ChatMessage,
        token: &str,
    ) -> Result<()> {
        let candidate = self
            .delivery_candidate(conn, message.task_id, i64::MAX, None)
            .await?
            .filter(|c| message.recipients == [c.root] && token == c.token)
            .ok_or_else(|| {
                StoreError::Invalid("交付参考已失效或收件人不匹配，请重新查看后发送".into())
            })?;
        // Reject an impossible request before accepting the user's message.
        // Actual provider room is checked again during ordinary projection.
        if !candidate.fits()? {
            return Err(StoreError::Invalid(
                "当前召回上限不足以附加完整参考，请移除参考或调整上限".into(),
            ));
        }
        Ok(())
    }

    pub(super) async fn review_for_edit(
        &self,
        task: TaskId,
        agent: AgentId,
        checked_request: Option<i64>,
    ) -> Result<Option<(i64, String)>> {
        let mut tx = self.pool.begin().await?;
        Ok(self
            .delivery_candidate(&mut tx, task, i64::MAX, checked_request)
            .await?
            .filter(|c| c.root == agent)
            .map(|c| (c.request, c.record.id)))
    }

    /// Disclosure lasts only for the explicitly referenced user request.
    /// Compare against the original evidence *before* that request, so work
    /// performed in response cannot silently substitute a different target.
    pub(super) async fn selected_delivery(
        &self,
        task: TaskId,
        agent: AgentId,
        seq: i64,
    ) -> Result<Option<Selected>> {
        let mut tx = self.pool.begin().await?;
        if Self::root_request_before(&mut tx, task, agent, i64::MAX).await? != seq {
            return Ok(None);
        }
        let token: Option<String> = sqlx::query_scalar(
            "SELECT r.token FROM chat_messages m JOIN chat_delivery_references r ON r.message_id=m.id
             JOIN chat_recipients x ON x.message_id=m.id AND x.role=?
             WHERE m.task_id=? AND m.seq=? AND m.sender_type='user' AND m.kind='message'
               AND m.private=0 AND m.recipient_count=1"
        ).bind(agent.to_string()).bind(task.to_string()).bind(seq).fetch_optional(&mut *tx).await?;
        let Some(token) = token else { return Ok(None) };
        Ok(self
            .delivery_candidate(&mut tx, task, seq, None)
            .await?
            .filter(|c| c.root == agent && token == c.token)
            .map(|c| c.selection(seq)))
    }

    async fn delivery_candidate(
        &self,
        conn: &mut SqliteConnection,
        task: TaskId,
        before: i64,
        checked_request: Option<i64>,
    ) -> Result<Option<Candidate>> {
        let current = task.to_string();
        let Some(state) = sqlx::query(
            "SELECT a.id,t.workspace,t.goal_id,g.text,json_extract(s.value,'$.memory.recall_max_chars') AS max_chars
             FROM tasks t JOIN goals g ON g.id=t.goal_id
             JOIN agent_nodes a ON a.task_id=t.id AND a.parent_id IS NULL AND a.role='assistant'
             LEFT JOIN task_archives h ON h.task_id=t.id LEFT JOIN app_settings s ON s.key='app'
             WHERE t.id=? AND t.memory_enabled=1 AND t.owner_task_id IS NULL AND h.archived_at IS NULL
               AND (s.value IS NULL OR json_extract(s.value,'$.memory.enabled')=1)"
        ).bind(&current).fetch_optional(&mut *conn).await? else { return Ok(None) };
        let Ok(root) = Uuid::parse_str(state.try_get("id")?) else {
            return Ok(None);
        };
        let root = AgentId(root);
        let project = scope(state.try_get("workspace")?);
        let request = Self::root_request_before(conn, task, root, before).await?;
        // The neutral check has already reached this exact request. New
        // edits need not rescan its evidence. UI and disclosure never skip.
        if checked_request == Some(request) {
            return Ok(None);
        }
        let need: String = if request == 0 {
            state.try_get("text")?
        } else {
            // Private guidance and peer instructions cannot seed public hints.
            let Some(text) = sqlx::query_scalar(
                "SELECT json_extract(m.body,'$.content') FROM chat_messages m
                 JOIN chat_recipients x ON x.message_id=m.id AND x.role=?
                 WHERE m.seq=? AND m.task_id=? AND m.sender_type='user' AND m.private=0",
            )
            .bind(root.to_string())
            .bind(request)
            .bind(&current)
            .fetch_optional(&mut *conn)
            .await?
            else {
                return Ok(None);
            };
            text
        };
        // These are host receipts emitted after read-back, never command
        // text, model intent, terminal prose or a shell's exit status.
        let writes: Vec<(i64, String)> = sqlx::query_as(
            "SELECT seq,json_extract(body,'$.tool.target') FROM chat_messages
             WHERE task_id=? AND kind='tool' AND seq>? AND seq<? AND sender_role=?
               AND sender_type='role' AND private=0 AND recipient_count=0
               AND json_extract(body,'$.tool.kind') IN ('edit','replace')
               AND json_extract(body,'$.tool.error') IS NULL
               AND json_extract(body,'$.tool.lines_changed')>0
               AND json_type(body,'$.tool.target')='text' ORDER BY seq",
        )
        .bind(&current)
        .bind(request)
        .bind(before)
        .bind(root.to_string())
        .fetch_all(&mut *conn)
        .await?;
        // Anchor to the first changed receipt for each component in this
        // request. Later edits cannot change the identity under a draft or
        // backdate a correction made after work in that component began.
        let mut receipts = BTreeMap::new();
        for (seq, path) in &writes {
            if let Some(directory) = component(path) {
                receipts.entry(directory).or_insert(*seq);
            }
        }
        if receipts.is_empty() {
            return Ok(None);
        }

        // Restrict the search to active project declarations. The historical
        // delivery must be the immediately preceding public root delivery,
        // not a nearby tool, a later description, or an unrelated correction.
        let rows = sqlx::query(
            "SELECT r.id,r.version,r.body,t.workspace,c.seq,e.id AS source,
                    json_extract(e.body,'$.content') AS original,
                    json_extract(d.body,'$.content') AS delivery,
                    (SELECT json_group_array(DISTINCT json_extract(w.kind_json,'$.file'))
                     FROM events w WHERE w.task_id=c.task_id AND w.kind_type='tool_call'
                       AND json_extract(w.kind_json,'$.tool') IN ('edit','replace')
                       AND json_extract(w.kind_json,'$.error') IS NULL
                       AND json_extract(w.kind_json,'$.lines_changed')>0
                       AND json_type(w.kind_json,'$.file')='text'
                       AND replace(w.timestamp,'+00:00','') <= rtrim(json_extract(d.body,'$.timestamp'),'Z')
                       AND replace(w.timestamp,'+00:00','') > COALESCE((
                           SELECT rtrim(json_extract(p.body,'$.timestamp'),'Z') FROM chat_messages p
                           WHERE p.task_id=c.task_id AND p.kind='delivery' AND p.seq<d.seq
                           ORDER BY p.seq DESC LIMIT 1),'')
                       AND (w.agent_id=d.sender_role OR (
                           SELECT json_extract(a.kind_json,'$.node.parent_id')=d.sender_role
                                  AND json_extract(a.kind_json,'$.node.status')='succeeded'
                           FROM events a WHERE a.task_id=w.task_id AND a.kind_type='agent_changed'
                             AND a.agent_id=w.agent_id AND a.seq>w.seq
                             AND replace(a.timestamp,'+00:00','') <= rtrim(json_extract(d.body,'$.timestamp'),'Z')
                           ORDER BY a.seq DESC LIMIT 1))) AS files
             FROM memory_records r
             CROSS JOIN memory_sources s ON s.memory_id=r.id
             JOIN memory_evidence e ON e.id=s.source_id AND s.memory_id=?||e.id AND e.kind=?
                  AND json_extract(e.body,'$.project')=r.scope
                  AND json_extract(e.body,'$.id')=e.id AND json_extract(e.body,'$.kind')=e.kind
                  AND json_extract(e.body,'$.task_id')=e.task_id
             JOIN tasks t ON t.id=e.task_id AND t.memory_enabled=1 AND t.id!=? AND t.owner_task_id IS NULL
             JOIN chat_messages c ON c.id=e.id AND c.task_id=t.id AND c.sender_type='user'
                  AND c.kind='message' AND c.private=0
                  AND json_extract(c.body,'$.content')=json_extract(e.body,'$.content')
             JOIN chat_messages d ON d.task_id=c.task_id AND d.seq=(SELECT MAX(m.seq) FROM chat_messages m
                                            WHERE m.task_id=c.task_id AND m.seq<c.seq)
                  AND d.kind='delivery' AND d.private=0 AND d.recipient_count=0 AND d.sender_type='role'
             JOIN agent_nodes a ON a.id=d.sender_role AND a.task_id=t.id AND a.parent_id IS NULL
                  AND a.role='assistant'
             JOIN chat_recipients x ON x.message_id=c.id AND x.role=a.id
             WHERE r.scope=? AND r.status='active' AND r.id GLOB 'chat-correction:*'
               AND NOT EXISTS (SELECT 1 FROM memory_links l JOIN memory_records n ON n.id=l.parent_id
                   WHERE l.child_id=r.id AND l.kind='supersedes' AND n.status IN ('active','tentative','conflict')
                     AND n.scope IN (r.scope,'global'))
               AND NOT EXISTS (SELECT 1 FROM memory_feedback f JOIN memory_usages u ON u.id=f.usage_id
                   WHERE f.kind='inapplicable' AND f.memory_id=r.id
                     AND json_extract(u.body,'$.task_id')=? AND json_extract(u.body,'$.packet.role')='assistant')"
        ).bind(CHAT_CORRECTION_PREFIX).bind(PROJECT_KIND).bind(&current).bind(&project).bind(&current)
            .fetch_all(&mut *conn).await?;
        let mut candidate = None;
        let current_topics: HashSet<_> = query_words(&need).into_iter().collect();
        for row in rows {
            let files: Vec<String> = serde_json::from_str(row.try_get("files")?)?;
            let Some((receipt, directory)) = files
                .iter()
                .filter_map(|p| component(p))
                .filter_map(|dir| Some((*receipts.get(dir)?, dir)))
                .min()
            else {
                continue;
            };
            if row.try_get::<i64, _>("seq")? >= receipt {
                continue;
            }
            let record: MemoryRecord = serde_json::from_str(row.try_get("body")?)?;
            let source: &str = row.try_get("source")?;
            if record.scope != project
                || scope(row.try_get("workspace")?) != project
                || !record.locked
                || record.inference
                || record.status != "active"
                || valid(&record, chrono::Utc::now()).is_some()
                || record.id != row.try_get::<&str, _>("id")?
                || record.version != row.try_get::<u32, _>("version")?
                || record.source_ids != [source]
                || !Uuid::parse_str(source).is_ok_and(|id| id.to_string() == source)
                || (!record.roles.is_empty() && !record.roles.contains(&AgentRole::Assistant))
                || standing_chat_body(row.try_get("original")?, false)
                    != Some(record.content.as_str())
                || !relevant(&record.content, row.try_get("delivery")?, &current_topics)
                || self.redact(&record.content).await != record.content
            {
                continue;
            }
            // Do not resolve ambiguity by ranking, recency or budget order.
            if candidate.is_some() {
                return Ok(None);
            }
            let goal: &str = state.try_get("goal_id")?;
            let token = hash(&serde_json::to_string(&(
                task,
                root,
                &project,
                goal,
                &need,
                request,
                receipt,
                directory,
                &record.id,
                record.version,
                &record.content,
            ))?);
            candidate = Some(Candidate {
                request,
                root,
                token,
                record,
                component: directory.into(),
                max_chars: state.try_get("max_chars")?,
            });
        }
        Ok(candidate)
    }
}

#[test]
fn association_abstains_on_generic_bridges_changed_qualifiers_and_current_topics() {
    let need = HashSet::new();
    for (correction, prior) in [
        (
            "Refresh the sandbox. Refresh the production copy.",
            "Next: manual refresh.",
        ),
        (
            "This test was omitted. This report is incomplete.",
            "I checked this source.",
        ),
        (
            "Always use timestamps. Always include rationale.",
            "Always available.",
        ),
        (
            "Never alter the running service.",
            "The running service is ready.",
        ),
        ("2026 update. 2026 update.", "2026 build."),
        ("我来确认。我会处理。", "我已检查。"),
    ] {
        assert!(!relevant(correction, prior, &need), "{correction}");
    }
    assert!(relevant(
        "Keep the reference measurement visible. Verify which reference was actually recorded.",
        "The reference is available.",
        &need,
    ));
    let statement = "每次完成记得校对。每次提交前要校对。";
    assert!(relevant(statement, "还需要手工校对。", &need));
    let explicit = query_words("本轮不需要校对").into_iter().collect();
    assert!(!relevant(statement, "还需要手工校对。", &explicit));
    assert_eq!(component("src/driver.rs"), Some("src"));
    assert_eq!(component("Cargo.toml"), Some("Cargo.toml"));
    for path in [
        "/src/file.rs",
        "src/../file.rs",
        "docs/index.html",
        "src/README.MD",
    ] {
        assert!(component(path).is_none());
    }
}
