//! Asynchronous self-growing evolution of the logical context tree.
//!
//! Runs inside `dream_once` (and can be triggered explicitly in maintenance or
//! tests). Driven strictly by cross-session co-occurrence, real usage &
//! feedback, and stability hysteresis—never reshuffling active warm paths for
//! marginal gains.

use super::{
    analytics::{self, CooccurringCluster},
    build_nav_summary, compute_membership_hash, compute_prefix_hash, is_tree_ref_eligible,
    role_to_str, str_to_role, superseded_ids_for_scope, KIND_PREFIX, KIND_ROLE_BRANCH, KIND_ROOT,
    KIND_TOPIC_BRANCH,
};
use crate::store::Result;
use crate::util::hash;
use crate::Store;
use chrono::{DateTime, Utc};
use polaris_core::{AgentRole, ContextTreeNode, ContextTreeRef, MemoryRecord};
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
    let now = Utc::now();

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
        let prefix_cluster = report.common_prefixes.iter().find(|c| c.scope == scope);
        let branch_clusters: Vec<&CooccurringCluster> = report
            .branch_clusters
            .iter()
            .filter(|c| c.scope == scope)
            .collect();

        let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = load_scope_nodes_tx(&mut tx, &scope).await?;

        // 1. Repair invalidated nodes whose memories were updated/archived/deleted.
        let repaired = repair_invalid_nodes(&mut tx, &existing, &live_records, now).await?;
        outcome.repaired_nodes = outcome.repaired_nodes.saturating_add(repaired);

        // Reload scope snapshot inside the same transaction so Step 2 / Step 3
        // always observe the post-repair nodes and refs instead of stale pre-repair data.
        let existing = if repaired > 0 {
            load_scope_nodes_tx(&mut tx, &scope).await?
        } else {
            existing
        };

        // 2. Ensure scope root exists when we have any prefix or branch cluster.
        let root_id = format!("root:{}", &hash(&scope)[..16]);
        let existing_root = existing.iter().find(|n| n.id == root_id);
        let prev_root_prefix_hash = existing_root.map(|n| n.prefix_hash.clone());
        let prev_root_ref_ids: HashSet<String> = existing_root
            .map(|n| n.refs.iter().map(|r| r.memory_id.clone()).collect())
            .unwrap_or_default();
        let mut root_prefix_hash = prev_root_prefix_hash.clone();

        if prefix_cluster.is_some() || !branch_clusters.is_empty() {
            let root_label = if scope == "global" {
                "Global Context Root".to_owned()
            } else {
                let tail = scope.rsplit('/').next().unwrap_or(&scope);
                format!("Project Root ({tail})")
            };
            let prefix_refs = prefix_cluster
                .map(|c| resolve_active_refs(&c.memory_ids, &scope, None, &live_records, now))
                .unwrap_or_default();

            // Stability hysteresis: if an active warm root already exists with
            // high stability (>= 3 distinct tasks & low negative feedback) and
            // its current valid refs are a strict subset/superset differing by
            // only 1 item without enough extra cross-session support, keep its
            // exact prefix order stable instead of thrashing warm KV caches!
            let should_update_root = match existing_root {
                None => true,
                Some(old) if !old.valid || old.status != "active" => true,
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
        let root_changed =
            root_prefix_hash != prev_root_prefix_hash || parent_ref_ids != prev_root_ref_ids;

        let mut touched_branch_ids: HashSet<String> = HashSet::new();
        let mut step3_changed = false;

        if let Some(parent_prefix) = root_prefix_hash.as_deref() {
            for (idx, cluster) in branch_clusters.iter().enumerate() {
                let delta_ids: Vec<String> = cluster
                    .memory_ids
                    .iter()
                    .filter(|id| !parent_ref_ids.contains(*id))
                    .cloned()
                    .collect();
                let refs =
                    resolve_active_refs(&delta_ids, &scope, cluster.role, &live_records, now);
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
                let expected_prefix =
                    compute_prefix_hash(&scope, cluster.role, Some(parent_prefix), &new_membership);
                if matched_existing.is_some_and(|n| {
                    n.valid
                        && n.membership_hash == new_membership
                        && n.prefix_hash == expected_prefix
                        && n.parent_id.as_deref() == Some(root_id.as_str())
                }) {
                    touched_branch_ids.insert(node_id);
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
                touched_branch_ids.insert(node_id);
                step3_changed = true;
                outcome.created_or_updated_branches =
                    outcome.created_or_updated_branches.saturating_add(1);
            }

            // 3b. Cascade root prefix/ref changes (or Step 1/3 parent changes) to
            //     all remaining active descendants so they deduplicate parent refs,
            //     recompute prefix_hash, refresh nav_summary when membership changes,
            //     archive if fully absorbed, and invalidate stale cache slots.
            if root_changed || step3_changed || repaired > 0 {
                let cascaded = sync_descendants_after_parent_change_tx(
                    &mut tx,
                    &scope,
                    &root_id,
                    parent_prefix,
                    &parent_ref_ids,
                    &touched_branch_ids,
                    &live_records,
                )
                .await?;
                outcome.created_or_updated_branches =
                    outcome.created_or_updated_branches.saturating_add(cascaded);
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

async fn load_scope_nodes_tx(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &str,
) -> Result<Vec<ContextTreeNode>> {
    let rows = sqlx::query(
        "SELECT id, parent_id, scope, kind, role, label, nav_summary,
                membership_hash, prefix_hash, valid, invalidated_reason,
                depth, sort_order, cross_session_hits, distinct_tasks,
                positive_feedback, negative_feedback, stability_score,
                status, created_at, updated_at, last_used_at
         FROM context_tree_nodes
         WHERE scope = ? AND status != 'archived'
         ORDER BY depth ASC, sort_order ASC, id ASC",
    )
    .bind(scope)
    .fetch_all(&mut **tx)
    .await?;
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
    .fetch_all(&mut **tx)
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

fn resolve_active_refs(
    ids: &[String],
    scope: &str,
    node_role: Option<AgentRole>,
    live_records: &HashMap<String, MemoryRecord>,
    now: DateTime<Utc>,
) -> Vec<(String, u32)> {
    let superseded = superseded_ids_for_scope(live_records, scope, node_role, now);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in ids {
        if !seen.insert(id.as_str()) {
            continue;
        }
        if let Some(rec) = live_records.get(id) {
            if is_tree_ref_eligible(rec, scope, node_role, &superseded, now) {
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
    now: DateTime<Utc>,
) -> Result<u32> {
    let mut repaired = 0u32;
    let mut prefix_by_id: HashMap<String, String> = existing
        .iter()
        .map(|n| (n.id.clone(), n.prefix_hash.clone()))
        .collect();
    let mut archived_ids: HashSet<String> = HashSet::new();
    // Existing nodes are already ordered by depth ASC so parents repair before children.
    for node in existing {
        if node.valid || node.status != "active" {
            continue;
        }
        let ts = Utc::now().to_rfc3339();
        if node
            .parent_id
            .as_deref()
            .is_some_and(|pid| archived_ids.contains(pid))
        {
            sqlx::query(
                "UPDATE context_tree_nodes
                 SET status='archived', valid=0, updated_at=?
                 WHERE id=?",
            )
            .bind(&ts)
            .bind(&node.id)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "UPDATE context_cache_slots
                 SET valid=0, updated_at=?
                 WHERE node_id=? OR prefix_hash=?",
            )
            .bind(&ts)
            .bind(&node.id)
            .bind(&node.prefix_hash)
            .execute(&mut **tx)
            .await?;
            archived_ids.insert(node.id.clone());
            repaired = repaired.saturating_add(1);
            continue;
        }
        let superseded = superseded_ids_for_scope(live_records, &node.scope, node.role, now);
        let mut seen = HashSet::new();
        let mut new_refs: Vec<(String, u32)> = Vec::new();
        for r in &node.refs {
            if !seen.insert(r.memory_id.as_str()) {
                continue;
            }
            if let Some(live) = live_records.get(&r.memory_id) {
                if is_tree_ref_eligible(live, &node.scope, node.role, &superseded, now) {
                    new_refs.push((live.id.clone(), live.version));
                }
            }
        }
        if new_refs.is_empty() && node.parent_id.is_some() {
            sqlx::query(
                "UPDATE context_tree_nodes
                 SET status='archived', valid=0, updated_at=?
                 WHERE id=?",
            )
            .bind(&ts)
            .bind(&node.id)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "UPDATE context_cache_slots
                 SET valid=0, updated_at=?
                 WHERE node_id=? OR prefix_hash=?",
            )
            .bind(&ts)
            .bind(&node.id)
            .bind(&node.prefix_hash)
            .execute(&mut **tx)
            .await?;
            archived_ids.insert(node.id.clone());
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
        let repaired_kind = if node.parent_id.is_none() && new_refs.is_empty() {
            KIND_ROOT
        } else {
            node.kind.as_str()
        };
        let new_prefix = Store::upsert_tree_node_tx(
            tx,
            &node.id,
            node.parent_id.as_deref(),
            &node.scope,
            repaired_kind,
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

#[allow(clippy::too_many_arguments)]
async fn sync_descendants_after_parent_change_tx(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &str,
    root_id: &str,
    root_prefix_hash: &str,
    root_ref_ids: &HashSet<String>,
    touched_branch_ids: &HashSet<String>,
    live_records: &HashMap<String, MemoryRecord>,
) -> Result<u32> {
    let nodes = load_scope_nodes_tx(tx, scope).await?;
    let mut prefix_by_id: HashMap<String, String> = HashMap::new();
    prefix_by_id.insert(root_id.to_owned(), root_prefix_hash.to_owned());
    let mut ancestor_refs_by_id: HashMap<String, HashSet<String>> = HashMap::new();
    ancestor_refs_by_id.insert(root_id.to_owned(), root_ref_ids.clone());
    // When a branch is archived because all of its refs were absorbed by its
    // parent, remap any deeper descendants onto its effective parent.
    let mut reparent_map: HashMap<String, (String, u32)> = HashMap::new();
    let mut updated = 0u32;

    // `nodes` is ordered by depth ASC so parents are always processed before children.
    for node in nodes {
        if node.id == root_id || node.status != "active" {
            continue;
        }
        let Some(raw_pid) = node.parent_id.as_deref() else {
            continue;
        };
        let (eff_pid, eff_depth, reparented) =
            if let Some((new_pid, new_parent_depth)) = reparent_map.get(raw_pid) {
                (new_pid.clone(), new_parent_depth.saturating_add(1), true)
            } else {
                (raw_pid.to_owned(), node.depth, false)
            };
        let Some(parent_prefix) = prefix_by_id.get(&eff_pid).cloned() else {
            continue;
        };
        let parent_ancestors = ancestor_refs_by_id
            .get(&eff_pid)
            .cloned()
            .unwrap_or_default();

        if !reparented && touched_branch_ids.contains(&node.id) {
            prefix_by_id.insert(node.id.clone(), node.prefix_hash.clone());
            let mut combined = parent_ancestors;
            combined.extend(node.refs.iter().map(|r| r.memory_id.clone()));
            ancestor_refs_by_id.insert(node.id.clone(), combined);
            continue;
        }

        let mut seen = HashSet::new();
        let deduped_refs: Vec<(String, u32)> = node
            .refs
            .iter()
            .filter(|r| {
                !parent_ancestors.contains(&r.memory_id) && seen.insert(r.memory_id.as_str())
            })
            .map(|r| (r.memory_id.clone(), r.memory_version))
            .collect();

        if deduped_refs.is_empty() {
            let ts = Utc::now().to_rfc3339();
            sqlx::query(
                "UPDATE context_tree_nodes
                 SET status = 'archived', valid = 0,
                     invalidated_reason = 'absorbed by parent prefix',
                     updated_at = ?
                 WHERE id = ?",
            )
            .bind(&ts)
            .bind(&node.id)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "UPDATE context_cache_slots
                 SET valid = 0, updated_at = ?
                 WHERE node_id = ? OR prefix_hash = ?",
            )
            .bind(&ts)
            .bind(&node.id)
            .bind(&node.prefix_hash)
            .execute(&mut **tx)
            .await?;
            reparent_map.insert(node.id.clone(), (eff_pid, eff_depth.saturating_sub(1)));
            updated = updated.saturating_add(1);
            continue;
        }

        let new_membership = compute_membership_hash(&deduped_refs);
        let new_prefix = compute_prefix_hash(
            &node.scope,
            node.role,
            Some(&parent_prefix),
            &new_membership,
        );
        if reparented || new_membership != node.membership_hash || new_prefix != node.prefix_hash {
            let summary = if new_membership != node.membership_hash {
                let ref_recs: Vec<&MemoryRecord> = deduped_refs
                    .iter()
                    .filter_map(|(id, _)| live_records.get(id))
                    .collect();
                build_nav_summary(&node.label, &ref_recs)
            } else {
                node.nav_summary.clone()
            };
            let persisted_prefix = Store::upsert_tree_node_tx(
                tx,
                &node.id,
                Some(&eff_pid),
                &node.scope,
                &node.kind,
                node.role,
                &node.label,
                &summary,
                &deduped_refs,
                Some(&parent_prefix),
                eff_depth,
                node.sort_order,
                node.distinct_tasks,
                node.stability_score,
                "active",
            )
            .await?;
            if persisted_prefix != node.prefix_hash {
                let ts = Utc::now().to_rfc3339();
                sqlx::query(
                    "UPDATE context_cache_slots
                     SET valid = 0, updated_at = ?
                     WHERE (node_id = ? AND prefix_hash != ?) OR prefix_hash = ?",
                )
                .bind(&ts)
                .bind(&node.id)
                .bind(&persisted_prefix)
                .bind(&node.prefix_hash)
                .execute(&mut **tx)
                .await?;
            }
            prefix_by_id.insert(node.id.clone(), persisted_prefix);
            updated = updated.saturating_add(1);
        } else {
            prefix_by_id.insert(node.id.clone(), node.prefix_hash.clone());
        }

        let mut combined = parent_ancestors;
        combined.extend(deduped_refs.iter().map(|(id, _)| id.clone()));
        ancestor_refs_by_id.insert(node.id.clone(), combined);
    }

    Ok(updated)
}

async fn recompute_subtree_prefix_hashes_tx(
    tx: &mut Transaction<'_, Sqlite>,
    parent_id: &str,
    parent_prefix_hash: &str,
    now: &str,
) -> Result<()> {
    let mut frontier: Vec<(String, String)> =
        vec![(parent_id.to_owned(), parent_prefix_hash.to_owned())];
    while !frontier.is_empty() {
        let mut next_frontier = Vec::new();
        for (pid, p_prefix) in frontier {
            let children = sqlx::query(
                "SELECT id, scope, role, membership_hash, prefix_hash
                 FROM context_tree_nodes
                 WHERE parent_id = ? AND status != 'archived'",
            )
            .bind(&pid)
            .fetch_all(&mut **tx)
            .await?;
            for child in children {
                let child_id: String = child.get("id");
                let child_scope: String = child.get("scope");
                let child_role_raw: Option<String> = child.get("role");
                let child_membership: String = child.get("membership_hash");
                let old_prefix: String = child.get("prefix_hash");
                let child_role = child_role_raw.as_deref().and_then(str_to_role);
                let new_prefix = compute_prefix_hash(
                    &child_scope,
                    child_role,
                    Some(&p_prefix),
                    &child_membership,
                );
                if new_prefix != old_prefix {
                    sqlx::query(
                        "UPDATE context_tree_nodes
                         SET prefix_hash = ?, updated_at = ?
                         WHERE id = ?",
                    )
                    .bind(&new_prefix)
                    .bind(now)
                    .bind(&child_id)
                    .execute(&mut **tx)
                    .await?;
                    sqlx::query(
                        "UPDATE context_cache_slots
                         SET valid = 0, updated_at = ?
                         WHERE (node_id = ? AND prefix_hash != ?) OR prefix_hash = ?",
                    )
                    .bind(now)
                    .bind(&child_id)
                    .bind(&new_prefix)
                    .bind(&old_prefix)
                    .execute(&mut **tx)
                    .await?;
                }
                next_frontier.push((child_id, new_prefix));
            }
        }
        frontier = next_frontier;
    }
    Ok(())
}

async fn merge_duplicate_siblings(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &str,
) -> Result<u32> {
    let rows = sqlx::query(
        "SELECT id, parent_id, role, prefix_hash, stability_score, distinct_tasks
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
        let keeper_prefix: String = rows[i].get("prefix_hash");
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
            let other_prefix: String = other.get("prefix_hash");
            if keeper_parent != other_parent || keeper_role != other_role {
                continue;
            }
            let other_mems: Vec<&str> = refs_map
                .get(&other_id)
                .map(|v| v.iter().map(String::as_str).collect())
                .unwrap_or_default();
            if overlap_ratio_ids(&keeper_mems, &other_mems) >= 0.80 {
                // Re-parent any children of the duplicate onto the higher-stability keeper,
                // then recursively recompute their prefix hashes in topological order.
                let reparented = sqlx::query(
                    "UPDATE context_tree_nodes SET parent_id = ?, updated_at = ?
                     WHERE parent_id = ?",
                )
                .bind(&keeper_id)
                .bind(&now)
                .bind(&other_id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
                if reparented > 0 {
                    recompute_subtree_prefix_hashes_tx(tx, &keeper_id, &keeper_prefix, &now)
                        .await?;
                }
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
                if other_prefix != keeper_prefix {
                    sqlx::query(
                        "UPDATE context_cache_slots SET valid = 0, updated_at = ?
                         WHERE node_id = ? OR prefix_hash = ?",
                    )
                    .bind(&now)
                    .bind(&other_id)
                    .bind(&other_prefix)
                    .execute(&mut **tx)
                    .await?;
                } else {
                    sqlx::query(
                        "UPDATE context_cache_slots SET valid = 0, updated_at = ?
                         WHERE node_id = ?",
                    )
                    .bind(&now)
                    .bind(&other_id)
                    .execute(&mut **tx)
                    .await?;
                }
                archived_ids.insert(other_id);
                merged = merged.saturating_add(1);
            }
        }
    }
    Ok(merged)
}

async fn demote_low_value_nodes(tx: &mut Transaction<'_, Sqlite>, scope: &str) -> Result<u32> {
    let now = Utc::now().to_rfc3339();
    // Demote only non-root active branches (parent_id IS NOT NULL) whose negative
    // feedback outweighs positive use, cascading demotion + valid=0 + cache-slot
    // invalidation to all non-archived descendants in the same transaction.
    let affected: Vec<(String, String)> = sqlx::query_as(
        "WITH RECURSIVE demote_roots(id) AS (
            SELECT id FROM context_tree_nodes
            WHERE scope = ? AND status = 'active'
              AND parent_id IS NOT NULL AND kind != 'root'
              AND negative_feedback >= 2
              AND negative_feedback > positive_feedback + 1
        ),
        affected(id) AS (
            SELECT id FROM demote_roots
            UNION
            SELECT n.id FROM context_tree_nodes n
            JOIN affected a ON n.parent_id = a.id
            WHERE n.status != 'archived'
        )
        SELECT n.id, n.prefix_hash
        FROM context_tree_nodes n
        JOIN affected a ON n.id = a.id",
    )
    .bind(scope)
    .fetch_all(&mut **tx)
    .await?;
    if affected.is_empty() {
        return Ok(0);
    }
    let ids: Vec<&str> = affected.iter().map(|(id, _)| id.as_str()).collect();
    let hashes: Vec<&str> = affected.iter().map(|(_, h)| h.as_str()).collect();
    let ids_json = serde_json::to_string(&ids)?;
    let hashes_json = serde_json::to_string(&hashes)?;
    let res = sqlx::query(
        "UPDATE context_tree_nodes
         SET status = 'demoted',
             valid = 0,
             invalidated_reason = 'demoted due to negative feedback',
             updated_at = ?
         WHERE id IN (SELECT value FROM json_each(?))",
    )
    .bind(&now)
    .bind(&ids_json)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE context_cache_slots
         SET valid = 0, updated_at = ?
         WHERE node_id IN (SELECT value FROM json_each(?))
            OR prefix_hash IN (SELECT value FROM json_each(?))",
    )
    .bind(&now)
    .bind(&ids_json)
    .bind(&hashes_json)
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
