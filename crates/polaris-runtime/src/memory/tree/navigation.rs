//! Tree-first navigation with deterministic indexing, optional lightweight
//! router disambiguation, strict permission/version verification, and
//! supplemental exploration signals.

use super::{router, KIND_PREFIX, KIND_ROOT};
use crate::memory::{lexical_score, query_words, valid, MemoryService};
use crate::store::Result;
use chrono::Utc;
use polaris_core::{AgentRole, ContextTreeNode, MemoryRecord, MemorySettings};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Result of navigating the logical context tree for a recall turn.
#[derive(Debug, Default)]
pub(crate) struct TreeNavigationPlan {
    /// Ordered node IDs traversed from root to chosen branch(es).
    pub tree_path: Vec<String>,
    /// Primary logical node ID owning the shared prefix (used to resolve a
    /// physical cache slot in M3).
    pub primary_node_id: Option<String>,
    /// Exact cumulative `prefix_hash` of the primary logical prefix node.
    pub prefix_hash: Option<String>,
    /// Ordered `(memory_id, node_id, boost_score)` activated via the tree path.
    /// Stable prefix memories come first in exact canonical order.
    pub ordered_memories: Vec<(String, String, f32)>,
    /// `"tree_deterministic"` or `"tree_router_model"`, or `None` if no valid
    /// tree applied and flat recall is used directly.
    pub decision_source: Option<&'static str>,
    /// Whether supplemental flat/associative retrieval should still search for
    /// additional memories outside the selected tree path.
    pub explore_flat: bool,
    /// Tokens spent if the optional lightweight router model was called.
    pub router_tokens: u32,
}

impl MemoryService {
    /// Navigate valid context-tree nodes for `(project, role)` against current
    /// query cues.
    ///
    /// Behavior:
    /// 1. If no valid active tree nodes exist for this scope/role, returns an
    ///    empty plan with `explore_flat = true` (cold-start fallback).
    /// 2. Deterministically scores root/prefix and child branches using node
    ///    labels, navigation summaries, role fit, and stability.
    /// 3. If a single clear branch wins (or only root/prefix exists), selects
    ///    deterministically with ZERO extra model calls.
    /// 4. If multiple sibling branches compete with a narrow score margin AND a
    ///    router model is configured (or injected), calls the lightweight router
    ///    with node summaries only.
    /// 5. Materializes ordered memory references while re-verifying every
    ///    referenced record against live `version`, `status`, `scope`, `roles`,
    ///    validity window, and supersession rules.
    pub(crate) async fn navigate_context_tree(
        &self,
        project: &str,
        role: AgentRole,
        queries: &[(&str, &str)],
        live_records: &HashMap<&str, &MemoryRecord>,
        settings: &MemorySettings,
    ) -> Result<TreeNavigationPlan> {
        let nodes = self.store.context_tree_nodes(Some(project), false).await?;
        let eligible: Vec<ContextTreeNode> = nodes
            .into_iter()
            .filter(|n| {
                n.valid
                    && n.status == "active"
                    && n.role.is_none_or(|r| r == role)
                    && (n.scope == project || n.scope == "global")
            })
            .collect();
        if eligible.is_empty() {
            return Ok(TreeNavigationPlan {
                explore_flat: true,
                ..Default::default()
            });
        }

        let query_tokens: Vec<Vec<String>> = queries
            .iter()
            .map(|(_, text)| query_words(text))
            .filter(|w| !w.is_empty())
            .collect();

        // Score each node deterministically from its label + nav_summary + scope/role fit.
        let mut scored: Vec<(&ContextTreeNode, f32)> = eligible
            .iter()
            .map(|node| {
                let text = format!("{} {}", node.label, node.nav_summary).to_lowercase();
                let lex = query_tokens
                    .iter()
                    .map(|words| lexical_score(words, &text))
                    .fold(0.0_f32, f32::max);
                let scope_bonus = if node.scope == project { 0.15 } else { 0.05 };
                let role_bonus = if node.role == Some(role) { 0.12 } else { 0.0 };
                let stability_bonus = ((node.stability_score as f32).min(5.0) / 5.0) * 0.10;
                let prefix_bonus = if node.kind == KIND_PREFIX || node.kind == KIND_ROOT {
                    0.20
                } else {
                    0.0
                };
                (node, lex + scope_bonus + role_bonus + stability_bonus + prefix_bonus)
            })
            .collect();

        // Separate root/prefix nodes (always evaluated first) from child branches.
        let mut selected_nodes: Vec<&ContextTreeNode> = Vec::new();
        let mut selected_ids: HashSet<String> = HashSet::new();
        let mut roots: Vec<(&ContextTreeNode, f32)> = scored
            .iter()
            .copied()
            .filter(|(n, _)| n.parent_id.is_none())
            .collect();
        roots.sort_by(|a, b| {
            // Project-scoped root first, then global root.
            let pa = usize::from(a.0.scope != project);
            let pb = usize::from(b.0.scope != project);
            pa.cmp(&pb)
                .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| a.0.id.cmp(&b.0.id))
        });
        for (root, _) in &roots {
            if !root.refs.is_empty() && selected_ids.insert(root.id.clone()) {
                selected_nodes.push(*root);
            }
        }

        let mut branches: Vec<(&ContextTreeNode, f32)> = scored
            .iter()
            .copied()
            .filter(|(n, _)| n.parent_id.is_some() && !n.refs.is_empty())
            .collect();
        branches.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.id.cmp(&b.0.id))
        });

        let mut decision_source = "tree_deterministic";
        let mut explore_flat = true;
        let mut router_tokens = 0u32;
        let mut router_empty_fallback = false;

        if !branches.is_empty() {
            // Check whether deterministic branch ranking is ambiguous:
            // >= 2 competing branches with close scores (margin < 0.15) or
            // low-to-medium lexical clarity.
            let top_score = branches[0].1;
            let ambiguous = branches.len() >= 2 && (top_score - branches[1].1) < 0.15;

            if ambiguous {
                if let Some((client, model)) = self.resolve_router_client(settings).await {
                    let timeout = Duration::from_secs(settings.reflection_timeout_secs.clamp(5, 20));
                    if let Some(outcome) = router::route_ambiguous_branches(
                        client.as_ref(),
                        model,
                        role,
                        queries,
                        &branches,
                        timeout,
                    )
                    .await
                    {
                        router_tokens = outcome.usage.total();
                        let by_id: HashMap<&str, &ContextTreeNode> =
                            eligible.iter().map(|n| (n.id.as_str(), n)).collect();
                        let mut added_branches = 0usize;
                        for nid in outcome.decision.selected_node_ids {
                            if let Some(&node) = by_id.get(nid.as_str()) {
                                if selected_ids.insert(node.id.clone()) {
                                    selected_nodes.push(node);
                                    added_branches += 1;
                                }
                            }
                        }
                        if added_branches > 0 {
                            decision_source = "tree_router_model";
                            explore_flat = outcome.decision.explore_flat;
                        } else {
                            // Router returned no valid new branches; fall back to deterministic
                            // branch selection and force flat exploration open (fail-open).
                            router_empty_fallback = true;
                        }
                    }
                }
            }

            // Deterministic branch selection if router was not needed or returned nothing.
            if decision_source == "tree_deterministic" {
                let threshold = 0.28_f32;
                let mut picked_branch = false;
                for (branch, score) in branches.iter().take(2) {
                    // Require meaningful lexical overlap or role match to activate a branch.
                    if (*score >= threshold || branch.role == Some(role))
                        && selected_ids.insert(branch.id.clone())
                    {
                        selected_nodes.push(*branch);
                        picked_branch = true;
                    }
                }
                // High-confidence deterministic match still keeps a light
                // exploration path when novel queries arrive, but marks exact
                // coverage clearly.
                explore_flat = router_empty_fallback || !picked_branch || top_score < 0.65;
            }
        }

        // Preserve canonical depth order: roots/prefixes first, then child branches.
        selected_nodes.sort_by(|a, b| {
            a.depth
                .cmp(&b.depth)
                .then_with(|| a.sort_order.cmp(&b.sort_order))
                .then_with(|| a.id.cmp(&b.id))
        });

        let now = Utc::now();
        let eligible_by_id: HashMap<&str, &ContextTreeNode> =
            eligible.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut seen_mem = HashSet::new();
        let mut ordered_memories = Vec::new();
        let mut verified_path = Vec::new();
        let mut stale_nodes = Vec::new();
        let mut stale_ids: HashSet<String> = HashSet::new();

        for node in &selected_nodes {
            let mut ancestor_stale = false;
            let mut cursor = node.parent_id.as_deref();
            while let Some(pid) = cursor {
                if stale_ids.contains(pid) {
                    ancestor_stale = true;
                    break;
                }
                cursor = eligible_by_id.get(pid).and_then(|p| p.parent_id.as_deref());
            }

            let mut node_had_valid_ref = false;
            let mut node_stale = false;
            for r in &node.refs {
                let Some(&live) = live_records.get(r.memory_id.as_str()) else {
                    node_stale = true;
                    continue;
                };
                // Strict live re-verification: version, status, validity window,
                // scope, structural node-role compatibility, caller role authorization,
                // and non-private guarantees.
                let role_incompatible = match node.role {
                    None => !live.roles.is_empty(),
                    Some(r) => !live.roles.is_empty() && !live.roles.contains(&r),
                };
                let scope_incompatible = live.scope != node.scope
                    && !(node.scope != "global" && live.scope == "global");
                if live.version != r.memory_version
                    || live.status != "active"
                    || valid(live, now).is_some()
                    || (live.scope != project && live.scope != "global")
                    || scope_incompatible
                    || role_incompatible
                    || (!live.roles.is_empty() && !live.roles.contains(&role))
                    || live.id.starts_with(crate::memory::store::CHAT_CORRECTION_PREFIX)
                {
                    node_stale = true;
                    continue;
                }
                node_had_valid_ref = true;
                if seen_mem.insert(live.id.clone()) {
                    // Prefix nodes get slightly stronger priority than child branches
                    // while preserving exact canonical order.
                    let boost = if node.depth == 0 { 0.45 } else { 0.35 };
                    ordered_memories.push((live.id.clone(), node.id.clone(), boost));
                }
            }
            if node_stale {
                stale_ids.insert(node.id.clone());
                stale_nodes.push(node.id.clone());
            } else if ancestor_stale {
                stale_ids.insert(node.id.clone());
            } else if node_had_valid_ref {
                verified_path.push(node.id.clone());
            }
        }

        // Immediately invalidate any node discovered to hold a stale version
        // (defense-in-depth alongside transactional write invalidation).
        let had_stale_nodes = !stale_nodes.is_empty();
        for stale_id in stale_nodes {
            let _ = self
                .store
                .invalidate_tree_node(&stale_id, "runtime version/validity mismatch")
                .await;
        }
        if had_stale_nodes {
            explore_flat = true;
        }

        if verified_path.is_empty() {
            return Ok(TreeNavigationPlan {
                ordered_memories,
                explore_flat: true,
                router_tokens,
                ..Default::default()
            });
        }

        // Primary logical node for physical cache routing: deepest verified
        // project-scoped node in the selected path (or deepest verified node).
        let by_id: HashMap<&str, &ContextTreeNode> =
            selected_nodes.iter().map(|n| (n.id.as_str(), *n)).collect();
        let primary = verified_path
            .iter()
            .rev()
            .filter_map(|id| by_id.get(id.as_str()).copied())
            .find(|n| n.scope == project)
            .or_else(|| {
                verified_path
                    .iter()
                    .rev()
                    .filter_map(|id| by_id.get(id.as_str()).copied())
                    .next()
            });

        // Clean up unused variable warning if any.
        let _ = &mut scored;

        Ok(TreeNavigationPlan {
            tree_path: verified_path,
            primary_node_id: primary.map(|n| n.id.clone()),
            prefix_hash: primary.map(|n| n.prefix_hash.clone()),
            ordered_memories,
            decision_source: Some(decision_source),
            explore_flat,
            router_tokens,
        })
    }

    async fn resolve_router_client(
        &self,
        settings: &MemorySettings,
    ) -> Option<(std::sync::Arc<dyn crate::llm::LlmClient>, crate::llm::ModelId)> {
        if let Some(override_router) = self.router_override.lock().await.clone() {
            return Some((override_router.client, override_router.model));
        }
        match self.models.context_router(settings).await {
            Ok(Some(binding)) => Some((binding.client, binding.model)),
            Ok(None) => None,
            Err(error) => {
                tracing::debug!(%error, "context-tree router model unavailable; falling back to deterministic routing");
                None
            }
        }
    }
}
