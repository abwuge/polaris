//! Self-growing logical context/memory tree and decoupled physical cache routing.
//!
//! Design invariants:
//! - Tree nodes store ONLY ordered `(memory_id, memory_version)` references,
//!   never duplicated fact text. The same memory may appear in multiple branches.
//! - Navigation summaries are built strictly from live record metadata and
//!   updated only when `membership_hash` changes (never recursively summarized).
//! - Physical cache slots are strictly keyed by `(provider_protocol, auth_domain,
//!   model, effort, config_hash, prefix_hash)` and only count provider-reported
//!   `cached_input_tokens > 0` as hits.
//! - Scope, role, expiry, status, version, supersession, and chat-correction
//!   privacy rules are always re-verified at activation time.

pub(crate) mod analytics;
pub(crate) mod cache;
pub(crate) mod evolution;
pub(crate) mod navigation;
pub(crate) mod router;

use crate::store::Result;
use crate::util::hash;
use crate::Store;
use chrono::Utc;
use polaris_core::{
    AgentRole, ContextTreeNode, ContextTreeRef, MemoryPurpose, MemoryRecord, TaskId,
};
use sqlx::{Row, Sqlite, Transaction};
use std::collections::{HashMap, HashSet};

pub(crate) const KIND_ROOT: &str = "root";
pub(crate) const KIND_PREFIX: &str = "prefix";
pub(crate) const KIND_ROLE_BRANCH: &str = "role_branch";
pub(crate) const KIND_TOPIC_BRANCH: &str = "topic_branch";

/// Collect IDs of records superseded by any currently valid live record
/// visible within `(scope, node_role)`.
pub(crate) fn superseded_ids_for_scope<'a>(
    live_records: &'a HashMap<String, MemoryRecord>,
    scope: &str,
    node_role: Option<AgentRole>,
    now: chrono::DateTime<Utc>,
) -> HashSet<&'a str> {
    let mut superseded = HashSet::new();
    for rec in live_records.values() {
        if rec.supersedes.is_empty()
            || rec
                .id
                .starts_with(crate::memory::store::CHAT_CORRECTION_PREFIX)
            || crate::memory::valid(rec, now).is_some()
        {
            continue;
        }
        let scope_ok = rec.scope == scope || (scope != "global" && rec.scope == "global");
        if !scope_ok {
            continue;
        }
        let applies = node_role.is_none_or(|r| rec.roles.is_empty() || rec.roles.contains(&r));
        if applies {
            for target in &rec.supersedes {
                superseded.insert(target.as_str());
            }
        }
    }
    superseded
}

/// Shared eligibility predicate for logical context-tree memory references.
/// Reused by both `analytics` and `evolution` so expired, not-yet-valid,
/// superseded, non-active, private chat-correction, cross-scope, or
/// role-incompatible memories never enter or re-enter a tree node.
pub(crate) fn is_tree_ref_eligible(
    rec: &MemoryRecord,
    scope: &str,
    node_role: Option<AgentRole>,
    superseded: &HashSet<&str>,
    now: chrono::DateTime<Utc>,
) -> bool {
    rec.status == "active"
        && crate::memory::valid(rec, now).is_none()
        && !superseded.contains(rec.id.as_str())
        && !rec
            .id
            .starts_with(crate::memory::store::CHAT_CORRECTION_PREFIX)
        && (rec.scope == scope || (scope != "global" && rec.scope == "global"))
        && node_role.map_or(rec.roles.is_empty(), |r| {
            rec.roles.is_empty() || rec.roles.contains(&r)
        })
}

pub(crate) fn role_to_str(role: AgentRole) -> &'static str {
    match role {
        AgentRole::Assistant => "assistant",
        AgentRole::TechDirector => "tech_director",
        AgentRole::Executor => "executor",
        AgentRole::QualityGate => "quality_gate",
    }
}

pub(crate) fn str_to_role(s: &str) -> Option<AgentRole> {
    match s {
        "assistant" => Some(AgentRole::Assistant),
        "tech_director" => Some(AgentRole::TechDirector),
        "executor" => Some(AgentRole::Executor),
        "quality_gate" => Some(AgentRole::QualityGate),
        _ => None,
    }
}

/// Exact deterministic hash of a node's ordered `(memory_id, version)` refs.
pub(crate) fn compute_membership_hash(refs: &[(String, u32)]) -> String {
    let mut material = String::new();
    for (idx, (id, ver)) in refs.iter().enumerate() {
        if idx > 0 {
            material.push('|');
        }
        material.push_str(id);
        material.push('@');
        material.push_str(&ver.to_string());
    }
    hash(&material)
}

/// Exact cumulative prefix hash from root through this node. Two paths share
/// a `prefix_hash` ONLY when their entire ordered `(memory_id, version)`
/// prefix sequence is byte-for-byte identical.
pub(crate) fn compute_prefix_hash(
    scope: &str,
    role: Option<AgentRole>,
    parent_prefix_hash: Option<&str>,
    membership_hash: &str,
) -> String {
    let role_part = role.map(role_to_str).unwrap_or("*");
    let parent_part = parent_prefix_hash.unwrap_or("ROOT");
    hash(&format!("{scope}|{role_part}|{parent_part}|{membership_hash}"))
}

/// Purpose priority for canonical ordering inside a common prefix:
/// standing preferences and architectural decisions come earliest (most stable).
pub(crate) fn purpose_order(purpose: Option<MemoryPurpose>) -> u8 {
    match purpose {
        Some(MemoryPurpose::UserPreference) => 0,
        Some(MemoryPurpose::DesignDecision) => 1,
        Some(MemoryPurpose::CausalLesson) => 2,
        Some(MemoryPurpose::SourceNavigation) => 3,
        None => 4,
    }
}

/// Deterministic navigation summary derived directly from referenced records'
/// titles, purposes, and locators. Never summarizes a previous summary.
pub(crate) fn build_nav_summary(label: &str, records: &[&MemoryRecord]) -> String {
    if records.is_empty() {
        return label.to_owned();
    }
    let mut parts = Vec::with_capacity(records.len().min(6));
    for r in records.iter().take(6) {
        let title = r.title.trim();
        if title.is_empty() {
            continue;
        }
        let mut entry = title.to_owned();
        if let Some(locator) = r
            .source_locator
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            entry.push_str(" [");
            entry.push_str(locator);
            entry.push(']');
        }
        parts.push(entry);
    }
    if records.len() > 6 {
        parts.push(format!("+{} 项", records.len() - 6));
    }
    if parts.is_empty() {
        label.to_owned()
    } else {
        format!("{label}: {}", parts.join("; "))
    }
}

impl Store {
    /// Load active context-tree nodes for a scope (plus optional `global` scope),
    /// with their ordered `(memory_id, memory_version)` references attached.
    pub async fn context_tree_nodes(
        &self,
        scope: Option<&str>,
        include_invalid: bool,
    ) -> Result<Vec<ContextTreeNode>> {
        let rows = if let Some(project) = scope {
            let scoped = super::scope(project);
            sqlx::query(
                "SELECT id, parent_id, scope, kind, role, label, nav_summary,
                        membership_hash, prefix_hash, valid, invalidated_reason,
                        depth, sort_order, cross_session_hits, distinct_tasks,
                        positive_feedback, negative_feedback, stability_score,
                        status, created_at, updated_at, last_used_at
                 FROM context_tree_nodes
                 WHERE scope IN (?, 'global') AND status != 'archived'
                   AND (? = 1 OR valid = 1)
                 ORDER BY depth ASC, sort_order ASC, id ASC",
            )
            .bind(scoped)
            .bind(i64::from(include_invalid))
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT id, parent_id, scope, kind, role, label, nav_summary,
                        membership_hash, prefix_hash, valid, invalidated_reason,
                        depth, sort_order, cross_session_hits, distinct_tasks,
                        positive_feedback, negative_feedback, stability_score,
                        status, created_at, updated_at, last_used_at
                 FROM context_tree_nodes
                 WHERE status != 'archived' AND (? = 1 OR valid = 1)
                 ORDER BY scope ASC, depth ASC, sort_order ASC, id ASC",
            )
            .bind(i64::from(include_invalid))
            .fetch_all(&self.pool)
            .await?
        };
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = rows.iter().map(|r| r.get::<String, _>("id")).collect();
        let ref_rows = sqlx::query(
            "SELECT node_id, position, memory_id, memory_version
             FROM context_tree_refs
             WHERE node_id IN (SELECT value FROM json_each(?))
             ORDER BY node_id ASC, position ASC",
        )
        .bind(serde_json::to_string(&ids)?)
        .fetch_all(&self.pool)
        .await?;
        let mut refs_by_node: HashMap<String, Vec<ContextTreeRef>> = HashMap::new();
        for rr in ref_rows {
            refs_by_node
                .entry(rr.get::<String, _>("node_id"))
                .or_default()
                .push(ContextTreeRef {
                    position: rr.get::<i64, _>("position") as u32,
                    memory_id: rr.get("memory_id"),
                    memory_version: rr.get::<i64, _>("memory_version") as u32,
                });
        }
        let mut nodes = Vec::with_capacity(rows.len());
        for r in rows {
            let id: String = r.get("id");
            let role_raw: Option<String> = r.get("role");
            nodes.push(ContextTreeNode {
                parent_id: r.get("parent_id"),
                scope: r.get("scope"),
                kind: r.get("kind"),
                role: role_raw.as_deref().and_then(str_to_role),
                label: r.get("label"),
                nav_summary: r.get("nav_summary"),
                membership_hash: r.get("membership_hash"),
                prefix_hash: r.get("prefix_hash"),
                valid: r.get::<i64, _>("valid") != 0,
                invalidated_reason: r.get("invalidated_reason"),
                depth: r.get::<i64, _>("depth") as u32,
                sort_order: r.get::<i64, _>("sort_order") as i32,
                cross_session_hits: r.get::<i64, _>("cross_session_hits") as u32,
                distinct_tasks: r.get::<i64, _>("distinct_tasks") as u32,
                positive_feedback: r.get::<i64, _>("positive_feedback") as u32,
                negative_feedback: r.get::<i64, _>("negative_feedback") as u32,
                stability_score: r.get("stability_score"),
                status: r.get("status"),
                refs: refs_by_node.remove(&id).unwrap_or_default(),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
                last_used_at: r.get("last_used_at"),
                id,
            });
        }
        Ok(nodes)
    }

    /// Record a real navigation hit on a set of traversed tree nodes for `task_id`.
    /// Deduplicates `distinct_tasks` per `(node_id, task_id)` so repeated turns
    /// inside one task never inflate cross-session reuse statistics.
    pub(crate) async fn record_tree_path_hit(
        &self,
        node_ids: &[String],
        task_id: TaskId,
    ) -> Result<()> {
        if node_ids.is_empty() {
            return Ok(());
        }
        let now = Utc::now().to_rfc3339();
        let task_str = task_id.to_string();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for node_id in node_ids {
            let inserted = sqlx::query(
                "INSERT OR IGNORE INTO context_tree_task_hits(node_id, task_id, first_hit_at)
                 VALUES(?, ?, ?)",
            )
            .bind(node_id)
            .bind(&task_str)
            .bind(&now)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if inserted > 0 {
                sqlx::query(
                    "UPDATE context_tree_nodes
                     SET distinct_tasks = distinct_tasks + 1,
                         cross_session_hits = cross_session_hits + 1,
                         last_used_at = ?,
                         updated_at = ?
                     WHERE id = ?",
                )
                .bind(&now)
                .bind(&now)
                .bind(node_id)
                .execute(&mut *tx)
                .await?;
            } else {
                sqlx::query("UPDATE context_tree_nodes SET last_used_at = ? WHERE id = ?")
                    .bind(&now)
                    .bind(node_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Upsert a tree node and its ordered refs inside an existing transaction.
    /// Preserves `nav_summary` if `membership_hash` did not change to avoid
    /// unnecessary churn or recursive summary drift.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn upsert_tree_node_tx(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
        parent_id: Option<&str>,
        scope: &str,
        kind: &str,
        role: Option<AgentRole>,
        label: &str,
        nav_summary: &str,
        refs: &[(String, u32)],
        parent_prefix_hash: Option<&str>,
        depth: u32,
        sort_order: i32,
        distinct_tasks: u32,
        stability_score: f64,
        status: &str,
    ) -> Result<String> {
        let now = Utc::now().to_rfc3339();
        let membership_hash = compute_membership_hash(refs);
        let prefix_hash = compute_prefix_hash(scope, role, parent_prefix_hash, &membership_hash);
        let existing: Option<(String, String, String)> = sqlx::query_as(
            "SELECT membership_hash, prefix_hash, nav_summary FROM context_tree_nodes WHERE id=?",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;

        let (effective_summary, old_prefix_if_changed) = match existing {
            Some((old_m, old_p, old_summary)) if old_m == membership_hash => {
                let changed = (old_p != prefix_hash).then_some(old_p);
                (old_summary, changed)
            }
            Some((_, old_p, _)) => {
                let changed = (old_p != prefix_hash).then_some(old_p);
                (nav_summary.to_owned(), changed)
            }
            None => (nav_summary.to_owned(), None),
        };

        sqlx::query(
            "INSERT INTO context_tree_nodes(
                id, parent_id, scope, kind, role, label, nav_summary,
                membership_hash, prefix_hash, valid, invalidated_reason,
                depth, sort_order, cross_session_hits, distinct_tasks,
                positive_feedback, negative_feedback, stability_score,
                status, created_at, updated_at, last_used_at
             ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, 1, NULL, ?, ?, ?, ?, 0, 0, ?, ?, ?, ?, NULL)
             ON CONFLICT(id) DO UPDATE SET
                parent_id = excluded.parent_id,
                kind = excluded.kind,
                role = excluded.role,
                label = excluded.label,
                nav_summary = excluded.nav_summary,
                membership_hash = excluded.membership_hash,
                prefix_hash = excluded.prefix_hash,
                valid = 1,
                invalidated_reason = NULL,
                depth = excluded.depth,
                sort_order = excluded.sort_order,
                distinct_tasks = MAX(context_tree_nodes.distinct_tasks, excluded.distinct_tasks),
                stability_score = excluded.stability_score,
                status = excluded.status,
                updated_at = excluded.updated_at",
        )
        .bind(id)
        .bind(parent_id)
        .bind(scope)
        .bind(kind)
        .bind(role.map(role_to_str))
        .bind(label)
        .bind(&effective_summary)
        .bind(&membership_hash)
        .bind(&prefix_hash)
        .bind(i64::from(depth))
        .bind(i64::from(sort_order))
        .bind(i64::from(distinct_tasks))
        .bind(i64::from(distinct_tasks))
        .bind(stability_score)
        .bind(status)
        .bind(&now)
        .bind(&now)
        .execute(&mut **tx)
        .await?;

        sqlx::query("DELETE FROM context_tree_refs WHERE node_id=?")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        for (pos, (memory_id, version)) in refs.iter().enumerate() {
            sqlx::query(
                "INSERT INTO context_tree_refs(node_id, position, memory_id, memory_version)
                 VALUES(?, ?, ?, ?)",
            )
            .bind(id)
            .bind(pos as i64)
            .bind(memory_id)
            .bind(i64::from(*version))
            .execute(&mut **tx)
            .await?;
        }

        if let Some(old_prefix) = old_prefix_if_changed {
            // Physical cache slots built on the old prefix sequence are no longer valid.
            sqlx::query(
                "UPDATE context_cache_slots SET valid=0, updated_at=?
                 WHERE (node_id=? AND prefix_hash != ?)
                    OR (node_id IS NULL AND prefix_hash = ?)",
            )
            .bind(&now)
            .bind(id)
            .bind(&prefix_hash)
            .bind(&old_prefix)
            .execute(&mut **tx)
            .await?;
        }

        Ok(prefix_hash)
    }

    /// Invalidate a specific tree node and its descendants (e.g. when a runtime
    /// version mismatch is discovered during materialization).
    pub(crate) async fn invalidate_tree_node(&self, node_id: &str, reason: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let affected: Vec<(String, String)> = sqlx::query_as(
            "WITH RECURSIVE affected(id) AS (
                SELECT ?
                UNION
                SELECT n.id FROM context_tree_nodes n JOIN affected a ON n.parent_id = a.id
            )
            SELECT n.id, n.prefix_hash FROM context_tree_nodes n JOIN affected a ON n.id = a.id",
        )
        .bind(node_id)
        .fetch_all(&mut *tx)
        .await?;
        if !affected.is_empty() {
            let ids: Vec<&str> = affected.iter().map(|(id, _)| id.as_str()).collect();
            let hashes: Vec<&str> = affected.iter().map(|(_, h)| h.as_str()).collect();
            sqlx::query(
                "UPDATE context_tree_nodes SET valid=0, invalidated_reason=?, updated_at=?
                 WHERE id IN (SELECT value FROM json_each(?))",
            )
            .bind(reason)
            .bind(&now)
            .bind(serde_json::to_string(&ids)?)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE context_cache_slots SET valid=0, updated_at=?
                 WHERE node_id IN (SELECT value FROM json_each(?))
                    OR prefix_hash IN (SELECT value FROM json_each(?))",
            )
            .bind(&now)
            .bind(serde_json::to_string(&ids)?)
            .bind(serde_json::to_string(&hashes)?)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
