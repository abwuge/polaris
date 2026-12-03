use super::{hash, scope, scrub};
use crate::{
    store::{Result, StoreError},
    Store,
};
use chrono::Utc;
use polaris_core::*;
use sqlx::{Executor, Row, Sqlite, Transaction};
use uuid::Uuid;

#[path = "corrections.rs"]
mod corrections;
pub(super) use corrections::CHAT_CORRECTION_PREFIX;
use corrections::{PRIVATE_KIND, PROJECT_KIND};

impl Store {
    pub(crate) async fn initialize_memory_schema(&self) -> Result<()> {
        for sql in [
            "CREATE TABLE IF NOT EXISTS memory_records(id TEXT PRIMARY KEY, scope TEXT NOT NULL, version INTEGER NOT NULL, status TEXT NOT NULL, body TEXT NOT NULL)",
            "CREATE INDEX IF NOT EXISTS memory_scope ON memory_records(scope,status)",
            "CREATE TABLE IF NOT EXISTS memory_revisions(memory_id TEXT NOT NULL, version INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(memory_id,version))",
            "CREATE TABLE IF NOT EXISTS memory_changes(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL, body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_sources(memory_id TEXT NOT NULL,source_id TEXT NOT NULL,PRIMARY KEY(memory_id,source_id))",
            "CREATE TABLE IF NOT EXISTS memory_links(parent_id TEXT NOT NULL,child_id TEXT NOT NULL,kind TEXT NOT NULL,PRIMARY KEY(parent_id,child_id,kind))",
            "CREATE TABLE IF NOT EXISTS memory_paths(uri TEXT PRIMARY KEY, memory_id TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_evidence(id TEXT PRIMARY KEY, task_id TEXT NOT NULL, kind TEXT NOT NULL, content_hash TEXT NOT NULL, body TEXT NOT NULL, UNIQUE(task_id,kind,content_hash))",
            "CREATE TABLE IF NOT EXISTS memory_blocked_sources(content_hash TEXT PRIMARY KEY)",
            "CREATE TABLE IF NOT EXISTS memory_budget(day TEXT PRIMARY KEY,tokens INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_jobs(id TEXT PRIMARY KEY, task_id TEXT NOT NULL, status TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, message TEXT NOT NULL DEFAULT '', tokens_used INTEGER NOT NULL DEFAULT 0, next_run INTEGER NOT NULL DEFAULT 0)",
            "CREATE TABLE IF NOT EXISTS memory_reflection_progress(task_id TEXT PRIMARY KEY, through_row INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_reflection_requests(seq INTEGER PRIMARY KEY, job_id TEXT NOT NULL, reserved_tokens INTEGER NOT NULL, input_tokens INTEGER, output_tokens INTEGER, cached_tokens INTEGER)",
            "CREATE TABLE IF NOT EXISTS memory_live_reflections(job_id TEXT PRIMARY KEY REFERENCES memory_jobs(id) ON DELETE CASCADE, body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_reflection_consumed(source_id TEXT PRIMARY KEY, task_id TEXT NOT NULL)",
            "CREATE INDEX IF NOT EXISTS memory_reflection_requests_job ON memory_reflection_requests(job_id)",
            "CREATE TABLE IF NOT EXISTS memory_dream(id INTEGER PRIMARY KEY CHECK(id=1),status TEXT NOT NULL,attempts INTEGER NOT NULL,message TEXT NOT NULL,tokens_used INTEGER NOT NULL,next_run INTEGER NOT NULL,anchor_id TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_dream_clusters(signature TEXT PRIMARY KEY,checked_at INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_dream_reviews(memory_id TEXT PRIMARY KEY,version INTEGER NOT NULL,checked_at INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_working_sets(task_id TEXT NOT NULL,role TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(task_id,role))",
            "CREATE TABLE IF NOT EXISTS memory_usages(seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT UNIQUE NOT NULL,body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_vectors(memory_id TEXT NOT NULL, content_hash TEXT NOT NULL, model_key TEXT NOT NULL, chunk INTEGER NOT NULL, vector BLOB NOT NULL, PRIMARY KEY(memory_id,model_key,chunk))",
            "CREATE TABLE IF NOT EXISTS memory_index_failures(memory_id TEXT NOT NULL,model_key TEXT NOT NULL,next_run INTEGER NOT NULL,PRIMARY KEY(memory_id,model_key))",
            "CREATE TABLE IF NOT EXISTS memory_tasks(task_id TEXT PRIMARY KEY, enabled INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS memory_feedback(usage_id TEXT NOT NULL,memory_id TEXT NOT NULL,kind TEXT NOT NULL,note TEXT NOT NULL,PRIMARY KEY(usage_id,memory_id))",
        ] { sqlx::query(sql).execute(&self.pool).await?; }
        Ok(())
    }
    pub async fn memory_retry_job(&self, id: &str) -> Result<()> {
        if id == "dreaming" {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("DELETE FROM memory_dream_reviews WHERE memory_id=(SELECT anchor_id FROM memory_dream WHERE id=1 AND status='failed')")
                .execute(&mut *tx).await?;
            sqlx::query("UPDATE memory_dream SET status='pending',message='',next_run=0 WHERE id=1 AND status='failed'")
                .execute(&mut *tx).await?;
            tx.commit().await?;
        } else {
            sqlx::query("UPDATE memory_jobs SET status='pending',attempts=0,next_run=0 WHERE id=? AND status='failed'").bind(id).execute(&self.pool).await?;
        }
        Ok(())
    }
    pub async fn memory_signature(&self) -> Result<String> {
        let c: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM memory_changes")
            .fetch_one(&self.pool)
            .await?;
        let u: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM memory_usages")
            .fetch_one(&self.pool)
            .await?;
        let j:Vec<String>=sqlx::query_scalar("SELECT id||status||attempts||tokens_used FROM memory_jobs ORDER BY rowid DESC LIMIT 50").fetch_all(&self.pool).await?;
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
            j.join(":"),
            dreaming.unwrap_or_default()
        ))
    }
    pub async fn memory_task_enabled(&self, id: TaskId) -> Result<bool> {
        Ok(
            sqlx::query_scalar::<_, i64>("SELECT enabled FROM memory_tasks WHERE task_id=?")
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?
                .unwrap_or(1)
                == 1,
        )
    }
    pub async fn set_memory_task_enabled(&self, id: TaskId, enabled: bool) -> Result<()> {
        sqlx::query("INSERT INTO memory_tasks VALUES(?,?) ON CONFLICT(task_id) DO UPDATE SET enabled=excluded.enabled")
            .bind(id.to_string()).bind(enabled).execute(&self.pool).await?;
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
        record: MemoryRecord,
        expected: u32,
        actor: &str,
        reason: &str,
    ) -> Result<MemoryChange> {
        self.memory_commit_checked(record, expected, actor, reason, &[])
            .await
    }

    pub(super) async fn memory_commit_checked(
        &self,
        mut record: MemoryRecord,
        expected: u32,
        actor: &str,
        reason: &str,
        inputs: &[(String, u32)],
    ) -> Result<MemoryChange> {
        if record.id.starts_with(CHAT_CORRECTION_PREFIX) && (expected == 0 || actor != "user") {
            return Err(StoreError::Invalid(
                "chat corrections are user-protected".into(),
            ));
        }
        validate(&record)?;
        record.content = self.memory_scrub(&record.content).await;
        record.title = self.memory_scrub(&record.title).await;
        record.scope_reason = self.memory_scrub(&record.scope_reason).await;
        for path in &mut record.paths {
            path.disclosure = self.memory_scrub(&path.disclosure).await;
            path.uri = self.memory_scrub(&path.uri).await;
        }
        let reason = self.memory_scrub(reason).await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !inputs.is_empty() {
            super::dreaming::validate_inputs(&mut tx, inputs).await?;
            if expected == 0 {
                let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_records WHERE scope=? AND json_extract(body,'$.title')=?)")
                    .bind(&record.scope).bind(&record.title).fetch_one(&mut *tx).await?;
                if exists {
                    return Err(StoreError::Invalid("同范围已有同标题记忆".into()));
                }
            }
        }
        record.scope = if record.scope == "global" {
            "global".into()
        } else {
            scope(&record.scope)
        };
        let change = Self::write_memory_change(&mut tx, record, expected, actor, reason).await?;
        tx.commit().await?;
        Ok(change)
    }

    async fn write_memory_change(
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
                .is_some_and(|r| r.locked || r.status == "deleted")
        {
            return Err(StoreError::Invalid(
                "memory is protected by the user".into(),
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
        if actor != "user" && record.source_ids.is_empty() {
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
                let source=sqlx::query("SELECT e.content_hash,t.workspace FROM memory_evidence e JOIN tasks t ON t.id=e.task_id WHERE e.id=?").bind(id).fetch_optional(&mut **tx).await?;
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
        // Records/context carry a bounded source summary; the complete source chain is independent.
        record.source_ids = sources.iter().rev().take(64).cloned().collect();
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
        sqlx::query("DELETE FROM memory_working_sets")
            .execute(&mut **tx)
            .await?;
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
    pub async fn memory_scrub(&self, input: &str) -> String {
        scrub_with_secrets(input, &self.cached_secrets(&self.pool).await)
    }

    async fn cached_secrets<'e>(&self, db: impl Executor<'e, Database = Sqlite>) -> Vec<String> {
        const TTL: std::time::Duration = std::time::Duration::from_secs(5);
        if let Ok(cache) = self.secret_cache.lock() {
            if cache.loaded_at.is_some_and(|at| at.elapsed() < TTL) {
                return cache.values.clone();
            }
        }
        let provider_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM providers")
            .fetch_all(db)
            .await
            .unwrap_or_default();
        let dir = self.credentials_dir.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let mut values = Vec::new();
            for id in provider_ids {
                if let Ok(Some(key)) = crate::settings::read_credential(&dir, &id) {
                    let trimmed = key.trim();
                    if !trimmed.is_empty() {
                        values.push(trimmed.to_owned());
                    }
                }
            }
            if let Ok(Some(raw)) = crate::settings::read_credential(&dir, "chatgpt-accounts") {
                if let Ok(map) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(obj) = map.as_object() {
                        for entry in obj.values() {
                            for field in ["access_token", "refresh_token", "id_token"] {
                                if let Some(tok) = entry.get(field).and_then(|v| v.as_str()) {
                                    let trimmed = tok.trim();
                                    if !trimmed.is_empty() {
                                        values.push(trimmed.to_owned());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            values
        })
        .await
        .unwrap_or_default();
        if let Ok(mut cache) = self.secret_cache.lock() {
            cache.loaded_at = Some(std::time::Instant::now());
            cache.values = loaded.clone();
        }
        loaded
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
        let clean = self.memory_scrub(content).await;
        let digest = hash(&clean);
        let id = hash(&format!("{task}:{kind}:{digest}"));
        let e = MemoryEvidence {
            id,
            task_id: task,
            kind: kind.into(),
            content: clean.chars().take(16000).collect(),
            content_hash: digest,
            truncated: previously_truncated || clean.chars().count() > 16000,
            created_at: Utc::now().to_rfc3339(),
        };
        sqlx::query("INSERT OR IGNORE INTO memory_evidence VALUES(?,?,?,?,?)")
            .bind(&e.id)
            .bind(task.to_string())
            .bind(kind)
            .bind(&e.content_hash)
            .bind(serde_json::to_string(&e)?)
            .execute(&self.pool)
            .await?;
        Ok(e)
    }
    pub async fn memory_task_evidence(&self, task: TaskId) -> Result<Vec<MemoryEvidence>> {
        let bodies: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM memory_evidence WHERE task_id=? ORDER BY rowid DESC LIMIT 100",
        )
        .bind(task.to_string())
        .fetch_all(&self.pool)
        .await?;
        bodies
            .into_iter()
            .map(|body| Ok(serde_json::from_str(&body)?))
            .collect()
    }

    pub(super) async fn memory_reflection_evidence(
        &self,
        task: TaskId,
        limit: i64,
    ) -> Result<Vec<(i64, MemoryEvidence)>> {
        let rows = sqlx::query(
            "SELECT rowid,body FROM memory_evidence WHERE task_id=?
             AND rowid>COALESCE((SELECT through_row FROM memory_reflection_progress WHERE task_id=?),0)
             AND kind NOT IN (?,?)
             AND NOT EXISTS(SELECT 1 FROM memory_reflection_consumed c WHERE c.source_id=memory_evidence.id)
             ORDER BY rowid LIMIT ?",
        )
        .bind(task.to_string())
        .bind(task.to_string())
        .bind(PROJECT_KIND)
        .bind(PRIVATE_KIND)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok((
                    r.get("rowid"),
                    serde_json::from_str(r.get::<&str, _>("body"))?,
                ))
            })
            .collect()
    }

    pub async fn memory_enqueue(&self, task: TaskId) -> Result<()> {
        if !self.memory_task_enabled(task).await? {
            return Ok(());
        }
        let task = task.to_string();
        sqlx::query(
            "INSERT OR IGNORE INTO memory_jobs(id,task_id,status)
             SELECT e.task_id||':'||MAX(e.rowid),e.task_id,'pending'
             FROM memory_evidence e LEFT JOIN memory_reflection_progress p ON p.task_id=e.task_id
             WHERE e.task_id=? AND e.rowid>COALESCE(p.through_row,0)
             AND e.kind NOT IN (?,?)
             AND NOT EXISTS(SELECT 1 FROM memory_reflection_consumed c WHERE c.source_id=e.id)
             GROUP BY e.task_id",
        )
        .bind(task)
        .bind(PROJECT_KIND)
        .bind(PRIVATE_KIND)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    pub async fn memory_save_usage(&self, usage: &MemoryUsage) -> Result<()> {
        sqlx::query("INSERT INTO memory_working_sets VALUES(?,?,?) ON CONFLICT(task_id,role) DO UPDATE SET body=excluded.body").bind(usage.task_id.to_string()).bind(serde_json::to_value(usage.packet.role)?.as_str().unwrap_or_default()).bind(serde_json::to_string(&usage.packet)?).execute(&self.pool).await?;
        sqlx::query("INSERT INTO memory_usages(id,body) VALUES(?,?)")
            .bind(&usage.id)
            .bind(serde_json::to_string(usage)?)
            .execute(&self.pool)
            .await?;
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
        let body: String = sqlx::query_scalar("SELECT body FROM memory_usages WHERE id=?")
            .bind(usage_id)
            .fetch_one(&self.pool)
            .await?;
        let usage: MemoryUsage = serde_json::from_str(&body)?;
        if !usage.packet.items.iter().any(|i| i.memory_id == memory_id) {
            return Err(StoreError::Invalid(
                "memory was not used in this call".into(),
            ));
        }
        sqlx::query("INSERT INTO memory_feedback VALUES(?,?,?,?) ON CONFLICT(usage_id,memory_id) DO UPDATE SET kind=excluded.kind,note=excluded.note")
            .bind(usage_id).bind(memory_id).bind(kind).bind(self.memory_scrub(note).await).execute(&self.pool).await?;
        if kind == "error" {
            let mut r = self.memory_record(memory_id).await?;
            let v = r.version;
            r.status = "conflict".into();
            r.confidence = r.confidence.min(0.5);
            self.memory_commit(r, v, "user", "用户指出内容错误，等待自主纠错")
                .await?;
        }
        self.memory_evidence(
            usage.task_id,
            "user_statement",
            &format!(
                "Recall feedback: memory={memory_id}, usage={usage_id}, kind={kind}, note={note}"
            ),
        )
        .await?;
        self.memory_enqueue(usage.task_id).await
    }
    pub async fn memory_snapshot(
        &self,
        project: Option<&str>,
        id: Option<&str>,
        index_status: String,
    ) -> Result<MemorySnapshot> {
        let records = self.memory_records(project).await?;
        let revisions = if let Some(id) = id {
            sqlx::query("SELECT body FROM memory_revisions WHERE memory_id=? ORDER BY version DESC")
                .bind(id)
                .fetch_all(&self.pool)
                .await?
        } else {
            vec![]
        };
        let changes = sqlx::query("SELECT body FROM memory_changes ORDER BY seq DESC LIMIT 100")
            .fetch_all(&self.pool)
            .await?;
        let usages = sqlx::query("SELECT body FROM memory_usages ORDER BY seq DESC LIMIT 100")
            .fetch_all(&self.pool)
            .await?;
        let evidence = if let Some(id) = id {
            match self.memory_record(id).await {
                Ok(rec) => {
                    let mut evidence = Vec::new();
                    for id in self.memory_source_ids(&rec.id).await?.into_iter().take(100) {
                        if let Some(b) = sqlx::query_scalar::<_, String>(
                            "SELECT body FROM memory_evidence WHERE id=?",
                        )
                        .bind(id)
                        .fetch_optional(&self.pool)
                        .await?
                        {
                            evidence.push(serde_json::from_str(&b)?);
                        }
                    }
                    evidence
                }
                Err(StoreError::NotFound(_)) => vec![],
                Err(error) => return Err(error),
            }
        } else {
            vec![]
        };
        let mut jobs = sqlx::query(
            "SELECT j.*,
                SUM(r.input_tokens) AS input_tokens,
                SUM(r.output_tokens) AS output_tokens,
                SUM(r.cached_tokens) AS cached_tokens,
                COALESCE(SUM(CASE WHEN r.input_tokens IS NULL THEN r.reserved_tokens END),0) AS unconfirmed_tokens
             FROM (SELECT rowid,* FROM memory_jobs ORDER BY rowid DESC LIMIT 50) j
             LEFT JOIN memory_reflection_requests r ON j.id=r.job_id
             GROUP BY j.rowid ORDER BY j.rowid DESC",
        )
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| {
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
                },
            );
        }
        Ok(MemorySnapshot {
            records,
            revisions: revisions
                .iter()
                .map(|r| serde_json::from_str(r.get::<&str, _>("body")))
                .collect::<std::result::Result<_, _>>()?,
            changes: changes
                .iter()
                .map(|r| serde_json::from_str(r.get::<&str, _>("body")))
                .collect::<std::result::Result<_, _>>()?,
            usages: usages
                .iter()
                .map(|r| serde_json::from_str(r.get::<&str, _>("body")))
                .collect::<std::result::Result<_, _>>()?,
            evidence,
            jobs,
            index_status,
        })
    }
}
fn scrub_with_secrets(input: &str, secrets: &[String]) -> String {
    let mut out = scrub(input);
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
}

fn validate(r: &MemoryRecord) -> Result<()> {
    if r.id.is_empty()
        || r.id.len() > 128
        || r.scope.is_empty()
        || r.title.trim().is_empty()
        || r.title.len() > 1024
        || r.content.len() > 64000
        || !r.confidence.is_finite()
        || !(0.0..=1.0).contains(&r.confidence)
        || !["active", "tentative", "conflict", "archived", "deleted"].contains(&r.status.as_str())
    {
        return Err(StoreError::Invalid("invalid memory record".into()));
    }
    if r.paths
        .iter()
        .any(|p| p.uri.is_empty() || p.uri.len() > 2048 || p.disclosure.len() > 4096)
        || r.scope_reason.len() > 8000
        || r.scope.len() > 4096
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
    if r.paths.len() > 32
        || r.source_ids.len() > 4096
        || r.related_ids.len() > 64
        || r.supersedes.len() > 64
    {
        return Err(StoreError::Invalid("too many memory relations".into()));
    }
    Ok(())
}
