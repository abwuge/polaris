//! Cross-session recall co-occurrence and reuse analytics.
//!
//! Strictly separates:
//! - In-session repetition (multiple turns inside the same `(task_id, agent_id)`)
//! - Cross-session reuse (distinct `task_id`s activating the same memory or set)
//! - Effective reuse (excluding `inapplicable`/`error` penalized records)
//! - Provider-reported cache telemetry (never fabricating hits when omitted)

use crate::memory::usage::UsageAnalyticsRow;
use crate::store::Result;
use crate::Store;
use chrono::Utc;
use polaris_core::{AgentId, AgentRole, MemoryRecord, TaskId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryReuseStats {
    pub memory_id: String,
    pub scope: String,
    pub total_selections: u32,
    pub in_session_repeats: u32,
    pub cross_session_tasks: u32,
    pub distinct_sessions: u32,
    pub positive_feedback: u32,
    pub negative_feedback: u32,
    pub roles: Vec<AgentRole>,
    /// Effective cross-session reuse score after discounting negative feedback.
    pub effective_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CooccurringCluster {
    pub scope: String,
    pub role: Option<AgentRole>,
    pub memory_ids: Vec<String>,
    pub distinct_tasks: u32,
    pub in_session_repeats: u32,
    pub support_ratio: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ObservedCacheSummary {
    pub total_receipts: u32,
    pub receipts_with_reported_usage: u32,
    pub receipts_with_reported_cache: u32,
    pub receipts_with_observed_hits: u32,
    pub total_observed_input_tokens: u64,
    pub total_observed_cached_tokens: u64,
    pub tree_routed_receipts: u32,
    pub flat_receipts: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecallCooccurrenceReport {
    pub scope: Option<String>,
    pub total_receipts: u32,
    pub distinct_tasks: u32,
    pub distinct_sessions: u32,
    pub in_session_repeat_selections: u32,
    pub cross_session_selections: u32,
    pub effective_cross_session_reuse_rate: f64,
    pub per_memory: Vec<MemoryReuseStats>,
    pub common_prefixes: Vec<CooccurringCluster>,
    pub branch_clusters: Vec<CooccurringCluster>,
    pub observed_cache: ObservedCacheSummary,
}

#[derive(Default)]
struct MemoryAcc {
    total_selections: u32,
    in_session_repeats: u32,
    tasks: HashSet<TaskId>,
    sessions: HashSet<(TaskId, Option<AgentId>)>,
    roles: BTreeSet<AgentRole>,
}

/// Analyze persisted `memory_usages` receipts to quantify cross-session reuse,
/// distinguish same-session noise, and identify stable candidate prefixes and
/// branching clusters.
pub(crate) async fn analyze_recall_cooccurrence(
    store: &Store,
    project: Option<&str>,
    limit: i64,
) -> Result<RecallCooccurrenceReport> {
    let rows = store.usage_receipts_for_analytics(project, limit).await?;
    let active_records = load_live_records(store, project).await?;
    let feedback = load_feedback_counts(store).await?;
    Ok(compute_report(project, &rows, &active_records, &feedback))
}

async fn load_live_records(
    store: &Store,
    project: Option<&str>,
) -> Result<HashMap<String, MemoryRecord>> {
    let bodies: Vec<String> = if let Some(p) = project {
        sqlx::query_scalar(
            "SELECT body FROM memory_records
             WHERE scope IN (?, 'global') AND status IN ('active','tentative','conflict')",
        )
        .bind(crate::util::scope(p))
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

async fn load_feedback_counts(store: &Store) -> Result<HashMap<String, (u32, u32)>> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT memory_id, kind, COUNT(*) FROM memory_feedback GROUP BY memory_id, kind",
    )
    .fetch_all(&store.pool)
    .await?;
    let mut out: HashMap<String, (u32, u32)> = HashMap::new();
    for (id, kind, count) in rows {
        let entry = out.entry(id).or_default();
        if kind == "correct" {
            entry.0 = entry.0.saturating_add(count as u32);
        } else if kind == "inapplicable" || kind == "error" {
            entry.1 = entry.1.saturating_add(count as u32);
        }
    }
    Ok(out)
}

pub(crate) fn compute_report(
    project: Option<&str>,
    rows: &[UsageAnalyticsRow],
    live_records: &HashMap<String, MemoryRecord>,
    feedback: &HashMap<String, (u32, u32)>,
) -> RecallCooccurrenceReport {
    let now = Utc::now();
    let mut all_tasks: HashSet<TaskId> = HashSet::new();
    let mut all_sessions: HashSet<(TaskId, Option<AgentId>)> = HashSet::new();
    let mut mem_acc: HashMap<String, MemoryAcc> = HashMap::new();
    // Deduplicated per-task memory sets by scope (and by scope+role) so
    // high-turn single tasks cannot bias cross-session co-occurrence.
    let mut task_sets_by_scope: BTreeMap<String, HashMap<TaskId, BTreeSet<String>>> =
        BTreeMap::new();
    let mut task_sets_by_scope_role: BTreeMap<(String, AgentRole), HashMap<TaskId, BTreeSet<String>>> =
        BTreeMap::new();
    let mut session_seen: HashMap<(TaskId, Option<AgentId>), HashSet<String>> = HashMap::new();

    let mut in_session_repeat_selections = 0u32;
    let mut cross_session_selections = 0u32;
    let mut cache = ObservedCacheSummary::default();

    for row in rows {
        cache.total_receipts = cache.total_receipts.saturating_add(1);
        if let Some(input) = row.observed_input_tokens {
            cache.receipts_with_reported_usage =
                cache.receipts_with_reported_usage.saturating_add(1);
            cache.total_observed_input_tokens = cache
                .total_observed_input_tokens
                .saturating_add(u64::from(input));
        }
        if let Some(cached) = row.observed_cached_tokens {
            cache.receipts_with_reported_cache =
                cache.receipts_with_reported_cache.saturating_add(1);
            cache.total_observed_cached_tokens = cache
                .total_observed_cached_tokens
                .saturating_add(u64::from(cached));
            if cached > 0 {
                cache.receipts_with_observed_hits =
                    cache.receipts_with_observed_hits.saturating_add(1);
            }
        }
        match row.decision_source.as_deref() {
            Some("tree_deterministic" | "tree_router_model") => {
                cache.tree_routed_receipts = cache.tree_routed_receipts.saturating_add(1);
            }
            _ => {
                cache.flat_receipts = cache.flat_receipts.saturating_add(1);
            }
        }

        all_tasks.insert(row.task_id);
        let session_key = (row.task_id, row.agent_id);
        all_sessions.insert(session_key);
        let seen_in_session = session_seen.entry(session_key).or_default();

        for (mem_id, _ver) in &row.selected {
            // Skip private chat corrections from shared cross-session tree promotion.
            if mem_id.starts_with(crate::memory::store::CHAT_CORRECTION_PREFIX) {
                continue;
            }
            let acc = mem_acc.entry(mem_id.clone()).or_default();
            acc.total_selections = acc.total_selections.saturating_add(1);
            acc.roles.insert(row.role);
            let is_repeat_in_session = !seen_in_session.insert(mem_id.clone());
            if is_repeat_in_session {
                acc.in_session_repeats = acc.in_session_repeats.saturating_add(1);
                in_session_repeat_selections = in_session_repeat_selections.saturating_add(1);
            } else {
                let first_time_in_task = acc.tasks.insert(row.task_id);
                acc.sessions.insert(session_key);
                if !first_time_in_task {
                    // Same task, different agent session (e.g. sub-agent reuse).
                    in_session_repeat_selections = in_session_repeat_selections.saturating_add(1);
                } else if acc.tasks.len() > 1 {
                    cross_session_selections = cross_session_selections.saturating_add(1);
                }
            }
            if live_records.contains_key(mem_id) {
                task_sets_by_scope
                    .entry(row.scope.clone())
                    .or_default()
                    .entry(row.task_id)
                    .or_default()
                    .insert(mem_id.clone());
                task_sets_by_scope_role
                    .entry((row.scope.clone(), row.role))
                    .or_default()
                    .entry(row.task_id)
                    .or_default()
                    .insert(mem_id.clone());
            }
        }
    }

    let mut per_memory: Vec<MemoryReuseStats> = mem_acc
        .into_iter()
        .map(|(memory_id, acc)| {
            let (pos, neg) = feedback.get(&memory_id).copied().unwrap_or((0, 0));
            let cross_tasks = acc.tasks.len() as u32;
            let penalty = 0.75_f64.powi(neg as i32);
            let boost = 1.0 + 0.15 * f64::from(pos.min(10));
            let effective_score = if cross_tasks >= 2 {
                f64::from(cross_tasks) * penalty * boost
            } else {
                0.0
            };
            let scope = live_records
                .get(&memory_id)
                .map(|r| r.scope.clone())
                .unwrap_or_else(|| "unknown".into());
            MemoryReuseStats {
                memory_id,
                scope,
                total_selections: acc.total_selections,
                in_session_repeats: acc.in_session_repeats,
                cross_session_tasks: cross_tasks,
                distinct_sessions: acc.sessions.len() as u32,
                positive_feedback: pos,
                negative_feedback: neg,
                roles: acc.roles.into_iter().collect(),
                effective_score,
            }
        })
        .collect();
    per_memory.sort_by(|a, b| {
        b.cross_session_tasks
            .cmp(&a.cross_session_tasks)
            .then_with(|| {
                b.effective_score
                    .partial_cmp(&a.effective_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.memory_id.cmp(&b.memory_id))
    });

    let effective_map: HashMap<&str, &MemoryReuseStats> = per_memory
        .iter()
        .map(|m| (m.memory_id.as_str(), m))
        .collect();

    // Identify common prefixes and role/topic branch clusters per scope.
    let mut common_prefixes = Vec::new();
    let mut branch_clusters = Vec::new();

    for (scope, tasks_map) in &task_sets_by_scope {
        let total_scope_tasks = tasks_map.len();
        if total_scope_tasks < 2 {
            continue;
        }
        let shared_superseded = super::superseded_ids_for_scope(live_records, scope, None, now);
        // Count per-memory task frequency within this scope.
        let mut mem_tasks: HashMap<&str, HashSet<TaskId>> = HashMap::new();
        for (task_id, mems) in tasks_map {
            for m in mems {
                mem_tasks.entry(m.as_str()).or_default().insert(*task_id);
            }
        }
        // Eligible common-prefix memories: active, non-expired, non-superseded,
        // scope-matching, role-agnostic, >= 2 distinct tasks,
        // negative_feedback <= positive_feedback + 1, and present across a strict
        // majority of scope tasks (>= 2/3, or 2/2 when only 2 tasks exist) so
        // two disjoint 50%/50% topic clusters become sibling branches instead of
        // merging into one shared prefix.
        let mut prefix_mems: Vec<&str> = mem_tasks
            .iter()
            .filter_map(|(&mid, tset)| {
                let rec = live_records.get(mid)?;
                if !super::is_tree_ref_eligible(rec, scope, None, &shared_superseded, now) {
                    return None;
                }
                let stats = effective_map.get(mid)?;
                if stats.negative_feedback > stats.positive_feedback.saturating_add(1) {
                    return None;
                }
                let ratio = tset.len() as f64 / total_scope_tasks as f64;
                let min_ratio = if total_scope_tasks <= 2 { 1.0 } else { 0.66 };
                if tset.len() >= 2 && ratio >= min_ratio {
                    Some(mid)
                } else {
                    None
                }
            })
            .collect();
        sort_canonical(&mut prefix_mems, live_records, &effective_map);

        let prefix_set: HashSet<&str> = prefix_mems.iter().copied().collect();
        if !prefix_mems.is_empty() {
            let supporting_tasks = tasks_map
                .values()
                .filter(|mems| prefix_mems.iter().all(|p| mems.contains(*p)))
                .count() as u32;
            let distinct_tasks = supporting_tasks.max(
                prefix_mems
                    .iter()
                    .filter_map(|m| mem_tasks.get(m).map(|s| s.len() as u32))
                    .min()
                    .unwrap_or(2),
            );
            let repeats: u32 = prefix_mems
                .iter()
                .filter_map(|m| effective_map.get(m).map(|s| s.in_session_repeats))
                .sum();
            common_prefixes.push(CooccurringCluster {
                scope: scope.clone(),
                role: None,
                memory_ids: prefix_mems.iter().map(|s| (*s).to_owned()).collect(),
                distinct_tasks,
                in_session_repeats: repeats,
                support_ratio: f64::from(distinct_tasks) / total_scope_tasks as f64,
            });
        }

        // Mine topic branch clusters from remaining co-occurring memories outside the common prefix.
        let mut residual_sets: Vec<(TaskId, BTreeSet<&str>)> = Vec::new();
        for (task_id, mems) in tasks_map {
            let rest: BTreeSet<&str> = mems
                .iter()
                .map(String::as_str)
                .filter(|m| {
                    !prefix_set.contains(m)
                        && live_records.get(*m).is_some_and(|r| {
                            super::is_tree_ref_eligible(r, scope, None, &shared_superseded, now)
                        })
                        && effective_map
                            .get(m)
                            .is_some_and(|s| s.negative_feedback <= s.positive_feedback + 1)
                })
                .collect();
            if !rest.is_empty() {
                residual_sets.push((*task_id, rest));
            }
        }
        // Group tasks with identical or overlapping residual sets (>= 2 distinct tasks).
        let mut residual_freq: HashMap<&str, HashSet<TaskId>> = HashMap::new();
        for (tid, rest) in &residual_sets {
            for &m in rest {
                residual_freq.entry(m).or_default().insert(*tid);
            }
        }
        // Build connected co-occurrence components where pairs co-occur in >= 2 distinct tasks.
        let frequent_residuals: Vec<&str> = residual_freq
            .iter()
            .filter(|(_, ts)| ts.len() >= 2)
            .map(|(&m, _)| m)
            .collect();
        let mut visited: HashSet<&str> = HashSet::new();
        for &seed in &frequent_residuals {
            if !visited.insert(seed) {
                continue;
            }
            let mut component = vec![seed];
            let mut queue = vec![seed];
            while let Some(cur) = queue.pop() {
                let cur_tasks = &residual_freq[cur];
                for &cand in &frequent_residuals {
                    if visited.contains(cand) {
                        continue;
                    }
                    let shared = cur_tasks.intersection(&residual_freq[cand]).count();
                    if shared >= 2 {
                        visited.insert(cand);
                        component.push(cand);
                        queue.push(cand);
                    }
                }
            }
            sort_canonical(&mut component, live_records, &effective_map);
            let mut union_tasks: HashSet<TaskId> = HashSet::new();
            for &m in &component {
                union_tasks.extend(&residual_freq[m]);
            }
            let distinct = union_tasks.len() as u32;
            if distinct >= 2 {
                let repeats: u32 = component
                    .iter()
                    .filter_map(|m| effective_map.get(m).map(|s| s.in_session_repeats))
                    .sum();
                branch_clusters.push(CooccurringCluster {
                    scope: scope.clone(),
                    role: None,
                    memory_ids: component.into_iter().map(str::to_owned).collect(),
                    distinct_tasks: distinct,
                    in_session_repeats: repeats,
                    support_ratio: f64::from(distinct) / total_scope_tasks as f64,
                });
            }
        }

        // Also mine role-specific branches (e.g., memories restricted to a role or consistently
        // recalled by one role outside the shared prefix).
        for ((r_scope, role), role_tasks) in &task_sets_by_scope_role {
            if r_scope != scope || role_tasks.len() < 2 {
                continue;
            }
            let role_superseded =
                super::superseded_ids_for_scope(live_records, scope, Some(*role), now);
            let mut role_freq: HashMap<&str, HashSet<TaskId>> = HashMap::new();
            for (tid, mems) in role_tasks {
                for m in mems {
                    let Some(rec) = live_records.get(m) else {
                        continue;
                    };
                    if !prefix_set.contains(m.as_str())
                        && !rec.roles.is_empty()
                        && super::is_tree_ref_eligible(
                            rec,
                            scope,
                            Some(*role),
                            &role_superseded,
                            now,
                        )
                    {
                        role_freq.entry(m.as_str()).or_default().insert(*tid);
                    }
                }
            }
            let mut role_mems: Vec<&str> = role_freq
                .iter()
                .filter(|(&m, ts)| {
                    ts.len() >= 2
                        && effective_map
                            .get(m)
                            .is_some_and(|s| s.negative_feedback <= s.positive_feedback + 1)
                })
                .map(|(&m, _)| m)
                .collect();
            if role_mems.is_empty() {
                continue;
            }
            sort_canonical(&mut role_mems, live_records, &effective_map);
            let mut union_tasks: HashSet<TaskId> = HashSet::new();
            for &m in &role_mems {
                union_tasks.extend(&role_freq[m]);
            }
            let distinct = union_tasks.len() as u32;
            let repeats: u32 = role_mems
                .iter()
                .filter_map(|m| effective_map.get(m).map(|s| s.in_session_repeats))
                .sum();
            branch_clusters.push(CooccurringCluster {
                scope: scope.clone(),
                role: Some(*role),
                memory_ids: role_mems.into_iter().map(str::to_owned).collect(),
                distinct_tasks: distinct,
                in_session_repeats: repeats,
                support_ratio: f64::from(distinct) / role_tasks.len() as f64,
            });
        }
    }

    let total_unique_task_selections: u32 = per_memory
        .iter()
        .map(|m| m.cross_session_tasks)
        .sum();
    let effective_cross_session_reuse_rate = if total_unique_task_selections == 0 {
        0.0
    } else {
        f64::from(cross_session_selections) / f64::from(total_unique_task_selections)
    };

    RecallCooccurrenceReport {
        scope: project.map(crate::util::scope),
        total_receipts: rows.len() as u32,
        distinct_tasks: all_tasks.len() as u32,
        distinct_sessions: all_sessions.len() as u32,
        in_session_repeat_selections,
        cross_session_selections,
        effective_cross_session_reuse_rate,
        per_memory,
        common_prefixes,
        branch_clusters,
        observed_cache: cache,
    }
}

fn sort_canonical(
    ids: &mut Vec<&str>,
    live_records: &HashMap<String, MemoryRecord>,
    effective_map: &HashMap<&str, &MemoryReuseStats>,
) {
    ids.sort_by(|a, b| {
        let pa = live_records.get(*a).and_then(|r| r.purpose);
        let pb = live_records.get(*b).and_then(|r| r.purpose);
        super::purpose_order(pa)
            .cmp(&super::purpose_order(pb))
            .then_with(|| {
                let da = effective_map.get(a).map_or(0, |s| s.cross_session_tasks);
                let db = effective_map.get(b).map_or(0, |s| s.cross_session_tasks);
                db.cmp(&da)
            })
            .then_with(|| {
                let sa = effective_map.get(a).map_or(0.0, |s| s.effective_score);
                let sb = effective_map.get(b).map_or(0.0, |s| s.effective_score);
                sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.cmp(b))
    });
}
