//! A claim accumulates resistance from independent support and relaxes in
//! the absence of new support. Neither retrieval nor a maintenance pass is
//! evidence. Time can retire a claim, but cannot invent its replacement.
use super::{dreaming, MemoryService};
use crate::{
    adaptive::{independent_support, Opportunity, Signal},
    store::{Result, StoreError},
    Store,
};
use chrono::{DateTime, Utc};
use futures_util::TryStreamExt;
use polaris_core::{MemoryPurpose, MemoryRecord, MemoryRevision, MemoryStability};
use serde::{Deserialize, Serialize};
use sqlx::{Row, Sqlite, Transaction};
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
pub(super) fn same_claim(a: &MemoryRecord, b: &MemoryRecord) -> bool {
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

pub(super) fn preference(record: &MemoryRecord) -> bool {
    record.purpose == Some(MemoryPurpose::UserPreference)
        || record.id.starts_with(super::store::CHAT_CORRECTION_PREFIX)
}

struct Support {
    manual: bool,
    at: DateTime<Utc>,
    tasks: HashSet<String>,
}

fn estimate(
    record: &MemoryRecord,
    support: Support,
    now: DateTime<Utc>,
) -> Result<MemoryStability> {
    // A scheduled rule starts aging only once applicable. Its actual
    // confirmation date is still the one to compare against new evidence.
    let mut starts = support.at;
    if let Some(start) = &record.valid_from {
        starts = starts.max(date(start)?);
    }
    let independent_tasks = support.tasks.len() as u32;
    let prior = match record.purpose {
        Some(MemoryPurpose::UserPreference) => 2.5,
        _ if support.manual => 2.0,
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
        observed_at: starts.timestamp(),
        half_life: Duration::from_secs_f64(half_life_days * DAY as f64),
    }
    .at(now.timestamp());
    Ok(MemoryStability {
        resistance,
        half_life_days,
        independent_tasks,
        last_supported_at: support.at.to_rfc3339(),
    })
}

async fn direct_support(
    tx: &mut Transaction<'_, Sqlite>,
    record: &MemoryRecord,
) -> Result<Support> {
    // Sources intentionally survive every edit for provenance. Only count
    // ones introduced for this assertion, not evidence for its opposite.
    let mut history = sqlx::query_scalar::<_, String>(
        "SELECT body FROM memory_revisions WHERE memory_id=? AND version<=? ORDER BY version DESC",
    )
    .bind(&record.id)
    .bind(record.version)
    .fetch(&mut **tx);
    let mut basis = record.version;
    let mut manual = false;
    let mut at = date(&record.updated_at)?;
    let mut previous = Vec::new();
    while let Some(body) = history.try_next().await? {
        let revision: MemoryRevision = serde_json::from_str(&body)?;
        if !same_claim(record, &revision.record) {
            previous = revision.record.source_ids;
            break;
        }
        basis = revision.version;
        manual = revision.actor == "user";
        at = date(&revision.created_at)?;
    }
    drop(history);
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
    // A delayed maintenance job must not make its source newer than a
    // correction that arrived while it was queued. A direct manual edit,
    // on the other hand, is itself fresh evidence at the time of the edit.
    let captured = basis == 1 && record.id.starts_with(super::store::CHAT_CORRECTION_PREFIX);
    let mut latest = (manual && !captured).then_some(at);
    let mut tasks = HashSet::new();
    for (id, time) in support {
        tasks.insert(id);
        latest = latest.max(Some(date(&time)?));
    }
    Ok(Support {
        manual,
        at: latest.unwrap_or(at),
        tasks,
    })
}

pub(super) async fn stability(
    tx: &mut Transaction<'_, Sqlite>,
    record: &MemoryRecord,
    now: DateTime<Utc>,
) -> Result<MemoryStability> {
    let mut support = direct_support(tx, record).await?;
    // Chat evidence belongs to its original ID, including after a duplicate
    // merge. Count support through a live edge, not by copying that evidence.
    // Revocation, undo, or a change in either claim severs the corroboration.
    for id in record
        .supersedes
        .iter()
        .filter(|id| id.starts_with(super::store::CHAT_CORRECTION_PREFIX))
    {
        let Some(peer) = current(tx, id).await? else {
            continue;
        };
        if same_claim(record, &peer) && public_source(tx, &peer).await? {
            let extra = direct_support(tx, &peer).await?;
            support.at = support.at.max(extra.at);
            support.tasks.extend(extra.tasks);
        }
    }
    estimate(record, support, now)
}

/// Semantics supplied by the existing reflection / consolidation pass.
/// A classification never creates authority: the quoted source must agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionIntent {
    #[default]
    Observation,
    Ongoing,
    Correction,
    Confirmation,
    Exception,
}

pub(super) struct Decision {
    pub reason: String,
    /// Witnesses from previous tasks that actually helped reach this result.
    pub supporting: Vec<String>,
}

fn weight(kind: &str, intent: RevisionIntent, preference: bool) -> Option<f64> {
    match kind {
        "user_statement" | "project_chat_correction" => match intent {
            RevisionIntent::Correction => Some(5.0),
            RevisionIntent::Confirmation | RevisionIntent::Ongoing => Some(1.25),
            RevisionIntent::Observation if !preference => Some(1.25),
            _ => None,
        },
        _ if intent == RevisionIntent::Correction => None,
        "acceptance_result" if !preference => Some(1.1),
        "tool_observation" if !preference => Some(0.85),
        _ => None,
    }
}

/// Neither a change to the editable roles nor a workspace move can turn
/// private chat into maintenance evidence.
pub(super) async fn public_source(
    tx: &mut Transaction<'_, Sqlite>,
    record: &MemoryRecord,
) -> Result<bool> {
    if !record.roles.is_empty() {
        return Ok(false);
    }
    if !record.id.starts_with(super::store::CHAT_CORRECTION_PREFIX) {
        return Ok(true);
    }
    Ok(Store::matching_chat_corrections(
        tx,
        &record.scope,
        polaris_core::AgentRole::Executor,
        &[&record.id],
    )
    .await?
    .contains(&record.id))
}

async fn current(tx: &mut Transaction<'_, Sqlite>, id: &str) -> Result<Option<MemoryRecord>> {
    let body: Option<String> = sqlx::query_scalar(
        "SELECT body FROM memory_records r WHERE id=?
         AND NOT EXISTS(SELECT 1 FROM memory_sources s
           LEFT JOIN memory_evidence e ON e.id=s.source_id LEFT JOIN tasks t ON t.id=e.task_id
           WHERE s.memory_id=r.id AND t.memory_enabled IS NOT 1)",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    body.map(|b| serde_json::from_str(&b).map_err(StoreError::from))
        .transpose()
}

pub(super) async fn target(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    version: u32,
) -> Result<MemoryRecord> {
    let record = current(tx, id)
        .await?
        .filter(|r| r.version == version)
        .ok_or_else(|| StoreError::Invalid("memory or its sources changed".into()))?;
    if !public_source(tx, &record).await? {
        return Err(StoreError::Invalid("memory disclosure changed".into()));
    }
    Ok(record)
}

/// Compare a material change with the evidence *for that particular change*
/// under the writer lock. Store only source references and a fingerprint when
/// a single observation is insufficient; there is no deferred write to replay.
pub(super) async fn decide(
    tx: &mut Transaction<'_, Sqlite>,
    before: &MemoryRecord,
    after: &MemoryRecord,
    intent: RevisionIntent,
    witnesses: &[String],
    now: DateTime<Utc>,
) -> Result<Option<Decision>> {
    let retiring = before.id != after.id || after.status == "archived";
    let confirm = intent == RevisionIntent::Confirmation;
    if intent == RevisionIntent::Exception
        || before.scope != after.scope
        || before.roles != after.roles
        || super::valid(before, now).is_some()
        || (confirm && (retiring || !same_claim(before, after)))
    {
        return Ok(None);
    }
    let preference = preference(before) || preference(after);
    let profile = stability(tx, before, now).await?;
    let supported = date(&profile.last_supported_at)?;
    let candidate = super::hash(&serde_json::to_string(&(
        retiring,
        after.status.as_str(),
        after.purpose,
        &after.valid_from,
        &after.valid_until,
        after.content.trim(),
        &after.source_locator,
        after.inference,
    ))?);
    // Corroboration is deliberately narrow: different claims, scopes, time
    // windows and dispositions cannot cast votes for each other.
    let rows = sqlx::query(
        "WITH cited(id, prior) AS (
           SELECT source_id,1 FROM memory_challenges WHERE memory_id=? AND version=? AND proposal=?
           UNION ALL SELECT value,0 FROM json_each(?))
         SELECT e.id,e.task_id,e.kind,e.content_hash,t.workspace,
                json_extract(e.body,'$.created_at') AS observed, MAX(c.prior) AS prior
         FROM cited c JOIN memory_evidence e ON e.id=c.id JOIN tasks t ON t.id=e.task_id
         WHERE t.memory_enabled=1
           AND NOT EXISTS(SELECT 1 FROM memory_sources s WHERE s.memory_id=? AND s.source_id=e.id)
         GROUP BY e.id",
    )
    .bind(&before.id)
    .bind(before.version)
    .bind(&candidate)
    .bind(serde_json::to_string(witnesses)?)
    .bind(&before.id)
    .fetch_all(&mut **tx)
    .await?;
    let mut fresh = Vec::new();
    let mut supporting = Vec::new();
    let mut signals = Vec::new();
    for row in rows {
        let prior: bool = row.get("prior");
        let kind: &str = row.get("kind");
        // An ordinary observation must not be promoted to a direct correction
        // just because a later source was classified as one.
        let meaning = if prior {
            RevisionIntent::Ongoing
        } else {
            intent
        };
        let Some(weight) = weight(kind, meaning, preference) else {
            continue;
        };
        let observed = date(row.get("observed"))?;
        if observed <= supported || observed > now {
            continue;
        }
        let workspace = super::scope(row.get("workspace"));
        if before.scope != "global" && workspace != before.scope {
            continue;
        }
        let key = super::hash(&format!(
            "{}:{}",
            workspace,
            row.get::<&str, _>("content_hash")
        ));
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_blocked_sources WHERE content_hash=?)",
        )
        .bind(key)
        .fetch_one(&mut **tx)
        .await?;
        if blocked {
            continue;
        }
        let id: String = row.get("id");
        if prior {
            if kind != "project_chat_correction" {
                supporting.push(id);
            }
        } else {
            fresh.push(id);
        }
        let signal = Signal {
            weight,
            observed_at: observed.timestamp(),
            half_life: Duration::from_secs(if meaning == RevisionIntent::Correction {
                730 * DAY
            } else {
                90 * DAY
            }),
        };
        signals.push((row.get::<String, _>("task_id"), signal));
    }
    if fresh.is_empty() {
        return Ok(None);
    }
    let pressure = independent_support(now.timestamp(), signals);
    let cost = if confirm {
        0.
    } else {
        profile.resistance + if retiring { 0.30 } else { 0.10 }
    };
    let change = Opportunity {
        gain: pressure,
        cost,
    };
    if change.intensity() > 0. {
        return Ok(Some(Decision {
            reason: format!("证据强度 {pressure:.2}，变更门槛 {cost:.2}"),
            supporting,
        }));
    }
    sqlx::query("INSERT OR IGNORE INTO memory_challenges SELECT ?,?,?,value FROM json_each(?)")
        .bind(&before.id)
        .bind(before.version)
        .bind(candidate)
        .bind(serde_json::to_string(&fresh)?)
        .execute(&mut **tx)
        .await?;
    Ok(None)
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
            "WITH earliest(cutoff) AS (SELECT julianday(?) - ?)
             SELECT id FROM memory_records r, earliest
             WHERE status IN ('active','tentative','conflict')
               AND (julianday(json_extract(body,'$.created_at')) < cutoff OR EXISTS(
                   SELECT 1 FROM memory_sources s JOIN memory_evidence e ON e.id=s.source_id
                   WHERE s.memory_id=r.id AND julianday(json_extract(e.body,'$.created_at')) < cutoff))
             ORDER BY r.rowid",
        )
        .bind(now.to_rfc3339())
        .bind(MIN_HALF_LIFE_DAYS)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for id in ids {
            // A deferred transaction does not take the writer lock just to
            // inspect a retained claim. A racing write invalidates the snapshot,
            // so a later maintenance pass retries rather than overwriting it.
            let mut tx = self.store.pool.begin().await?;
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
