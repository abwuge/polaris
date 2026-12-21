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
const SQLITE_BIND_BATCH_SIZE: usize = 500;
const DEFAULT_UI_SEARCH_LIMIT: usize = 30;
const MAX_UI_SEARCH_LIMIT: usize = 100;
const UI_EXCERPT_CHARS: usize = 160;
const SHORT_MESSAGE_SCAN_LIMIT: i64 = 4000;

/// Matches `!crate::autonomous::is_background_autonomous(...)` so UI global
/// search and filtered listings share the exact same visibility rules as the
/// primary sidebar: hide unpromoted background patrol cycles (and their
/// unpromoted dispatched children), while keeping user onboarding alignments
/// and promoted autonomous sessions visible.
const UI_VISIBLE_TASK_SQL: &str = "NOT (
    COALESCE(t.autonomous, 0) = 1
    AND COALESCE(t.autonomous_promoted, 0) = 0
    AND (
        trim(COALESCE(t.autonomous_kind, '')) = 'cycle'
        OR (
            trim(COALESCE(t.autonomous_kind, '')) NOT IN ('onboarding', 'cycle')
            AND instr(ltrim(COALESCE(g.text, ''), char(9, 10, 11, 12, 13, 32)), '[AUTONOMOUS_CYCLE]') = 1
        )
    )
)";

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
}

impl ParsedSearchQuery {
    pub(crate) fn parse(raw: &str) -> Self {
        let mut seen = HashSet::new();
        let mut terms = Vec::new();
        for part in raw.split_whitespace() {
            let cleaned = strip_control_chars(part);
            let trimmed = cleaned.trim();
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

        Self { terms }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

fn strip_control_chars(raw: &str) -> String {
    raw.chars().filter(|ch| !ch.is_control()).collect()
}

/// Quotes a literal substring for SQLite FTS5 `MATCH`, stripping dangerous
/// control characters (including NUL `\0`) and escaping embedded quotes.
pub(crate) fn fts5_quote_literal(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 2);
    out.push('"');
    for ch in term.chars() {
        if ch.is_control() {
            continue;
        }
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Builds a single-phrase FTS5 `MATCH` expression when the raw query has no
/// control characters and is at least 3 Unicode scalar characters long (the
/// trigram tokenizer minimum).
pub(crate) fn fts5_single_phrase(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return None;
    }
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

#[derive(Debug, Clone, Copy)]
struct MessageHitSummary {
    match_count: u32,
    representative_seq: i64,
}

#[derive(Debug, Clone, Copy)]
struct MessageMatchHit {
    task_id: TaskId,
    seq: i64,
    non_tool: bool,
}

#[derive(Debug, Clone, Copy)]
struct MessageCandidateScore {
    term_mask: u8,
    non_tool: bool,
}

impl Store {
    /// Creates FTS5 virtual tables (`tasks_fts`, `chat_messages_fts`), keeps them
    /// synchronized via SQLite triggers that survive `VACUUM`, and heals missing
    /// or drifted index rows inside a transaction on open.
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

        let table_stmts = [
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
        ];
        for stmt in table_stmts {
            sqlx::query(stmt).execute(&self.pool).await?;
        }

        // Recreate task triggers using `task_id` instead of implicit `tasks.rowid`
        // so `VACUUM` cannot misalign or corrupt trigger updates/deletes.
        let trigger_stmts = [
            "DROP TRIGGER IF EXISTS tasks_fts_ai",
            "DROP TRIGGER IF EXISTS tasks_fts_au",
            "DROP TRIGGER IF EXISTS tasks_fts_ad",
            "DROP TRIGGER IF EXISTS goals_fts_au",
            "CREATE TRIGGER tasks_fts_ai AFTER INSERT ON tasks BEGIN
                INSERT INTO tasks_fts(task_id, title, goal_text, workspace)
                VALUES (
                    NEW.id,
                    COALESCE(NEW.title, ''),
                    CASE WHEN NEW.owner_task_id IS NULL AND NEW.autonomous = 1
                         THEN COALESCE(NEW.display_goal, '')
                         ELSE COALESCE((SELECT g.text FROM goals g WHERE g.id = NEW.goal_id), '') END,
                    COALESCE(NEW.workspace, '')
                );
            END",
            "CREATE TRIGGER tasks_fts_au
             AFTER UPDATE OF title, workspace, display_goal, autonomous, owner_task_id, goal_id ON tasks BEGIN
                DELETE FROM tasks_fts WHERE task_id = OLD.id;
                INSERT INTO tasks_fts(task_id, title, goal_text, workspace)
                VALUES (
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
            "CREATE TRIGGER tasks_fts_ad AFTER DELETE ON tasks BEGIN
                DELETE FROM tasks_fts WHERE task_id = OLD.id;
            END",
            "CREATE TRIGGER goals_fts_au AFTER UPDATE OF text ON goals BEGIN
                DELETE FROM tasks_fts WHERE task_id IN (SELECT id FROM tasks WHERE goal_id = NEW.id);
                INSERT INTO tasks_fts(task_id, title, goal_text, workspace)
                SELECT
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
        let mut trigger_tx = self.pool.begin().await?;
        for stmt in trigger_stmts {
            sqlx::query(stmt).execute(&mut *trigger_tx).await?;
        }
        trigger_tx.commit().await?;

        let needs_tasks_backfill = if !tasks_fts_existed {
            true
        } else {
            let tasks_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
                .fetch_one(&self.pool)
                .await?;
            let fts_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks_fts")
                .fetch_one(&self.pool)
                .await?;
            if tasks_count != fts_count {
                true
            } else {
                let aligned_count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(DISTINCT f.task_id)
                     FROM tasks_fts f
                     JOIN tasks t ON t.id = f.task_id",
                )
                .fetch_one(&self.pool)
                .await?;
                aligned_count != tasks_count
            }
        };

        let needs_messages_backfill = if !messages_fts_existed {
            true
        } else {
            let expected_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)
                 FROM chat_messages
                 WHERE length(COALESCE(json_extract(body, '$.content'), '')) > 0",
            )
            .fetch_one(&self.pool)
            .await?;
            let fts_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_messages_fts")
                .fetch_one(&self.pool)
                .await?;
            if expected_count != fts_count {
                true
            } else {
                let aligned_count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*)
                     FROM chat_messages_fts f
                     JOIN chat_messages m ON m.seq = f.rowid
                     WHERE f.task_id = m.task_id
                       AND f.message_id = m.id
                       AND length(COALESCE(json_extract(m.body, '$.content'), '')) > 0",
                )
                .fetch_one(&self.pool)
                .await?;
                aligned_count != expected_count
            }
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
    ///
    /// Multi-term queries intersect across fields and messages: a conversation
    /// matches when every query term matches its metadata (title/goal/workspace)
    /// or at least one of its messages.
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

        let mut tasks_by_id: HashMap<TaskId, TaskMetaRow> = HashMap::new();
        let mut matched_meta_ids: HashSet<TaskId> = HashSet::new();
        let mut msg_summaries: HashMap<TaskId, MessageHitSummary> = HashMap::new();
        let matched_task_ids: HashSet<TaskId>;

        if parsed.terms.len() == 1 {
            let term = &parsed.terms[0];
            let meta_rows = self
                .query_single_term_metadata_hits(term, workspace, params.status, params.archived)
                .await?;
            let summaries = self
                .query_single_term_message_summaries(
                    term,
                    workspace,
                    params.status,
                    params.archived,
                )
                .await?;

            let mut all_ids =
                HashSet::with_capacity(meta_rows.len().saturating_add(summaries.len()));
            for row in meta_rows {
                all_ids.insert(row.id);
                matched_meta_ids.insert(row.id);
                tasks_by_id.insert(row.id, row);
            }
            for &task_id in summaries.keys() {
                all_ids.insert(task_id);
            }
            msg_summaries = summaries;
            matched_task_ids = all_ids;
        } else {
            // Evaluate FTS5 trigram terms first to prune candidates rapidly, then
            // ASCII short terms, then non-ASCII Unicode short terms.
            let mut ordered_terms: Vec<(usize, &str)> = parsed
                .terms
                .iter()
                .enumerate()
                .map(|(idx, term)| (idx, term.as_str()))
                .collect();
            ordered_terms.sort_by_key(|(idx, term)| (term_eval_priority(term), *idx));

            let mut candidate_tasks: Option<HashSet<TaskId>> = None;
            let mut meta_mask_by_task: HashMap<TaskId, u8> = HashMap::new();
            let mut msg_hits_by_task: HashMap<TaskId, HashMap<i64, MessageCandidateScore>> =
                HashMap::new();

            for (term_idx, term) in ordered_terms {
                let bit = 1u8 << term_idx;
                let term_meta_ids = self
                    .collect_term_metadata_task_ids(
                        term,
                        candidate_tasks.as_ref(),
                        &mut tasks_by_id,
                        workspace,
                        params.status,
                        params.archived,
                    )
                    .await?;
                let term_msg_hits = self
                    .query_term_message_hits(
                        term,
                        candidate_tasks.as_ref(),
                        workspace,
                        params.status,
                        params.archived,
                    )
                    .await?;

                let mut term_tasks: HashSet<TaskId> =
                    HashSet::with_capacity(term_meta_ids.len().saturating_add(term_msg_hits.len()));
                term_tasks.extend(term_meta_ids.iter().copied());
                for hit in &term_msg_hits {
                    term_tasks.insert(hit.task_id);
                }

                match &mut candidate_tasks {
                    None => candidate_tasks = Some(term_tasks),
                    Some(existing) => existing.retain(|id| term_tasks.contains(id)),
                }

                let active = candidate_tasks
                    .as_ref()
                    .expect("candidate_tasks initialized above");
                if active.is_empty() {
                    let elapsed_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
                    return Ok(UiConversationSearchPage {
                        hits: Vec::new(),
                        total_matches: 0,
                        elapsed_ms,
                    });
                }

                for task_id in term_meta_ids {
                    if active.contains(&task_id) {
                        *meta_mask_by_task.entry(task_id).or_insert(0) |= bit;
                    }
                }
                for hit in term_msg_hits {
                    if active.contains(&hit.task_id) {
                        let entry = msg_hits_by_task
                            .entry(hit.task_id)
                            .or_default()
                            .entry(hit.seq)
                            .or_insert(MessageCandidateScore {
                                term_mask: 0,
                                non_tool: hit.non_tool,
                            });
                        entry.term_mask |= bit;
                    }
                }

                meta_mask_by_task.retain(|id, _| active.contains(id));
                msg_hits_by_task.retain(|id, _| active.contains(id));
            }

            let all_mask = ((1u16 << parsed.terms.len()) - 1) as u8;
            let final_ids = candidate_tasks.unwrap_or_default();
            for &task_id in &final_ids {
                if meta_mask_by_task.get(&task_id).copied().unwrap_or(0) == all_mask {
                    matched_meta_ids.insert(task_id);
                }
                if let Some(per_msg) = msg_hits_by_task.get(&task_id) {
                    if let Some((&best_seq, _)) = per_msg.iter().max_by_key(|(&seq, score)| {
                        (score.term_mask.count_ones(), score.non_tool, seq)
                    }) {
                        msg_summaries.insert(
                            task_id,
                            MessageHitSummary {
                                match_count: u32::try_from(per_msg.len()).unwrap_or(u32::MAX),
                                representative_seq: best_seq,
                            },
                        );
                    }
                }
            }
            matched_task_ids = final_ids;
        }

        if matched_task_ids.is_empty() {
            let elapsed_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
            return Ok(UiConversationSearchPage {
                hits: Vec::new(),
                total_matches: 0,
                elapsed_ms,
            });
        }

        // Load task metadata in safe SQLite bind batches for any matched tasks not yet loaded.
        let missing_ids: Vec<TaskId> = matched_task_ids
            .iter()
            .copied()
            .filter(|id| !tasks_by_id.contains_key(id))
            .collect();
        if !missing_ids.is_empty() {
            for row in self.load_task_meta_by_ids(&missing_ids).await? {
                tasks_by_id.insert(row.id, row);
            }
        }

        // Classify match kind and rank all matched conversations.
        struct RankedCandidate {
            meta: TaskMetaRow,
            match_kind: ConversationSearchMatchKind,
            msg: Option<MessageHitSummary>,
        }

        let mut candidates = Vec::with_capacity(matched_task_ids.len());
        for task_id in matched_task_ids {
            let Some(meta) = tasks_by_id.remove(&task_id) else {
                continue;
            };
            let msg = msg_summaries.get(&task_id).copied();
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

        // Fetch representative message details & excerpts only for the final page.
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
        let mut count_qb = QueryBuilder::<Sqlite>::new(format!(
            "SELECT COUNT(*)
             FROM tasks t
             JOIN goals g ON g.id = t.goal_id
             LEFT JOIN task_archives a ON a.task_id = t.id
             WHERE {UI_VISIBLE_TASK_SQL}"
        ));
        push_task_filters(&mut count_qb, workspace, status, archived);
        let total_matches: i64 = count_qb.build_query_scalar().fetch_one(&self.pool).await?;

        let mut qb = QueryBuilder::<Sqlite>::new(format!(
            "SELECT t.id, t.title, {PUBLIC_GOAL_SQL} AS goal_text, t.workspace, t.status,
                    t.updated_at, COALESCE(t.autonomous, 0) AS autonomous, t.autonomous_kind,
                    t.owner_task_id, (a.archived_at IS NOT NULL) AS archived
             FROM tasks t
             JOIN goals g ON g.id = t.goal_id
             LEFT JOIN task_archives a ON a.task_id = t.id
             WHERE {UI_VISIBLE_TASK_SQL}"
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

    async fn query_single_term_metadata_hits(
        &self,
        term: &str,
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

        let needs_rust_ci_filter = if is_fts_term(term) {
            qb.push(
                "tasks_fts
                 JOIN tasks t ON t.id = tasks_fts.task_id
                 JOIN goals g ON g.id = t.goal_id
                 LEFT JOIN task_archives a ON a.task_id = t.id
                 WHERE tasks_fts MATCH ",
            );
            qb.push_bind(fts5_quote_literal(term));
            qb.push(format!(" AND {UI_VISIBLE_TASK_SQL}"));
            false
        } else if term.is_ascii() {
            qb.push(format!(
                "tasks t
                 JOIN goals g ON g.id = t.goal_id
                 LEFT JOIN task_archives a ON a.task_id = t.id
                 WHERE {UI_VISIBLE_TASK_SQL}"
            ));
            push_task_term_instr(&mut qb, term);
            false
        } else {
            // SQLite's built-in lower() only folds ASCII A-Z; match non-ASCII
            // 1-2 char Unicode terms accurately in Rust.
            qb.push(format!(
                "tasks t
                 JOIN goals g ON g.id = t.goal_id
                 LEFT JOIN task_archives a ON a.task_id = t.id
                 WHERE {UI_VISIBLE_TASK_SQL}"
            ));
            true
        };

        push_task_filters(&mut qb, workspace, status, archived);
        qb.push(" ORDER BY t.updated_at DESC, t.id DESC");

        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        let needle_lower = needs_rust_ci_filter.then(|| term.to_lowercase());
        for row in &rows {
            let meta = TaskMetaRow::from_row(row)?;
            if let Some(needle) = needle_lower.as_deref() {
                if !meta_contains_term_ci(&meta, needle) {
                    continue;
                }
            }
            out.push(meta);
        }
        Ok(out)
    }

    async fn collect_term_metadata_task_ids(
        &self,
        term: &str,
        allowed: Option<&HashSet<TaskId>>,
        tasks_by_id: &mut HashMap<TaskId, TaskMetaRow>,
        workspace: Option<&str>,
        status: Option<TaskStatus>,
        archived: Option<bool>,
    ) -> Result<HashSet<TaskId>> {
        if !is_fts_term(term) {
            if let Some(allowed_ids) = allowed {
                let missing: Vec<TaskId> = allowed_ids
                    .iter()
                    .copied()
                    .filter(|id| !tasks_by_id.contains_key(id))
                    .collect();
                if !missing.is_empty() {
                    for meta in self.load_task_meta_by_ids(&missing).await? {
                        tasks_by_id.insert(meta.id, meta);
                    }
                }
                let needle_lower = term.to_lowercase();
                let mut matched = HashSet::new();
                for id in allowed_ids {
                    if let Some(meta) = tasks_by_id.get(id) {
                        if meta_contains_term_ci(meta, &needle_lower) {
                            matched.insert(*id);
                        }
                    }
                }
                return Ok(matched);
            }
        }

        let rows = self
            .query_single_term_metadata_hits(term, workspace, status, archived)
            .await?;
        let mut matched = HashSet::with_capacity(rows.len());
        for meta in rows {
            if let Some(allowed_ids) = allowed {
                if !allowed_ids.contains(&meta.id) {
                    continue;
                }
            }
            matched.insert(meta.id);
            tasks_by_id.entry(meta.id).or_insert(meta);
        }
        Ok(matched)
    }

    async fn query_single_term_message_summaries(
        &self,
        term: &str,
        workspace: Option<&str>,
        status: Option<TaskStatus>,
        archived: Option<bool>,
    ) -> Result<HashMap<TaskId, MessageHitSummary>> {
        if !is_fts_term(term) && !term.is_ascii() {
            let hits = self
                .query_term_message_hits(term, None, workspace, status, archived)
                .await?;
            let mut per_task: HashMap<TaskId, (u32, i64, i64)> = HashMap::new();
            for hit in hits {
                let entry = per_task.entry(hit.task_id).or_insert((0, 0, 0));
                entry.0 = entry.0.saturating_add(1);
                if hit.non_tool {
                    entry.1 = entry.1.max(hit.seq);
                }
                entry.2 = entry.2.max(hit.seq);
            }
            return Ok(per_task
                .into_iter()
                .map(|(task_id, (count, best_non_tool, latest))| {
                    let representative_seq = if best_non_tool > 0 {
                        best_non_tool
                    } else {
                        latest
                    };
                    (
                        task_id,
                        MessageHitSummary {
                            match_count: count,
                            representative_seq,
                        },
                    )
                })
                .collect());
        }

        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT m.task_id,
                    COUNT(*) AS match_count,
                    MAX(CASE WHEN m.kind != 'tool' THEN m.seq ELSE 0 END) AS best_non_tool_seq,
                    MAX(m.seq) AS latest_seq
             FROM ",
        );

        if is_fts_term(term) {
            qb.push(
                "chat_messages_fts
                 JOIN chat_messages m ON m.seq = chat_messages_fts.rowid
                 JOIN tasks t ON t.id = m.task_id
                 JOIN goals g ON g.id = t.goal_id
                 LEFT JOIN task_archives a ON a.task_id = t.id
                 WHERE chat_messages_fts MATCH ",
            );
            qb.push_bind(fts5_quote_literal(term));
            qb.push(format!(" AND {UI_VISIBLE_TASK_SQL}"));
            push_task_filters(&mut qb, workspace, status, archived);
            qb.push(" GROUP BY m.task_id");
        } else {
            // Short 1-2 char ASCII queries cannot use trigram FTS5 directly; cap scan to recent
            // messages so interactive typing remains responsive on huge histories.
            qb.push(format!(
                "(SELECT m.seq, m.task_id, m.kind, m.body
                  FROM chat_messages m
                  JOIN tasks t ON t.id = m.task_id
                  JOIN goals g ON g.id = t.goal_id
                  LEFT JOIN task_archives a ON a.task_id = t.id
                  WHERE {UI_VISIBLE_TASK_SQL}"
            ));
            push_task_filters(&mut qb, workspace, status, archived);
            qb.push(" ORDER BY m.seq DESC LIMIT ");
            qb.push_bind(SHORT_MESSAGE_SCAN_LIMIT);
            qb.push(") m WHERE instr(lower(COALESCE(json_extract(m.body, '$.content'), '')), lower(");
            qb.push_bind(term.to_string());
            qb.push(")) > 0 GROUP BY m.task_id");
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

    async fn query_term_message_hits(
        &self,
        term: &str,
        allowed: Option<&HashSet<TaskId>>,
        workspace: Option<&str>,
        status: Option<TaskStatus>,
        archived: Option<bool>,
    ) -> Result<Vec<MessageMatchHit>> {
        if is_fts_term(term) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "SELECT m.task_id, m.seq, (m.kind != 'tool') AS non_tool
                 FROM chat_messages_fts
                 JOIN chat_messages m ON m.seq = chat_messages_fts.rowid
                 JOIN tasks t ON t.id = m.task_id
                 JOIN goals g ON g.id = t.goal_id
                 LEFT JOIN task_archives a ON a.task_id = t.id
                 WHERE chat_messages_fts MATCH ",
            );
            qb.push_bind(fts5_quote_literal(term));
            qb.push(format!(" AND {UI_VISIBLE_TASK_SQL}"));
            push_task_filters(&mut qb, workspace, status, archived);

            let rows = qb.build().fetch_all(&self.pool).await?;
            let mut hits = Vec::with_capacity(rows.len());
            for row in rows {
                let task_id_str: String = row.try_get("task_id")?;
                let task_id = TaskId(Uuid::parse_str(&task_id_str).map_err(|e| {
                    StoreError::Invalid(format!("invalid task id {task_id_str}: {e}"))
                })?);
                if let Some(allowed_ids) = allowed {
                    if !allowed_ids.contains(&task_id) {
                        continue;
                    }
                }
                let seq: i64 = row.try_get("seq")?;
                let non_tool: i64 = row.try_get("non_tool")?;
                hits.push(MessageMatchHit {
                    task_id,
                    seq,
                    non_tool: non_tool != 0,
                });
            }
            return Ok(hits);
        }

        // Short term (1-2 chars): when narrowed by prior terms, query only messages
        // belonging to those candidate tasks in safe SQLite bind batches.
        if let Some(allowed_ids) = allowed {
            if allowed_ids.is_empty() {
                return Ok(Vec::new());
            }
            let ids: Vec<TaskId> = allowed_ids.iter().copied().collect();
            let needle_lower = (!term.is_ascii()).then(|| term.to_lowercase());
            let mut hits = Vec::new();
            for chunk in ids.chunks(SQLITE_BIND_BATCH_SIZE) {
                let mut qb = if term.is_ascii() {
                    QueryBuilder::<Sqlite>::new(
                        "SELECT m.task_id, m.seq, (m.kind != 'tool') AS non_tool
                         FROM chat_messages m
                         WHERE m.task_id IN (",
                    )
                } else {
                    QueryBuilder::<Sqlite>::new(
                        "SELECT m.task_id, m.seq, (m.kind != 'tool') AS non_tool,
                                COALESCE(json_extract(m.body, '$.content'), '') AS content
                         FROM chat_messages m
                         WHERE m.task_id IN (",
                    )
                };
                let mut separated = qb.separated(", ");
                for id in chunk {
                    separated.push_bind(id.to_string());
                }
                qb.push(")");
                if term.is_ascii() {
                    qb.push(" AND instr(lower(COALESCE(json_extract(m.body, '$.content'), '')), lower(");
                    qb.push_bind(term.to_string());
                    qb.push(")) > 0");
                } else {
                    qb.push(" AND length(COALESCE(json_extract(m.body, '$.content'), '')) > 0");
                }

                let rows = qb.build().fetch_all(&self.pool).await?;
                for row in rows {
                    if let Some(needle) = needle_lower.as_deref() {
                        let content: String = row.try_get("content")?;
                        if !contains_ci(&content, needle) {
                            continue;
                        }
                    }
                    let task_id_str: String = row.try_get("task_id")?;
                    let task_id = TaskId(Uuid::parse_str(&task_id_str).map_err(|e| {
                        StoreError::Invalid(format!("invalid task id {task_id_str}: {e}"))
                    })?);
                    let seq: i64 = row.try_get("seq")?;
                    let non_tool: i64 = row.try_get("non_tool")?;
                    hits.push(MessageMatchHit {
                        task_id,
                        seq,
                        non_tool: non_tool != 0,
                    });
                }
            }
            return Ok(hits);
        }

        // Unconstrained short term: scan recent visible messages up to SHORT_MESSAGE_SCAN_LIMIT.
        let mut qb = if term.is_ascii() {
            QueryBuilder::<Sqlite>::new(format!(
                "SELECT m.task_id, m.seq, (m.kind != 'tool') AS non_tool
                 FROM (
                     SELECT m.seq, m.task_id, m.kind, m.body
                     FROM chat_messages m
                     JOIN tasks t ON t.id = m.task_id
                     JOIN goals g ON g.id = t.goal_id
                     LEFT JOIN task_archives a ON a.task_id = t.id
                     WHERE {UI_VISIBLE_TASK_SQL}"
            ))
        } else {
            QueryBuilder::<Sqlite>::new(format!(
                "SELECT m.task_id, m.seq, (m.kind != 'tool') AS non_tool,
                        COALESCE(json_extract(m.body, '$.content'), '') AS content
                 FROM chat_messages m
                 JOIN tasks t ON t.id = m.task_id
                 JOIN goals g ON g.id = t.goal_id
                 LEFT JOIN task_archives a ON a.task_id = t.id
                 WHERE {UI_VISIBLE_TASK_SQL}
                   AND length(COALESCE(json_extract(m.body, '$.content'), '')) > 0"
            ))
        };
        push_task_filters(&mut qb, workspace, status, archived);
        qb.push(" ORDER BY m.seq DESC LIMIT ");
        qb.push_bind(SHORT_MESSAGE_SCAN_LIMIT);
        if term.is_ascii() {
            qb.push(") m WHERE instr(lower(COALESCE(json_extract(m.body, '$.content'), '')), lower(");
            qb.push_bind(term.to_string());
            qb.push(")) > 0");
        }

        let rows = qb.build().fetch_all(&self.pool).await?;
        let needle_lower = (!term.is_ascii()).then(|| term.to_lowercase());
        let mut hits = Vec::with_capacity(rows.len());
        for row in rows {
            if let Some(needle) = needle_lower.as_deref() {
                let content: String = row.try_get("content")?;
                if !contains_ci(&content, needle) {
                    continue;
                }
            }
            let task_id_str: String = row.try_get("task_id")?;
            let task_id = TaskId(Uuid::parse_str(&task_id_str).map_err(|e| {
                StoreError::Invalid(format!("invalid task id {task_id_str}: {e}"))
            })?);
            let seq: i64 = row.try_get("seq")?;
            let non_tool: i64 = row.try_get("non_tool")?;
            hits.push(MessageMatchHit {
                task_id,
                seq,
                non_tool: non_tool != 0,
            });
        }
        Ok(hits)
    }

    async fn load_task_meta_by_ids(&self, ids: &[TaskId]) -> Result<Vec<TaskMetaRow>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique_ids = Vec::with_capacity(ids.len());
        let mut seen = HashSet::with_capacity(ids.len());
        for &id in ids {
            if seen.insert(id) {
                unique_ids.push(id);
            }
        }

        let mut by_id: HashMap<TaskId, TaskMetaRow> = HashMap::with_capacity(unique_ids.len());
        for chunk in unique_ids.chunks(SQLITE_BIND_BATCH_SIZE) {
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
            for id in chunk {
                separated.push_bind(id.to_string());
            }
            qb.push(")");

            let rows = qb.build().fetch_all(&self.pool).await?;
            for row in &rows {
                let meta = TaskMetaRow::from_row(row)?;
                by_id.insert(meta.id, meta);
            }
        }

        let mut ordered = Vec::with_capacity(by_id.len());
        for id in unique_ids {
            if let Some(meta) = by_id.remove(&id) {
                ordered.push(meta);
            }
        }
        Ok(ordered)
    }

    async fn load_message_excerpts(
        &self,
        seqs: &[i64],
        terms: &[String],
    ) -> Result<HashMap<i64, (Uuid, String, String)>> {
        if seqs.is_empty() {
            return Ok(HashMap::new());
        }
        let mut unique_seqs = Vec::with_capacity(seqs.len());
        let mut seen = HashSet::with_capacity(seqs.len());
        for &seq in seqs {
            if seen.insert(seq) {
                unique_seqs.push(seq);
            }
        }

        let mut map = HashMap::with_capacity(unique_seqs.len());
        for chunk in unique_seqs.chunks(SQLITE_BIND_BATCH_SIZE) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "SELECT seq, id, kind, COALESCE(json_extract(body, '$.content'), '') AS content
                 FROM chat_messages
                 WHERE seq IN (",
            );
            let mut separated = qb.separated(", ");
            for seq in chunk {
                separated.push_bind(*seq);
            }
            qb.push(")");

            let rows = qb.build().fetch_all(&self.pool).await?;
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
        }
        Ok(map)
    }
}

fn is_fts_term(term: &str) -> bool {
    term.chars().count() >= 3
}

fn term_eval_priority(term: &str) -> u8 {
    if is_fts_term(term) {
        0
    } else if term.is_ascii() {
        1
    } else {
        2
    }
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    !haystack.is_empty()
        && !needle_lower.is_empty()
        && haystack.to_lowercase().contains(needle_lower)
}

fn meta_contains_term_ci(meta: &TaskMetaRow, needle_lower: &str) -> bool {
    meta.title_raw
        .as_deref()
        .is_some_and(|title| contains_ci(title, needle_lower))
        || contains_ci(&meta.goal_text, needle_lower)
        || contains_ci(&meta.workspace, needle_lower)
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

    #[tokio::test]
    async fn cross_field_and_cross_message_multi_term_search_ranks_best_representative_message() {
        let (_dir, store) = test_store().await;

        // Task 1: workspace/title has "polaris", message has "websocket" (cross-field).
        let t_cross_field =
            create_test_task(&store, "Polaris Runtime Diagnostics", "/projects/polaris").await;
        let ws_msg = insert_chat(
            &store,
            t_cross_field,
            ChatKind::Reply,
            "Investigated websocket reconnect backoff and heartbeat timeout.",
        )
        .await;

        // Task 2: two terms spread across separate messages + a tool message matching both
        // + an older non-tool message matching both (non-tool with 2 hits should beat tool with 2 hits
        // and non-tool with 1 hit).
        let t_multi_msg =
            create_test_task(&store, "General networking audit", "/projects/other").await;
        let _msg_only_a = insert_chat(
            &store,
            t_multi_msg,
            ChatKind::Reply,
            "First step checked polaris connection pool.",
        )
        .await;
        let msg_both_reply = insert_chat(
            &store,
            t_multi_msg,
            ChatKind::Reply,
            "Confirmed polaris websocket handshake completes cleanly.",
        )
        .await;
        let _msg_both_tool = insert_chat(
            &store,
            t_multi_msg,
            ChatKind::Tool,
            "tool stdout: polaris websocket trace ok",
        )
        .await;
        let _msg_only_b_latest = insert_chat(
            &store,
            t_multi_msg,
            ChatKind::Delivery,
            "Final summary mentions websocket only.",
        )
        .await;

        // Task 3: separate messages only (each matches 1 term, tool matches both -> tool wins because 2 > 1).
        let t_tool_more_terms =
            create_test_task(&store, "Separate message match", "/projects/other").await;
        let _m_reply_one = insert_chat(
            &store,
            t_tool_more_terms,
            ChatKind::Reply,
            "Only mentions polaris here.",
        )
        .await;
        let m_tool_two = insert_chat(
            &store,
            t_tool_more_terms,
            ChatKind::Tool,
            "Tool log mentions both polaris and websocket together.",
        )
        .await;

        // Task 4: matches only "polaris" (missing "websocket") -> must NOT appear.
        let t_partial =
            create_test_task(&store, "Polaris only task", "/projects/polaris").await;
        insert_chat(&store, t_partial, ChatKind::Reply, "No socket term here.").await;

        let res = store
            .search_ui_conversations(UiConversationSearch {
                query: "polaris websocket".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 20,
            })
            .await
            .unwrap();

        let hit_ids: HashSet<TaskId> = res.hits.iter().map(|h| h.task_id).collect();
        assert_eq!(res.total_matches, 3);
        assert!(hit_ids.contains(&t_cross_field));
        assert!(hit_ids.contains(&t_multi_msg));
        assert!(hit_ids.contains(&t_tool_more_terms));
        assert!(!hit_ids.contains(&t_partial));

        let cross_hit = res
            .hits
            .iter()
            .find(|h| h.task_id == t_cross_field)
            .unwrap();
        assert_eq!(cross_hit.match_kind, ConversationSearchMatchKind::Message);
        assert_eq!(cross_hit.message_id, Some(ws_msg));
        assert!(cross_hit
            .excerpt
            .as_deref()
            .unwrap_or_default()
            .contains("websocket"));

        let multi_hit = res
            .hits
            .iter()
            .find(|h| h.task_id == t_multi_msg)
            .unwrap();
        assert_eq!(multi_hit.message_id, Some(msg_both_reply));
        assert_eq!(multi_hit.message_match_count, 4);

        let tool_hit = res
            .hits
            .iter()
            .find(|h| h.task_id == t_tool_more_terms)
            .unwrap();
        assert_eq!(tool_hit.message_id, Some(m_tool_two));
    }

    #[tokio::test]
    async fn load_task_meta_by_ids_batches_over_sqlite_variable_limit_preserving_order_and_dedup() {
        let (_dir, store) = test_store().await;
        let now = Utc::now().to_rfc3339();
        let total = 1100usize;
        let mut all_ids = Vec::with_capacity(total);

        let mut tx = store.pool.begin().await.unwrap();
        for i in 0..total {
            let goal_id = Uuid::new_v4().to_string();
            let task_id = TaskId::new();
            all_ids.push(task_id);
            sqlx::query("INSERT INTO goals(id, text, created_at) VALUES (?, ?, ?)")
                .bind(&goal_id)
                .bind(format!("Batch task #{i}"))
                .bind(&now)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO tasks(id, goal_id, status, workspace, created_at, updated_at)
                 VALUES (?, ?, 'succeeded', '/projects/batch', ?, ?)",
            )
            .bind(task_id.to_string())
            .bind(&goal_id)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .unwrap();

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
                "content": "frequent_variable_limit_token message body",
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
        tx.commit().await.unwrap();

        // 1. High-frequency message-only query hitting 1,100 tasks (> 999 SQLite variable limit).
        let page = store
            .search_ui_conversations(UiConversationSearch {
                query: "frequent_variable_limit_token".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 25,
            })
            .await
            .unwrap();
        assert_eq!(page.total_matches, total as u32);
        assert_eq!(page.hits.len(), 25);

        // 2. Direct batched load preserves requested order and deduplicates repeated IDs.
        let mut requested: Vec<TaskId> = all_ids.iter().rev().copied().collect();
        requested.push(all_ids[0]);
        requested.push(all_ids[500]);
        requested.push(all_ids[1099]);
        let loaded = store.load_task_meta_by_ids(&requested).await.unwrap();
        assert_eq!(loaded.len(), total);
        let expected_order: Vec<TaskId> = all_ids.into_iter().rev().collect();
        let actual_order: Vec<TaskId> = loaded.into_iter().map(|m| m.id).collect();
        assert_eq!(actual_order, expected_order);
    }

    #[tokio::test]
    async fn tasks_fts_survives_vacuum_and_self_heals_index_drift_on_reopen() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("vacuum.db");
        let (t3, t4, msg4_token) = {
            let store = Store::open(&db_path).await.unwrap();
            let t1 = create_test_task(&store, "Vacuum deleted alpha", "/projects/v").await;
            let t2 = create_test_task(&store, "Vacuum deleted beta", "/projects/v").await;
            let t3 = create_test_task(&store, "Vacuum survivor gamma", "/projects/v").await;
            let t4 = create_test_task(&store, "Vacuum survivor delta", "/projects/v").await;
            insert_chat(&store, t4, ChatKind::Reply, "delta_vacuum_message_token").await;

            // Delete the first two tasks, run VACUUM, and also force an explicit
            // implicit-rowid shift on `tasks` (which SQLite VACUUM is permitted to
            // perform on tables without INTEGER PRIMARY KEY) so this test verifies
            // rowid-desync resilience deterministically across all SQLite versions.
            store.set_task_status(t1, TaskStatus::Succeeded).await.unwrap();
            store.set_task_status(t2, TaskStatus::Succeeded).await.unwrap();
            store.set_task_status(t3, TaskStatus::Succeeded).await.unwrap();
            store.set_task_status(t4, TaskStatus::Succeeded).await.unwrap();
            store.delete_task(t1).await.unwrap();
            store.delete_task(t2).await.unwrap();
            sqlx::query("VACUUM").execute(&store.pool).await.unwrap();
            sqlx::query("UPDATE tasks SET rowid = rowid + 100")
                .execute(&store.pool)
                .await
                .unwrap();

            // Verify tasks.rowid is now shifted away from tasks_fts.rowid.
            let misaligned: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM tasks_fts f JOIN tasks t ON t.id = f.task_id WHERE f.rowid != t.rowid",
            )
            .fetch_one(&store.pool)
            .await
            .unwrap();
            assert_eq!(misaligned, 2, "tasks.rowid should be shifted relative to tasks_fts.rowid");

            // 1. UI search and conversations.rs search both still resolve survivor tasks accurately.
            let ui_hit = store
                .search_ui_conversations(UiConversationSearch {
                    query: "survivor gamma".into(),
                    workspace: None,
                    status: None,
                    archived: None,
                    limit: 10,
                })
                .await
                .unwrap();
            assert_eq!(ui_hit.hits.len(), 1);
            assert_eq!(ui_hit.hits[0].task_id, t3);

            let conv_hit = store
                .search_conversations(t4, "survivor gamma", 0, 1024)
                .await
                .unwrap();
            let conv_items = conv_hit["conversations"].as_array().unwrap();
            assert_eq!(conv_items.len(), 1);
            assert_eq!(conv_items[0]["task_id"].as_str(), Some(t3.to_string().as_str()));

            // 2. Rename and delete AFTER VACUUM must not fail or corrupt sibling rows.
            store
                .rename_task(t3, "Renamed gamma post vacuum")
                .await
                .unwrap();
            let after_rename = store
                .search_ui_conversations(UiConversationSearch {
                    query: "Renamed gamma".into(),
                    workspace: None,
                    status: None,
                    archived: None,
                    limit: 10,
                })
                .await
                .unwrap();
            assert_eq!(after_rename.hits.len(), 1);
            assert_eq!(after_rename.hits[0].task_id, t3);

            let delta_still_present = store
                .search_ui_conversations(UiConversationSearch {
                    query: "survivor delta".into(),
                    workspace: None,
                    status: None,
                    archived: None,
                    limit: 10,
                })
                .await
                .unwrap();
            assert_eq!(delta_still_present.hits.len(), 1);
            assert_eq!(delta_still_present.hits[0].task_id, t4);

            (t3, t4, "delta_vacuum_message_token")
        };

        // 3. Reopening validates alignment by task_id without triggering a full rebuild on rowid drift.
        {
            let reopened = Store::open(&db_path).await.unwrap();
            let aligned_by_task_id: i64 = sqlx::query_scalar(
                "SELECT COUNT(DISTINCT f.task_id) FROM tasks_fts f JOIN tasks t ON t.id = f.task_id",
            )
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
            assert_eq!(aligned_by_task_id, 2);

            // 4. Introduce explicit drift in both tasks_fts and chat_messages_fts, then reopen.
            sqlx::query("DELETE FROM tasks_fts WHERE task_id = ?")
                .bind(t3.to_string())
                .execute(&reopened.pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM chat_messages_fts WHERE task_id = ?")
                .bind(t4.to_string())
                .execute(&reopened.pool)
                .await
                .unwrap();
        }

        let healed = Store::open(&db_path).await.unwrap();
        let healed_task = healed
            .search_ui_conversations(UiConversationSearch {
                query: "Renamed gamma".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(healed_task.hits.len(), 1);
        assert_eq!(healed_task.hits[0].task_id, t3);

        let healed_msg = healed
            .search_ui_conversations(UiConversationSearch {
                query: msg4_token.into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(healed_msg.hits.len(), 1);
        assert_eq!(healed_msg.hits[0].task_id, t4);
    }

    #[tokio::test]
    async fn autonomous_visibility_matches_sidebar_for_onboarding_cycles_and_dispatched() {
        let (_dir, store) = test_store().await;

        let t_user = create_test_task(&store, "User visibility_probe task", "/projects/a").await;

        // 1. User-initiated onboarding alignment (autonomous=1, promoted=0, kind='onboarding') -> VISIBLE.
        let t_onboarding =
            create_test_task(&store, "[AUTONOMOUS_ONBOARDING] raw prompt", "/projects/a").await;
        sqlx::query(
            "UPDATE tasks
             SET autonomous = 1,
                 autonomous_kind = ?,
                 autonomous_promoted = 0,
                 display_goal = 'Onboarding visibility_probe preferences'
             WHERE id = ?",
        )
        .bind(AUTONOMOUS_KIND_ONBOARDING)
        .bind(t_onboarding.to_string())
        .execute(&store.pool)
        .await
        .unwrap();

        // 2. Unpromoted background patrol cycle -> HIDDEN.
        let t_cycle_bg =
            create_test_task(&store, "[AUTONOMOUS_CYCLE] background patrol", "/projects/a").await;
        sqlx::query(
            "UPDATE tasks
             SET autonomous = 1,
                 autonomous_kind = ?,
                 autonomous_promoted = 0,
                 display_goal = 'Background cycle visibility_probe hidden'
             WHERE id = ?",
        )
        .bind(crate::autonomous::AUTONOMOUS_KIND_CYCLE)
        .bind(t_cycle_bg.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
        insert_chat(
            &store,
            t_cycle_bg,
            ChatKind::Reply,
            "hidden background visibility_probe message",
        )
        .await;

        // 3. Dispatched owned child of an unpromoted patrol cycle -> HIDDEN.
        store
            .set_task_status(t_cycle_bg, TaskStatus::Running)
            .await
            .unwrap();
        let mut cycle_root_agent = store.agents(t_cycle_bg).await.unwrap().remove(0);
        cycle_root_agent.status = polaris_core::AgentStatus::Running;
        store.put_agent(&cycle_root_agent).await.unwrap();
        let t_dispatched_bg = store
            .queue_owned_task(
                TaskId::new(),
                polaris_core::TaskOwner {
                    task_id: t_cycle_bg,
                    agent_id: cycle_root_agent.id,
                },
                "Dispatched child visibility_probe hidden".into(),
                "/projects/a",
                false,
            )
            .await
            .unwrap();

        // 4. Legacy unpromoted patrol cycle (autonomous_kind IS NULL, marker in goal) -> HIDDEN.
        let t_legacy_cycle = create_test_task(
            &store,
            "[AUTONOMOUS_CYCLE] legacy visibility_probe hidden",
            "/projects/a",
        )
        .await;
        sqlx::query(
            "UPDATE tasks
             SET autonomous = 1,
                 autonomous_kind = NULL,
                 autonomous_promoted = 0,
                 display_goal = 'Legacy cycle visibility_probe hidden'
             WHERE id = ?",
        )
        .bind(t_legacy_cycle.to_string())
        .execute(&store.pool)
        .await
        .unwrap();

        // 5. Promoted patrol cycle -> VISIBLE.
        let t_cycle_promoted =
            create_test_task(&store, "[AUTONOMOUS_CYCLE] promoted patrol", "/projects/a").await;
        sqlx::query(
            "UPDATE tasks
             SET autonomous = 1,
                 autonomous_kind = ?,
                 autonomous_promoted = 1,
                 display_goal = 'Promoted cycle visibility_probe visible'
             WHERE id = ?",
        )
        .bind(crate::autonomous::AUTONOMOUS_KIND_CYCLE)
        .bind(t_cycle_promoted.to_string())
        .execute(&store.pool)
        .await
        .unwrap();

        // Verify parity with list_tasks().autonomous_background!
        let sidebar_visible: HashSet<TaskId> = store
            .list_task_summaries()
            .await
            .unwrap()
            .into_iter()
            .filter(|task| !task.autonomous_background)
            .map(|task| task.id)
            .collect();
        let expected_visible: HashSet<TaskId> =
            HashSet::from([t_user, t_onboarding, t_cycle_promoted]);
        assert_eq!(sidebar_visible, expected_visible);
        assert!(!sidebar_visible.contains(&t_cycle_bg));
        assert!(!sidebar_visible.contains(&t_dispatched_bg));
        assert!(!sidebar_visible.contains(&t_legacy_cycle));

        // Check empty-query list_filtered_conversations.
        let listed = store
            .search_ui_conversations(UiConversationSearch {
                query: "".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 50,
            })
            .await
            .unwrap();
        let listed_ids: HashSet<TaskId> = listed.hits.iter().map(|h| h.task_id).collect();
        assert_eq!(listed_ids, expected_visible);
        assert_eq!(listed.total_matches, expected_visible.len() as u32);

        // Check FTS5 query search_ui_conversations.
        let searched = store
            .search_ui_conversations(UiConversationSearch {
                query: "visibility_probe".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 50,
            })
            .await
            .unwrap();
        let searched_ids: HashSet<TaskId> = searched.hits.iter().map(|h| h.task_id).collect();
        assert_eq!(searched_ids, expected_visible);
    }

    #[tokio::test]
    async fn special_fts_characters_nul_quotes_and_unicode_case_insensitive_queries() {
        let (_dir, store) = test_store().await;

        let t_latin = create_test_task(&store, "Café menu sync", "/projects/polaris").await;
        insert_chat(
            &store,
            t_latin,
            ChatKind::Reply,
            "Parsed \"quoted\" header with Éclair payload",
        )
        .await;

        let t_cyrillic =
            create_test_task(&store, "Привет мир сервис", "/projects/polaris").await;
        insert_chat(
            &store,
            t_cyrillic,
            ChatKind::Reply,
            "Websocket Приветствие получено успешно",
        )
        .await;

        // 1. NUL & control chars are sanitized safely without SQLite FTS5 syntax errors.
        assert_eq!(fts5_quote_literal("foo\0bar"), "\"foobar\"");
        assert_eq!(fts5_single_phrase("foo\0bar"), None);

        let nul_only = store
            .search_ui_conversations(UiConversationSearch {
                query: "\0\x01\x07".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(nul_only.hits.len(), 2);

        let with_nul = store
            .search_ui_conversations(UiConversationSearch {
                query: "polaris\0".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(with_nul.hits.len(), 2);

        // 2. Quotes and FTS5 operator-looking inputs are matched literally without syntax error.
        let quoted_hit = store
            .search_ui_conversations(UiConversationSearch {
                query: "\"quoted\"".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(quoted_hit.hits.len(), 1);
        assert_eq!(quoted_hit.hits[0].task_id, t_latin);

        let operators_safe = store
            .search_ui_conversations(UiConversationSearch {
                query: "OR (unbalanced \"quote NEAR*".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert!(operators_safe.hits.is_empty());

        // 3. 1-2 char non-ASCII Unicode short queries are case-insensitive in both title & messages.
        let short_latin_upper = store
            .search_ui_conversations(UiConversationSearch {
                query: "É".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(short_latin_upper.hits.len(), 1);
        assert_eq!(short_latin_upper.hits[0].task_id, t_latin);

        let short_latin_lower = store
            .search_ui_conversations(UiConversationSearch {
                query: "éc".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(short_latin_lower.hits.len(), 1);
        assert_eq!(short_latin_lower.hits[0].task_id, t_latin);

        let short_cyrillic_lower = store
            .search_ui_conversations(UiConversationSearch {
                query: "пр".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(short_cyrillic_lower.hits.len(), 1);
        assert_eq!(short_cyrillic_lower.hits[0].task_id, t_cyrillic);

        // 4. Mixed queries (FTS term + non-ASCII 1-2 char short term).
        let mixed_latin = store
            .search_ui_conversations(UiConversationSearch {
                query: "polaris É".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(mixed_latin.hits.len(), 1);
        assert_eq!(mixed_latin.hits[0].task_id, t_latin);

        let mixed_cyrillic = store
            .search_ui_conversations(UiConversationSearch {
                query: "websocket пр".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(mixed_cyrillic.hits.len(), 1);
        assert_eq!(mixed_cyrillic.hits[0].task_id, t_cyrillic);

        // 5. >= 3 char non-ASCII Unicode case-insensitive FTS5 trigram match.
        let long_latin = store
            .search_ui_conversations(UiConversationSearch {
                query: "CAFÉ".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(long_latin.hits.len(), 1);
        assert_eq!(long_latin.hits[0].task_id, t_latin);

        let long_cyrillic = store
            .search_ui_conversations(UiConversationSearch {
                query: "ПРИВЕТ".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(long_cyrillic.hits.len(), 1);
        assert_eq!(long_cyrillic.hits[0].task_id, t_cyrillic);
    }

    #[tokio::test]
    async fn initialize_search_fts_aligns_by_task_id_without_rebuilding_on_rowid_drift() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("polaris.db");
        let store = Store::open(&db_path).await.unwrap();
        let t1 = store
            .queue_task("First task alpha".into(), "/ws-fts", false)
            .await
            .unwrap();
        let t2 = store
            .queue_task("Second task beta".into(), "/ws-fts", false)
            .await
            .unwrap();

        // Updating title triggers DELETE + INSERT into tasks_fts, shifting tasks_fts.rowid
        // away from tasks.rowid.
        sqlx::query("UPDATE tasks SET title = ? WHERE id = ?")
            .bind("First task alpha updated")
            .bind(t1.to_string())
            .execute(&store.pool)
            .await
            .unwrap();
        let (task_rowid, fts_rowid_before): (i64, i64) = sqlx::query_as(
            "SELECT t.rowid, f.rowid FROM tasks t JOIN tasks_fts f ON f.task_id = t.id WHERE t.id = ?",
        )
        .bind(t1.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_ne!(task_rowid, fts_rowid_before);
        drop(store);

        // Reopening must NOT rebuild tasks_fts solely because rowids diverged.
        let reopened = Store::open(&db_path).await.unwrap();
        let fts_rowid_after: i64 = sqlx::query_scalar(
            "SELECT rowid FROM tasks_fts WHERE task_id = ?",
        )
        .bind(t1.to_string())
        .fetch_one(&reopened.pool)
        .await
        .unwrap();
        assert_eq!(
            fts_rowid_before, fts_rowid_after,
            "tasks_fts should not be rebuilt when task_id alignment is already valid"
        );

        // Corrupt tasks_fts with duplicate t1 and missing t2 (same total row count = 2).
        sqlx::query("DELETE FROM tasks_fts WHERE task_id = ?")
            .bind(t2.to_string())
            .execute(&reopened.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO tasks_fts(task_id, title, goal_text, workspace) VALUES (?, 'dup', 'dup', '/ws-fts')",
        )
        .bind(t1.to_string())
        .execute(&reopened.pool)
        .await
        .unwrap();
        drop(reopened);

        // Reopening must detect COUNT(DISTINCT task_id) != tasks_count and rebuild cleanly.
        let repaired = Store::open(&db_path).await.unwrap();
        let distinct_ids: i64 = sqlx::query_scalar("SELECT COUNT(DISTINCT task_id) FROM tasks_fts")
            .fetch_one(&repaired.pool)
            .await
            .unwrap();
        assert_eq!(distinct_ids, 2);
    }
}
