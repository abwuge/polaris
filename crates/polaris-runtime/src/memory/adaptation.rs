//! A claim accumulates resistance from independent support and relaxes via a
//! dual clock (same-scope task activity + low-weight calendar time) plus
//! cross-task negative feedback erosion. Neither retrieval nor a maintenance
//! pass is evidence. Time or activity can retire a claim, but cannot invent
//! its replacement.
use super::{dreaming, MemoryService};
use crate::{
    adaptive::{decay, independent_support, Opportunity, Signal},
    store::{Result, StoreError},
    Store,
};
use chrono::{DateTime, Utc};
use futures_util::TryStreamExt;
use polaris_core::{MemoryPurpose, MemoryRecord, MemoryRevision, MemoryStability, RuntimeTuning};
use serde::{Deserialize, Serialize};
use sqlx::{Row, Sqlite, Transaction};
use std::{collections::HashSet, time::Duration};

const DAY: u64 = 86_400;
const DAY_MS: f64 = 86_400_000.0;
const JULIAN_PAD_DAYS: f64 = 0.001;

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
    inapplicable_tasks: HashSet<String>,
}

struct PurposeDecay {
    half_tasks: f64,
    half_days: f64,
    activity_weight_pct: u32,
    dormant_floor: f64,
}

fn purpose_decay(record: &MemoryRecord, tuning: &RuntimeTuning) -> PurposeDecay {
    if preference(record) {
        return PurposeDecay {
            half_tasks: f64::from(tuning.decay_preference_half_tasks),
            half_days: f64::from(tuning.decay_preference_half_days),
            activity_weight_pct: tuning.decay_preference_activity_pct,
            dormant_floor: f64::from(tuning.decay_preference_dormant_floor_pct) / 100.0,
        };
    }
    match record.purpose {
        Some(MemoryPurpose::DesignDecision) => PurposeDecay {
            half_tasks: f64::from(tuning.decay_design_half_tasks),
            half_days: f64::from(tuning.decay_design_half_days),
            activity_weight_pct: tuning.decay_default_activity_pct,
            dormant_floor: 0.0,
        },
        Some(MemoryPurpose::SourceNavigation) => PurposeDecay {
            half_tasks: f64::from(tuning.decay_navigation_half_tasks),
            half_days: f64::from(tuning.decay_navigation_half_days),
            activity_weight_pct: tuning.decay_navigation_activity_pct,
            dormant_floor: 0.0,
        },
        Some(MemoryPurpose::CausalLesson) | None => PurposeDecay {
            half_tasks: f64::from(tuning.decay_lesson_half_tasks),
            half_days: f64::from(tuning.decay_lesson_half_days),
            activity_weight_pct: tuning.decay_default_activity_pct,
            dormant_floor: 0.0,
        },
        Some(MemoryPurpose::UserPreference) => unreachable!(),
    }
}

fn aging_start(record: &MemoryRecord, support_at: DateTime<Utc>) -> Result<DateTime<Utc>> {
    // A scheduled rule starts aging only once applicable. Its actual
    // confirmation date is still the one to compare against new evidence.
    let mut starts = support_at;
    if let Some(start) = &record.valid_from {
        starts = starts.max(date(start)?);
    }
    Ok(starts)
}

fn estimate(
    record: &MemoryRecord,
    support: &Support,
    starts: DateTime<Utc>,
    subsequent_tasks: u32,
    tuning: &RuntimeTuning,
    now: DateTime<Utc>,
) -> MemoryStability {
    let independent_tasks = support.tasks.len() as u32;
    let inapplicable_tasks = support.inapplicable_tasks.len() as u32;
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
    let initial_weight = intrinsic * (1. + reinforcement / 2.);

    let profile = purpose_decay(record, tuning);
    let scale = firmness * (1. + reinforcement * 0.6);
    let half_life_tasks = (profile.half_tasks * scale).max(1.0);
    let half_life_days = (profile.half_days * scale).max(1.0);
    let activity_weight = f64::from(profile.activity_weight_pct) / 100.0;

    let elapsed_days = (now - starts).num_milliseconds().max(0) as f64 / DAY_MS;
    let task_decay = f64::from(subsequent_tasks) / half_life_tasks;
    let time_decay = elapsed_days / half_life_days;
    let combined_halvings = activity_weight * task_decay + (1.0 - activity_weight) * time_decay;

    let retention = (1.0 - f64::from(tuning.decay_inapplicable_erosion_pct) / 100.0).clamp(0.0, 1.0);
    let negative_factor = retention.powi(inapplicable_tasks.min(i32::MAX as u32) as i32);

    let mut resistance = decay(initial_weight, combined_halvings) * negative_factor;
    let dormant_protected = profile.dormant_floor > 0.0
        && record.status == "active"
        && !record.inference
        && subsequent_tasks == 0
        && inapplicable_tasks == 0;
    if dormant_protected {
        resistance = resistance.max(profile.dormant_floor);
    }

    MemoryStability {
        resistance,
        half_life_days,
        half_life_tasks,
        independent_tasks,
        subsequent_tasks,
        inapplicable_tasks,
        activity_weight_pct: profile.activity_weight_pct,
        dormant_protected,
        last_supported_at: support.at.to_rfc3339(),
    }
}

async fn direct_support(
    tx: &mut Transaction<'_, Sqlite>,
    record: &MemoryRecord,
    now: DateTime<Utc>,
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
    )
    .bind(&record.id)
    .bind(serde_json::to_string(&previous)?)
    .bind(&record.id)
    .bind(basis)
    .bind(record.version)
    .fetch_all(&mut **tx)
    .await?;

    // Cross-task "inapplicable" feedback on the same claim erodes resistance,
    // scoped to memory-enabled tasks and revision range [basis..=version].
    let inapplicable_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT json_extract(u.body,'$.task_id'), json_extract(u.body,'$.created_at')
         FROM memory_feedback f
         JOIN memory_usages u ON u.id=f.usage_id
         JOIN tasks t ON t.id=json_extract(u.body,'$.task_id') AND t.memory_enabled=1
         JOIN json_each(u.body,'$.packet.items') item
         WHERE f.memory_id=? AND f.kind='inapplicable'
           AND json_extract(item.value,'$.memory_id')=f.memory_id
           AND json_extract(item.value,'$.version') BETWEEN ? AND ?",
    )
    .bind(&record.id)
    .bind(basis)
    .bind(record.version)
    .fetch_all(&mut **tx)
    .await?;
    let mut inapplicable_tasks = HashSet::new();
    for (task_id, created_at) in inapplicable_rows {
        if date(&created_at)? <= now {
            inapplicable_tasks.insert(task_id);
        }
    }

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
        inapplicable_tasks,
    })
}

async fn count_subsequent_tasks(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &str,
    starts: DateTime<Utc>,
    now: DateTime<Utc>,
    excluded_tasks: &HashSet<String>,
) -> Result<u32> {
    if now <= starts {
        return Ok(0);
    }
    let starts_rfc = starts.to_rfc3339();
    let now_rfc = now.to_rfc3339();
    let rows: Vec<(String, String)> = if scope == "global" {
        sqlx::query_as(
            "SELECT id, created_at FROM tasks
             WHERE memory_enabled=1 AND owner_task_id IS NULL
               AND julianday(created_at) >= julianday(?) - ?
               AND julianday(created_at) <= julianday(?) + ?",
        )
        .bind(&starts_rfc)
        .bind(JULIAN_PAD_DAYS)
        .bind(&now_rfc)
        .bind(JULIAN_PAD_DAYS)
        .fetch_all(&mut **tx)
        .await?
    } else {
        let raw_workspaces: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT workspace FROM tasks WHERE memory_enabled=1 AND owner_task_id IS NULL",
        )
        .fetch_all(&mut **tx)
        .await?;
        let matching: Vec<String> = raw_workspaces
            .into_iter()
            .filter(|w| super::scope(w) == scope)
            .collect();
        if matching.is_empty() {
            return Ok(0);
        }
        sqlx::query_as(
            "SELECT id, created_at FROM tasks
             WHERE memory_enabled=1 AND owner_task_id IS NULL
               AND workspace IN (SELECT value FROM json_each(?))
               AND julianday(created_at) >= julianday(?) - ?
               AND julianday(created_at) <= julianday(?) + ?",
        )
        .bind(serde_json::to_string(&matching)?)
        .bind(&starts_rfc)
        .bind(JULIAN_PAD_DAYS)
        .bind(&now_rfc)
        .bind(JULIAN_PAD_DAYS)
        .fetch_all(&mut **tx)
        .await?
    };
    let mut count = 0u32;
    for (id, created_at) in rows {
        if excluded_tasks.contains(&id) {
            continue;
        }
        let created = date(&created_at)?;
        if created > starts && created <= now {
            count = count.saturating_add(1);
        }
    }
    Ok(count)
}

pub(super) async fn stability(
    tx: &mut Transaction<'_, Sqlite>,
    record: &MemoryRecord,
    tuning: &RuntimeTuning,
    now: DateTime<Utc>,
) -> Result<MemoryStability> {
    let mut support = direct_support(tx, record, now).await?;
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
            let extra = direct_support(tx, &peer, now).await?;
            support.at = support.at.max(extra.at);
            support.tasks.extend(extra.tasks);
            support.inapplicable_tasks.extend(extra.inapplicable_tasks);
        }
    }
    let starts = aging_start(record, support.at)?;
    let subsequent = count_subsequent_tasks(tx, &record.scope, starts, now, &support.tasks).await?;
    Ok(estimate(record, &support, starts, subsequent, tuning, now))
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
    tuning: &RuntimeTuning,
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
    let profile = stability(tx, before, tuning, now).await?;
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
    let correction_half_life = Duration::from_secs(u64::from(tuning.decay_correction_half_days) * DAY);
    let challenge_half_life = Duration::from_secs(u64::from(tuning.decay_challenge_half_days) * DAY);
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
            half_life: if meaning == RevisionIntent::Correction {
                correction_half_life
            } else {
                challenge_half_life
            },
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

/// Sound pigeonhole lower bounds for pre-filtering fade candidates with zero
/// inapplicable feedback: at least one clock must reach half of the minimum
/// halvings needed for the weakest possible claim (`intrinsic = 0.2`) to drop
/// below `keep_cost`.
fn fade_prefilter_bounds(tuning: &RuntimeTuning) -> (Option<f64>, Option<i64>) {
    let keep_cost = f64::from(tuning.decay_archive_threshold_pct) / 100.0;
    if keep_cost >= 0.2 {
        return (Some(0.0), Some(0));
    }
    let min_halvings = (0.2 / keep_cost).log2();
    let min_base_days = [
        tuning.decay_preference_half_days,
        tuning.decay_design_half_days,
        tuning.decay_lesson_half_days,
        tuning.decay_navigation_half_days,
    ]
    .into_iter()
    .min()
    .unwrap_or(60);
    let min_base_tasks = [
        tuning.decay_preference_half_tasks,
        tuning.decay_design_half_tasks,
        tuning.decay_lesson_half_tasks,
        tuning.decay_navigation_half_tasks,
    ]
    .into_iter()
    .min()
    .unwrap_or(20);
    let min_activity_pct = [
        tuning.decay_preference_activity_pct,
        tuning.decay_navigation_activity_pct,
        tuning.decay_default_activity_pct,
    ]
    .into_iter()
    .min()
    .unwrap_or(70);
    let max_activity_pct = [
        tuning.decay_preference_activity_pct,
        tuning.decay_navigation_activity_pct,
        tuning.decay_default_activity_pct,
    ]
    .into_iter()
    .max()
    .unwrap_or(85);
    let max_time_weight = f64::from(100u32.saturating_sub(min_activity_pct)) / 100.0;
    let max_task_weight = f64::from(max_activity_pct) / 100.0;
    let min_half_days = (f64::from(min_base_days) * 0.3).max(1.0);
    let min_half_tasks = (f64::from(min_base_tasks) * 0.3).max(1.0);
    let (days_share, tasks_share) = match (max_time_weight > 0.0, max_task_weight > 0.0) {
        (true, true) => (min_halvings * 0.5, min_halvings * 0.5),
        (true, false) => (min_halvings, f64::INFINITY),
        (false, true) => (f64::INFINITY, min_halvings),
        (false, false) => (f64::INFINITY, f64::INFINITY),
    };
    let min_days = (max_time_weight > 0.0 && days_share.is_finite())
        .then(|| (days_share * min_half_days / max_time_weight).floor().max(0.0));
    let min_tasks = (max_task_weight > 0.0 && tasks_share.is_finite())
        .then(|| (tasks_share * min_half_tasks / max_task_weight).floor().max(0.0) as i64);
    (min_days, min_tasks)
}

impl MemoryService {
    /// False means the work was deferred. Inspect one row per transaction
    /// so a foreground edit or freshly started task can preempt a sweep.
    pub(super) async fn fade_at(&self, now: DateTime<Utc>) -> Result<bool> {
        let tuning = self.store.tuning();
        let keep_cost = f64::from(tuning.decay_archive_threshold_pct) / 100.0;
        let (min_days, min_tasks) = fade_prefilter_bounds(&tuning);
        let now_rfc = now.to_rfc3339();

        let mut tx = self.store.pool.begin().await?;
        if !dreaming::idle(&mut tx).await? {
            return Ok(false);
        }
        let ids: Vec<String> = if min_days == Some(0.0) || min_tasks == Some(0) {
            sqlx::query_scalar(
                "SELECT id FROM memory_records r
                 WHERE status IN ('active','tentative','conflict')
                   AND NOT EXISTS(SELECT 1 FROM memory_links l JOIN memory_records child ON child.id=l.child_id
                     WHERE l.parent_id=r.id AND l.kind='supersedes' AND child.status IN ('active','tentative','conflict'))
                 ORDER BY r.rowid",
            )
            .fetch_all(&mut *tx)
            .await?
        } else {
            let total_tasks: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM tasks
                 WHERE memory_enabled=1 AND owner_task_id IS NULL
                   AND julianday(created_at) <= julianday(?) + ?",
            )
            .bind(&now_rfc)
            .bind(JULIAN_PAD_DAYS)
            .fetch_one(&mut *tx)
            .await?;
            let check_tasks = min_tasks.filter(|&threshold| total_tasks >= threshold);
            sqlx::query_scalar(
                "SELECT id FROM memory_records r
                 WHERE status IN ('active','tentative','conflict')
                   AND NOT EXISTS(SELECT 1 FROM memory_links l JOIN memory_records child ON child.id=l.child_id
                     WHERE l.parent_id=r.id AND l.kind='supersedes' AND child.status IN ('active','tentative','conflict'))
                   AND (
                     EXISTS(SELECT 1 FROM memory_feedback f WHERE f.memory_id=r.id AND f.kind='inapplicable')
                     OR (?1 IS NOT NULL AND (
                         julianday(json_extract(r.body,'$.created_at')) < julianday(?2) - ?1
                         OR EXISTS(
                           SELECT 1 FROM memory_sources s JOIN memory_evidence e ON e.id=s.source_id
                           WHERE s.memory_id=r.id AND julianday(json_extract(e.body,'$.created_at')) < julianday(?2) - ?1
                         )
                     ))
                     OR (?3 IS NOT NULL AND (
                         SELECT COUNT(*) FROM tasks t
                         WHERE t.memory_enabled=1 AND t.owner_task_id IS NULL
                           AND julianday(t.created_at) <= julianday(?2) + ?4
                           AND julianday(t.created_at) >= MIN(
                               julianday(json_extract(r.body,'$.created_at')),
                               COALESCE(
                                   (SELECT MIN(julianday(json_extract(e.body,'$.created_at')))
                                    FROM memory_sources s JOIN memory_evidence e ON e.id=s.source_id
                                    WHERE s.memory_id=r.id),
                                   julianday(json_extract(r.body,'$.created_at'))
                               )
                           ) - ?4
                     ) >= ?3)
                   )
                 ORDER BY r.rowid",
            )
            .bind(min_days)
            .bind(&now_rfc)
            .bind(check_tasks)
            .bind(JULIAN_PAD_DAYS)
            .fetch_all(&mut *tx)
            .await?
        };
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
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            // Retire predecessors first. Dropping a successor alone would
            // accidentally bring back the very rule that it replaced.
            if let Some(body) = body {
                let mut record: MemoryRecord = serde_json::from_str(&body)?;
                let profile = stability(&mut tx, &record, &tuning, now).await?;
                let fading = Opportunity {
                    gain: keep_cost,
                    cost: profile.resistance,
                };
                if !profile.dormant_protected && fading.intensity() > 0. {
                    let version = record.version;
                    record.status = "archived".into();
                    let days = (now - date(&profile.last_supported_at)?).num_days().max(0);
                    let reason = if profile.inapplicable_tasks > 0 {
                        format!(
                            "长期未获新支持且收到负反馈（{days} 天，后续 {} 任务，不适用 {} 任务，半衰期 {:.0} 任务 / {:.0} 天，强度 {:.3}），自动归档",
                            profile.subsequent_tasks,
                            profile.inapplicable_tasks,
                            profile.half_life_tasks,
                            profile.half_life_days,
                            profile.resistance
                        )
                    } else {
                        format!(
                            "长期未获新支持（{days} 天，后续 {} 任务，半衰期 {:.0} 任务 / {:.0} 天，强度 {:.3}），自动归档",
                            profile.subsequent_tasks,
                            profile.half_life_tasks,
                            profile.half_life_days,
                            profile.resistance
                        )
                    };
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
