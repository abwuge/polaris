use super::{hash, scope};
use crate::{
    store::{Result, StoreError},
    Store,
};
use chrono::Utc;
use polaris_core::*;
use sqlx::{Row, Sqlite, Transaction};
use uuid::Uuid;

#[path = "corrections.rs"]
mod corrections;
pub(super) use corrections::{quoted_rule, CHAT_CORRECTION_PREFIX};
use corrections::{PRIVATE_KIND, PROJECT_KIND};

pub(super) struct MemoryGoal {
    pub text: String,
    user_authored: bool,
}

impl Store {
    pub(crate) async fn initialize_memory_schema(&self) -> Result<()> {
        for sql in [
            "CREATE TABLE IF NOT EXISTS memory_records(id TEXT PRIMARY KEY, scope TEXT NOT NULL, version INTEGER NOT NULL, status TEXT NOT NULL, body TEXT NOT NULL)",
            "CREATE INDEX IF NOT EXISTS memory_scope ON memory_records(scope,status)",
            "CREATE INDEX IF NOT EXISTS memory_expiry ON memory_records(julianday(json_extract(body,'$.valid_until'))) WHERE status IN ('active','tentative','conflict') AND json_extract(body,'$.valid_until') IS NOT NULL",
            "CREATE TABLE IF NOT EXISTS memory_recall_epochs(scope TEXT PRIMARY KEY, revision INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_revisions(memory_id TEXT NOT NULL, version INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(memory_id,version))",
            "CREATE TABLE IF NOT EXISTS memory_changes(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL, body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_sources(memory_id TEXT NOT NULL,source_id TEXT NOT NULL,PRIMARY KEY(memory_id,source_id))",
            "CREATE INDEX IF NOT EXISTS memory_sources_evidence ON memory_sources(source_id,memory_id)",
            "CREATE TABLE IF NOT EXISTS memory_links(parent_id TEXT NOT NULL,child_id TEXT NOT NULL,kind TEXT NOT NULL,PRIMARY KEY(parent_id,child_id,kind))",
            "CREATE INDEX IF NOT EXISTS memory_links_by_child ON memory_links(child_id,kind,parent_id)",
            "CREATE TABLE IF NOT EXISTS memory_paths(uri TEXT PRIMARY KEY, memory_id TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_evidence(id TEXT PRIMARY KEY, task_id TEXT NOT NULL, kind TEXT NOT NULL, content_hash TEXT NOT NULL, body TEXT NOT NULL, UNIQUE(task_id,kind,content_hash))",
            "CREATE TABLE IF NOT EXISTS memory_blocked_sources(content_hash TEXT PRIMARY KEY)",
            "CREATE TABLE IF NOT EXISTS memory_budget(day TEXT PRIMARY KEY,tokens INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_jobs(id TEXT PRIMARY KEY, task_id TEXT NOT NULL, status TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, message TEXT NOT NULL DEFAULT '', tokens_used INTEGER NOT NULL DEFAULT 0, next_run INTEGER NOT NULL DEFAULT 0)",
            "CREATE TABLE IF NOT EXISTS memory_job_revision(id INTEGER PRIMARY KEY,revision INTEGER NOT NULL)",
            "INSERT OR IGNORE INTO memory_job_revision VALUES(1,0)",
            "CREATE TRIGGER IF NOT EXISTS memory_jobs_insert AFTER INSERT ON memory_jobs BEGIN UPDATE memory_job_revision SET revision=revision+1 WHERE id=1; END",
            "CREATE TRIGGER IF NOT EXISTS memory_jobs_update AFTER UPDATE ON memory_jobs BEGIN UPDATE memory_job_revision SET revision=revision+1 WHERE id=1; END",
            "CREATE TRIGGER IF NOT EXISTS memory_jobs_delete AFTER DELETE ON memory_jobs BEGIN UPDATE memory_job_revision SET revision=revision+1 WHERE id=1; END",
            "CREATE TABLE IF NOT EXISTS memory_reflection_pages(task_id TEXT PRIMARY KEY, source_id TEXT NOT NULL, next_char INTEGER NOT NULL, page_bytes INTEGER NOT NULL, capacity_key TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_reflection_context(task_id TEXT PRIMARY KEY REFERENCES memory_reflection_pages(task_id) ON DELETE CASCADE, capacity_key TEXT NOT NULL, page_bytes INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_claim_witnesses(memory_id TEXT NOT NULL,source_id TEXT NOT NULL,start_char INTEGER NOT NULL,end_char INTEGER NOT NULL,PRIMARY KEY(memory_id,source_id,start_char,end_char))",
            "CREATE TABLE IF NOT EXISTS memory_reflection_progress(task_id TEXT PRIMARY KEY, through_row INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_reflection_requests(seq INTEGER PRIMARY KEY, job_id TEXT NOT NULL, reserved_tokens INTEGER NOT NULL, input_tokens INTEGER, output_tokens INTEGER, cached_tokens INTEGER, model TEXT, reasoning_effort TEXT, page_bytes INTEGER, session_reused INTEGER NOT NULL DEFAULT 0, started_at INTEGER, first_progress_ms INTEGER, first_text_ms INTEGER, last_progress_ms INTEGER, tool_rounds INTEGER NOT NULL DEFAULT 0, finished_ms INTEGER, duration_ms INTEGER, outcome TEXT)",
            "CREATE TABLE IF NOT EXISTS memory_live_reflections(job_id TEXT PRIMARY KEY REFERENCES memory_jobs(id) ON DELETE CASCADE, body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_reflection_consumed(source_id TEXT PRIMARY KEY, task_id TEXT NOT NULL)",
            "CREATE INDEX IF NOT EXISTS memory_jobs_task_status ON memory_jobs(task_id,status)",
            "CREATE VIEW IF NOT EXISTS memory_pending_evidence AS
             SELECT e.rowid AS evidence_row,e.id,e.task_id,e.body,t.status AS task_status
             FROM memory_evidence e JOIN tasks t ON t.id=e.task_id
             LEFT JOIN memory_reflection_progress p ON p.task_id=t.id
             WHERE t.memory_enabled=1 AND e.rowid>COALESCE(p.through_row,0)
             AND e.kind IN ('user_statement','acceptance_result','tool_observation')
             AND NOT EXISTS(SELECT 1 FROM memory_reflection_consumed c WHERE c.source_id=e.id)",
            "CREATE INDEX IF NOT EXISTS memory_reflection_requests_job ON memory_reflection_requests(job_id)",
            "CREATE TABLE IF NOT EXISTS memory_dream(id INTEGER PRIMARY KEY CHECK(id=1),status TEXT NOT NULL,attempts INTEGER NOT NULL,message TEXT NOT NULL,tokens_used INTEGER NOT NULL,next_run INTEGER NOT NULL,anchor_id TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_dream_clusters(signature TEXT PRIMARY KEY,checked_at INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_dream_reviews(memory_id TEXT PRIMARY KEY,version INTEGER NOT NULL,checked_at INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_dream_anchor_failures(memory_id TEXT PRIMARY KEY,version INTEGER NOT NULL,failures INTEGER NOT NULL,next_run INTEGER NOT NULL)",
            "DROP TABLE IF EXISTS memory_searches",
            "CREATE TABLE IF NOT EXISTS memory_usages(seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT UNIQUE NOT NULL,body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_vectors(memory_id TEXT NOT NULL, content_hash TEXT NOT NULL, model_key TEXT NOT NULL, chunk INTEGER NOT NULL, vector BLOB NOT NULL, PRIMARY KEY(memory_id,model_key,chunk))",
            "CREATE TABLE IF NOT EXISTS memory_index_failures(memory_id TEXT NOT NULL,model_key TEXT NOT NULL,next_run INTEGER NOT NULL,PRIMARY KEY(memory_id,model_key))",
            "CREATE TABLE IF NOT EXISTS memory_challenges(memory_id TEXT NOT NULL, version INTEGER NOT NULL, proposal TEXT NOT NULL, source_id TEXT NOT NULL, PRIMARY KEY(memory_id,version,proposal,source_id))",
            "CREATE TABLE IF NOT EXISTS memory_confirmations(memory_id TEXT NOT NULL, usage_id TEXT NOT NULL, version INTEGER NOT NULL, task_id TEXT NOT NULL, confirmed_at TEXT NOT NULL, PRIMARY KEY(memory_id,usage_id))",
            "CREATE TABLE IF NOT EXISTS memory_feedback(usage_id TEXT NOT NULL,memory_id TEXT NOT NULL,kind TEXT NOT NULL,note TEXT NOT NULL,PRIMARY KEY(usage_id,memory_id))",
            "CREATE INDEX IF NOT EXISTS memory_feedback_memory_kind ON memory_feedback(memory_id,kind)",
            "CREATE TABLE IF NOT EXISTS context_tree_nodes(
                id TEXT PRIMARY KEY,
                parent_id TEXT REFERENCES context_tree_nodes(id) ON DELETE CASCADE,
                scope TEXT NOT NULL,
                kind TEXT NOT NULL,
                role TEXT,
                label TEXT NOT NULL,
                nav_summary TEXT NOT NULL,
                membership_hash TEXT NOT NULL,
                prefix_hash TEXT NOT NULL,
                valid INTEGER NOT NULL DEFAULT 1,
                invalidated_reason TEXT,
                depth INTEGER NOT NULL DEFAULT 0,
                sort_order INTEGER NOT NULL DEFAULT 0,
                cross_session_hits INTEGER NOT NULL DEFAULT 0,
                distinct_tasks INTEGER NOT NULL DEFAULT 0,
                positive_feedback INTEGER NOT NULL DEFAULT 0,
                negative_feedback INTEGER NOT NULL DEFAULT 0,
                stability_score REAL NOT NULL DEFAULT 0.0,
                status TEXT NOT NULL DEFAULT 'active',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                last_used_at TEXT
            )",
            "CREATE INDEX IF NOT EXISTS idx_context_tree_nodes_scope ON context_tree_nodes(scope, status, valid)",
            "CREATE INDEX IF NOT EXISTS idx_context_tree_nodes_parent ON context_tree_nodes(parent_id, sort_order)",
            "CREATE TABLE IF NOT EXISTS context_tree_refs(
                node_id TEXT NOT NULL REFERENCES context_tree_nodes(id) ON DELETE CASCADE,
                position INTEGER NOT NULL,
                memory_id TEXT NOT NULL,
                memory_version INTEGER NOT NULL,
                PRIMARY KEY(node_id, position),
                UNIQUE(node_id, memory_id)
            )",
            "CREATE INDEX IF NOT EXISTS idx_context_tree_refs_memory ON context_tree_refs(memory_id, memory_version)",
            "CREATE TABLE IF NOT EXISTS context_tree_task_hits(
                node_id TEXT NOT NULL REFERENCES context_tree_nodes(id) ON DELETE CASCADE,
                task_id TEXT NOT NULL,
                first_hit_at TEXT NOT NULL,
                PRIMARY KEY(node_id, task_id)
            )",
            "CREATE TABLE IF NOT EXISTS context_cache_slots(
                slot_key TEXT PRIMARY KEY,
                prompt_cache_key TEXT NOT NULL,
                scope TEXT NOT NULL,
                node_id TEXT REFERENCES context_tree_nodes(id) ON DELETE SET NULL,
                prefix_hash TEXT NOT NULL,
                provider_protocol TEXT NOT NULL,
                auth_domain TEXT NOT NULL,
                model TEXT NOT NULL,
                config_hash TEXT NOT NULL,
                valid INTEGER NOT NULL DEFAULT 1,
                requests INTEGER NOT NULL DEFAULT 0,
                observed_hits INTEGER NOT NULL DEFAULT 0,
                total_input_tokens INTEGER NOT NULL DEFAULT 0,
                total_cached_tokens INTEGER NOT NULL DEFAULT 0,
                last_task_id TEXT,
                last_agent_id TEXT,
                source_task_id TEXT,
                source_agent_id TEXT,
                source_stream TEXT,
                source_version TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                last_hit_at TEXT
            )",
            "CREATE INDEX IF NOT EXISTS idx_context_cache_slots_prefix ON context_cache_slots(prefix_hash, valid)",
            "CREATE INDEX IF NOT EXISTS idx_context_cache_slots_node ON context_cache_slots(node_id, valid)",
        ] { sqlx::query(sql).execute(&self.pool).await?; }
        let existing_cols: std::collections::HashSet<String> =
            sqlx::query("PRAGMA table_info(memory_reflection_requests)")
                .fetch_all(&self.pool)
                .await?
                .into_iter()
                .map(|row| row.get::<String, _>("name"))
                .collect();
        for (column, definition) in [
            ("model", "TEXT"),
            ("reasoning_effort", "TEXT"),
            ("page_bytes", "INTEGER"),
            ("session_reused", "INTEGER NOT NULL DEFAULT 0"),
            ("started_at", "INTEGER"),
            ("first_progress_ms", "INTEGER"),
            ("first_text_ms", "INTEGER"),
            ("last_progress_ms", "INTEGER"),
            ("tool_rounds", "INTEGER NOT NULL DEFAULT 0"),
            ("finished_ms", "INTEGER"),
            ("duration_ms", "INTEGER"),
            ("outcome", "TEXT"),
        ] {
            if !existing_cols.contains(column) {
                sqlx::query(&format!(
                    "ALTER TABLE memory_reflection_requests ADD COLUMN {column} {definition}"
                ))
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(())
    }

    /// Advance the recall stamp atomically with the change that affects ranking.
    pub(super) async fn advance_recall(tx: &mut Transaction<'_, Sqlite>, scope: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO memory_recall_epochs VALUES(?,1)
             ON CONFLICT(scope) DO UPDATE SET revision=revision+1",
        )
        .bind(scope)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Invalidate only the context-tree nodes referencing `memory_id`, their
    /// descendants, and any physical cache slots backed by those affected nodes
    /// or prefixes. Unrelated sibling branches and ancestor prefixes stay valid.
    pub(super) async fn invalidate_tree_for_memory(
        tx: &mut Transaction<'_, Sqlite>,
        memory_id: &str,
        reason: &str,
    ) -> Result<u64> {
        let now = Utc::now().to_rfc3339();
        let affected_nodes: Vec<(String, String)> = sqlx::query_as(
            "WITH RECURSIVE affected(id) AS (
                SELECT DISTINCT node_id FROM context_tree_refs WHERE memory_id=?
                UNION
                SELECT n.id FROM context_tree_nodes n
                JOIN affected a ON n.parent_id = a.id
            )
            SELECT n.id, n.prefix_hash FROM context_tree_nodes n
            JOIN affected a ON n.id = a.id",
        )
        .bind(memory_id)
        .fetch_all(&mut **tx)
        .await?;
        if affected_nodes.is_empty() {
            return Ok(0);
        }
        let ids: Vec<&str> = affected_nodes.iter().map(|(id, _)| id.as_str()).collect();
        let hashes: Vec<&str> = affected_nodes.iter().map(|(_, h)| h.as_str()).collect();
        let res = sqlx::query(
            "UPDATE context_tree_nodes
             SET valid=0, invalidated_reason=?, updated_at=?
             WHERE id IN (SELECT value FROM json_each(?))",
        )
        .bind(reason)
        .bind(&now)
        .bind(serde_json::to_string(&ids)?)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE context_cache_slots
             SET valid=0, updated_at=?
             WHERE node_id IN (SELECT value FROM json_each(?))
                OR prefix_hash IN (SELECT value FROM json_each(?))",
        )
        .bind(&now)
        .bind(serde_json::to_string(&ids)?)
        .bind(serde_json::to_string(&hashes)?)
        .execute(&mut **tx)
        .await?;
        Ok(res.rows_affected())
    }

    pub(super) async fn recall_records(
        &self,
        project: &str,
        previous: &std::collections::HashSet<String>,
        read_id: Option<&str>,
    ) -> Result<Vec<MemoryRecord>> {
        let previous = serde_json::to_string(previous)?;
        let bodies = if let Some(id) = read_id {
            // An exact read needs only the requested revision, prior material whose
            // authorization must still hold, and records that could supersede either.
            sqlx::query_scalar::<_, String>(
                "WITH requested(id) AS (SELECT ? UNION SELECT value FROM json_each(?)),
                 candidates(id) AS (SELECT id FROM requested UNION
                     SELECT l.parent_id FROM requested q CROSS JOIN memory_links l
                     ON l.child_id=q.id AND l.kind='supersedes')
                 SELECT r.body FROM candidates c CROSS JOIN memory_records r ON r.id=c.id
                 WHERE r.scope IN (?, 'global') AND r.status!='deleted'",
            )
            .bind(id)
            .bind(previous)
            .bind(project)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query_scalar::<_, String>(
                "SELECT body FROM memory_records WHERE scope IN (?, 'global')
                 AND (status IN ('active','tentative','conflict') OR
                      (status='archived' AND id IN (SELECT value FROM json_each(?))))",
            )
            .bind(project)
            .bind(previous)
            .fetch_all(&self.pool)
            .await?
        };
        bodies.into_iter().map(|body| Ok(serde_json::from_str(&body)?)).collect()
    }

    pub async fn memory_retry_job(&self, id: &str) -> Result<()> {
        if id == "dreaming" {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM memory_dream_reviews WHERE memory_id=(SELECT anchor_id FROM memory_dream WHERE id=1 AND status='failed')")
                .execute(&mut *tx).await?;
            sqlx::query("DELETE FROM memory_dream_anchor_failures WHERE memory_id=(SELECT anchor_id FROM memory_dream WHERE id=1 AND status='failed')")
                .execute(&mut *tx).await?;
            sqlx::query("UPDATE memory_dream SET status='pending',message='',next_run=0 WHERE id=1 AND status='failed'")
                .execute(&mut *tx).await?;
            tx.commit().await?;
        } else {
            sqlx::query("UPDATE memory_jobs SET status='pending',attempts=0,next_run=0 WHERE id=? AND status='failed'").bind(id).execute(&self.pool).await?;
        }
        self.notify_memory_work();
        self.notify_memory_changed();
        Ok(())
    }
    pub async fn memory_signature(&self) -> Result<String> {
        let c: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM memory_changes")
            .fetch_one(&self.pool)
            .await?;
        let u: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM memory_usages")
            .fetch_one(&self.pool)
            .await?;
        let j:i64=sqlx::query_scalar("SELECT revision FROM memory_job_revision WHERE id=1").fetch_one(&self.pool).await?;
        let vectors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_vectors")
            .fetch_one(&self.pool)
            .await?;
        let failures: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_index_failures")
            .fetch_one(&self.pool)
            .await?;
        let dreaming: Option<String> = sqlx::query_scalar(
            "SELECT status||attempts||tokens_used||message FROM memory_dream WHERE id=1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(format!(
            "{c}:{u}:{vectors}:{failures}:{}:{}",
            j,
            dreaming.unwrap_or_default()
        ))
    }
    pub async fn memory_task_enabled(&self, id: TaskId) -> Result<bool> {
        Ok(
            sqlx::query_scalar::<_, i64>("SELECT memory_enabled FROM tasks WHERE id=?")
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?
                .unwrap_or(1)
                == 1,
        )
    }
    pub async fn set_memory_task_enabled(&self, id: TaskId, enabled: bool) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let update = sqlx::query(
            "UPDATE tasks SET memory_enabled=? WHERE id=? AND memory_enabled<>?",
        )
        .bind(enabled)
        .bind(id.to_string())
        .bind(enabled)
        .execute(&mut *tx)
        .await?;
        if update.rows_affected() != 0 {
            // An empty continuation can reuse its candidate page. Invalidate
            // exactly the scopes containing evidence from this task, even if
            // its workspace has since moved.
            sqlx::query(
                "INSERT INTO memory_recall_epochs(scope, revision)
                 SELECT DISTINCT r.scope, 1 FROM memory_evidence e
                 JOIN memory_sources s ON s.source_id=e.id
                 JOIN memory_records r ON r.id=s.memory_id WHERE e.task_id=?
                 ON CONFLICT(scope) DO UPDATE SET revision=revision+1",
            )
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        }
        if enabled {
            Self::enqueue_reflection(&mut tx, Some(id), true).await?;
        }
        tx.commit().await?;
        self.notify_memory_changed();
        if enabled {
            self.notify_memory_work();
        }
        Ok(())
    }
    pub async fn memory_records(&self, project: Option<&str>) -> Result<Vec<MemoryRecord>> {
        let rows = if let Some(project) = project {
            sqlx::query("SELECT body FROM memory_records WHERE scope IN (?, 'global')")
                .bind(scope(project))
                .fetch_all(&self.pool)
                .await?
        } else {
            sqlx::query("SELECT body FROM memory_records")
                .fetch_all(&self.pool)
                .await?
        };
        rows.iter()
            .map(|r| Ok(serde_json::from_str(r.get::<&str, _>("body"))?))
            .collect()
    }
    pub async fn memory_source_ids(&self, id: &str) -> Result<Vec<String>> {
        let mut ids: Vec<String> =
            sqlx::query_scalar("SELECT source_id FROM memory_sources WHERE memory_id=?")
                .bind(id)
                .fetch_all(&self.pool)
                .await?;
        ids.extend(self.memory_record(id).await?.source_ids);
        ids.sort();
        ids.dedup();
        Ok(ids)
    }
    pub async fn memory_record(&self, id: &str) -> Result<MemoryRecord> {
        let body: Option<String> = sqlx::query_scalar("SELECT body FROM memory_records WHERE id=? OR id=(SELECT memory_id FROM memory_paths WHERE uri=?)")
            .bind(id).bind(id).fetch_optional(&self.pool).await?;
        Ok(serde_json::from_str(
            &body.ok_or_else(|| StoreError::NotFound(id.into()))?,
        )?)
    }
    /// All record/path/revision/index/tombstone writes are one atomic transaction.
    pub async fn memory_commit(
        &self,
        mut record: MemoryRecord,
        expected: u32,
        actor: &str,
        reason: &str,
    ) -> Result<MemoryChange> {
        let reason = self.prepare_memory_change(&mut record, expected, reason).await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        record.scope = if record.scope == "global" {
            "global".into()
        } else {
            scope(&record.scope)
        };
        let change = Self::write_memory_change(&mut tx, record, expected, actor, reason).await?;
        tx.commit().await?;
        self.notify_memory_work();
        self.notify_memory_changed();
        Ok(change)
    }

    pub(super) async fn prepare_memory_change(
        &self,
        record: &mut MemoryRecord,
        expected: u32,
        reason: &str,
    ) -> Result<String> {
        // Only chat ingestion can create this identity. Existing corrections
        // follow the same revision and lifecycle rules as other memories.
        if record.id.starts_with(CHAT_CORRECTION_PREFIX) && expected == 0 {
            return Err(StoreError::Invalid("reserved chat correction identity".into()));
        }
        validate(record)?;
        record.content = self.redact(&record.content).await;
        record.title = self.redact(&record.title).await;
        if let Some(locator) = &mut record.source_locator {
            *locator = self.redact(locator).await;
        }
        record.scope_reason = self.redact(&record.scope_reason).await;
        for path in &mut record.paths {
            path.disclosure = self.redact(&path.disclosure).await;
            path.uri = self.redact(&path.uri).await;
        }
        Ok(self.redact(reason).await)
    }

    pub(super) async fn write_memory_change(
        tx: &mut Transaction<'_, Sqlite>,
        mut record: MemoryRecord,
        expected: u32,
        actor: &str,
        reason: String,
    ) -> Result<MemoryChange> {
        let old: Option<String> = sqlx::query_scalar("SELECT body FROM memory_records WHERE id=?")
            .bind(&record.id)
            .fetch_optional(&mut **tx)
            .await?;
        let before: Option<MemoryRecord> = old.map(|s| serde_json::from_str(&s)).transpose()?;
        if before.as_ref().map(|r| r.version).unwrap_or(0) != expected {
            return Err(StoreError::Invalid(
                "memory version changed; reload and retry".into(),
            ));
        }
        if actor != "user"
            && before
                .as_ref()
                .is_some_and(|r| r.status == "deleted")
        {
            return Err(StoreError::Invalid(
                "cannot revive a deleted memory automatically".into(),
            ));
        }
        let existing_sources: Vec<String> =
            sqlx::query_scalar("SELECT source_id FROM memory_sources WHERE memory_id=?")
                .bind(&record.id)
                .fetch_all(&mut **tx)
                .await?;
        let mut sources = existing_sources.clone();
        sources.extend(record.source_ids.clone());
        sources.sort();
        sources.dedup();
        let retirement = actor == "lifecycle" && before.is_some() && record.status == "archived";
        if actor != "user" && !retirement && record.source_ids.is_empty() {
            return Err(StoreError::Invalid(
                "automatic memory requires evidence".into(),
            ));
        }
        for id in sources.iter().filter(|id| !existing_sources.contains(id)) {
            let correction_source: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM memory_evidence WHERE id=? AND kind IN (?,?))",
            )
            .bind(id)
            .bind(PROJECT_KIND)
            .bind(PRIVATE_KIND)
            .fetch_one(&mut **tx)
            .await?;
            if correction_source
                && (actor != "user"
                    || record.id.strip_prefix(CHAT_CORRECTION_PREFIX) != Some(id.as_str()))
            {
                return Err(StoreError::Invalid(
                    "chat correction evidence belongs to its original record".into(),
                ));
            }
            // Split records can share evidence. Suppress new uses without
            // blocking revisions of other records that already cite it.
            if actor != "user" {
                let source = sqlx::query(
                    "SELECT e.content_hash,t.workspace FROM memory_evidence e
                     JOIN tasks t ON t.id=e.task_id WHERE e.id=? AND t.memory_enabled=1",
                )
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(source) = source else {
                    return Err(StoreError::Invalid("source is missing".into()));
                };
                let source_key = hash(&format!(
                    "{}:{}",
                    scope(source.get::<&str, _>("workspace")),
                    source.get::<&str, _>("content_hash")
                ));
                let blocked: Option<i64> =
                    sqlx::query_scalar("SELECT 1 FROM memory_blocked_sources WHERE content_hash=?")
                        .bind(&source_key)
                        .fetch_optional(&mut **tx)
                        .await?;
                if blocked.is_some() {
                    return Err(StoreError::Invalid("source was user-deleted".into()));
                }
            }
        }
        for id in &sources {
            sqlx::query("INSERT OR IGNORE INTO memory_sources VALUES(?,?)")
                .bind(&record.id)
                .bind(id)
                .execute(&mut **tx)
                .await?;
        }
        // Source membership is authoritative even after a record acquires many revisions.
        record.source_ids = sources.iter().rev().cloned().collect();
        record.version = expected + 1;
        record.updated_at = Utc::now().to_rfc3339();
        record.created_at = before
            .as_ref()
            .map(|r| r.created_at.clone())
            .unwrap_or_else(|| record.updated_at.clone());
        for id in record.related_ids.iter().chain(record.supersedes.iter()) {
            let b: Option<String> =
                sqlx::query_scalar("SELECT body FROM memory_records WHERE id=?")
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await?;
            let p: MemoryRecord =
                serde_json::from_str(&b.ok_or_else(|| StoreError::NotFound(id.clone()))?)?;
            if id == &record.id || (p.scope != "global" && p.scope != record.scope) {
                return Err(StoreError::Invalid("invalid memory relation".into()));
            }
        }
        sqlx::query("INSERT INTO memory_records VALUES(?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET scope=excluded.scope,version=excluded.version,status=excluded.status,body=excluded.body")
            .bind(&record.id).bind(&record.scope).bind(record.version).bind(&record.status).bind(serde_json::to_string(&record)?).execute(&mut **tx).await?;
        // Pending counterevidence is tied to the exact revision it challenged.
        if expected != 0 {
            sqlx::query("DELETE FROM memory_challenges WHERE memory_id=?")
                .bind(&record.id).execute(&mut **tx).await?;
        }
        Self::advance_recall(tx, &record.scope).await?;
        if let Some(old) = before.as_ref().filter(|old| old.scope != record.scope) {
            Self::advance_recall(tx, &old.scope).await?;
        }
        if expected != 0 {
            let inv_reason = format!("memory {} updated to v{} ({})", record.id, record.version, record.status);
            Self::invalidate_tree_for_memory(tx, &record.id, &inv_reason).await?;
        }
        for superseded_id in &record.supersedes {
            let inv_reason = format!("superseded by {}@v{}", record.id, record.version);
            Self::invalidate_tree_for_memory(tx, superseded_id, &inv_reason).await?;
        }
        sqlx::query("DELETE FROM memory_paths WHERE memory_id=?")
            .bind(&record.id)
            .execute(&mut **tx)
            .await?;
        for p in &record.paths {
            sqlx::query("INSERT INTO memory_paths VALUES(?,?)")
                .bind(&p.uri)
                .bind(&record.id)
                .execute(&mut **tx)
                .await?;
        }
        // Source suppression persists across automatic retries and repeated task observations.
        if actor == "user"
            && (record.status == "deleted"
                || before.as_ref().is_some_and(|r| r.status == "deleted"))
        {
            for id in &sources {
                if let Some(source)=sqlx::query("SELECT e.content_hash,t.workspace FROM memory_evidence e JOIN tasks t ON t.id=e.task_id WHERE e.id=?").bind(id).fetch_optional(&mut **tx).await? {
                    let source_key=hash(&format!("{}:{}",scope(source.get::<&str,_>("workspace")),source.get::<&str,_>("content_hash")));
                    if record.status=="deleted" {sqlx::query("INSERT OR IGNORE INTO memory_blocked_sources VALUES(?)").bind(source_key).execute(&mut **tx).await?;}
                    else {sqlx::query("DELETE FROM memory_blocked_sources WHERE content_hash=?").bind(source_key).execute(&mut **tx).await?;}
                }
            }
        }
        sqlx::query("DELETE FROM memory_links WHERE parent_id=?")
            .bind(&record.id)
            .execute(&mut **tx)
            .await?;
        for (kind, ids) in [
            ("related", &record.related_ids),
            ("supersedes", &record.supersedes),
        ] {
            for id in ids {
                sqlx::query("INSERT OR IGNORE INTO memory_links VALUES(?,?,?)")
                    .bind(&record.id)
                    .bind(id)
                    .bind(kind)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        let invalidate = before
            .as_ref()
            .is_none_or(|r| r.content != record.content || r.title != record.title)
            || ["archived", "deleted"].contains(&record.status.as_str());
        let change = MemoryChange {
            id: Uuid::new_v4().to_string(),
            memory_id: record.id.clone(),
            before,
            after: record.clone(),
            actor: actor.into(),
            reason,
            created_at: record.updated_at.clone(),
        };
        let revision = MemoryRevision {
            stability: None,
            memory_id: record.id.clone(),
            version: record.version,
            record: record.clone(),
            actor: actor.into(),
            reason: change.reason.clone(),
            created_at: change.created_at.clone(),
        };
        sqlx::query("INSERT INTO memory_revisions VALUES(?,?,?)")
            .bind(&record.id)
            .bind(record.version)
            .bind(serde_json::to_string(&revision)?)
            .execute(&mut **tx)
            .await?;
        sqlx::query("INSERT INTO memory_changes(id,body) VALUES(?,?)")
            .bind(&change.id)
            .bind(serde_json::to_string(&change)?)
            .execute(&mut **tx)
            .await?;
        if invalidate {
            sqlx::query("DELETE FROM memory_vectors WHERE memory_id=?")
                .bind(&record.id)
                .execute(&mut **tx)
                .await?;
            sqlx::query("DELETE FROM memory_index_failures WHERE memory_id=?")
                .bind(&record.id)
                .execute(&mut **tx)
                .await?;
        }
        Ok(change)
    }
    pub async fn memory_undo(&self, change_id: &str, expected: u32) -> Result<MemoryChange> {
        let body: String = sqlx::query_scalar("SELECT body FROM memory_changes WHERE id=?")
            .bind(change_id)
            .fetch_one(&self.pool)
            .await?;
        let c: MemoryChange = serde_json::from_str(&body)?;
        if c.after.version != expected {
            return Err(StoreError::Invalid(
                "later edits exist; restore a version explicitly instead".into(),
            ));
        }
        let record = if let Some(r) = c.before {
            r
        } else {
            let mut r = c.after;
            r.status = "deleted".into();
            r
        };
        self.memory_commit(record, expected, "user", "撤销记忆变化")
            .await
    }
    pub async fn memory_restore(
        &self,
        id: &str,
        version: u32,
        expected: u32,
    ) -> Result<MemoryChange> {
        let body: String =
            sqlx::query_scalar("SELECT body FROM memory_revisions WHERE memory_id=? AND version=?")
                .bind(id)
                .bind(version)
                .fetch_one(&self.pool)
                .await?;
        let r: MemoryRevision = serde_json::from_str(&body)?;
        self.memory_commit(r.record, expected, "user", "恢复历史版本")
            .await
    }
    // Authorship comes from the submission, never from markers in the text.
    // An owned task supplies context only. Onboarding and card replies have
    // an explicit user note independent of the host's private instructions.
    pub(super) async fn memory_goal(&self, task: TaskId) -> Result<MemoryGoal> {
        let sql = format!(
            "SELECT t.owner_task_id IS NOT NULL, {} FROM tasks t JOIN goals g ON g.id=t.goal_id WHERE t.id=?",
            crate::store::PUBLIC_GOAL_SQL,
        );
        let (owned, text): (bool, String) = sqlx::query_as(&sql)
            .bind(task.to_string()).fetch_one(&self.pool).await?;
        Ok(MemoryGoal { user_authored: !owned && !text.trim().is_empty(), text })
    }

    pub(crate) async fn record_initial_statement(&self, task: TaskId) -> Result<()> {
        let goal = self.memory_goal(task).await?;
        if goal.user_authored {
            self.memory_evidence(task, "user_statement", &goal.text).await?;
        }
        Ok(())
    }

    pub async fn memory_evidence(
        &self,
        task: TaskId,
        kind: &str,
        content: &str,
    ) -> Result<MemoryEvidence> {
        self.memory_evidence_bounded(task, kind, content, false)
            .await
    }
    pub async fn memory_evidence_bounded(
        &self,
        task: TaskId,
        kind: &str,
        content: &str,
        previously_truncated: bool,
    ) -> Result<MemoryEvidence> {
        if [PROJECT_KIND, PRIVATE_KIND].contains(&kind) {
            return Err(StoreError::Invalid(
                "chat correction evidence is reserved".into(),
            ));
        }
        let clean = self.redact_evidence(content).await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let evidence = Self::insert_evidence(&mut tx, task, kind, &clean, previously_truncated).await?;
        tx.commit().await?;
        self.notify_memory_work();
        Ok(evidence)
    }

    async fn insert_evidence(
        tx: &mut Transaction<'_, Sqlite>, task: TaskId, kind: &str, clean: &str, previously_truncated: bool,
    ) -> Result<MemoryEvidence> {
        let digest = hash(clean);
        let id = hash(&format!("{task}:{kind}:{digest}"));
        let e = MemoryEvidence {
            id,
            task_id: task,
            kind: kind.into(),
            content: clean.to_owned(),
            content_hash: digest,
            truncated: previously_truncated,
            created_at: Utc::now().to_rfc3339(),
        };
        let inserted = sqlx::query("INSERT OR IGNORE INTO memory_evidence VALUES(?,?,?,?,?)")
            .bind(&e.id)
            .bind(task.to_string())
            .bind(kind)
            .bind(&e.content_hash)
            .bind(serde_json::to_string(&e)?)
            .execute(&mut **tx)
            .await?;
        if inserted.rows_affected() > 0 {
            Self::enqueue_reflection(tx, Some(task), true).await?;
        }
        Ok(e)
    }
    pub async fn memory_task_evidence(&self, task: TaskId) -> Result<Vec<MemoryEvidence>> {
        let bodies: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM memory_evidence WHERE task_id=? ORDER BY rowid DESC",
        )
        .bind(task.to_string())
        .fetch_all(&self.pool)
        .await?;
        bodies
            .into_iter()
            .map(|body| Ok(serde_json::from_str(&body)?))
            .collect()
    }

    #[cfg(test)]
    pub(super) async fn memory_reflection_evidence(
        &self,
        task: TaskId,
        limit: i64,
    ) -> Result<Vec<(i64, MemoryEvidence)>> {
        let rows = sqlx::query(
            "SELECT evidence_row,body FROM memory_pending_evidence WHERE task_id=?
             ORDER BY evidence_row LIMIT ?",
        )
        .bind(task.to_string())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok((
                    r.get("evidence_row"),
                    serde_json::from_str(r.get::<&str, _>("body"))?,
                ))
            })
            .collect()
    }

    pub async fn memory_enqueue(&self, task: TaskId) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::enqueue_reflection(&mut tx, Some(task), false).await?;
        tx.commit().await?;
        self.notify_memory_work();
        self.notify_memory_changed();
        Ok(())
    }

    /// The evidence cursor owns completion. A job only schedules work on that cursor.
    pub(super) async fn enqueue_reflection(
        tx: &mut Transaction<'_, Sqlite>,
        task: Option<TaskId>,
        completed_tasks_only: bool,
    ) -> Result<()> {
        let task_filter = if task.is_some() { "e.task_id=?" } else { "1" };
        let sql = format!(
            "INSERT INTO memory_jobs(id,task_id,status)
             SELECT e.task_id||':'||MAX(e.evidence_row),e.task_id,'pending'
             FROM memory_pending_evidence e
             WHERE {task_filter} AND (NOT ? OR e.task_status NOT IN ('pending','running'))
             AND NOT EXISTS(SELECT 1 FROM memory_jobs j WHERE j.task_id=e.task_id
                            AND j.status IN ('pending','running','failed') AND j.id NOT LIKE 'live:%')
             GROUP BY e.task_id
             ON CONFLICT(id) DO UPDATE SET status='pending',attempts=0,next_run=0
             WHERE memory_jobs.status='completed'",
        );
        let mut query = sqlx::query(&sql);
        if let Some(task) = task {
            query = query.bind(task.to_string());
        }
        query.bind(completed_tasks_only)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub(super) async fn recover_reflection_jobs(&self) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("UPDATE memory_jobs SET status='pending' WHERE status='running'")
            .execute(&mut *tx).await?;
        Self::enqueue_reflection(&mut tx, None, true).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn memory_usage_feedback(
        &self,
        usage_id: &str,
        memory_id: &str,
        kind: &str,
        note: &str,
    ) -> Result<()> {
        if !["correct", "inapplicable", "error"].contains(&kind) {
            return Err(StoreError::Invalid("invalid memory feedback".into()));
        }
        let note = self.redact(note.trim()).await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (task, version, project) = Self::usage_item_revision(&mut tx, usage_id, memory_id).await?;
        let previous_kind: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM memory_feedback WHERE usage_id = ? AND memory_id = ?",
        )
        .bind(usage_id)
        .bind(memory_id)
        .fetch_optional(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO memory_feedback VALUES(?,?,?,?) ON CONFLICT(usage_id,memory_id) DO UPDATE SET kind=excluded.kind,note=excluded.note")
            .bind(usage_id).bind(memory_id).bind(kind).bind(&note).execute(&mut *tx).await?;
        // One explicit endorsement per receipt. Editing its note is not
        // further support; changing the judgment retracts it.
        if kind == "correct" {
            sqlx::query("INSERT OR IGNORE INTO memory_confirmations VALUES(?,?,?,?,?)")
                .bind(memory_id).bind(usage_id).bind(version).bind(task.to_string())
                .bind(Utc::now().to_rfc3339()).execute(&mut *tx).await?;
        } else {
            sqlx::query("DELETE FROM memory_confirmations WHERE memory_id=? AND usage_id=?")
                .bind(memory_id).bind(usage_id).execute(&mut *tx).await?;
        }
        Self::advance_recall(&mut tx, &project).await?;
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum FeedbackBucket {
            Positive,
            Negative,
        }
        let bucket = |k: &str| match k {
            "correct" => Some(FeedbackBucket::Positive),
            "inapplicable" | "error" => Some(FeedbackBucket::Negative),
            _ => None,
        };
        let old_bucket = previous_kind.as_deref().and_then(bucket);
        let new_bucket = bucket(kind);
        if old_bucket != new_bucket {
            let now = Utc::now().to_rfc3339();
            match (old_bucket, new_bucket) {
                (None, Some(FeedbackBucket::Positive)) => {
                    sqlx::query(
                        "UPDATE context_tree_nodes
                         SET positive_feedback = positive_feedback + 1, updated_at = ?
                         WHERE id IN (SELECT DISTINCT node_id FROM context_tree_refs WHERE memory_id = ?)",
                    )
                    .bind(&now)
                    .bind(memory_id)
                    .execute(&mut *tx)
                    .await?;
                }
                (None, Some(FeedbackBucket::Negative)) => {
                    sqlx::query(
                        "UPDATE context_tree_nodes
                         SET negative_feedback = negative_feedback + 1, updated_at = ?
                         WHERE id IN (SELECT DISTINCT node_id FROM context_tree_refs WHERE memory_id = ?)",
                    )
                    .bind(&now)
                    .bind(memory_id)
                    .execute(&mut *tx)
                    .await?;
                }
                (Some(FeedbackBucket::Positive), Some(FeedbackBucket::Negative)) => {
                    sqlx::query(
                        "UPDATE context_tree_nodes
                         SET positive_feedback = MAX(0, positive_feedback - 1),
                             negative_feedback = negative_feedback + 1,
                             updated_at = ?
                         WHERE id IN (SELECT DISTINCT node_id FROM context_tree_refs WHERE memory_id = ?)",
                    )
                    .bind(&now)
                    .bind(memory_id)
                    .execute(&mut *tx)
                    .await?;
                }
                (Some(FeedbackBucket::Negative), Some(FeedbackBucket::Positive)) => {
                    sqlx::query(
                        "UPDATE context_tree_nodes
                         SET negative_feedback = MAX(0, negative_feedback - 1),
                             positive_feedback = positive_feedback + 1,
                             updated_at = ?
                         WHERE id IN (SELECT DISTINCT node_id FROM context_tree_refs WHERE memory_id = ?)",
                    )
                    .bind(&now)
                    .bind(memory_id)
                    .execute(&mut *tx)
                    .await?;
                }
                _ => {}
            }
        }
        if kind == "error" {
            // A complaint about an older projection cannot revive a deleted claim
            // or override a subsequent correction. Keep the feedback on its receipt.
            let body: Option<String> = sqlx::query_scalar(
                "SELECT body FROM memory_records WHERE id=? AND version=? AND status IN ('active','tentative','conflict')")
                .bind(memory_id).bind(version).fetch_optional(&mut *tx).await?;
            if let Some(body) = body {
                let mut record: MemoryRecord = serde_json::from_str(&body)?;
                let learn = !note.is_empty() && super::adaptation::public_source(&mut tx, &record).await?;
                record.status = "conflict".into();
                record.confidence = record.confidence.min(super::percent(self.tuning().conflict_confidence_pct));
                Self::write_memory_change(&mut tx, record, version, "user", "用户指出此版本内容错误".into()).await?;
                if learn {
                    let evidence = format!("User correction of {memory_id}@{version}: {note}");
                    Self::insert_evidence(&mut tx, task, "user_statement", &evidence, false).await?;
                }
            }
        }
        tx.commit().await?;
        self.notify_memory_work();
        self.notify_memory_changed();
        Ok(())
    }

    pub async fn memory_history(
        &self,
        id: &str,
        history_limit: Option<u32>,
    ) -> Result<(Vec<MemoryRevision>, Vec<MemoryEvidence>)> {
        let limit = history_limit.map(i64::from).unwrap_or(-1);
        let mut tx = self.pool.begin().await?;
        let revisions = sqlx::query_scalar::<_, String>(
            "SELECT body FROM memory_revisions WHERE memory_id=? ORDER BY version DESC LIMIT ?",
        )
        .bind(id)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        let evidence = sqlx::query_scalar::<_, String>(
            "SELECT e.body FROM memory_sources s JOIN memory_evidence e ON e.id=s.source_id
             WHERE s.memory_id=? ORDER BY e.rowid DESC LIMIT ?",
        )
        .bind(id)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        let mut revisions = revisions.iter().map(|body| serde_json::from_str::<MemoryRevision>(body))
            .collect::<serde_json::Result<Vec<_>>>()?;
        if let Some(head) = revisions.first_mut().filter(|r| !matches!(r.record.status.as_str(), "archived" | "deleted")) {
            let tuning = self.tuning();
            head.stability = Some(super::adaptation::stability(&mut tx, &head.record, &tuning, Utc::now()).await?);
        }
        tx.commit().await?;

        Ok((
            revisions,
            evidence.iter().map(|body| serde_json::from_str(body)).collect::<serde_json::Result<_>>()?,
        ))
    }

    pub async fn memory_snapshot(
        &self,
        history_limit: Option<u32>,
        project: Option<&str>,
        id: Option<&str>,
        index_status: String,
    ) -> Result<MemorySnapshot> {
        let limit = history_limit.map(i64::from).unwrap_or(-1);
        let records = self.memory_records(project).await?;
        let (revisions, evidence) = match id {
            Some(id) => self.memory_history(id, history_limit).await?,
            None => Default::default(),
        };
        let changes = sqlx::query("SELECT body FROM memory_changes ORDER BY seq DESC LIMIT ?").bind(limit)
            .fetch_all(&self.pool)
            .await?;
        let usages = self.usage_history(project,limit).await?;
        let mut jobs = sqlx::query(
            "SELECT j.*,
                SUM(r.input_tokens) AS input_tokens,
                SUM(r.output_tokens) AS output_tokens,
                SUM(r.cached_tokens) AS cached_tokens,
                COALESCE(SUM(CASE WHEN r.input_tokens IS NULL THEN r.reserved_tokens END),0) AS unconfirmed_tokens,
                COUNT(r.seq) AS req_count,
                COALESCE(SUM(CASE WHEN r.outcome='timeout' THEN 1 ELSE 0 END),0) AS timeout_count,
                COALESCE(SUM(COALESCE(r.session_reused,0)),0) AS reused_count,
                COALESCE(SUM(COALESCE(r.tool_rounds,0)),0) AS tool_rounds_sum,
                (SELECT lr.model FROM memory_reflection_requests lr WHERE lr.job_id=j.id ORDER BY lr.seq DESC LIMIT 1) AS last_model,
                (SELECT lr.reasoning_effort FROM memory_reflection_requests lr WHERE lr.job_id=j.id ORDER BY lr.seq DESC LIMIT 1) AS last_effort,
                (SELECT lr.first_progress_ms FROM memory_reflection_requests lr WHERE lr.job_id=j.id ORDER BY lr.seq DESC LIMIT 1) AS last_first_progress_ms,
                (SELECT lr.first_text_ms FROM memory_reflection_requests lr WHERE lr.job_id=j.id ORDER BY lr.seq DESC LIMIT 1) AS last_first_text_ms,
                (SELECT lr.finished_ms FROM memory_reflection_requests lr WHERE lr.job_id=j.id ORDER BY lr.seq DESC LIMIT 1) AS last_finished_ms,
                (SELECT lr.duration_ms FROM memory_reflection_requests lr WHERE lr.job_id=j.id ORDER BY lr.seq DESC LIMIT 1) AS last_duration_ms,
                (SELECT lr.outcome FROM memory_reflection_requests lr WHERE lr.job_id=j.id ORDER BY lr.seq DESC LIMIT 1) AS last_outcome
             FROM (SELECT rowid,* FROM memory_jobs ORDER BY rowid DESC LIMIT ?) j
             LEFT JOIN memory_reflection_requests r ON j.id=r.job_id
             GROUP BY j.rowid ORDER BY j.rowid DESC",
        ).bind(limit)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| {
                let req_count = r.get::<i64, _>("req_count") as u32;
                let opt_u32 = |col: &str| {
                    r.get::<Option<i64>, _>(col)
                        .map(|n| n.clamp(0, i64::from(u32::MAX)) as u32)
                };
                let metrics = (req_count > 0).then(|| ReflectionMetrics {
                    requests: req_count,
                    timeouts: r.get::<i64, _>("timeout_count") as u32,
                    reused_sessions: r.get::<i64, _>("reused_count") as u32,
                    tool_rounds: r.get::<i64, _>("tool_rounds_sum") as u32,
                    last_model: r.get("last_model"),
                    last_effort: r.get("last_effort"),
                    last_first_progress_ms: opt_u32("last_first_progress_ms"),
                    last_first_text_ms: opt_u32("last_first_text_ms"),
                    last_finished_ms: opt_u32("last_finished_ms"),
                    last_duration_ms: opt_u32("last_duration_ms"),
                    last_outcome: r.get("last_outcome"),
                });
                Ok(MemoryJob {
                    id: r.get("id"),
                    task_id: Some(TaskId(
                        Uuid::parse_str(r.get::<&str, _>("task_id"))
                            .map_err(|_| StoreError::Invalid("task ID".into()))?,
                    )),
                    status: r.get("status"),
                    attempts: r.get::<i64, _>("attempts") as u32,
                    message: r.get("message"),
                    tokens_used: r.get::<i64, _>("tokens_used") as u32,
                    input_tokens: r.get::<Option<i64>, _>("input_tokens").map(|n| n as u32),
                    output_tokens: r.get::<Option<i64>, _>("output_tokens").map(|n| n as u32),
                    cached_input_tokens: r.get::<Option<i64>, _>("cached_tokens").map(|n| n as u32),
                    unconfirmed_tokens: r.get::<i64, _>("unconfirmed_tokens") as u32,
                    metrics,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if let Some(dream) = sqlx::query("SELECT * FROM memory_dream WHERE id=1")
            .fetch_optional(&self.pool)
            .await?
        {
            jobs.insert(
                0,
                MemoryJob {
                    id: "dreaming".into(),
                    task_id: None,
                    status: dream.get("status"),
                    attempts: dream.get::<i64, _>("attempts") as u32,
                    message: dream.get("message"),
                    tokens_used: dream.get::<i64, _>("tokens_used") as u32,
                    input_tokens: None,
                    output_tokens: None,
                    cached_input_tokens: None,
                    unconfirmed_tokens: 0,
                    metrics: None,
                },
            );
        }
        Ok(MemorySnapshot {
            records,
            revisions,
            changes: changes
                .iter()
                .map(|r| serde_json::from_str(r.get::<&str, _>("body")))
                .collect::<std::result::Result<_, _>>()?,
            usages,
            evidence,
            jobs,
            index_status,
        })
    }
}
fn validate(r: &MemoryRecord) -> Result<()> {
    if r.id.is_empty()
        || r.scope.is_empty()
        || r.title.trim().is_empty()
        || !r.confidence.is_finite()
        || !(0.0..=1.0).contains(&r.confidence)
        || !["active", "tentative", "conflict", "archived", "deleted"].contains(&r.status.as_str())
    {
        return Err(StoreError::Invalid("invalid memory record".into()));
    }
    if r.paths
        .iter()
        .any(|p| p.uri.is_empty())
    {
        return Err(StoreError::Invalid("invalid memory metadata".into()));
    }
    for d in [r.valid_from.as_ref(), r.valid_until.as_ref()]
        .into_iter()
        .flatten()
    {
        if chrono::DateTime::parse_from_rfc3339(d).is_err() {
            return Err(StoreError::Invalid("invalid validity date".into()));
        }
    }
    Ok(())
}
