//! Selection receipts point to immutable revisions. The dashboard expands only
//! the requested history window, including the exact bytes of any excerpt.
use crate::{
    store::{Result, StoreError},
    Store,
};
use polaris_core::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Serialize, Deserialize)]
struct Receipt {
    id: String,
    task_id: TaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_id: Option<AgentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trigger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decision_source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tree_path: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    candidates: Vec<RecallCandidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dynamic_additions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_cache_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed_input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed_cached_tokens: Option<u32>,
    embedding_tokens: u32,
    packet: PacketRefs,
    excluded: BTreeMap<String, u32>,
    created_at: String,
}

#[derive(Serialize, Deserialize)]
struct PacketRefs {
    scope: String,
    role: AgentRole,
    estimated_chars: u32,
    items: Vec<Selection>,
}

#[derive(Serialize, Deserialize)]
struct Selection {
    memory_id: String,
    version: u32,
    /// Half-open UTF-8 byte range; absent for the entire revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    span: Option<(usize, usize)>,
    source_ids: Vec<String>,
    purpose: String,
    reason: String,
}

/// Compact receipt projection used by cross-session co-occurrence analytics
/// and tree evolution without hydrating memory revision text.
#[derive(Debug, Clone)]
pub(crate) struct UsageAnalyticsRow {
    pub task_id: TaskId,
    pub agent_id: Option<AgentId>,
    pub scope: String,
    pub role: AgentRole,
    pub decision_source: Option<String>,
    pub selected: Vec<(String, u32)>,
    pub observed_input_tokens: Option<u32>,
    pub observed_cached_tokens: Option<u32>,
}

type Revisions = HashMap<(String, u32), MemoryRevision>;

impl Store {
    async fn selected_revisions(&self, keys: HashSet<(&str, u32)>) -> Result<Revisions> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT r.body FROM json_each(?) k JOIN memory_revisions r
             ON r.memory_id=json_extract(k.value,'$[0]') AND r.version=json_extract(k.value,'$[1]')",
        )
        .bind(serde_json::to_string(&keys)?)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|body| {
                let rev: MemoryRevision = serde_json::from_str(&body)?;
                Ok(((rev.memory_id.clone(), rev.version), rev))
            })
            .collect()
    }

    pub async fn memory_save_usage(&self, usage: &MemoryUsage) -> Result<()> {
        let revisions = self
            .selected_revisions(
                usage
                    .packet
                    .items
                    .iter()
                    .map(|i| (i.memory_id.as_str(), i.version))
                    .collect(),
            )
            .await?;
        let mut items = Vec::with_capacity(usage.packet.items.len());
        for item in &usage.packet.items {
            let r = revision(&revisions, &item.memory_id, item.version)?;
            let span = if r.content == item.content {
                None
            } else {
                let start = r
                    .content
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain([r.content.len()])
                    .nth(item.content_start as usize)
                    .ok_or_else(|| {
                        StoreError::Invalid("recall excerpt is not in its cited revision".into())
                    })?;
                if !r.content[start..].starts_with(&item.content) {
                    return Err(StoreError::Invalid(
                        "recall excerpt differs from cited range".into(),
                    ));
                }
                Some((start, start + item.content.len()))
            };
            items.push(Selection {
                memory_id: item.memory_id.clone(),
                version: item.version,
                span,
                source_ids: item.source_ids.clone(),
                purpose: item.purpose.clone(),
                reason: item.reason.clone(),
            });
        }
        let receipt = Receipt {
            id: usage.id.clone(),
            task_id: usage.task_id,
            agent_id: usage.agent_id,
            turn_index: usage.turn_index,
            model: usage.model.clone(),
            provider_protocol: usage.provider_protocol.clone(),
            connection_key: usage.connection_key.clone(),
            trigger: usage.trigger.clone(),
            decision_source: usage.decision_source.clone(),
            tree_path: usage.tree_path.clone(),
            candidates: usage.candidates.clone(),
            dynamic_additions: usage.dynamic_additions.clone(),
            prompt_cache_key: usage.prompt_cache_key.clone(),
            observed_input_tokens: usage.observed_input_tokens,
            observed_cached_tokens: usage.observed_cached_tokens,
            embedding_tokens: usage.embedding_tokens,
            packet: PacketRefs {
                scope: usage.packet.scope.clone(),
                role: usage.packet.role,
                estimated_chars: usage.packet.estimated_chars,
                items,
            },
            created_at: usage.created_at.clone(),
            excluded: usage.excluded.clone(),
        };
        sqlx::query("INSERT INTO memory_usages(id,body) VALUES(?,?)")
            .bind(&usage.id)
            .bind(serde_json::to_string(&receipt)?)
            .execute(&self.pool)
            .await?;
        self.notify_memory_changed();
        // A receipt is the immutable audit/feedback address of a particular
        // request. UI paging and later unrelated calls do not revoke it.
        Ok(())
    }

    /// Settle provider-reported token & cache usage on an already recorded
    /// recall receipt after the model request completes. Only provider-reported
    /// `cached_input_tokens` are persisted; absence stays `None`.
    pub async fn memory_settle_usage_tokens(
        &self,
        usage_id: &str,
        input_tokens: u32,
        cached_input_tokens: Option<u32>,
        prompt_cache_key: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(body): Option<String> =
            sqlx::query_scalar("SELECT body FROM memory_usages WHERE id=?")
                .bind(usage_id)
                .fetch_optional(&mut *tx)
                .await?
        else {
            return Ok(());
        };
        let mut receipt: Receipt = serde_json::from_str(&body)?;
        receipt.observed_input_tokens = Some(input_tokens);
        receipt.observed_cached_tokens = cached_input_tokens.map(|c| c.min(input_tokens));
        if let Some(key) = prompt_cache_key {
            receipt.prompt_cache_key = Some(key.to_owned());
        }
        sqlx::query("UPDATE memory_usages SET body=? WHERE id=?")
            .bind(serde_json::to_string(&receipt)?)
            .bind(usage_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn usage_receipts_for_analytics(
        &self,
        project: Option<&str>,
        limit: i64,
    ) -> Result<Vec<UsageAnalyticsRow>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM memory_usages
             WHERE ? IS NULL OR json_extract(body,'$.packet.scope')=?
             ORDER BY seq ASC LIMIT ?",
        )
        .bind(project)
        .bind(project.map(super::scope))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for body in rows {
            let receipt: Receipt = serde_json::from_str(&body)?;
            out.push(UsageAnalyticsRow {
                task_id: receipt.task_id,
                agent_id: receipt.agent_id,
                scope: receipt.packet.scope,
                role: receipt.packet.role,
                decision_source: receipt.decision_source,
                selected: receipt
                    .packet
                    .items
                    .into_iter()
                    .map(|i| (i.memory_id, i.version))
                    .collect(),
                observed_input_tokens: receipt.observed_input_tokens,
                observed_cached_tokens: receipt.observed_cached_tokens,
            });
        }
        Ok(out)
    }

    pub(super) async fn usage_history(
        &self,
        project: Option<&str>,
        limit: i64,
    ) -> Result<Vec<MemoryUsage>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM memory_usages
            WHERE ? IS NULL OR json_extract(body,'$.packet.scope')=? ORDER BY seq DESC LIMIT ?",
        )
        .bind(project)
        .bind(project.map(super::scope))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let receipts = rows
            .iter()
            .map(|b| serde_json::from_str::<Receipt>(b))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let keys = receipts
            .iter()
            .flat_map(|u| &u.packet.items)
            .map(|i| (i.memory_id.as_str(), i.version))
            .collect();
        let revisions = self.selected_revisions(keys).await?;
        receipts
            .into_iter()
            .map(|u| {
                let items = u
                    .packet
                    .items
                    .into_iter()
                    .map(|i| {
                        let r = revision(&revisions, &i.memory_id, i.version)?;
                        let content = match i.span {
                            None => &r.content,
                            Some((start, end)) => r.content.get(start..end).ok_or_else(|| {
                                StoreError::Invalid("invalid recall excerpt range".into())
                            })?,
                        };
                        Ok(ContextItem {
                            memory_id: i.memory_id,
                            version: i.version,
                            content: content.into(),
                            content_start: i
                                .span
                                .map_or(0, |(start, _)| r.content[..start].chars().count() as u32),
                            content_total: r.content.chars().count() as u32,
                            title: r.title.clone(),
                            confidence: r.confidence,
                            status: r.status.clone(),
                            source_ids: i.source_ids,
                            purpose: i.purpose,
                            reason: i.reason,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(MemoryUsage {
                    id: u.id,
                    task_id: u.task_id,
                    agent_id: u.agent_id,
                    turn_index: u.turn_index,
                    model: u.model,
                    provider_protocol: u.provider_protocol,
                    connection_key: u.connection_key,
                    trigger: u.trigger,
                    decision_source: u.decision_source,
                    tree_path: u.tree_path,
                    candidates: u.candidates,
                    dynamic_additions: u.dynamic_additions,
                    prompt_cache_key: u.prompt_cache_key,
                    observed_input_tokens: u.observed_input_tokens,
                    observed_cached_tokens: u.observed_cached_tokens,
                    embedding_tokens: u.embedding_tokens,
                    packet: ContextPacket {
                        scope: u.packet.scope,
                        role: u.packet.role,
                        estimated_chars: u.packet.estimated_chars,
                        items,
                    },
                    excluded: u.excluded,
                    created_at: u.created_at,
                })
            })
            .collect()
    }

    pub(super) async fn usage_item_revision(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        usage: &str,
        memory: &str,
    ) -> Result<(TaskId, u32, String)> {
        let body: String = sqlx::query_scalar("SELECT body FROM memory_usages WHERE id=?")
            .bind(usage)
            .fetch_one(&mut **tx)
            .await?;
        let receipt: Receipt = serde_json::from_str(&body)?;
        let selected = receipt
            .packet
            .items
            .iter()
            .find(|i| i.memory_id == memory)
            .ok_or_else(|| StoreError::Invalid("memory was not used in this call".into()))?;
        Ok((receipt.task_id, selected.version, receipt.packet.scope))
    }
}

fn revision<'a>(revisions: &'a Revisions, id: &str, version: u32) -> Result<&'a MemoryRecord> {
    revisions
        .get(&(id.to_owned(), version))
        .map(|r| &r.record)
        .ok_or_else(|| StoreError::Invalid(format!("missing cited memory revision {id}@{version}")))
}
