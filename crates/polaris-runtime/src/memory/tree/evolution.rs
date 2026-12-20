//! Asynchronous self-growing evolution of the logical context tree.
//!
//! Runs inside `dream_once` (and can be triggered explicitly in maintenance or
//! tests). Driven strictly by cross-session co-occurrence, real usage &
//! feedback, and stability hysteresis—never reshuffling active warm paths for
//! marginal gains.

use super::{
    analytics::{self, CooccurringCluster},
    build_nav_summary, compute_membership_hash, role_to_str, KIND_PREFIX, KIND_ROLE_BRANCH,
    KIND_ROOT, KIND_TOPIC_BRANCH,
};
use crate::store::Result;
use crate::util::hash;
use crate::Store;
use chrono::Utc;
use polaris_core::{AgentRole, ContextTreeNode, MemoryRecord};
use serde::{Deserialize, Serialize};
use sqlx::{Row, Sqlite, Transaction};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Summary of structural changes performed during one evolution cycle.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TreeEvolutionOutcome {
    pub scopes_evaluated: u32,
    pub promoted_prefixes: u32,
    pub created_or_updated_branches: u32,
    pub merged_branches: u32,
    pub repaired_nodes: u32,
    pub demoted_nodes: u32,
}

impl TreeEvolutionOutcome {
    pub fn changed(&self) -> bool {
        self.promoted_prefixes > 0
            || self.created_or_updated_branches > 0
            || self.merged_branches > 0
            || self.repaired_nodes > 0
            || self.demoted_nodes > 0
    }
}

/// Evolve logical context trees across all scopes (or one target scope) from
/// persisted cross-session recall history, live memory revisions, and feedback.
pub(crate) async fn evolve_context_tree(
    store: &Store,
    target_scope: Option<&str>,
) -> Result<TreeEvolutionOutcome> {
    let report = analytics::analyze_recall_cooccurrence(store, target_scope, 5000).await?;
    let live_records = load_all_live_records(store, target_scope).await?;
    let mut outcome = TreeEvolutionOutcome::default();

    let mut scopes: BTreeSet<String> = BTreeSet::new();
    for c in &report.common_prefixes {
        scopes.insert(c.scope.clone());
    }
    for c in &report.branch_clusters {
        scopes.insert(c.scope.clone());
    }
    // Also include scopes that already have tree nodes (for repair / demotion / merge).
    for node in store.context_tree_nodes(target_scope, true).await? {
        scopes.insert(node.scope);
    }

    for scope in scopes {
        outcome.scopes_evaluated = outcome.scopes_evaluated.saturating_add(1);
        let existing = load_scope_nodes(store, &scope).await?;
        let prefix_cluster = report.common_prefixes.iter().find(|c| c.scope == scope);
        let branch_clusters: Vec<&CooccurringCluster> = report
            .branch_clusters
            .iter()
            .filter(|c| c.scope == scope)
            .collect();

        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;

        // 1. Repair invalidated nodes whose memories were updated/archived/deleted.
        let repaired = repair_invalid_nodes(&mut tx, &existing, &live_records).await?;
        outcome.repaired_nodes = outcome.repaired_nodes.saturating_add(repaired);

        // 2. Ensure scope root exists when we have any prefix or branch cluster.
        let root_id = format!("root:{}", &hash(&scope)[..16]);
        let mut root_prefix_hash = existing
            .iter()
            .find(|n| n.id == root_id)
            .map(|n| n.prefix_hash.clone());

        if prefix_cluster.is_some() || !branch_clusters.is_empty() {
            let root_label = if scope == "global" {
                "Global Context Root".to_owned()
            } else {
                let tail = scope.rsplit('/').next().unwrap_or(&scope);
                format!("Project Root ({tail})")
            };
            let prefix_refs = prefix_cluster
                .map(|c| resolve_active_refs(&c.memory_ids, &live_records))
                .unwrap_or_default();

            // Stability hysteresis: if an active warm root already exists with
            // high stability (>= 3 distinct tasks & low negative feedback) and
            // its current valid refs are a strict subset/superset differing by
            // only 1 item without enough extra cross-session support, keep its
            // exact prefix order stable instead of thrashing warm KV caches!
            let existing_root = existing.iter().find(|n| n.id == root_id);
            let should_update_root = match existing_root {
                None => true,
                Some(old) if !old.valid => true,
                Some(old) => {
                    let old_refs: Vec<(String, u32)> = old
                        .refs
                        .iter()
                        .map(|r| (r.memory_id.clone(), r.memory_version))
                        .collect();
                    let new_hash = compute_membership_hash(&prefix_refs);
                    if old.membership_hash == new_hash {
                        false
                    } else if old.distinct_tasks >= 3
                        && old.negative_feedback == 0
                        && overlap_ratio(&old_refs, &prefix_refs) >= 0.75
                        && prefix_cluster
                            .is_none_or(|c| c.distinct_tasks <= old.distinct_tasks)
                    {
                        // Stabilize active warm path against minor reshuffling.
                        false
                    } else {
                        true
                    }
                }
            };

            if should_update_root {
                let ref_recs: Vec<&MemoryRecord> = prefix_refs
                    .iter()
                    .filter_map(|(id, _)| live_records.get(id))
                    .collect();
                let summary = build_nav_summary(&root_label, &ref_recs);
                let distinct = prefix_cluster.map_or(0, |c| c.distinct_tasks);
                let stability = compute_stability(
                    distinct,
                    existing_root.map_or(0, |n| n.positive_feedback),
                    existing_root.map_or(0, |n| n.negative_feedback),
                );
                let kind = if prefix_refs.is_empty() {
                    KIND_ROOT
                } else {
                    KIND_PREFIX
                };
                let p_hash = Store::upsert_tree_node_tx(
                    &mut tx,
                    &root_id,
                    None,
                    &scope,
                    kind,
                    None,
                    &root_label,
                    &summary,
                    &prefix_refs,
                    None,
                    0,
                    0,
                    distinct,
                    stability,
                    "active",
                )
                .await?;
                root_prefix_hash = Some(p_hash);
                if !prefix_refs.is_empty() {
                    outcome.promoted_prefixes = outcome.promoted_prefixes.saturating_add(1);
                }
            }
        }

        // 3. Create / update child branches under the scope root without duplicating
        //    any memory already held by the parent prefix.
        let parent_ref_ids: HashSet<String> = sqlx::query_scalar(
            "SELECT memory_id FROM context_tree_refs WHERE node_id = ?",
        )
        .bind(&root_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();

        if let Some(parent_prefix) = root_prefix_hash.as_deref() {
            for (idx, cluster) in branch_clusters.iter().enumerate() {
                let delta_ids: Vec<String> = cluster
                    .memory_ids
                    .iter()
                    .filter(|id| !parent_ref_ids.contains(*id))
                    .cloned()
                    .collect();
                let refs = resolve_active_refs(&delta_ids, &live_records);
                if refs.is_empty() {
                    continue;
                }
                let kind = if cluster.role.is_some() {
                    KIND_ROLE_BRANCH
                } else {
                    KIND_TOPIC_BRANCH
                };
                // Reuse an existing sibling node if it shares >= 80% of the same
                // memories (preserving its node_id and warm cache lineage).
                let matched_existing = existing.iter().find(|n| {
                    n.parent_id.as_deref() == Some(root_id.as_str())
                        && n.role == cluster.role
                        && n.status == "active"
                        && overlap_ratio_ids(
                            &n.refs.iter().map(|r| r.memory_id.as_str()).collect::<Vec<_>>(),
                            &refs.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
                        ) >= 0.80
                });

                let node_id = if let Some(existing_node) = matched_existing {
                    existing_node.id.clone()
                } else {
                    let sig = format!(
                        "{}|{}|{}",
                        scope,
                        cluster.role.map(role_to_str).unwrap_or("*"),
                        refs.iter()
                            .map(|(id, _)| id.as_str())
                            .collect::<Vec<_>>()
                            .join(",")
                    );
                    format!("branch:{}", &hash(&sig)[..16])
                };

                let new_membership = compute_membership_hash(&refs);
                if matched_existing.is_some_and(|n| {
                    n.valid && n.membership_hash == new_membership && n.parent_id.as_deref() == Some(root_id.as_str())
                }) {
                    continue;
                }

                let ref_recs: Vec<&MemoryRecord> = refs
                    .iter()
                    .filter_map(|(id, _)| live_records.get(id))
                    .collect();
                let label = branch_label(cluster.role, &ref_recs, idx);
                let summary = build_nav_summary(&label, &ref_recs);
                let stability = compute_stability(
                    cluster.distinct_tasks,
                    matched_existing.map_or(0, |n| n.positive_feedback),
                    matched_existing.map_or(0, |n| n.negative_feedback),
                );
                Store::upsert_tree_node_tx(
                    &mut tx,
                    &node_id,
                    Some(&root_id),
                    &scope,
                    kind,
                    cluster.role,
                    &label,
                    &summary,
                    &refs,
                    Some(parent_prefix),
                    1,
                    (idx as i32) + 1,
                    cluster.distinct_tasks,
                    stability,
                    "active",
                )
                .await?;
                outcome.created_or_updated_branches =
                    outcome.created_or_updated_branches.saturating_add(1);
            }
        }

        // 4. Merge duplicate sibling branches (same parent & role, >= 80% overlap).
        let merged = merge_duplicate_siblings(&mut tx, &scope).await?;
        outcome.merged_branches = outcome.merged_branches.saturating_add(merged);

        // 5. Demote low-value branches with negative feedback outweighing positive use.
        let demoted = demote_low_value_nodes(&mut tx, &scope).await?;
        outcome.demoted_nodes = outcome.demoted_nodes.saturating_add(demoted);

        tx.commit().await?;
    }

    Ok(outcome)
}

async fn load_all_live_records(
    store: &Store,
    target_scope: Option<&str>,
) -> Result<HashMap<String, MemoryRecord>> {
    let bodies: Vec<String> = if let Some(s) = target_scope {
        sqlx::query_scalar(
            "SELECT body FROM memory_records
             WHERE scope IN (?, 'global') AND status IN ('active','tentative','conflict')",
        )
        .bind(crate::util::scope(s))
        .fetch_all(&store.pool)
        .await?
    } else {
        sqlx::query_scalar(
            "SELECT body FROM memory_records WHERE status IN ('active','tentative','conflict')",
        )
        .fetch_all(&store.pool)
        .await?
    };
    let mut map = HashMap::with_capacity(bodies.len());
    for body in bodies {
        let rec: MemoryRecord = serde_json::from_str(&body)?;
        map.insert(rec.id.clone(), rec);
    }
    Ok(map)
}

async fn load_scope_nodes(store: &Store, scope: &str) -> Result<Vec<ContextTreeNode>> {
    let all = store.context_tree_nodes(Some(scope), true).await?;
    Ok(all.into_iter().filter(|n| n.scope == scope).collect())
}

fn resolve_active_refs(
    ids: &[String],
    live_records: &HashMap<String, MemoryRecord>,
) -> Vec<(String, u32)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in ids {
        if !seen.insert(id.as_str()) {
            continue;
        }
        if let Some(rec) = live_records.get(id) {
            if rec.status == "active" {
                out.push((rec.id.clone(), rec.version));
            }
        }
    }
    out
}

async fn repair_invalid_nodes(
    tx: &mut Transaction<'_, Sqlite>,
    existing: &[ContextTreeNode],
    live_records: &HashMap<String, MemoryRecord>,
) -> Result<u32> {
    let mut repaired = 0u32;
    let mut prefix_by_id: HashMap<String, String> = existing
        .iter()
        .map(|n| (n.id.clone(), n.prefix_hash.clone()))
        .collect();
    // Existing nodes are already ordered by depth ASC so parents repair before children.
    for node in existing {
        if node.valid || node.status == "archived" {
            continue;
        }
        let mut new_refs: Vec<(String, u32)> = Vec::new();
        for r in &node.refs {
            if let Some(live) = live_records.get(&r.memory_id) {
                if live.status == "active" {
                    new_refs.push((live.id.clone(), live.version));
                }
            }
        }
        let now = Utc::now().to_rfc3339();
        if new_refs.is_empty() && node.kind != KIND_ROOT {
            sqlx::query(
                "UPDATE context_tree_nodes
                 SET status='archived', valid=0, updated_at=?
                 WHERE id=?",
            )
            .bind(&now)
            .bind(&node.id)
            .execute(&mut **tx)
            .await?;
            repaired = repaired.saturating_add(1);
            continue;
        }
        let parent_prefix = node
            .parent_id
            .as_deref()
            .and_then(|pid| prefix_by_id.get(pid))
            .map(String::as_str);
        let ref_recs: Vec<&MemoryRecord> = new_refs
            .iter()
            .filter_map(|(id, _)| live_records.get(id))
            .collect();
        let summary = build_nav_summary(&node.label, &ref_recs);
        let new_prefix = Store::upsert_tree_node_tx(
            tx,
            &node.id,
            node.parent_id.as_deref(),
            &node.scope,
            &node.kind,
            node.role,
            &node.label,
            &summary,
            &new_refs,
            parent_prefix,
            node.depth,
            node.sort_order,
            node.distinct_tasks,
            node.stability_score,
            &node.status,
        )
        .await?;
        prefix_by_id.insert(node.id.clone(), new_prefix);
        repaired = repaired.saturating_add(1);
    }
    Ok(repaired)
}

async fn merge_duplicate_siblings(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &str,
) -> Result<u32> {
    let rows = sqlx::query(
        "SELECT id, parent_id, role, stability_score, distinct_tasks
         FROM context_tree_nodes
         WHERE scope = ? AND status = 'active' AND valid = 1 AND parent_id IS NOT NULL
         ORDER BY stability_score DESC, distinct_tasks DESC, id ASC",
    )
    .bind(scope)
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() < 2 {
        return Ok(0);
    }
    let mut refs_map: HashMap<String, Vec<String>> = HashMap::new();
    for row in &rows {
        let id: String = row.get("id");
        let mems: Vec<String> = sqlx::query_scalar(
            "SELECT memory_id FROM context_tree_refs WHERE node_id = ? ORDER BY position ASC",
        )
        .bind(&id)
        .fetch_all(&mut **tx)
        .await?;
        refs_map.insert(id, mems);
    }
    let now = Utc::now().to_rfc3339();
    let mut archived_ids: HashSet<String> = HashSet::new();
    let mut merged = 0u32;

    for i in 0..rows.len() {
        let keeper_id: String = rows[i].get("id");
        if archived_ids.contains(&keeper_id) {
            continue;
        }
        let keeper_parent: Option<String> = rows[i].get("parent_id");
        let keeper_role: Option<String> = rows[i].get("role");
        let keeper_mems: Vec<&str> = refs_map
            .get(&keeper_id)
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_default();
        if keeper_mems.is_empty() {
            continue;
        }
        for other in rows.iter().skip(i + 1) {
            let other_id: String = other.get("id");
            if archived_ids.contains(&other_id) {
                continue;
            }
            let other_parent: Option<String> = other.get("parent_id");
            let other_role: Option<String> = other.get("role");
            if keeper_parent != other_parent || keeper_role != other_role {
                continue;
            }
            let other_mems: Vec<&str> = refs_map
                .get(&other_id)
                .map(|v| v.iter().map(String::as_str).collect())
                .unwrap_or_default();
            if overlap_ratio_ids(&keeper_mems, &other_mems) >= 0.80 {
                // Re-parent any children of the duplicate onto the higher-stability keeper.
                sqlx::query(
                    "UPDATE context_tree_nodes SET parent_id = ?, updated_at = ?
                     WHERE parent_id = ?",
                )
                .bind(&keeper_id)
                .bind(&now)
                .bind(&other_id)
                .execute(&mut **tx)
                .await?;
                sqlx::query(
                    "UPDATE context_tree_nodes
                     SET status = 'archived', valid = 0,
                         invalidated_reason = ?, updated_at = ?
                     WHERE id = ?",
                )
                .bind(format!("merged into {keeper_id}"))
                .bind(&now)
                .bind(&other_id)
                .execute(&mut **tx)
                .await?;
                sqlx::query(
                    "UPDATE context_cache_slots SET valid = 0, updated_at = ? WHERE node_id = ?",
                )
                .bind(&now)
                .bind(&other_id)
                .execute(&mut **tx)
                .await?;
                archived_ids.insert(other_id);
                merged = merged.saturating_add(1);
            }
        }
    }
    Ok(merged)
}

async fn demote_low_value_nodes(tx: &mut Transaction<'_, Sqlite>, scope: &str) -> Result<u32> {
    let now = Utc::now().to_rfc3339();
    // Demote branches whose negative feedback exceeds positive feedback by >= 2
    // (or exceeds distinct_tasks), without touching underlying memory records.
    let res = sqlx::query(
        "UPDATE context_tree_nodes
         SET status = 'demoted', updated_at = ?
         WHERE scope = ? AND status = 'active' AND kind != 'root'
           AND negative_feedback >= 2
           AND negative_feedback > positive_feedback + 1",
    )
    .bind(&now)
    .bind(scope)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected() as u32)
}

fn compute_stability(distinct_tasks: u32, positive: u32, negative: u32) -> f64 {
    let base = f64::from(distinct_tasks) + 0.5 * f64::from(positive);
    let penalty = 0.70_f64.powi(negative as i32);
    (base * penalty).max(0.0)
}

fn overlap_ratio(a: &[(String, u32)], b: &[(String, u32)]) -> f64 {
    let a_ids: Vec<&str> = a.iter().map(|(id, _)| id.as_str()).collect();
    let b_ids: Vec<&str> = b.iter().map(|(id, _)| id.as_str()).collect();
    overlap_ratio_ids(&a_ids, &b_ids)
}

fn overlap_ratio_ids(a: &[&str], b: &[&str]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let set_a: HashSet<&str> = a.iter().copied().collect();
    let set_b: HashSet<&str> = b.iter().copied().collect();
    let inter = set_a.intersection(&set_b).count();
    let union = set_a.union(&set_b).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

fn branch_label(role: Option<AgentRole>, records: &[&MemoryRecord], index: usize) -> String {
    if let Some(role) = role {
        return format!("Role Branch ({})", role_to_str(role));
    }
    if let Some(first) = records.first().filter(|r| !r.title.trim().is_empty()) {
        let short: String = first.title.trim().chars().take(36).collect();
        return format!("Topic: {short}");
    }
    format!("Topic Branch #{}", index + 1)
}
