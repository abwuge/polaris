//! A claim accumulates resistance from independent support and relaxes in
//! the absence of new support. Neither retrieval nor a maintenance pass is
//! evidence. Time can retire a claim, but cannot invent its replacement.
use super::{dreaming, MemoryService};
use crate::{
    adaptive::{Opportunity, Signal},
    store::{Result, StoreError},
    Store,
};
use chrono::{DateTime, Utc};
use polaris_core::{MemoryPurpose, MemoryRecord, MemoryRevision, MemoryStability};
use sqlx::{Sqlite, Transaction};
use std::{collections::HashSet, time::Duration};

const DAY: u64 = 86_400;
// The weakest allowed claim still survives a full half-life. These are
// evidence units and a time scale, not an estimated probability of truth.
const MIN_HALF_LIFE_DAYS: i64 = 30;
const KEEP_COST: f64 = 0.08;

fn date(value: &str) -> Result<DateTime<Utc>> {
    value
        .parse()
        .map_err(|_| StoreError::Invalid("invalid memory observation date".into()))
}

// Aliases, links and reviewer notes are not a fresh assertion. In particular,
// repeatedly relating old records must not make them immortal.
fn same_claim(a: &MemoryRecord, b: &MemoryRecord) -> bool {
    a.content == b.content
        && a.purpose == b.purpose
        && a.source_locator == b.source_locator
        && a.scope == b.scope
        && a.roles == b.roles
        && a.valid_from == b.valid_from
        && a.valid_until == b.valid_until
        && a.status == b.status
        && a.inference == b.inference
}

fn estimate(
    record: &MemoryRecord,
    manual: bool,
    independent_tasks: u32,
    at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> MemoryStability {
    let prior = match record.purpose {
        Some(MemoryPurpose::UserPreference) => 2.5,
        _ if manual => 2.0,
        Some(MemoryPurpose::DesignDecision) => 1.4,
        Some(MemoryPurpose::SourceNavigation) => 0.8,
        _ => 1.0,
    };
    let firmness = match record.status.as_str() {
        "conflict" => 0.3,
        "tentative" => 0.55,
        _ if record.inference => 0.55,
        _ => 1.0,
    };
    let intrinsic = (prior * firmness * (0.6 + 0.4 * f64::from(record.confidence))).max(0.2);
    // Diminishing returns: even thousands of confirmations leave a finite
    // half-life, and a direct correction can still outweigh the strongest claim.
    let reinforcement = 1. - 1. / f64::from(independent_tasks.max(1));
    let half_life_days = (120. * intrinsic * (1. + reinforcement)).max(MIN_HALF_LIFE_DAYS as f64);
    let resistance = Signal {
        weight: intrinsic * (1. + reinforcement / 2.),
        observed_at: at.timestamp(),
        half_life: Duration::from_secs_f64(half_life_days * DAY as f64),
    }
    .at(now.timestamp());
    MemoryStability {
        resistance,
        half_life_days,
        independent_tasks,
        last_supported_at: at.to_rfc3339(),
    }
}

pub(super) async fn stability(
    tx: &mut Transaction<'_, Sqlite>,
    record: &MemoryRecord,
    now: DateTime<Utc>,
) -> Result<MemoryStability> {
    // Sources intentionally survive every edit for provenance. Only count
    // ones introduced for this assertion, not evidence for its opposite.
    let history: Vec<String> = sqlx::query_scalar(
        "SELECT body FROM memory_revisions WHERE memory_id=? AND version<=? ORDER BY version DESC",
    )
    .bind(&record.id)
    .bind(record.version)
    .fetch_all(&mut **tx)
    .await?;
    let mut basis = record.version;
    let mut manual = false;
    let mut at = date(&record.updated_at)?;
    let mut previous = Vec::new();
    for body in history {
        let revision: MemoryRevision = serde_json::from_str(&body)?;
        if !same_claim(record, &revision.record) {
            previous = revision.record.source_ids;
            break;
        }
        basis = revision.version;
        manual = revision.actor == "user";
        at = date(&revision.created_at)?;
    }
    let support: Vec<(String, String)> = sqlx::query_as(
        "SELECT e.task_id,json_extract(e.body,'$.created_at')
         FROM memory_sources s JOIN memory_evidence e ON e.id=s.source_id
         JOIN tasks t ON t.id=e.task_id AND t.memory_enabled=1
         WHERE s.memory_id=? AND e.id NOT IN (SELECT value FROM json_each(?))
           AND e.kind IN ('user_statement','project_chat_correction','assistant_private_chat_correction',
                          'tool_observation','acceptance_result')
         UNION ALL
         SELECT c.task_id,c.confirmed_at FROM memory_confirmations c
         JOIN tasks t ON t.id=c.task_id AND t.memory_enabled=1
         WHERE c.memory_id=? AND c.version BETWEEN ? AND ?",
    ).bind(&record.id).bind(serde_json::to_string(&previous)?).bind(&record.id)
        .bind(basis).bind(record.version).fetch_all(&mut **tx).await?;
    let mut tasks = HashSet::new();
    for (id, time) in support {
        tasks.insert(id);
        at = at.max(date(&time)?);
    }
    if let Some(start) = &record.valid_from {
        at = at.max(date(start)?);
    }
    Ok(estimate(record, manual, tasks.len() as u32, at, now))
}

impl MemoryService {
    /// False means the work was deferred. Inspect one row per transaction
    /// so a foreground edit or freshly started task can preempt a sweep.
    pub(super) async fn fade_at(&self, now: DateTime<Utc>) -> Result<bool> {
        let mut tx = self.store.pool.begin().await?;
        if !dreaming::idle(&mut tx).await? {
            return Ok(false);
        }
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM memory_records
             WHERE status IN ('active','tentative','conflict')
               AND julianday(json_extract(body,'$.created_at')) < julianday(?) - ?
             ORDER BY rowid",
        )
        .bind(now.to_rfc3339())
        .bind(MIN_HALF_LIFE_DAYS)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for id in ids {
            let mut tx = self.store.pool.begin_with("BEGIN IMMEDIATE").await?;
            if !dreaming::idle(&mut tx).await? {
                return Ok(false);
            }
            let body: Option<String> = sqlx::query_scalar(
                "SELECT body FROM memory_records r WHERE id=? AND status IN ('active','tentative','conflict')
                 AND NOT EXISTS(SELECT 1 FROM memory_sources s
                   LEFT JOIN memory_evidence e ON e.id=s.source_id LEFT JOIN tasks t ON t.id=e.task_id
                   WHERE s.memory_id=r.id AND t.memory_enabled IS NOT 1)
                 AND NOT EXISTS(SELECT 1 FROM memory_links l JOIN memory_records child ON child.id=l.child_id
                   WHERE l.parent_id=r.id AND l.kind='supersedes' AND child.status IN ('active','tentative','conflict'))",
            ).bind(id).fetch_optional(&mut *tx).await?;
            // Retire predecessors first. Dropping a successor alone would
            // accidentally bring back the very rule that it replaced.
            if let Some(body) = body {
                let mut record: MemoryRecord = serde_json::from_str(&body)?;
                let profile = stability(&mut tx, &record, now).await?;
                let fading = Opportunity {
                    gain: KEEP_COST,
                    cost: profile.resistance,
                };
                if fading.intensity() > 0. {
                    let version = record.version;
                    record.status = "archived".into();
                    let days = (now - date(&profile.last_supported_at)?).num_days();
                    let reason = format!(
                        "长期未获新支持（{days} 天，半衰期 {:.0} 天，强度 {:.3}），自动归档",
                        profile.half_life_days, profile.resistance
                    );
                    Store::write_memory_change(&mut tx, record, version, "lifecycle", reason)
                        .await?;
                    tx.commit().await?;
                    self.store.notify_memory_changed();
                    continue;
                }
            }
            tx.commit().await?;
        }
        Ok(true)
    }
}
