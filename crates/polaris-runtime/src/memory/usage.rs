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

type Revisions = HashMap<(String, u32), MemoryRevision>;

impl Store {
    async fn selected_revisions(&self, keys: HashSet<(&str, u32)>) -> Result<Revisions> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT r.body FROM json_each(?) k JOIN memory_revisions r
             ON r.memory_id=json_extract(k.value,'$[0]') AND r.version=json_extract(k.value,'$[1]')"
        ).bind(serde_json::to_string(&keys)?).fetch_all(&self.pool).await?;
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
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("INSERT INTO memory_usages(id,body) VALUES(?,?)")
            .bind(&usage.id)
            .bind(serde_json::to_string(&receipt)?)
            .execute(&mut *tx)
            .await?;
        // Feedback remains explainable even when its receipt leaves the recent window.
        sqlx::query(
            "DELETE FROM memory_usages WHERE seq <=
            (SELECT seq FROM memory_usages ORDER BY seq DESC LIMIT 1 OFFSET 4096)
            AND NOT EXISTS(SELECT 1 FROM memory_feedback f WHERE f.usage_id=memory_usages.id)",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn usage_history(&self, project: Option<&str>) -> Result<Vec<MemoryUsage>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM memory_usages
            WHERE ? IS NULL OR json_extract(body,'$.packet.scope')=? ORDER BY seq DESC LIMIT 100",
        )
        .bind(project)
        .bind(project.map(super::scope))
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
    ) -> Result<(TaskId, u32)> {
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
        Ok((receipt.task_id, selected.version))
    }
}

fn revision<'a>(revisions: &'a Revisions, id: &str, version: u32) -> Result<&'a MemoryRecord> {
    revisions
        .get(&(id.to_owned(), version))
        .map(|r| &r.record)
        .ok_or_else(|| StoreError::Invalid(format!("missing cited memory revision {id}@{version}")))
}
