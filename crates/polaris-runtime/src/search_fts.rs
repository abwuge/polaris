//! SQLite FTS5 full-text search index and queries for tasks and chat messages.
//!
//! Uses SQLite's built-in `trigram` tokenizer so both CJK (Chinese/Japanese/Korean)
//! substrings and English/code identifiers (`open_evidence`, `ws.rs`, etc.) match
//! in milliseconds across thousands of conversations. Queries containing only
//! 1-2 character terms fall back transparently to case-insensitive substring checks.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use chrono::{DateTime, Utc};
use polaris_core::{TaskId, TaskStatus};
use sqlx::{QueryBuilder, Row, Sqlite};
use uuid::Uuid;

use crate::autonomous::{
    AUTONOMOUS_KIND_ONBOARDING, DEFAULT_CYCLE_TITLE, DEFAULT_ONBOARDING_TITLE,
};
use crate::store::{parse_task_status, Result, StoreError, PUBLIC_GOAL_SQL};
use crate::Store;

const MAX_SEARCH_TERMS: usize = 8;
const DEFAULT_UI_SEARCH_LIMIT: usize = 30;
const MAX_UI_SEARCH_LIMIT: usize = 100;
const UI_EXCERPT_CHARS: usize = 160;
const SHORT_MESSAGE_SCAN_LIMIT: i64 = 4000;

/// Which field matched best for a conversation search hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationSearchMatchKind {
    Title,
    Goal,
    Workspace,
    Message,
}

impl ConversationSearchMatchKind {
    fn rank(self) -> u8 {
        match self {
            Self::Title => 0,
            Self::Goal => 1,
            Self::Message => 2,
            Self::Workspace => 3,
        }
    }
}

/// Filters and parameters for a human-UI cross-conversation search request.
#[derive(Debug, Clone)]
pub struct UiConversationSearch {
    pub query: String,
    pub workspace: Option<String>,
    pub status: Option<TaskStatus>,
    pub archived: Option<bool>,
    pub limit: usize,
}

/// One ranked conversation hit returned to the UI command palette.
#[derive(Debug, Clone)]
pub struct UiConversationSearchHit {
    pub task_id: TaskId,
    pub title: String,
    pub workspace: String,
    pub status: TaskStatus,
    pub archived: bool,
    pub updated_at: DateTime<Utc>,
    pub match_kind: ConversationSearchMatchKind,
    pub message_id: Option<Uuid>,
    pub message_kind: Option<String>,
    pub excerpt: Option<String>,
    pub message_match_count: u32,
}

/// Full-text search response page with total matched conversations and latency.
#[derive(Debug, Clone)]
pub struct UiConversationSearchPage {
    pub hits: Vec<UiConversationSearchHit>,
    pub total_matches: u32,
    pub elapsed_ms: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedSearchQuery {
    pub(crate) terms: Vec<String>,
    pub(crate) fts_match: Option<String>,
    pub(crate) short_terms: Vec<String>,
}

impl ParsedSearchQuery {
    pub(crate) fn parse(raw: &str) -> Self {
        let mut seen = HashSet::new();
        let mut terms = Vec::new();
        for part in raw.split_whitespace() {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_lowercase();
            if seen.insert(lower) {
                terms.push(trimmed.to_string());
                if terms.len() >= MAX_SEARCH_TERMS {
                    break;
                }
            }
        }

        let mut fts_parts = Vec::new();
        let mut short_terms = Vec::new();
        for term in &terms {
            if term.chars().count() >= 3 {
                fts_parts.push(fts5_quote_literal(term));
            } else {
                short_terms.push(term.clone());
            }
        }
        let fts_match = if fts_parts.is_empty() {
            None
        } else {
            Some(fts_parts.join(" "))
        };

        Self {
            terms,
            fts_match,
            short_terms,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

/// Quotes a literal substring for SQLite FTS5 `MATCH`.
pub(crate) fn fts5_quote_literal(term: &str) -> String {
    let escaped = term.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

/// Builds a single-phrase FTS5 `MATCH` expression when the raw query is at least
/// 3 Unicode scalar characters long (the trigram tokenizer minimum).
pub(crate) fn fts5_single_phrase(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.chars().count() >= 3 {
        Some(fts5_quote_literal(trimmed))
    } else {
        None
    }
}

struct TaskMetaRow {
    id: TaskId,
    title_raw: Option<String>,
    goal_text: String,
    workspace: String,
    status: TaskStatus,
    archived: bool,
    updated_at: DateTime<Utc>,
    autonomous: bool,
    autonomous_kind: Option<String>,
    has_owner: bool,
}

impl TaskMetaRow {
    fn from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Self> {
        let id_str: String = row.try_get("id")?;
        let id = TaskId(
            Uuid::parse_str(&id_str)
                .map_err(|e| StoreError::Invalid(format!("invalid task id {id_str}: {e}")))?,
        );
        let status_str: String = row.try_get("status")?;
        let updated_str: String = row.try_get("updated_at")?;
        let updated_at = DateTime::parse_from_rfc3339(&updated_str)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|e| StoreError::Invalid(format!("invalid updated_at {updated_str}: {e}")))?;
        let archived: i64 = row.try_get("archived")?;
        let autonomous: i64 = row.try_get("autonomous")?;
        let owner_task_id: Option<String> = row.try_get("owner_task_id")?;
        Ok(Self {
            id,
            title_raw: row.try_get("title")?,
            goal_text: row.try_get("goal_text")?,
            workspace: row.try_get("workspace")?,
            status: parse_task_status(&status_str)?,
            archived: archived != 0,
            updated_at,
            autonomous: autonomous != 0,
            autonomous_kind: row.try_get("autonomous_kind")?,
            has_owner: owner_task_id.is_some(),
        })
    }

    fn display_title(&self) -> String {
        if let Some(title) = self.title_raw.as_deref().map(str::trim) {
            if !title.is_empty() {
                return first_non_empty_line(title);
            }
        }
        let goal_line = first_non_empty_line(&self.goal_text);
        if !goal_line.is_empty() {
            return goal_line;
        }
        if self.autonomous && !self.has_owner {
            return match self.autonomous_kind.as_deref() {
                Some(AUTONOMOUS_KIND_ONBOARDING) => DEFAULT_ONBOARDING_TITLE.to_string(),
                _ => DEFAULT_CYCLE_TITLE.to_string(),
            };
        }
        String::new()
    }
}

struct MessageHitSummary {
    match_count: u32,
    representative_seq: i64,
}

impl Store {
    /// Creates FTS5 virtual tables (`tasks_fts`, `chat_messages_fts`), keeps them
    /// synchronized via SQLite triggers, and backfills existing rows once.
    pub(crate) async fn initialize_search_fts_schema(&self) -> Result<()> {
        let tasks_fts_existed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'tasks_fts')",
        )
        .fetch_one(&self.pool)
        .await?;
        let messages_fts_existed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chat_messages_fts')",
        )
        .fetch_one(&self.pool)
        .await?;

        let ddl_stmts = [
            "CREATE VIRTUAL TABLE IF NOT EXISTS tasks_fts USING fts5(
                task_id UNINDEXED,
                title,
                goal_text,
                workspace,
                tokenize = 'trigram'
            )",
            "CREATE VIRTUAL TABLE IF NOT EXISTS chat_messages_fts USING fts5(
                task_id UNINDEXED,
                message_id UNINDEXED,
                content,
                tokenize = 'trigram'
            )",
            "CREATE TRIGGER IF NOT EXISTS tasks_fts_ai AFTER INSERT ON tasks BEGIN
                INSERT INTO tasks_fts(rowid, task_id, title, goal_text, workspace)
                VALUES (
                    NEW.rowid,
                    NEW.id,
                    COALESCE(NEW.title, ''),
                    CASE WHEN NEW.owner_task_id IS NULL AND NEW.autonomous = 1
                         THEN COALESCE(NEW.display_goal, '')
                         ELSE COALESCE((SELECT g.text FROM goals g WHERE g.id = NEW.goal_id), '') END,
                    COALESCE(NEW.workspace, '')
                );
            END",
            "CREATE TRIGGER IF NOT EXISTS tasks_fts_au
             AFTER UPDATE OF title, workspace, display_goal, autonomous, owner_task_id, goal_id ON tasks BEGIN
                DELETE FROM tasks_fts WHERE rowid = OLD.rowid;
                INSERT INTO tasks_fts(rowid, task_id, title, goal_text, workspace)
                VALUES (
                    NEW.rowid,
                    NEW.id,
                    COALESCE(NEW.title, ''),
                    CASE WHEN NEW.owner_task_id IS NULL AND NEW.autonomous = 1
                         THEN COALESCE(NEW.display_goal, '')
                         ELSE COALESCE((SELECT g.text FROM goals g WHERE g.id = NEW.goal_id), '') END,
                    COALESCE(NEW.workspace, '')
                );
            END",
            "CREATE TRIGGER IF NOT EXISTS tasks_chat_messages_fts_bd BEFORE DELETE ON tasks BEGIN
                DELETE FROM chat_messages_fts
                WHERE rowid IN (SELECT seq FROM chat_messages WHERE task_id = OLD.id);
            END",
            "CREATE TRIGGER IF NOT EXISTS tasks_fts_ad AFTER DELETE ON tasks BEGIN
                DELETE FROM tasks_fts WHERE rowid = OLD.rowid;
            END",
            "CREATE TRIGGER IF NOT EXISTS goals_fts_au AFTER UPDATE OF text ON goals BEGIN
                DELETE FROM tasks_fts WHERE rowid IN (SELECT rowid FROM tasks WHERE goal_id = NEW.id);
                INSERT INTO tasks_fts(rowid, task_id, title, goal_text, workspace)
                SELECT
                    t.rowid,
                    t.id,
                    COALESCE(t.title, ''),
                    CASE WHEN t.owner_task_id IS NULL AND t.autonomous = 1
                         THEN COALESCE(t.display_goal, '')
                         ELSE COALESCE(NEW.text, '') END,
                    COALESCE(t.workspace, '')
                FROM tasks t
                WHERE t.goal_id = NEW.id;
            END",
            "CREATE TRIGGER IF NOT EXISTS chat_messages_fts_ai AFTER INSERT ON chat_messages
             WHEN length(COALESCE(json_extract(NEW.body, '$.content'), '')) > 0 BEGIN
                INSERT INTO chat_messages_fts(rowid, task_id, message_id, content)
                VALUES (NEW.seq, NEW.task_id, NEW.id, COALESCE(json_extract(NEW.body, '$.content'), ''));
            END",
            "CREATE TRIGGER IF NOT EXISTS chat_messages_fts_au
             AFTER UPDATE OF body, task_id, id ON chat_messages BEGIN
                DELETE FROM chat_messages_fts WHERE rowid = OLD.seq;
                INSERT INTO chat_messages_fts(rowid, task_id, message_id, content)
                SELECT NEW.seq, NEW.task_id, NEW.id, COALESCE(json_extract(NEW.body, '$.content'), '')
                WHERE length(COALESCE(json_extract(NEW.body, '$.content'), '')) > 0;
            END",
            "CREATE TRIGGER IF NOT EXISTS chat_messages_fts_ad AFTER DELETE ON chat_messages BEGIN
                DELETE FROM chat_messages_fts WHERE rowid = OLD.seq;
            END",
        ];

        for stmt in ddl_stmts {
            sqlx::query(stmt).execute(&self.pool).await?;
        }

        let needs_tasks_backfill = if !tasks_fts_existed {
            true
        } else {
            let has_tasks: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks LIMIT 1)")
                .fetch_one(&self.pool)
                .await?;
            let has_fts: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks_fts LIMIT 1)")
                    .fetch_one(&self.pool)
                    .await?;
            has_tasks && !has_fts
        };

        let needs_messages_backfill = if !messages_fts_existed {
            true
        } else {
            let has_msgs: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM chat_messages WHERE length(COALESCE(json_extract(body, '$.content'), '')) > 0 LIMIT 1)",
            )
            .fetch_one(&self.pool)
            .await?;
            let has_fts: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_messages_fts LIMIT 1)")
                    .fetch_one(&self.pool)
                    .await?;
            has_msgs && !has_fts
        };

        if needs_tasks_backfill || needs_messages_backfill {
            let mut tx = self.pool.begin().await?;
            if needs_tasks_backfill {
                sqlx::query("DELETE FROM tasks_fts")
                    .execute(&mut *tx)
                    .await?;
                let sql = format!(
                    "INSERT INTO tasks_fts(rowid, task_id, title, goal_text, workspace)
                     SELECT t.rowid, t.id, COALESCE(t.title, ''), COALESCE({PUBLIC_GOAL_SQL}, ''), COALESCE(t.workspace, '')
                     FROM tasks t
                     JOIN goals g ON g.id = t.goal_id"
                );
                sqlx::query(&sql).execute(&mut *tx).await?;
            }
            if needs_messages_backfill {
                sqlx::query("DELETE FROM chat_messages_fts")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "INSERT INTO chat_messages_fts(rowid, task_id, message_id, content)
                     SELECT m.seq, m.task_id, m.id, COALESCE(json_extract(m.body, '$.content'), '')
                     FROM chat_messages m
                     WHERE length(COALESCE(json_extract(m.body, '$.content'), '')) > 0",
                )
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
        }

        Ok(())
    }

    /// Full-text search across conversations (title, goal, workspace, and message
    /// bodies) with optional workspace, status, and archive filters for the UI.
    pub async fn search_ui_conversations(
        &self,
        params: UiConversationSearch,
    ) -> Result<UiConversationSearchPage> {
        let started = Instant::now();
        let limit = if params.limit == 0 {
            DEFAULT_UI_SEARCH_LIMIT
        } else {
            params.limit.min(MAX_UI_SEARCH_LIMIT)
        };
        let workspace = params
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let parsed = ParsedSearchQuery::parse(&params.query);

        if parsed.is_empty() {
            return self
                .list_filtered_conversations(workspace, params.status, params.archived, limit, started)
                .await;
        }

        // 1. Find task-metadata hits (title / goal / workspace).
        let meta_rows = self
            .query_task_metadata_hits(&parsed, workspace, params.status, params.archived)
            .await?;

        // 2. Find message-body hits grouped per task without touching full body JSON.
        let msg_summaries = self
            .query_message_hit_summaries(&parsed, workspace, params.status, params.archived)
            .await?;

        // 3. Load task metadata for tasks that matched only in message bodies.
        let mut tasks_by_id: HashMap<TaskId, TaskMetaRow> = HashMap::with_capacity(
            meta_rows.len().saturating_add(msg_summaries.len()),
        );
        let mut matched_meta_ids: HashSet<TaskId> = HashSet::with_capacity(meta_rows.len());
        for row in meta_rows {
            matched_meta_ids.insert(row.id);
            tasks_by_id.insert(row.id, row);
        }

        let missing_ids: Vec<TaskId> = msg_summaries
            .keys()
            .copied()
            .filter(|id| !tasks_by_id.contains_key(id))
            .collect();
        if !missing_ids.is_empty() {
            for row in self.load_task_meta_by_ids(&missing_ids).await? {
                tasks_by_id.insert(row.id, row);
            }
        }

        // 4. Classify match kind and rank all matched conversations.
        struct RankedCandidate {
            meta: TaskMetaRow,
            match_kind: ConversationSearchMatchKind,
            msg: Option<MessageHitSummary>,
        }

        let mut candidates = Vec::with_capacity(tasks_by_id.len());
        for (task_id, meta) in tasks_by_id {
            let msg = msg_summaries.get(&task_id).map(|m| MessageHitSummary {
                match_count: m.match_count,
                representative_seq: m.representative_seq,
            });
            let match_kind = classify_match_kind(
                &meta,
                &parsed.terms,
                matched_meta_ids.contains(&task_id),
                msg.is_some(),
            );
            candidates.push(RankedCandidate {
                meta,
                match_kind,
                msg,
            });
        }

        candidates.sort_by(|a, b| {
            a.match_kind
                .rank()
                .cmp(&b.match_kind.rank())
                .then_with(|| b.meta.updated_at.cmp(&a.meta.updated_at))
                .then_with(|| b.meta.id.0.cmp(&a.meta.id.0))
        });

        let total_matches = u32::try_from(candidates.len()).unwrap_or(u32::MAX);
        candidates.truncate(limit);

        // 5. Fetch representative message details & excerpts only for the final page.
        let rep_seqs: Vec<i64> = candidates
            .iter()
            .filter_map(|c| c.msg.as_ref().map(|m| m.representative_seq))
            .collect();
        let rep_messages = self.load_message_excerpts(&rep_seqs, &parsed.terms).await?;

        let mut hits = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let title = self.redact(&candidate.meta.display_title()).await;
            let (message_id, message_kind, excerpt, message_match_count) =
                if let Some(msg) = candidate.msg {
                    if let Some((id, kind, snippet)) = rep_messages.get(&msg.representative_seq) {
                        (
                            Some(*id),
                            Some(kind.clone()),
                            Some(snippet.clone()),
                            msg.match_count,
                        )
                    } else {
                        (None, None, None, msg.match_count)
                    }
                } else if candidate.match_kind == ConversationSearchMatchKind::Goal {
                    let goal_snippet =
                        build_search_excerpt(&candidate.meta.goal_text, &parsed.terms, UI_EXCERPT_CHARS);
                    let redacted = self.redact(&goal_snippet).await;
                    (None, None, (!redacted.is_empty()).then_some(redacted), 0)
                } else {
                    (None, None, None, 0)
                };

            hits.push(UiConversationSearchHit {
                task_id: candidate.meta.id,
                title,
                workspace: candidate.meta.workspace,
                status: candidate.meta.status,
                archived: candidate.meta.archived,
                updated_at: candidate.meta.updated_at,
                match_kind: candidate.match_kind,
                message_id,
                message_kind,
                excerpt,
                message_match_count,
            });
        }

        let elapsed_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        Ok(UiConversationSearchPage {
            hits,
            total_matches,
            elapsed_ms,
        })
    }

    async fn list_filtered_conversations(
        &self,
        workspace: Option<&str>,
        status: Option<TaskStatus>,
        archived: Option<bool>,
        limit: usize,
        started: Instant,
    ) -> Result<UiConversationSearchPage> {
        let mut count_qb = QueryBuilder::<Sqlite>::new(
            "SELECT COUNT(*) FROM tasks t LEFT JOIN task_archives a ON a.task_id = t.id WHERE NOT (t.autonomous = 1 AND t.autonomous_promoted = 0)",
        );
        push_task_filters(&mut count_qb, workspace, status, archived);
        let total_matches: i64 = count_qb.build_query_scalar().fetch_one(&self.pool).await?;

        let mut qb = QueryBuilder::<Sqlite>::new(format!(
            "SELECT t.id, t.title, {PUBLIC_GOAL_SQL} AS goal_text, t.workspace, t.status,
                    t.updated_at, COALESCE(t.autonomous, 0) AS autonomous, t.autonomous_kind,
                    t.owner_task_id, (a.archived_at IS NOT NULL) AS archived
             FROM tasks t
             JOIN goals g ON g.id = t.goal_id
             LEFT JOIN task_archives a ON a.task_id = t.id
             WHERE NOT (t.autonomous = 1 AND t.autonomous_promoted = 0)"
        ));
        push_task_filters(&mut qb, workspace, status, archived);
        qb.push(" ORDER BY t.updated_at DESC, t.id DESC LIMIT ");
        qb.push_bind(limit as i64);

        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut hits = Vec::with_capacity(rows.len());
        for row in rows {
            let meta = TaskMetaRow::from_row(&row)?;
            let title = self.redact(&meta.display_title()).await;
            hits.push(UiConversationSearchHit {
                task_id: meta.id,
                title,
                workspace: meta.workspace,
                status: meta.status,
                archived: meta.archived,
                updated_at: meta.updated_at,
                match_kind: ConversationSearchMatchKind::Title,
                message_id: None,
                message_kind: None,
                excerpt: None,
                message_match_count: 0,
            });
        }

        let elapsed_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        Ok(UiConversationSearchPage {
            hits,
            total_matches: u32::try_from(total_matches.max(0)).unwrap_or(u32::MAX),
            elapsed_ms,
        })
    }

    async fn query_task_metadata_hits(
        &self,
        parsed: &ParsedSearchQuery,
        workspace: Option<&str>,
        status: Option<TaskStatus>,
        archived: Option<bool>,
    ) -> Result<Vec<TaskMetaRow>> {
        let mut qb = QueryBuilder::<Sqlite>::new(format!(
            "SELECT t.id, t.title, {PUBLIC_GOAL_SQL} AS goal_text, t.workspace, t.status,
                    t.updated_at, COALESCE(t.autonomous, 0) AS autonomous, t.autonomous_kind,
                    t.owner_task_id, (a.archived_at IS NOT NULL) AS archived
             FROM "
        ));

        if let Some(fts_match) = &parsed.fts_match {
            qb.push(
                "tasks_fts
                 JOIN tasks t ON t.rowid = tasks_fts.rowid
                 JOIN goals g ON g.id = t.goal_id
                 LEFT JOIN task_archives a ON a.task_id = t.id
                 WHERE tasks_fts MATCH ",
            );
            qb.push_bind(fts_match.clone());
            qb.push(" AND NOT (t.autonomous = 1 AND t.autonomous_promoted = 0)");
            for short in &parsed.short_terms {
                push_task_term_instr(&mut qb, short);
            }
        } else {
            qb.push(
                "tasks t
                 JOIN goals g ON g.id = t.goal_id
                 LEFT JOIN task_archives a ON a.task_id = t.id
                 WHERE NOT (t.autonomous = 1 AND t.autonomous_promoted = 0)",
            );
            for short in &parsed.short_terms {
                push_task_term_instr(&mut qb, short);
            }
        }

        push_task_filters(&mut qb, workspace, status, archived);
        qb.push(" ORDER BY t.updated_at DESC, t.id DESC");

        let rows = qb.build().fetch_all(&self.pool).await?;
        rows.iter().map(TaskMetaRow::from_row).collect()
    }

    async fn query_message_hit_summaries(
        &self,
        parsed: &ParsedSearchQuery,
        workspace: Option<&str>,
        status: Option<TaskStatus>,
        archived: Option<bool>,
    ) -> Result<HashMap<TaskId, MessageHitSummary>> {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT m.task_id,
                    COUNT(*) AS match_count,
                    MAX(CASE WHEN m.kind != 'tool' THEN m.seq ELSE 0 END) AS best_non_tool_seq,
                    MAX(m.seq) AS latest_seq
             FROM ",
        );

        if let Some(fts_match) = &parsed.fts_match {
            qb.push(
                "chat_messages_fts
                 JOIN chat_messages m ON m.seq = chat_messages_fts.rowid
                 JOIN tasks t ON t.id = m.task_id
                 LEFT JOIN task_archives a ON a.task_id = t.id
                 WHERE chat_messages_fts MATCH ",
            );
            qb.push_bind(fts_match.clone());
            qb.push(" AND NOT (t.autonomous = 1 AND t.autonomous_promoted = 0)");
            for short in &parsed.short_terms {
                qb.push(" AND instr(lower(chat_messages_fts.content), lower(");
                qb.push_bind(short.clone());
                qb.push(")) > 0");
            }
            push_task_filters(&mut qb, workspace, status, archived);
            qb.push(" GROUP BY m.task_id");
        } else {
            // Short 1-2 char queries cannot use trigram FTS5 directly; cap scan to recent
            // messages so interactive typing remains responsive on huge histories.
            qb.push(
                "(SELECT m.seq, m.task_id, m.kind, m.body
                  FROM chat_messages m
                  JOIN tasks t ON t.id = m.task_id
                  LEFT JOIN task_archives a ON a.task_id = t.id
                  WHERE NOT (t.autonomous = 1 AND t.autonomous_promoted = 0)",
            );
            push_task_filters(&mut qb, workspace, status, archived);
            qb.push(" ORDER BY m.seq DESC LIMIT ");
            qb.push_bind(SHORT_MESSAGE_SCAN_LIMIT);
            qb.push(") m WHERE 1 = 1");
            for short in &parsed.short_terms {
                qb.push(" AND instr(lower(COALESCE(json_extract(m.body, '$.content'), '')), lower(");
                qb.push_bind(short.clone());
                qb.push(")) > 0");
            }
            qb.push(" GROUP BY m.task_id");
        }

        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut map = HashMap::with_capacity(rows.len());
        for row in rows {
            let task_id_str: String = row.try_get("task_id")?;
            let task_id = TaskId(
                Uuid::parse_str(&task_id_str)
                    .map_err(|e| StoreError::Invalid(format!("invalid task id {task_id_str}: {e}")))?,
            );
            let count: i64 = row.try_get("match_count")?;
            let best_non_tool: i64 = row.try_get("best_non_tool_seq")?;
            let latest: i64 = row.try_get("latest_seq")?;
            let representative_seq = if best_non_tool > 0 { best_non_tool } else { latest };
            map.insert(
                task_id,
                MessageHitSummary {
                    match_count: u32::try_from(count.max(0)).unwrap_or(u32::MAX),
                    representative_seq,
                },
            );
        }
        Ok(map)
    }

    async fn load_task_meta_by_ids(&self, ids: &[TaskId]) -> Result<Vec<TaskMetaRow>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut qb = QueryBuilder::<Sqlite>::new(format!(
            "SELECT t.id, t.title, {PUBLIC_GOAL_SQL} AS goal_text, t.workspace, t.status,
                    t.updated_at, COALESCE(t.autonomous, 0) AS autonomous, t.autonomous_kind,
                    t.owner_task_id, (a.archived_at IS NOT NULL) AS archived
             FROM tasks t
             JOIN goals g ON g.id = t.goal_id
             LEFT JOIN task_archives a ON a.task_id = t.id
             WHERE t.id IN ("
        ));
        let mut separated = qb.separated(", ");
        for id in ids {
            separated.push_bind(id.to_string());
        }
        qb.push(")");

        let rows = qb.build().fetch_all(&self.pool).await?;
        rows.iter().map(TaskMetaRow::from_row).collect()
    }

    async fn load_message_excerpts(
        &self,
        seqs: &[i64],
        terms: &[String],
    ) -> Result<HashMap<i64, (Uuid, String, String)>> {
        if seqs.is_empty() {
            return Ok(HashMap::new());
        }
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT seq, id, kind, COALESCE(json_extract(body, '$.content'), '') AS content
             FROM chat_messages
             WHERE seq IN (",
        );
        let mut separated = qb.separated(", ");
        for seq in seqs {
            separated.push_bind(*seq);
        }
        qb.push(")");

        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut map = HashMap::with_capacity(rows.len());
        for row in rows {
            let seq: i64 = row.try_get("seq")?;
            let id_str: String = row.try_get("id")?;
            let id = Uuid::parse_str(&id_str)
                .map_err(|e| StoreError::Invalid(format!("invalid message id {id_str}: {e}")))?;
            let kind: String = row.try_get("kind")?;
            let content: String = row.try_get("content")?;
            let snippet = build_search_excerpt(&content, terms, UI_EXCERPT_CHARS);
            let redacted = self.redact(&snippet).await;
            map.insert(seq, (id, kind, redacted));
        }
        Ok(map)
    }
}

fn push_task_filters(
    qb: &mut QueryBuilder<'_, Sqlite>,
    workspace: Option<&str>,
    status: Option<TaskStatus>,
    archived: Option<bool>,
) {
    if let Some(ws) = workspace {
        qb.push(" AND t.workspace = ");
        qb.push_bind(ws.to_string());
    }
    if let Some(st) = status {
        match st {
            TaskStatus::Running => {
                qb.push(" AND t.status IN ('running', 'pending')");
            }
            TaskStatus::Pending => {
                qb.push(" AND t.status = 'pending'");
            }
            TaskStatus::Succeeded => {
                qb.push(" AND t.status = 'succeeded'");
            }
            TaskStatus::Failed => {
                qb.push(" AND t.status = 'failed'");
            }
            TaskStatus::Halted => {
                qb.push(" AND t.status = 'halted'");
            }
            TaskStatus::Aborted => {
                qb.push(" AND t.status = 'aborted'");
            }
        }
    }
    if let Some(want_archived) = archived {
        if want_archived {
            qb.push(" AND a.archived_at IS NOT NULL");
        } else {
            qb.push(" AND a.archived_at IS NULL");
        }
    }
}

fn push_task_term_instr(qb: &mut QueryBuilder<'_, Sqlite>, term: &str) {
    let owned = term.to_string();
    qb.push(" AND (instr(lower(COALESCE(t.title, '')), lower(");
    qb.push_bind(owned.clone());
    qb.push(format!(")) > 0 OR instr(lower(COALESCE({PUBLIC_GOAL_SQL}, '')), lower("));
    qb.push_bind(owned.clone());
    qb.push(")) > 0 OR instr(lower(COALESCE(t.workspace, '')), lower(");
    qb.push_bind(owned);
    qb.push(")) > 0)");
}

fn contains_all_terms_ci(text: &str, terms: &[String]) -> bool {
    if text.is_empty() || terms.is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    terms.iter().all(|term| lower.contains(&term.to_lowercase()))
}

fn classify_match_kind(
    meta: &TaskMetaRow,
    terms: &[String],
    matched_meta: bool,
    has_message_hit: bool,
) -> ConversationSearchMatchKind {
    if let Some(title) = meta.title_raw.as_deref() {
        if contains_all_terms_ci(title, terms) {
            return ConversationSearchMatchKind::Title;
        }
    }
    if contains_all_terms_ci(&meta.goal_text, terms) {
        return ConversationSearchMatchKind::Goal;
    }
    if has_message_hit {
        return ConversationSearchMatchKind::Message;
    }
    if matched_meta {
        // Multi-term match across title + goal + workspace or workspace-only match.
        let title_or_goal = format!("{} {}", meta.title_raw.as_deref().unwrap_or(""), meta.goal_text);
        if contains_all_terms_ci(&title_or_goal, terms) {
            return ConversationSearchMatchKind::Goal;
        }
        return ConversationSearchMatchKind::Workspace;
    }
    ConversationSearchMatchKind::Message
}

fn first_non_empty_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// Builds a Unicode-safe single-line snippet centered around the earliest match.
pub(crate) fn build_search_excerpt(content: &str, terms: &[String], max_chars: usize) -> String {
    let mut clean: Vec<char> = Vec::new();
    let mut prev_ws = true;
    for ch in content.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                clean.push(' ');
                prev_ws = true;
            }
        } else {
            clean.push(ch);
            prev_ws = false;
        }
    }
    if clean.last() == Some(&' ') {
        clean.pop();
    }
    if clean.is_empty() || max_chars == 0 {
        return String::new();
    }
    if clean.len() <= max_chars {
        return clean.into_iter().collect();
    }

    // Build lowercase char stream with exact back-mapping to `clean` char indices.
    let mut lower_chars: Vec<char> = Vec::with_capacity(clean.len());
    let mut orig_indices: Vec<usize> = Vec::with_capacity(clean.len());
    for (idx, ch) in clean.iter().enumerate() {
        for lc in ch.to_lowercase() {
            lower_chars.push(lc);
            orig_indices.push(idx);
        }
    }

    let mut best_pos: Option<usize> = None;
    for term in terms {
        let needle: Vec<char> = term.to_lowercase().chars().collect();
        if needle.is_empty() || needle.len() > lower_chars.len() {
            continue;
        }
        if let Some(pos) = lower_chars
            .windows(needle.len())
            .position(|window| window == needle.as_slice())
        {
            let orig = orig_indices[pos];
            best_pos = Some(match best_pos {
                Some(prev) => prev.min(orig),
                None => orig,
            });
        }
    }

    let lead = max_chars * 3 / 10;
    let start = best_pos
        .map(|pos| pos.saturating_sub(lead))
        .unwrap_or(0)
        .min(clean.len().saturating_sub(max_chars));
    let end = (start + max_chars).min(clean.len());

    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    for ch in &clean[start..end] {
        out.push(*ch);
    }
    if end < clean.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::InitialImages;
    use polaris_core::{ChatKind, ChatMessage, ChatSender};
    use tempfile::tempdir;

    async fn test_store() -> (tempfile::TempDir, Store) {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("search.db")).await.unwrap();
        (dir, store)
    }

    async fn insert_chat(store: &Store, task_id: TaskId, kind: ChatKind, content: &str) -> Uuid {
        let id = Uuid::new_v4();
        let msg = ChatMessage {
            id,
            task_id,
            seq: 0,
            kind,
            sender: ChatSender::User,
            recipients: vec![],
            private: false,
            reply_to: None,
            quote: None,
            content: content.to_string(),
            images: vec![],
            artifacts: vec![],
            deliveries: vec![],
            tool: None,
            review_status: None,
            timestamp: Utc::now(),
        };
        let mut tx = store.pool.begin().await.unwrap();
        crate::chat::insert_message(&mut tx, msg).await.unwrap();
        tx.commit().await.unwrap();
        id
    }

    async fn create_test_task(store: &Store, goal: &str, workspace: &str) -> TaskId {
        let id = TaskId::new();
        store
            .create_submitted_task(
                id,
                &id.to_string(),
                goal.to_string(),
                workspace,
                true,
                TaskStatus::Pending,
                InitialImages::Pasted(&[]),
                None,
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn fts5_syncs_triggers_cjk_english_rename_archive_and_delete() {
        let (_dir, store) = test_store().await;
        let t1 = create_test_task(&store, "修复 ws.rs 质检回归测试", "/projects/polaris").await;
        let t2 = create_test_task(&store, "优化桌面端平滑重启链路", "/projects/polaris").await;
        let t3 = create_test_task(
            &store,
            "Fix MCP CORS preflight headers",
            "/projects/mcp-target-ops",
        )
        .await;

        let msg1 = insert_chat(
            &store,
            t1,
            ChatKind::Reply,
            "QA 默认 review_receipt_kib=0 采用引用模式，测试核验完整回执需走 open_evidence 接口读取",
        )
        .await;
        let _tool_msg = insert_chat(
            &store,
            t1,
            ChatKind::Tool,
            "ran open_evidence tool call in trace",
        )
        .await;
        let _msg2 = insert_chat(
            &store,
            t2,
            ChatKind::Delivery,
            "macOS 重启 polaris-ui 已统一改用 polaris-server update 协同重启",
        )
        .await;

        store.set_task_status(t1, TaskStatus::Succeeded).await.unwrap();
        store.set_task_status(t2, TaskStatus::Failed).await.unwrap();
        store.set_task_archived(t2, true).await.unwrap();
        store.set_task_status(t3, TaskStatus::Running).await.unwrap();

        // 1. English identifier search matches message body, prefers non-tool message, reports count=2.
        let res = store
            .search_ui_conversations(UiConversationSearch {
                query: "open_evidence".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].task_id, t1);
        assert_eq!(res.hits[0].match_kind, ConversationSearchMatchKind::Message);
        assert_eq!(res.hits[0].message_id, Some(msg1));
        assert_eq!(res.hits[0].message_match_count, 2);
        assert!(res.hits[0]
            .excerpt
            .as_deref()
            .unwrap_or_default()
            .contains("open_evidence"));

        // 2. CJK >= 3-char query uses FTS5 trigram across archived + active.
        let res_cjk = store
            .search_ui_conversations(UiConversationSearch {
                query: "平滑重启".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert_eq!(res_cjk.hits.len(), 1);
        assert_eq!(res_cjk.hits[0].task_id, t2);
        assert!(res_cjk.hits[0].archived);

        // 3. Short 2-char CJK query ("重启") falls back seamlessly.
        let res_short = store
            .search_ui_conversations(UiConversationSearch {
                query: "重启".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert_eq!(res_short.hits.len(), 1);
        assert_eq!(res_short.hits[0].task_id, t2);

        // 4. Workspace + status + archive filters.
        let res_ws = store
            .search_ui_conversations(UiConversationSearch {
                query: "".into(),
                workspace: Some("/projects/mcp-target-ops".into()),
                status: Some(TaskStatus::Running),
                archived: Some(false),
                limit: 20,
            })
            .await
            .unwrap();
        assert_eq!(res_ws.hits.len(), 1);
        assert_eq!(res_ws.hits[0].task_id, t3);

        // 5. Rename updates tasks_fts trigger immediately.
        store.rename_task(t3, "自定义全局面板标题").await.unwrap();
        let res_renamed = store
            .search_ui_conversations(UiConversationSearch {
                query: "全局面板".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert_eq!(res_renamed.hits.len(), 1);
        assert_eq!(res_renamed.hits[0].task_id, t3);
        assert_eq!(res_renamed.hits[0].match_kind, ConversationSearchMatchKind::Title);

        // 6. Deleting task cleans both tasks_fts and chat_messages_fts via triggers.
        store.delete_task(t1).await.unwrap();
        let after_delete = store
            .search_ui_conversations(UiConversationSearch {
                query: "open_evidence".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert!(after_delete.hits.is_empty());
        let orphan_msg_fts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM chat_messages_fts WHERE task_id = ?",
        )
        .bind(t1.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!(orphan_msg_fts, 0);
    }

    #[tokio::test]
    async fn fts5_handles_thousand_conversations_in_milliseconds() {
        let (_dir, store) = test_store().await;
        let now = Utc::now().to_rfc3339();
        let mut tx = store.pool.begin().await.unwrap();
        let mut target_task = None;
        for i in 0..1000u32 {
            let goal_id = Uuid::new_v4().to_string();
            let task_id = TaskId::new();
            let ws = if i % 2 == 0 {
                "/projects/polaris"
            } else {
                "/projects/other"
            };
            let goal = if i == 777 {
                "千级会话全量检索基准测试任务"
            } else {
                "常规历史会话任务记录用于验证大规模索引查询延迟"
            };
            sqlx::query("INSERT INTO goals(id, text, created_at) VALUES (?, ?, ?)")
                .bind(&goal_id)
                .bind(goal)
                .bind(&now)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO tasks(id, goal_id, status, workspace, created_at, updated_at)
                 VALUES (?, ?, 'succeeded', ?, ?, ?)",
            )
            .bind(task_id.to_string())
            .bind(&goal_id)
            .bind(ws)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .unwrap();

            for m in 0..3u32 {
                let body_content = if i == 777 && m == 2 {
                    "此处记录了唯一标识符 needle_trigram_benchmark_99182 与中文精确锚点「毫秒级全文索引」"
                } else {
                    "普通对话上下文内容包含一些常规说明文字、日志摘要与阶段性结论"
                };
                let body = serde_json::json!({
                    "id": Uuid::new_v4(),
                    "task_id": task_id,
                    "seq": 0,
                    "kind": "reply",
                    "sender": { "type": "user" },
                    "recipients": [],
                    "private": false,
                    "reply_to": null,
                    "quote": null,
                    "content": body_content,
                    "images": [],
                    "files": [],
                    "deliveries": [],
                    "tool": null,
                    "timestamp": now,
                })
                .to_string();
                sqlx::query(
                    "INSERT INTO chat_messages(id, task_id, kind, sender_type, sender_role, private, reply_to, recipient_count, body)
                     VALUES (?, ?, 'reply', 'user', NULL, 0, NULL, 0, ?)",
                )
                .bind(Uuid::new_v4().to_string())
                .bind(task_id.to_string())
                .bind(body)
                .execute(&mut *tx)
                .await
                .unwrap();
            }
            if i == 777 {
                target_task = Some(task_id);
            }
        }
        tx.commit().await.unwrap();

        let res = store
            .search_ui_conversations(UiConversationSearch {
                query: "needle_trigram_benchmark_99182".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 30,
            })
            .await
            .unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].task_id, target_task.unwrap());
        assert!(
            res.elapsed_ms < 250,
            "expected fast FTS5 search on 1,000 conversations / 3,000 messages, got {}ms",
            res.elapsed_ms
        );

        let res_cjk = store
            .search_ui_conversations(UiConversationSearch {
                query: "毫秒级全文索引".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 30,
            })
            .await
            .unwrap();
        assert_eq!(res_cjk.hits.len(), 1);
        assert_eq!(res_cjk.hits[0].task_id, target_task.unwrap());
    }

    #[tokio::test]
    async fn fts5_backfills_existing_database_on_reopen() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("legacy.db");
        let task_id = {
            let store = Store::open(&db_path).await.unwrap();
            let t = create_test_task(&store, "历史旧库回填验证任务", "/projects/polaris").await;
            insert_chat(
                &store,
                t,
                ChatKind::Reply,
                "旧库中已有历史消息正文 legacy_backfill_token_77",
            )
            .await;
            // Simulate a database created before FTS5 existed.
            sqlx::query("DROP TRIGGER IF EXISTS tasks_fts_ai").execute(&store.pool).await.unwrap();
            sqlx::query("DROP TRIGGER IF EXISTS tasks_fts_au").execute(&store.pool).await.unwrap();
            sqlx::query("DROP TRIGGER IF EXISTS tasks_fts_ad").execute(&store.pool).await.unwrap();
            sqlx::query("DROP TRIGGER IF EXISTS tasks_chat_messages_fts_bd").execute(&store.pool).await.unwrap();
            sqlx::query("DROP TRIGGER IF EXISTS goals_fts_au").execute(&store.pool).await.unwrap();
            sqlx::query("DROP TRIGGER IF EXISTS chat_messages_fts_ai").execute(&store.pool).await.unwrap();
            sqlx::query("DROP TRIGGER IF EXISTS chat_messages_fts_au").execute(&store.pool).await.unwrap();
            sqlx::query("DROP TRIGGER IF EXISTS chat_messages_fts_ad").execute(&store.pool).await.unwrap();
            sqlx::query("DROP TABLE IF EXISTS tasks_fts").execute(&store.pool).await.unwrap();
            sqlx::query("DROP TABLE IF EXISTS chat_messages_fts").execute(&store.pool).await.unwrap();
            t
        };

        let reopened = Store::open(&db_path).await.unwrap();
        let res = reopened
            .search_ui_conversations(UiConversationSearch {
                query: "legacy_backfill_token_77".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].task_id, task_id);

        let res_title = reopened
            .search_ui_conversations(UiConversationSearch {
                query: "历史旧库回填".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(res_title.hits.len(), 1);
        assert_eq!(res_title.hits[0].task_id, task_id);
    }

    #[test]
    fn excerpt_handles_multibyte_cjk_and_turkish_case_safely() {
        // 'İ'.to_lowercase() expands 1 char to 2 chars; verify orig_indices stays exact.
        let text = format!(
            "{}İİİ_ANCHOR_MATCH{}",
            "中".repeat(120),
            "文".repeat(120)
        );
        let snippet = build_search_excerpt(&text, &["anchor_match".into()], 60);
        assert!(snippet.contains("İİİ_ANCHOR_MATCH"));
        assert!(snippet.starts_with('…'));
        assert!(snippet.ends_with('…'));
    }
}
