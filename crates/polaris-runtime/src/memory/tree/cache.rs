//! Physical provider cache slot routing decoupled from the logical context tree.
//!
//! Strict separation invariants:
//! - Logical nodes share selection experience across models and sessions.
//! - Physical cache slots are strictly keyed by
//!   `(provider_protocol, auth_domain, model, effort, config_hash, prefix_hash)`.
//! - Cross-model requests NEVER share a physical `prompt_cache_key` or assume
//!   compatible KV state.
//! - Only provider-reported `cached_input_tokens > 0` counts as a cache hit.

use crate::store::Result;
use crate::util::hash;
use crate::Store;
use chrono::Utc;
use polaris_core::{AgentId, ContextCacheSlot, TaskId};
use sqlx::Row;

/// Complete physical cache domain identifying a provider-compatible KV prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalCacheDomain {
    pub scope: String,
    pub node_id: Option<String>,
    pub prefix_hash: String,
    pub provider_protocol: String,
    pub auth_domain: String,
    pub model: String,
    pub config_hash: String,
}

/// Persisted warm checkpoint metadata for a cross-task native prefix fork.
#[derive(Debug, Clone)]
pub struct WarmForkCheckpoint {
    pub slot_key: String,
    pub prompt_cache_key: String,
    pub prefix_hash: String,
    pub source_task: TaskId,
    pub source_agent: AgentId,
    pub source_stream: String,
    pub source_version: uuid::Uuid,
}

impl PhysicalCacheDomain {
    /// Deterministic physical slot identity. Any difference in scope, provider,
    /// authorization/account domain, model, reasoning/tool/system config, or
    /// exact logical prefix produces a distinct slot key.
    pub(crate) fn slot_key(&self) -> String {
        hash(&format!(
            "slot|{}|{}|{}|{}|{}|{}",
            self.scope,
            self.provider_protocol,
            self.auth_domain,
            self.model,
            self.config_hash,
            self.prefix_hash
        ))
    }

    /// Stable, provider-safe `prompt_cache_key` reusable across sessions within
    /// the exact same physical cache domain and valid logical prefix.
    pub(crate) fn prompt_cache_key(&self) -> String {
        let key = self.slot_key();
        format!("polaris:ctx:{}", &key[..24])
    }
}

/// Build a canonical configuration fingerprint covering reasoning effort,
/// tool schema definitions, and the base system prompt prefix.
pub(crate) fn config_fingerprint(
    effort: &str,
    tools: &[serde_json::Value],
    system_base: Option<&str>,
) -> String {
    let tools_json = serde_json::to_string(tools).unwrap_or_default();
    let system_hash = system_base.map(hash).unwrap_or_default();
    hash(&format!("{effort}|{}|{system_hash}", hash(&tools_json)))
}

/// Derive a non-secret authorization/connection domain string from a runtime
/// execution identity (or explicit profile/account key).
pub(crate) fn auth_domain_from_identity(
    protocol: Option<&str>,
    execution_identity: Option<u64>,
) -> String {
    let proto = protocol.unwrap_or("generic");
    match execution_identity {
        Some(id) => hash(&format!("auth:{proto}:{id}")),
        None => format!("anon:{proto}"),
    }
}

impl Store {
    /// Resolve or create a valid physical cache slot for `domain`.
    /// If the backing logical node was invalidated, returns `Ok(None)` so the
    /// caller never routes to a stale cache slot.
    pub(crate) async fn resolve_cache_slot(
        &self,
        domain: &PhysicalCacheDomain,
    ) -> Result<Option<ContextCacheSlot>> {
        if let Some(node_id) = &domain.node_id {
            let valid: Option<i64> = sqlx::query_scalar(
                "SELECT valid FROM context_tree_nodes WHERE id = ? AND status = 'active'",
            )
            .bind(node_id)
            .fetch_optional(&self.pool)
            .await?;
            if valid != Some(1) {
                return Ok(None);
            }
        }
        let slot_key = domain.slot_key();
        let prompt_cache_key = domain.prompt_cache_key();
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO context_cache_slots(
                slot_key, prompt_cache_key, scope, node_id, prefix_hash,
                provider_protocol, auth_domain, model, config_hash,
                valid, requests, observed_hits, total_input_tokens,
                total_cached_tokens, created_at, updated_at
             ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 0, 0, 0, 0, ?, ?)
             ON CONFLICT(slot_key) DO UPDATE SET
                node_id = COALESCE(excluded.node_id, context_cache_slots.node_id),
                valid = 1,
                updated_at = excluded.updated_at",
        )
        .bind(&slot_key)
        .bind(&prompt_cache_key)
        .bind(&domain.scope)
        .bind(&domain.node_id)
        .bind(&domain.prefix_hash)
        .bind(&domain.provider_protocol)
        .bind(&domain.auth_domain)
        .bind(&domain.model)
        .bind(&domain.config_hash)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        self.get_cache_slot(&slot_key).await
    }

    pub async fn get_cache_slot(&self, slot_key: &str) -> Result<Option<ContextCacheSlot>> {
        let row = sqlx::query(
            "SELECT slot_key, prompt_cache_key, scope, node_id, prefix_hash,
                    provider_protocol, auth_domain, model, config_hash, valid,
                    requests, observed_hits, total_input_tokens, total_cached_tokens,
                    last_task_id, last_agent_id, created_at, updated_at, last_hit_at
             FROM context_cache_slots WHERE slot_key = ?",
        )
        .bind(slot_key)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(row_to_slot))
    }

    pub async fn list_cache_slots(
        &self,
        scope: Option<&str>,
        only_valid: bool,
    ) -> Result<Vec<ContextCacheSlot>> {
        let rows = if let Some(s) = scope {
            sqlx::query(
                "SELECT slot_key, prompt_cache_key, scope, node_id, prefix_hash,
                        provider_protocol, auth_domain, model, config_hash, valid,
                        requests, observed_hits, total_input_tokens, total_cached_tokens,
                        last_task_id, last_agent_id, created_at, updated_at, last_hit_at
                 FROM context_cache_slots
                 WHERE scope IN (?, 'global') AND (? = 0 OR valid = 1)
                 ORDER BY observed_hits DESC, updated_at DESC",
            )
            .bind(crate::util::scope(s))
            .bind(i64::from(only_valid))
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT slot_key, prompt_cache_key, scope, node_id, prefix_hash,
                        provider_protocol, auth_domain, model, config_hash, valid,
                        requests, observed_hits, total_input_tokens, total_cached_tokens,
                        last_task_id, last_agent_id, created_at, updated_at, last_hit_at
                 FROM context_cache_slots
                 WHERE (? = 0 OR valid = 1)
                 ORDER BY observed_hits DESC, updated_at DESC",
            )
            .bind(i64::from(only_valid))
            .fetch_all(&self.pool)
            .await?
        };
        Ok(rows.into_iter().map(row_to_slot).collect())
    }

    /// Record actual provider-reported usage for a physical cache slot.
    /// Increments `observed_hits` ONLY when `cached_input_tokens` is `Some(n)`
    /// with `n > 0`. Absence (`None`) never fabricates a hit.
    pub(crate) async fn record_cache_slot_observation(
        &self,
        slot_key: &str,
        task_id: TaskId,
        agent_id: AgentId,
        input_tokens: u32,
        cached_input_tokens: Option<u32>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let clamped_cached = cached_input_tokens.map(|c| c.min(input_tokens));
        let hit = clamped_cached.is_some_and(|c| c > 0);
        sqlx::query(
            "UPDATE context_cache_slots
             SET requests = requests + 1,
                 observed_hits = observed_hits + ?,
                 total_input_tokens = total_input_tokens + ?,
                 total_cached_tokens = total_cached_tokens + ?,
                 last_task_id = ?,
                 last_agent_id = ?,
                 updated_at = ?,
                 last_hit_at = CASE WHEN ? = 1 THEN ? ELSE last_hit_at END
             WHERE slot_key = ?",
        )
        .bind(i64::from(hit))
        .bind(i64::from(input_tokens))
        .bind(i64::from(clamped_cached.unwrap_or(0)))
        .bind(task_id.to_string())
        .bind(agent_id.to_string())
        .bind(&now)
        .bind(i64::from(hit))
        .bind(&now)
        .bind(slot_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Register a clean, committed prefix window checkpoint on a physical cache
    /// slot so a subsequent task or sub-agent in the exact same physical domain
    /// can fork natively from that committed checkpoint.
    pub async fn register_warm_fork_checkpoint(
        &self,
        domain: &PhysicalCacheDomain,
        source_task: TaskId,
        source_agent: AgentId,
        source_stream: &str,
        source_version: uuid::Uuid,
    ) -> Result<Option<String>> {
        let Some(slot) = self.resolve_cache_slot(domain).await? else {
            return Ok(None);
        };
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE context_cache_slots
             SET source_task_id = ?,
                 source_agent_id = ?,
                 source_stream = ?,
                 source_version = ?,
                 updated_at = ?
             WHERE slot_key = ? AND valid = 1",
        )
        .bind(source_task.to_string())
        .bind(source_agent.to_string())
        .bind(source_stream)
        .bind(source_version.to_string())
        .bind(&now)
        .bind(&slot.slot_key)
        .execute(&self.pool)
        .await?;
        Ok(Some(slot.slot_key))
    }

    /// Look up a valid, committed warm fork checkpoint matching `domain`.
    /// Returns `None` if the slot or its logical tree node has been invalidated.
    pub async fn find_warm_fork_checkpoint(
        &self,
        domain: &PhysicalCacheDomain,
    ) -> Result<Option<WarmForkCheckpoint>> {
        let slot_key = domain.slot_key();
        let row = sqlx::query(
            "SELECT s.slot_key, s.prompt_cache_key, s.prefix_hash,
                    s.source_task_id, s.source_agent_id, s.source_stream, s.source_version
             FROM context_cache_slots s
             LEFT JOIN context_tree_nodes n ON n.id = s.node_id
             WHERE s.slot_key = ? AND s.scope = ? AND s.valid = 1
               AND (s.node_id IS NULL OR (n.valid = 1 AND n.status = 'active'))
               AND s.source_task_id IS NOT NULL
               AND s.source_agent_id IS NOT NULL
               AND s.source_stream IS NOT NULL
               AND s.source_version IS NOT NULL",
        )
        .bind(&slot_key)
        .bind(&domain.scope)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let source_task: String = row.get("source_task_id");
        let source_agent: String = row.get("source_agent_id");
        let source_version: String = row.get("source_version");
        let (Ok(task_uuid), Ok(agent_uuid), Ok(ver_uuid)) = (
            uuid::Uuid::parse_str(&source_task),
            uuid::Uuid::parse_str(&source_agent),
            uuid::Uuid::parse_str(&source_version),
        ) else {
            return Ok(None);
        };
        Ok(Some(WarmForkCheckpoint {
            slot_key: row.get("slot_key"),
            prompt_cache_key: row.get("prompt_cache_key"),
            prefix_hash: row.get("prefix_hash"),
            source_task: TaskId(task_uuid),
            source_agent: AgentId(agent_uuid),
            source_stream: row.get("source_stream"),
            source_version: ver_uuid,
        }))
    }

    /// Check whether a logical `prefix_hash` is still valid in the context tree
    /// and cache slot registry (used during cross-task `Batch::Fork` verification).
    pub(crate) async fn prefix_hash_valid(&self, prefix_hash: &str) -> Result<bool> {
        let any_invalid: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM context_tree_nodes
             WHERE prefix_hash = ? AND (valid = 0 OR status != 'active')",
        )
        .bind(prefix_hash)
        .fetch_one(&self.pool)
        .await?;
        if any_invalid > 0 {
            return Ok(false);
        }
        let any_valid: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM context_tree_nodes
             WHERE prefix_hash = ? AND valid = 1 AND status = 'active'",
        )
        .bind(prefix_hash)
        .fetch_one(&self.pool)
        .await?;
        if any_valid > 0 {
            return Ok(true);
        }
        // If no logical tree node owns this hash (e.g. ad-hoc warm discovery slot),
        // require at least one valid registered cache slot and no invalidated slot
        // (fail-closed for unknown or deleted prefix hashes).
        let slot_invalid: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM context_cache_slots WHERE prefix_hash = ? AND valid = 0",
        )
        .bind(prefix_hash)
        .fetch_one(&self.pool)
        .await?;
        let slot_valid: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM context_cache_slots WHERE prefix_hash = ? AND valid = 1",
        )
        .bind(prefix_hash)
        .fetch_one(&self.pool)
        .await?;
        Ok(slot_invalid == 0 && slot_valid > 0)
    }
}

fn row_to_slot(r: sqlx::sqlite::SqliteRow) -> ContextCacheSlot {
    let last_task_id = r
        .get::<Option<String>, _>("last_task_id")
        .and_then(|s| uuid::Uuid::parse_str(&s).ok())
        .map(TaskId);
    let last_agent_id = r
        .get::<Option<String>, _>("last_agent_id")
        .and_then(|s| uuid::Uuid::parse_str(&s).ok())
        .map(AgentId);
    ContextCacheSlot {
        slot_key: r.get("slot_key"),
        prompt_cache_key: r.get("prompt_cache_key"),
        scope: r.get("scope"),
        node_id: r.get("node_id"),
        prefix_hash: r.get("prefix_hash"),
        provider_protocol: r.get("provider_protocol"),
        auth_domain: r.get("auth_domain"),
        model: r.get("model"),
        config_hash: r.get("config_hash"),
        valid: r.get::<i64, _>("valid") != 0,
        requests: r.get::<i64, _>("requests") as u32,
        observed_hits: r.get::<i64, _>("observed_hits") as u32,
        total_input_tokens: r.get::<i64, _>("total_input_tokens") as u64,
        total_cached_tokens: r.get::<i64, _>("total_cached_tokens") as u64,
        last_task_id,
        last_agent_id,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
        last_hit_at: r.get("last_hit_at"),
    }
}

#[cfg(test)]
mod scope_isolation_tests {
    use super::*;

    fn sample_domain(scope: &str) -> PhysicalCacheDomain {
        PhysicalCacheDomain {
            scope: scope.into(),
            node_id: None,
            prefix_hash: "prefix-abc".into(),
            provider_protocol: "openai_responses".into(),
            auth_domain: "auth-1".into(),
            model: "gpt-5".into(),
            config_hash: "cfg-1".into(),
        }
    }

    #[test]
    fn slot_key_incorporates_scope() {
        let a = sample_domain("proj-a");
        let b = sample_domain("proj-b");
        assert_ne!(a.slot_key(), b.slot_key());
        assert_ne!(a.prompt_cache_key(), b.prompt_cache_key());
    }

    #[tokio::test]
    async fn find_warm_fork_checkpoint_enforces_scope_predicate() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let domain_a = sample_domain("proj-a");
        let domain_b = sample_domain("proj-b");
        let source_task = TaskId::new();
        let source_agent = AgentId::new();
        let source_version = uuid::Uuid::new_v4();

        store
            .register_warm_fork_checkpoint(
                &domain_a,
                source_task,
                source_agent,
                "model:main",
                source_version,
            )
            .await
            .unwrap();
        assert!(store
            .find_warm_fork_checkpoint(&domain_a)
            .await
            .unwrap()
            .is_some());
        assert!(store
            .find_warm_fork_checkpoint(&domain_b)
            .await
            .unwrap()
            .is_none());

        // Defense in depth: even if a DB row's scope column differs from domain.scope
        // for the same slot_key, find_warm_fork_checkpoint must reject it.
        sqlx::query("UPDATE context_cache_slots SET scope = 'proj-other' WHERE slot_key = ?")
            .bind(domain_a.slot_key())
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(store
            .find_warm_fork_checkpoint(&domain_a)
            .await
            .unwrap()
            .is_none());
    }
}
