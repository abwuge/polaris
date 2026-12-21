//! Model behavior telemetry, visual profile aggregation, deterministic
//! calibration recommendations, and versioned rollback protection.

use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use polaris_core::{
    AgentRole, AppSettings, BehaviorProfileSnapshot, CalibrationMetricsSnapshot,
    CalibrationRecommendation, CalibrationRevision, CalibrationRevisionStatus,
    ExecutionKnobOverrides, ExecutionKnobs, ExecutionPolicySnapshot, ExecutionTransport,
    ModelBehaviorProfile, ProfileHealth, ProfileScopeKey, PromptProfile, TaskId,
};
use sqlx::Row;
use uuid::Uuid;

use crate::profile::{resolve_execution_profile, resolve_prompt_profile};
use crate::store::{Result, Store, StoreError};

/// Only the most recent tasks inform behavior profiles and calibration.
const BEHAVIOR_TASK_WINDOW: i64 = 200;
const REVISION_HISTORY_LIMIT: i64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BehaviorEventKind {
    Turn,
    FormatRepair,
    Repetition,
    ReplaceOk,
    ReplaceConflict,
    QaPass,
    QaRework,
    Compaction,
    MidrunAuditOnTrack,
    MidrunAuditCourseCorrect,
    MidrunAuditSkipped,
    MidrunAuditOutcome,
}

impl BehaviorEventKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::FormatRepair => "format_repair",
            Self::Repetition => "repetition",
            Self::ReplaceOk => "replace_ok",
            Self::ReplaceConflict => "replace_conflict",
            Self::QaPass => "qa_pass",
            Self::QaRework => "qa_rework",
            Self::Compaction => "compaction",
            Self::MidrunAuditOnTrack => "midrun_audit_on_track",
            Self::MidrunAuditCourseCorrect => "midrun_audit_course_correct",
            Self::MidrunAuditSkipped => "midrun_audit_skipped",
            Self::MidrunAuditOutcome => "midrun_audit_outcome",
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MidrunAuditTelemetrySummary {
    pub on_track: u64,
    pub course_correct: u64,
    pub skipped: u64,
    pub total_latency_ms: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub helped_first_pass: u64,
    pub corrected_still_reworked: u64,
    pub unnecessary_on_track_checks: u64,
    pub skipped_only_outcomes: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct BehaviorEventInput {
    pub task_id: TaskId,
    pub workspace: String,
    pub agent_id: Option<polaris_core::AgentId>,
    pub role: AgentRole,
    pub connection_id: String,
    pub model: String,
    pub transport: ExecutionTransport,
    pub profile: PromptProfile,
    pub kind: BehaviorEventKind,
    pub detail: Option<String>,
}

#[derive(Default)]
struct ScopeAccumulator {
    tasks: BTreeSet<String>,
    turns: u64,
    format_repairs: u64,
    repetitions: u64,
    replace_calls: u64,
    replace_conflicts: u64,
    replace_size_conflicts: u64,
    qa_reviews: u64,
    qa_reworks: u64,
    compactions: u64,
}

impl ScopeAccumulator {
    fn into_metrics(self) -> CalibrationMetricsSnapshot {
        let turns_denom = self.turns.max(self.format_repairs.max(self.repetitions));
        CalibrationMetricsSnapshot {
            sample_tasks: self.tasks.len() as u64,
            turns: self.turns,
            format_repairs: self.format_repairs,
            format_failure_rate: rate(self.format_repairs, turns_denom),
            repetitions: self.repetitions,
            repetition_rate: rate(self.repetitions, turns_denom),
            replace_calls: self.replace_calls,
            replace_conflicts: self.replace_conflicts,
            replace_size_conflicts: self.replace_size_conflicts,
            replace_conflict_rate: rate(self.replace_conflicts, self.replace_calls),
            qa_reviews: self.qa_reviews,
            qa_reworks: self.qa_reworks,
            qa_rework_rate: rate(self.qa_reworks, self.qa_reviews),
            compactions: self.compactions,
        }
    }
}

fn rate(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        return 0.0;
    }
    ((numerator as f64 / denominator as f64) * 1000.0).round() / 1000.0
}

fn classify_health(metrics: &CalibrationMetricsSnapshot) -> ProfileHealth {
    let has_enough = metrics.turns >= 5 || metrics.replace_calls >= 3 || metrics.qa_reviews >= 3;
    if !has_enough {
        return ProfileHealth::InsufficientData;
    }
    let degraded = (metrics.turns >= 5
        && (metrics.format_failure_rate >= 0.25 || metrics.repetition_rate >= 0.12))
        || (metrics.replace_calls >= 3 && metrics.replace_conflict_rate >= 0.40)
        || (metrics.qa_reviews >= 3 && metrics.qa_rework_rate >= 0.50);
    if degraded {
        return ProfileHealth::Degraded;
    }
    let watch = (metrics.turns >= 5
        && (metrics.format_failure_rate >= 0.15 || metrics.repetition_rate >= 0.08))
        || (metrics.replace_calls >= 3 && metrics.replace_conflict_rate >= 0.25)
        || (metrics.qa_reviews >= 3 && metrics.qa_rework_rate >= 0.35);
    if watch {
        ProfileHealth::Watch
    } else {
        ProfileHealth::Healthy
    }
}

pub(crate) fn compute_recommendation(
    scope: &ProfileScopeKey,
    metrics: &CalibrationMetricsSnapshot,
    effective: ExecutionKnobs,
    active_override: Option<&ExecutionKnobOverrides>,
) -> Option<CalibrationRecommendation> {
    let has_enough = metrics.turns >= 5 || metrics.replace_calls >= 3 || metrics.qa_reviews >= 3;
    if !has_enough {
        return None;
    }

    let mut proposed = active_override.cloned().unwrap_or_default();
    let mut reason_codes: Vec<&'static str> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    if metrics.turns >= 5
        && (metrics.format_failure_rate >= 0.15 || metrics.repetition_rate >= 0.08)
    {
        let next_repairs = effective.format_repairs.saturating_add(2).min(8);
        if next_repairs > effective.format_repairs {
            proposed.format_repairs = Some(next_repairs);
            reason_codes.push("high_format_failure");
            notes.push(format!(
                "格式/重复失败偏高（格式 {:.0}%、重复 {:.0}% / {} 轮），建议将 format_repairs 调整为 {}",
                metrics.format_failure_rate * 100.0,
                metrics.repetition_rate * 100.0,
                metrics.turns,
                next_repairs,
            ));
        }
        if scope.role == AgentRole::QualityGate && effective.review_receipt_kib == 0 {
            proposed.review_receipt_kib = Some(32);
            reason_codes.push("qa_inline_receipts");
            notes.push("质检解析反复触发续跑，建议将 review_receipt_kib 调至 32 KiB 启用内联回执".into());
        }
    }

    if metrics.replace_calls >= 3 && metrics.replace_conflict_rate >= 0.25 {
        if metrics.replace_size_conflicts.saturating_mul(2) >= metrics.replace_conflicts {
            let next_kib = effective.replace_kib.saturating_mul(2).clamp(64, 128);
            if next_kib > effective.replace_kib {
                proposed.replace_kib = Some(next_kib);
                reason_codes.push("replace_size_conflict");
                notes.push(format!(
                    "replace 超限冲突率 {:.0}%（{}/{}），建议将 replace_kib 放宽至 {} KiB",
                    metrics.replace_conflict_rate * 100.0,
                    metrics.replace_conflicts,
                    metrics.replace_calls,
                    next_kib,
                ));
            }
        } else {
            let next_kib = effective.replace_kib.min(32);
            if next_kib < effective.replace_kib {
                proposed.replace_kib = Some(next_kib);
                reason_codes.push("high_replace_conflict");
                notes.push(format!(
                    "replace 锚点冲突率 {:.0}%（{}/{}），建议收紧 replace_kib 至 {} KiB 以鼓励小范围精确锚点",
                    metrics.replace_conflict_rate * 100.0,
                    metrics.replace_conflicts,
                    metrics.replace_calls,
                    next_kib,
                ));
            }
        }
    }

    if metrics.qa_reviews >= 3 && metrics.qa_rework_rate >= 0.35 {
        if scope.role == AgentRole::QualityGate && effective.review_receipt_kib == 0 {
            proposed.review_receipt_kib = Some(32);
            if !reason_codes.contains(&"qa_inline_receipts") {
                reason_codes.push("qa_inline_receipts");
                notes.push(format!(
                    "质检返工率 {:.0}%（{}/{}），建议将 review_receipt_kib 设为 32 KiB 减少漏看回执",
                    metrics.qa_rework_rate * 100.0,
                    metrics.qa_reworks,
                    metrics.qa_reviews,
                ));
            }
        } else if scope.role != AgentRole::QualityGate && effective.compact_at_pct > 80 {
            proposed.compact_at_pct = Some(80);
            reason_codes.push("high_qa_rework");
            notes.push(format!(
                "质检返工率 {:.0}%（{}/{}），建议将 compact_at_pct 降至 80% 提前压缩上下文以减少长程失焦",
                metrics.qa_rework_rate * 100.0,
                metrics.qa_reworks,
                metrics.qa_reviews,
            ));
        }
    }

    // Recovery tightening when a previously loosened override is now stable.
    if reason_codes.is_empty()
        && active_override.is_some()
        && metrics.turns >= 20
        && metrics.format_failure_rate < 0.02
        && metrics.repetition_rate < 0.02
        && metrics.qa_rework_rate < 0.10
        && effective.format_repairs > 2
    {
        let tightened = effective.format_repairs.saturating_sub(1).max(2);
        proposed.format_repairs = Some(tightened);
        reason_codes.push("stable_tighten");
        notes.push(format!(
            "近 {} 轮运行稳定（格式失败 {:.1}%），可将 format_repairs 回调至 {}",
            metrics.turns,
            metrics.format_failure_rate * 100.0,
            tightened,
        ));
    }

    let mut proposed_knobs = effective;
    proposed.apply_to(&mut proposed_knobs);
    if proposed_knobs == effective || proposed.is_empty() || reason_codes.is_empty() {
        return None;
    }

    let total_signals = metrics.turns + metrics.replace_calls + metrics.qa_reviews;
    let confidence = (0.55 + ((total_signals as f64).min(40.0) / 40.0) * 0.40 * 100.0 / 100.0)
        .clamp(0.55, 0.95);
    let confidence = (confidence * 100.0).round() / 100.0;
    let digest_input = format!(
        "{}|{}|{:?}",
        scope.canonical_key(),
        reason_codes.join("+"),
        proposed_knobs
    );
    Some(CalibrationRecommendation {
        id: crate::util::hash(&digest_input)[..16].to_owned(),
        scope: scope.clone(),
        reason_code: reason_codes.join("+"),
        summary: notes.join("；"),
        current_knobs: effective,
        proposed_overrides: proposed,
        proposed_knobs,
        confidence,
    })
}

fn revision_status_str(status: CalibrationRevisionStatus) -> &'static str {
    match status {
        CalibrationRevisionStatus::Active => "active",
        CalibrationRevisionStatus::RolledBack => "rolled_back",
        CalibrationRevisionStatus::AutoRolledBack => "auto_rolled_back",
        CalibrationRevisionStatus::Superseded => "superseded",
    }
}

fn parse_revision_status(value: &str) -> CalibrationRevisionStatus {
    match value {
        "active" => CalibrationRevisionStatus::Active,
        "rolled_back" => CalibrationRevisionStatus::RolledBack,
        "auto_rolled_back" => CalibrationRevisionStatus::AutoRolledBack,
        _ => CalibrationRevisionStatus::Superseded,
    }
}

fn decode_revision_row(row: &sqlx::sqlite::SqliteRow) -> Option<CalibrationRevision> {
    let role_str: String = row.get("role");
    let transport_str: String = row.get("transport");
    let scope = ProfileScopeKey {
        model: row.get("model"),
        role: ProfileScopeKey::parse_role(&role_str)?,
        transport: ExecutionTransport::parse(&transport_str)?,
    };
    let prev_json: Option<String> = row.get("previous_overrides_json");
    let applied_json: String = row.get("applied_overrides_json");
    let baseline_json: String = row.get("baseline_metrics_json");
    let status_str: String = row.get("status");
    Some(CalibrationRevision {
        id: row.get("id"),
        version: row.get::<i64, _>("version").max(0) as u64,
        scope,
        previous_overrides: prev_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok()),
        applied_overrides: serde_json::from_str(&applied_json).ok()?,
        baseline_metrics: serde_json::from_str(&baseline_json).unwrap_or_default(),
        status: parse_revision_status(&status_str),
        reason: row.get("reason"),
        created_at: row.get("created_at"),
        rolled_back_at: row.get("rolled_back_at"),
        rollback_reason: row.get("rollback_reason"),
    })
}

impl Store {
    pub(crate) async fn initialize_calibration_schema(&self) -> Result<()> {
        let stmts = [
            "CREATE TABLE IF NOT EXISTS model_behavior_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                workspace TEXT NOT NULL,
                agent_id TEXT,
                role TEXT NOT NULL,
                connection_id TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL,
                transport TEXT NOT NULL,
                profile TEXT NOT NULL,
                calibration_version INTEGER,
                kind TEXT NOT NULL,
                detail TEXT,
                created_at TEXT NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_model_behavior_scope
             ON model_behavior_events(workspace, model, role, transport, id DESC)",
            "CREATE INDEX IF NOT EXISTS idx_model_behavior_task
             ON model_behavior_events(task_id, id)",
            "CREATE INDEX IF NOT EXISTS idx_model_behavior_cal
             ON model_behavior_events(model, role, transport, calibration_version)",
            "CREATE TABLE IF NOT EXISTS profile_calibration_revisions (
                id TEXT PRIMARY KEY,
                version INTEGER NOT NULL,
                scope_key TEXT NOT NULL,
                model TEXT NOT NULL,
                role TEXT NOT NULL,
                transport TEXT NOT NULL,
                previous_overrides_json TEXT,
                applied_overrides_json TEXT NOT NULL,
                baseline_metrics_json TEXT NOT NULL,
                status TEXT NOT NULL,
                reason TEXT NOT NULL,
                created_at TEXT NOT NULL,
                rolled_back_at TEXT,
                rollback_reason TEXT
            )",
            "CREATE INDEX IF NOT EXISTS idx_profile_calibration_scope_status
             ON profile_calibration_revisions(scope_key, status, version DESC)",
        ];
        for stmt in stmts {
            sqlx::query(stmt).execute(&self.pool).await?;
        }
        Ok(())
    }

    pub(crate) async fn latest_agent_transport(
        &self,
        task_id: TaskId,
        agent_id: polaris_core::AgentId,
    ) -> Option<ExecutionTransport> {
        let raw: String = sqlx::query_scalar(
            "SELECT transport FROM model_behavior_events
             WHERE task_id = ? AND agent_id = ?
             ORDER BY id DESC LIMIT 1",
        )
        .bind(task_id.to_string())
        .bind(agent_id.to_string())
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten()?;
        ExecutionTransport::parse(&raw)
    }

    pub(crate) async fn record_behavior_event(&self, input: BehaviorEventInput) {
        if input.model.trim().is_empty() {
            return;
        }
        let scope = ProfileScopeKey {
            model: input.model.clone(),
            role: input.role,
            transport: input.transport,
        };
        let scope_key = scope.canonical_key();
        let active_version: Option<i64> = sqlx::query_scalar(
            "SELECT version FROM profile_calibration_revisions
             WHERE scope_key = ? AND status = 'active'
             ORDER BY version DESC LIMIT 1",
        )
        .bind(&scope_key)
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();

        let workspace = if input.workspace.is_empty() {
            sqlx::query_scalar::<_, String>("SELECT workspace FROM tasks WHERE id = ?")
                .bind(input.task_id.to_string())
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten()
                .unwrap_or_default()
        } else {
            input.workspace
        };

        let insert = sqlx::query(
            "INSERT INTO model_behavior_events (
                task_id, workspace, agent_id, role, connection_id, model,
                transport, profile, calibration_version, kind, detail, created_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(input.task_id.to_string())
        .bind(&workspace)
        .bind(input.agent_id.map(|id| id.to_string()))
        .bind(ProfileScopeKey::role_str(input.role))
        .bind(&input.connection_id)
        .bind(&input.model)
        .bind(input.transport.as_str())
        .bind(input.profile.as_str())
        .bind(active_version)
        .bind(input.kind.as_str())
        .bind(input.detail.as_deref())
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await;

        if let Err(error) = insert {
            tracing::debug!(%error, "skipped recording model behavior telemetry");
            return;
        }

        if active_version.is_some() {
            if let Err(error) = self.evaluate_calibration_guardrails(&scope).await {
                tracing::warn!(%error, scope = %scope_key, "calibration guardrail evaluation failed");
            }
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn midrun_audit_telemetry(
        &self,
        task_id: Option<TaskId>,
    ) -> Result<MidrunAuditTelemetrySummary> {
        let rows = if let Some(task_id) = task_id {
            sqlx::query(
                "SELECT kind, detail FROM model_behavior_events
                 WHERE task_id = ? AND kind IN (
                     'midrun_audit_on_track',
                     'midrun_audit_course_correct',
                     'midrun_audit_skipped',
                     'midrun_audit_outcome'
                 )",
            )
            .bind(task_id.to_string())
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT kind, detail FROM model_behavior_events
                 WHERE kind IN (
                     'midrun_audit_on_track',
                     'midrun_audit_course_correct',
                     'midrun_audit_skipped',
                     'midrun_audit_outcome'
                 )",
            )
            .fetch_all(&self.pool)
            .await?
        };
        let mut summary = MidrunAuditTelemetrySummary::default();
        for row in rows {
            let kind: String = row.get("kind");
            let detail: Option<String> = row.get("detail");
            let parsed = detail
                .as_deref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
            match kind.as_str() {
                "midrun_audit_on_track" => {
                    summary.on_track += 1;
                    if let Some(val) = parsed.as_ref() {
                        summary.total_latency_ms +=
                            val.get("latency_ms").and_then(|v| v.as_u64()).unwrap_or(0);
                        summary.total_input_tokens +=
                            val.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        summary.total_output_tokens +=
                            val.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                    }
                }
                "midrun_audit_course_correct" => {
                    summary.course_correct += 1;
                    if let Some(val) = parsed.as_ref() {
                        summary.total_latency_ms +=
                            val.get("latency_ms").and_then(|v| v.as_u64()).unwrap_or(0);
                        summary.total_input_tokens +=
                            val.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        summary.total_output_tokens +=
                            val.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                    }
                }
                "midrun_audit_skipped" => {
                    summary.skipped += 1;
                }
                "midrun_audit_outcome" => {
                    if let Some(attribution) = parsed
                        .as_ref()
                        .and_then(|val| val.get("attribution"))
                        .and_then(|v| v.as_str())
                    {
                        match attribution {
                            "helped_first_pass" => summary.helped_first_pass += 1,
                            "corrected_still_reworked" => summary.corrected_still_reworked += 1,
                            "unnecessary_on_track_check" => {
                                summary.unnecessary_on_track_checks += 1
                            }
                            "skipped_only" => summary.skipped_only_outcomes += 1,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(summary)
    }

    /// Evaluate whether an active calibration revision for `scope` has regressed
    /// relative to its recorded pre-calibration baseline. If so, automatically
    /// roll back to `previous_overrides`.
    pub async fn evaluate_calibration_guardrails(
        &self,
        scope: &ProfileScopeKey,
    ) -> Result<Option<CalibrationRevision>> {
        let scope_key = scope.canonical_key();
        let Some(row) = sqlx::query(
            "SELECT id, version, model, role, transport, previous_overrides_json,
                    applied_overrides_json, baseline_metrics_json, status, reason,
                    created_at, rolled_back_at, rollback_reason
             FROM profile_calibration_revisions
             WHERE scope_key = ? AND status = 'active'
             ORDER BY version DESC LIMIT 1",
        )
        .bind(&scope_key)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(None);
        };
        let Some(rev) = decode_revision_row(&row) else {
            return Ok(None);
        };

        let post = self
            .post_calibration_metrics(scope, rev.version)
            .await?;
        let base = &rev.baseline_metrics;
        let regression = if post.turns >= 5
            && post.format_failure_rate >= 0.20
            && post.format_failure_rate > base.format_failure_rate + 0.10
        {
            Some(format!(
                "自动回滚保护：校准后格式失败率升至 {:.1}%（基线 {:.1}%，样本 {} 轮）",
                post.format_failure_rate * 100.0,
                base.format_failure_rate * 100.0,
                post.turns,
            ))
        } else if post.turns >= 5
            && post.repetition_rate >= 0.12
            && post.repetition_rate > base.repetition_rate + 0.08
        {
            Some(format!(
                "自动回滚保护：校准后重复触发率升至 {:.1}%（基线 {:.1}%，样本 {} 轮）",
                post.repetition_rate * 100.0,
                base.repetition_rate * 100.0,
                post.turns,
            ))
        } else if post.replace_calls >= 3
            && post.replace_conflict_rate >= 0.30
            && post.replace_conflict_rate > base.replace_conflict_rate + 0.15
        {
            Some(format!(
                "自动回滚保护：校准后 replace 冲突率升至 {:.1}%（基线 {:.1}%，样本 {} 次）",
                post.replace_conflict_rate * 100.0,
                base.replace_conflict_rate * 100.0,
                post.replace_calls,
            ))
        } else if post.qa_reviews >= 3
            && post.qa_rework_rate >= 0.40
            && post.qa_rework_rate > base.qa_rework_rate + 0.15
        {
            Some(format!(
                "自动回滚保护：校准后质检返工率升至 {:.1}%（基线 {:.1}%，样本 {} 次）",
                post.qa_rework_rate * 100.0,
                base.qa_rework_rate * 100.0,
                post.qa_reviews,
            ))
        } else {
            None
        };

        let Some(reason) = regression else {
            return Ok(None);
        };
        tracing::warn!(revision = %rev.id, scope = %scope_key, %reason, "auto-rolling back regressed profile calibration");
        let rolled = self
            .rollback_calibration_inner(&rev.id, Some(reason), true)
            .await?;
        Ok(Some(rolled))
    }

    async fn post_calibration_metrics(
        &self,
        scope: &ProfileScopeKey,
        version: u64,
    ) -> Result<CalibrationMetricsSnapshot> {
        let rows = sqlx::query(
            "SELECT task_id, kind, detail
             FROM model_behavior_events
             WHERE model = ? AND role = ? AND transport = ? AND calibration_version = ?",
        )
        .bind(&scope.model)
        .bind(ProfileScopeKey::role_str(scope.role))
        .bind(scope.transport.as_str())
        .bind(version as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut acc = ScopeAccumulator::default();
        for row in rows {
            let task_id: String = row.get("task_id");
            let kind: String = row.get("kind");
            let detail: Option<String> = row.get("detail");
            acc.tasks.insert(task_id);
            accumulate_event(&mut acc, &kind, detail.as_deref());
        }
        Ok(acc.into_metrics())
    }

    pub async fn behavior_profile_snapshot(
        &self,
        workspace: Option<&str>,
    ) -> Result<BehaviorProfileSnapshot> {
        let policy = self.execution_policy();
        let workspace_filter = workspace.map(str::trim).filter(|w| !w.is_empty());

        let mut buckets: BTreeMap<ProfileScopeKey, ScopeAccumulator> = BTreeMap::new();
        let mut tracked_tasks: BTreeSet<String> = BTreeSet::new();

        // 1. Primary source: structured model_behavior_events from recent tasks.
        let rows = if let Some(ws) = workspace_filter {
            sqlx::query(
                "WITH recent AS (
                    SELECT id FROM tasks
                    WHERE workspace = ?
                    ORDER BY updated_at DESC, rowid DESC
                    LIMIT ?
                )
                SELECT e.task_id, e.model, e.role, e.transport, e.kind, e.detail
                FROM model_behavior_events e
                JOIN recent ON recent.id = e.task_id",
            )
            .bind(ws)
            .bind(BEHAVIOR_TASK_WINDOW)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "WITH recent AS (
                    SELECT id FROM tasks
                    ORDER BY updated_at DESC, rowid DESC
                    LIMIT ?
                )
                SELECT e.task_id, e.model, e.role, e.transport, e.kind, e.detail
                FROM model_behavior_events e
                JOIN recent ON recent.id = e.task_id",
            )
            .bind(BEHAVIOR_TASK_WINDOW)
            .fetch_all(&self.pool)
            .await?
        };

        for row in rows {
            let task_id: String = row.get("task_id");
            let model: String = row.get("model");
            let role_str: String = row.get("role");
            let transport_str: String = row.get("transport");
            let kind: String = row.get("kind");
            let detail: Option<String> = row.get("detail");
            let (Some(role), Some(transport)) = (
                ProfileScopeKey::parse_role(&role_str),
                ExecutionTransport::parse(&transport_str),
            ) else {
                continue;
            };
            tracked_tasks.insert(task_id.clone());
            let scope = ProfileScopeKey {
                model,
                role,
                transport,
            };
            let acc = buckets.entry(scope).or_default();
            acc.tasks.insert(task_id);
            accumulate_event(acc, &kind, detail.as_deref());
        }

        // 2. Historical backfill from `events` for tasks recorded before
        //    `model_behavior_events` existed (replace conflicts + QA reworks).
        self.backfill_historical_events(workspace_filter, &tracked_tasks, &mut buckets)
            .await?;

        // 3. Load calibration revisions (recent history + active per scope).
        let rev_rows = sqlx::query(
            "SELECT id, version, model, role, transport, previous_overrides_json,
                    applied_overrides_json, baseline_metrics_json, status, reason,
                    created_at, rolled_back_at, rollback_reason
             FROM profile_calibration_revisions
             ORDER BY created_at DESC, version DESC
             LIMIT ?",
        )
        .bind(REVISION_HISTORY_LIMIT)
        .fetch_all(&self.pool)
        .await?;

        let mut revisions = Vec::with_capacity(rev_rows.len());
        let mut active_rev_by_scope: BTreeMap<String, String> = BTreeMap::new();
        for row in &rev_rows {
            if let Some(rev) = decode_revision_row(row) {
                if rev.status == CalibrationRevisionStatus::Active {
                    active_rev_by_scope
                        .entry(rev.scope.canonical_key())
                        .or_insert_with(|| rev.id.clone());
                }
                revisions.push(rev);
            }
        }

        // Also surface scopes that have an active calibration override even if
        // no recent task ran yet in the selected workspace.
        for rev in &revisions {
            if rev.status == CalibrationRevisionStatus::Active {
                buckets.entry(rev.scope.clone()).or_default();
            }
        }

        // 4. Build ModelBehaviorProfile entries + deterministic recommendations.
        let mut profiles = Vec::with_capacity(buckets.len());
        let mut recommendations = Vec::new();
        for (scope, acc) in buckets {
            let metrics = acc.into_metrics();
            let resolved = resolve_execution_profile(
                &policy,
                &scope.model,
                None,
                scope.role,
                scope.transport,
            );
            let scope_key = scope.canonical_key();
            let active_override = policy
                .execution_overrides
                .get(&scope_key)
                .or_else(|| policy.execution_overrides.get(&scope.model))
                .cloned();
            let active_revision_id = active_rev_by_scope.get(&scope_key).cloned();
            let health = classify_health(&metrics);
            if let Some(rec) = compute_recommendation(
                &scope,
                &metrics,
                resolved.knobs,
                active_override.as_ref(),
            ) {
                recommendations.push(rec);
            }
            profiles.push(ModelBehaviorProfile {
                scope,
                profile: resolved.profile,
                metrics,
                effective_knobs: resolved.knobs,
                active_override,
                active_revision_id,
                health,
            });
        }

        profiles.sort_by(|a, b| {
            let rank = |h: ProfileHealth| match h {
                ProfileHealth::Degraded => 0,
                ProfileHealth::Watch => 1,
                ProfileHealth::Healthy => 2,
                ProfileHealth::InsufficientData => 3,
            };
            rank(a.health)
                .cmp(&rank(b.health))
                .then_with(|| b.metrics.turns.cmp(&a.metrics.turns))
                .then_with(|| b.metrics.replace_calls.cmp(&a.metrics.replace_calls))
                .then_with(|| a.scope.cmp(&b.scope))
        });

        Ok(BehaviorProfileSnapshot {
            profiles,
            recommendations,
            revisions,
            generated_at: Utc::now().to_rfc3339(),
        })
    }

    async fn backfill_historical_events(
        &self,
        workspace: Option<&str>,
        tracked_tasks: &BTreeSet<String>,
        buckets: &mut BTreeMap<ProfileScopeKey, ScopeAccumulator>,
    ) -> Result<()> {
        let replace_rows = if let Some(ws) = workspace {
            sqlx::query(
                "WITH recent AS (
                    SELECT id, model_plan_json FROM tasks
                    WHERE workspace = ?
                    ORDER BY updated_at DESC, rowid DESC
                    LIMIT ?
                )
                SELECT e.task_id,
                       COALESCE(a.role, 'assistant') AS role,
                       COALESCE(
                           NULLIF(json_extract(a.body, '$.model_binding.model_override'), ''),
                           NULLIF(json_extract(recent.model_plan_json, '$.' || COALESCE(a.role, 'assistant') || '.model_override'), '')
                       ) AS model,
                       CASE WHEN COALESCE(json_extract(cs.body, '$.bound_model.is_agent'), 0) = 1
                            THEN 'agent' ELSE 'functions' END AS transport,
                       json_extract(e.kind_json, '$.error') AS error
                FROM recent
                JOIN events e ON e.task_id = recent.id
                LEFT JOIN agent_nodes a ON a.id = e.agent_id AND a.task_id = recent.id
                LEFT JOIN context_state cs ON cs.task_id = recent.id AND cs.agent_id = e.agent_id AND cs.stream = 'executor'
                WHERE e.kind_type = 'tool_call' AND json_extract(e.kind_json, '$.tool') = 'replace'",
            )
            .bind(ws)
            .bind(BEHAVIOR_TASK_WINDOW)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "WITH recent AS (
                    SELECT id, model_plan_json FROM tasks
                    ORDER BY updated_at DESC, rowid DESC
                    LIMIT ?
                )
                SELECT e.task_id,
                       COALESCE(a.role, 'assistant') AS role,
                       COALESCE(
                           NULLIF(json_extract(a.body, '$.model_binding.model_override'), ''),
                           NULLIF(json_extract(recent.model_plan_json, '$.' || COALESCE(a.role, 'assistant') || '.model_override'), '')
                       ) AS model,
                       CASE WHEN COALESCE(json_extract(cs.body, '$.bound_model.is_agent'), 0) = 1
                            THEN 'agent' ELSE 'functions' END AS transport,
                       json_extract(e.kind_json, '$.error') AS error
                FROM recent
                JOIN events e ON e.task_id = recent.id
                LEFT JOIN agent_nodes a ON a.id = e.agent_id AND a.task_id = recent.id
                LEFT JOIN context_state cs ON cs.task_id = recent.id AND cs.agent_id = e.agent_id AND cs.stream = 'executor'
                WHERE e.kind_type = 'tool_call' AND json_extract(e.kind_json, '$.tool') = 'replace'",
            )
            .bind(BEHAVIOR_TASK_WINDOW)
            .fetch_all(&self.pool)
            .await?
        };

        for row in replace_rows {
            let task_id: String = row.get("task_id");
            if tracked_tasks.contains(&task_id) {
                continue;
            }
            let Some(model) = row.get::<Option<String>, _>("model") else {
                continue;
            };
            let role_str: String = row.get("role");
            let transport_str: String = row.get("transport");
            let (Some(role), Some(transport)) = (
                ProfileScopeKey::parse_role(&role_str),
                ExecutionTransport::parse(&transport_str),
            ) else {
                continue;
            };
            let error: Option<String> = row.get("error");
            let acc = buckets
                .entry(ProfileScopeKey {
                    model,
                    role,
                    transport,
                })
                .or_default();
            acc.tasks.insert(task_id);
            acc.replace_calls += 1;
            if let Some(err) = error.as_deref() {
                if let Some(tag) = classify_replace_error(err) {
                    acc.replace_conflicts += 1;
                    if tag == "size_limit" {
                        acc.replace_size_conflicts += 1;
                    }
                }
            }
        }

        let qa_rows = if let Some(ws) = workspace {
            sqlx::query(
                "WITH recent AS (
                    SELECT id, model_plan_json FROM tasks
                    WHERE workspace = ?
                    ORDER BY updated_at DESC, rowid DESC
                    LIMIT ?
                )
                SELECT e.task_id,
                       COALESCE(subj.role, 'assistant') AS role,
                       COALESCE(
                           NULLIF(json_extract(subj.body, '$.model_binding.model_override'), ''),
                           NULLIF(json_extract(recent.model_plan_json, '$.' || COALESCE(subj.role, 'assistant') || '.model_override'), '')
                       ) AS model,
                       CASE WHEN COALESCE(json_extract(cs.body, '$.bound_model.is_agent'), 0) = 1
                            THEN 'agent' ELSE 'functions' END AS transport,
                       COALESCE(json_extract(e.kind_json, '$.passed'), 0) AS passed
                FROM recent
                JOIN events e ON e.task_id = recent.id
                LEFT JOIN agent_nodes subj ON subj.id = json_extract(e.kind_json, '$.subject') AND subj.task_id = recent.id
                LEFT JOIN context_state cs ON cs.task_id = recent.id AND cs.agent_id = subj.id AND cs.stream = 'executor'
                WHERE e.kind_type = 'quality_review'",
            )
            .bind(ws)
            .bind(BEHAVIOR_TASK_WINDOW)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "WITH recent AS (
                    SELECT id, model_plan_json FROM tasks
                    ORDER BY updated_at DESC, rowid DESC
                    LIMIT ?
                )
                SELECT e.task_id,
                       COALESCE(subj.role, 'assistant') AS role,
                       COALESCE(
                           NULLIF(json_extract(subj.body, '$.model_binding.model_override'), ''),
                           NULLIF(json_extract(recent.model_plan_json, '$.' || COALESCE(subj.role, 'assistant') || '.model_override'), '')
                       ) AS model,
                       CASE WHEN COALESCE(json_extract(cs.body, '$.bound_model.is_agent'), 0) = 1
                            THEN 'agent' ELSE 'functions' END AS transport,
                       COALESCE(json_extract(e.kind_json, '$.passed'), 0) AS passed
                FROM recent
                JOIN events e ON e.task_id = recent.id
                LEFT JOIN agent_nodes subj ON subj.id = json_extract(e.kind_json, '$.subject') AND subj.task_id = recent.id
                LEFT JOIN context_state cs ON cs.task_id = recent.id AND cs.agent_id = subj.id AND cs.stream = 'executor'
                WHERE e.kind_type = 'quality_review'",
            )
            .bind(BEHAVIOR_TASK_WINDOW)
            .fetch_all(&self.pool)
            .await?
        };

        for row in qa_rows {
            let task_id: String = row.get("task_id");
            if tracked_tasks.contains(&task_id) {
                continue;
            }
            let Some(model) = row.get::<Option<String>, _>("model") else {
                continue;
            };
            let role_str: String = row.get("role");
            let transport_str: String = row.get("transport");
            let (Some(role), Some(transport)) = (
                ProfileScopeKey::parse_role(&role_str),
                ExecutionTransport::parse(&transport_str),
            ) else {
                continue;
            };
            let passed: i64 = row.get("passed");
            let acc = buckets
                .entry(ProfileScopeKey {
                    model,
                    role,
                    transport,
                })
                .or_default();
            acc.tasks.insert(task_id);
            acc.qa_reviews += 1;
            if passed == 0 {
                acc.qa_reworks += 1;
            }
        }
        Ok(())
    }

    pub async fn apply_calibration(
        &self,
        scope: ProfileScopeKey,
        overrides: ExecutionKnobOverrides,
        reason: String,
    ) -> Result<CalibrationRevision> {
        scope.validate().map_err(StoreError::Invalid)?;
        overrides.validate().map_err(StoreError::Invalid)?;
        if overrides.is_empty() {
            return Err(StoreError::Invalid("请至少指定一项需要校准的执行参数".into()));
        }
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(StoreError::Invalid("请提供校准原因".into()));
        }
        let scope_key = scope.canonical_key();
        let snapshot = self.behavior_profile_snapshot(None).await?;
        let baseline_metrics = snapshot
            .profiles
            .iter()
            .find(|p| p.scope == scope)
            .map(|p| p.metrics.clone())
            .unwrap_or_default();

        let _writer = self.settings_writer.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let saved: Option<String> =
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'app'")
                .fetch_optional(&mut *tx)
                .await?;
        let mut settings: AppSettings = saved
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let previous_overrides = settings.execution_overrides.get(&scope_key).cloned();
        settings
            .execution_overrides
            .insert(scope_key.clone(), overrides.clone());
        settings.validate_tuning().map_err(StoreError::Invalid)?;

        let next_version: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM profile_calibration_revisions WHERE scope_key = ?",
        )
        .bind(&scope_key)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE profile_calibration_revisions
             SET status = 'superseded'
             WHERE scope_key = ? AND status = 'active'",
        )
        .bind(&scope_key)
        .execute(&mut *tx)
        .await?;

        let id = Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339();
        let prev_json = previous_overrides
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let applied_json = serde_json::to_string(&overrides)?;
        let baseline_json = serde_json::to_string(&baseline_metrics)?;

        sqlx::query(
            "INSERT INTO profile_calibration_revisions (
                id, version, scope_key, model, role, transport,
                previous_overrides_json, applied_overrides_json, baseline_metrics_json,
                status, reason, created_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', ?, ?)",
        )
        .bind(&id)
        .bind(next_version)
        .bind(&scope_key)
        .bind(&scope.model)
        .bind(ProfileScopeKey::role_str(scope.role))
        .bind(scope.transport.as_str())
        .bind(prev_json)
        .bind(applied_json)
        .bind(baseline_json)
        .bind(reason)
        .bind(&created_at)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO app_settings(key, value) VALUES ('app', ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(serde_json::to_string(&settings)?)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        self.publish_policy_snapshot(&settings);

        Ok(CalibrationRevision {
            id,
            version: next_version as u64,
            scope,
            previous_overrides,
            applied_overrides: overrides,
            baseline_metrics,
            status: CalibrationRevisionStatus::Active,
            reason: reason.to_owned(),
            created_at,
            rolled_back_at: None,
            rollback_reason: None,
        })
    }

    pub async fn rollback_calibration(
        &self,
        revision_id: &str,
        reason: Option<String>,
    ) -> Result<CalibrationRevision> {
        self.rollback_calibration_inner(revision_id, reason, false)
            .await
    }

    async fn rollback_calibration_inner(
        &self,
        revision_id: &str,
        reason: Option<String>,
        automatic: bool,
    ) -> Result<CalibrationRevision> {
        let _writer = self.settings_writer.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let Some(row) = sqlx::query(
            "SELECT id, version, model, role, transport, previous_overrides_json,
                    applied_overrides_json, baseline_metrics_json, status, reason,
                    created_at, rolled_back_at, rollback_reason
             FROM profile_calibration_revisions
             WHERE id = ?",
        )
        .bind(revision_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Err(StoreError::NotFound("校准版本".into()));
        };
        let mut rev = decode_revision_row(&row)
            .ok_or_else(|| StoreError::Invalid("校准记录损坏".into()))?;
        if matches!(
            rev.status,
            CalibrationRevisionStatus::RolledBack | CalibrationRevisionStatus::AutoRolledBack
        ) {
            return Ok(rev);
        }
        if rev.status != CalibrationRevisionStatus::Active {
            return Err(StoreError::Invalid("只能回滚当前生效中的校准版本".into()));
        }

        let scope_key = rev.scope.canonical_key();
        let saved: Option<String> =
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'app'")
                .fetch_optional(&mut *tx)
                .await?;
        let mut settings: AppSettings = saved
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        match &rev.previous_overrides {
            Some(prev) => {
                settings
                    .execution_overrides
                    .insert(scope_key.clone(), prev.clone());
            }
            None => {
                settings.execution_overrides.remove(&scope_key);
            }
        }
        settings.validate_tuning().map_err(StoreError::Invalid)?;

        let new_status = if automatic {
            CalibrationRevisionStatus::AutoRolledBack
        } else {
            CalibrationRevisionStatus::RolledBack
        };
        let rolled_back_at = Utc::now().to_rfc3339();
        let rollback_reason = reason
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| {
                if automatic {
                    "自动回滚保护触发".into()
                } else {
                    "用户手动回滚".into()
                }
            });

        sqlx::query(
            "UPDATE profile_calibration_revisions
             SET status = ?, rolled_back_at = ?, rollback_reason = ?
             WHERE id = ?",
        )
        .bind(revision_status_str(new_status))
        .bind(&rolled_back_at)
        .bind(&rollback_reason)
        .bind(revision_id)
        .execute(&mut *tx)
        .await?;

        if rev.previous_overrides.is_some() {
            sqlx::query(
                "UPDATE profile_calibration_revisions
                 SET status = 'active'
                 WHERE id = (
                     SELECT id FROM profile_calibration_revisions
                     WHERE scope_key = ? AND status = 'superseded' AND version < ?
                     ORDER BY version DESC
                     LIMIT 1
                 )",
            )
            .bind(&scope_key)
            .bind(rev.version as i64)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            "INSERT INTO app_settings(key, value) VALUES ('app', ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(serde_json::to_string(&settings)?)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        self.publish_policy_snapshot(&settings);

        rev.status = new_status;
        rev.rolled_back_at = Some(rolled_back_at);
        rev.rollback_reason = Some(rollback_reason);
        Ok(rev)
    }

    pub(crate) fn publish_policy_snapshot(&self, settings: &AppSettings) {
        self.tuning.send_if_modified(|policy| {
            if *policy == settings.tuning {
                return false;
            }
            *policy = settings.tuning;
            true
        });
        let snapshot = ExecutionPolicySnapshot::from_settings(settings);
        self.execution_policy.send_if_modified(|current| {
            if *current == snapshot {
                return false;
            }
            *current = snapshot;
            true
        });
    }

    pub fn execution_policy(&self) -> ExecutionPolicySnapshot {
        self.execution_policy.borrow().clone()
    }

    pub(crate) fn resolve_profile_for(
        &self,
        model_id: &str,
        protocol: Option<&str>,
        role: AgentRole,
        transport: ExecutionTransport,
    ) -> crate::profile::ResolvedExecutionProfile {
        let policy = self.execution_policy();
        resolve_execution_profile(&policy, model_id, protocol, role, transport)
    }

    pub(crate) fn resolve_prompt_profile_for(
        &self,
        model_id: &str,
        protocol: Option<&str>,
    ) -> PromptProfile {
        let policy = self.execution_policy();
        resolve_prompt_profile(&policy, model_id, protocol)
    }
}

pub(crate) fn classify_replace_error(error: &str) -> Option<&'static str> {
    if error.contains("No exact match") {
        Some("no_match")
    } else if error.contains("Multiple matches") {
        Some("multi_match")
    } else if error.contains("UTF-8 bytes") || error.contains("size limit") || error.contains("at most") {
        Some("size_limit")
    } else {
        None
    }
}

fn accumulate_event(acc: &mut ScopeAccumulator, kind: &str, detail: Option<&str>) {
    match kind {
        "turn" => acc.turns += 1,
        "format_repair" => acc.format_repairs += 1,
        "repetition" => acc.repetitions += 1,
        "replace_ok" => acc.replace_calls += 1,
        "replace_conflict" => {
            acc.replace_calls += 1;
            acc.replace_conflicts += 1;
            if detail == Some("size_limit") {
                acc.replace_size_conflicts += 1;
            }
        }
        "qa_pass" => acc.qa_reviews += 1,
        "qa_rework" => {
            acc.qa_reviews += 1;
            acc.qa_reworks += 1;
        }
        "compaction" => acc.compactions += 1,
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::{Goal, TaskState, TaskStatus};

    async fn seed_task(store: &Store, workspace: &str) -> TaskId {
        let goal = Goal {
            id: polaris_core::GoalId::new(),
            text: "test calibration".into(),
        };
        store.put_goal(&goal).await.unwrap();
        let id = TaskId::new();
        store
            .put_task(
                &TaskState {
                    id,
                    goal_id: goal.id,
                    status: TaskStatus::Running,
                },
                workspace,
            )
            .await
            .unwrap();
        id
    }

    #[tokio::test]
    async fn behavior_snapshot_recommends_applies_and_auto_rolls_back_on_regression() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let task_id = seed_task(&store, "/ws").await;
        let scope = ProfileScopeKey {
            model: "local-test-7b".into(),
            role: AgentRole::Executor,
            transport: ExecutionTransport::Json,
        };

        // Record 6 turns with 2 format repairs (33.3% failure) + 4 replace calls with 2 conflicts (50%).
        for i in 0..6 {
            store
                .record_behavior_event(BehaviorEventInput {
                    task_id,
                    workspace: "/ws".into(),
                    agent_id: None,
                    role: scope.role,
                    connection_id: "ollama".into(),
                    model: scope.model.clone(),
                    transport: scope.transport,
                    profile: PromptProfile::Local,
                    kind: BehaviorEventKind::Turn,
                    detail: None,
                })
                .await;
            if i < 2 {
                store
                    .record_behavior_event(BehaviorEventInput {
                        task_id,
                        workspace: "/ws".into(),
                        agent_id: None,
                        role: scope.role,
                        connection_id: "ollama".into(),
                        model: scope.model.clone(),
                        transport: scope.transport,
                        profile: PromptProfile::Local,
                        kind: BehaviorEventKind::FormatRepair,
                        detail: Some("parse_error".into()),
                    })
                    .await;
            }
        }
        for i in 0..4 {
            store
                .record_behavior_event(BehaviorEventInput {
                    task_id,
                    workspace: "/ws".into(),
                    agent_id: None,
                    role: scope.role,
                    connection_id: "ollama".into(),
                    model: scope.model.clone(),
                    transport: scope.transport,
                    profile: PromptProfile::Local,
                    kind: if i < 2 {
                        BehaviorEventKind::ReplaceConflict
                    } else {
                        BehaviorEventKind::ReplaceOk
                    },
                    detail: (i < 2).then(|| "no_match".into()),
                })
                .await;
        }

        let snap = store.behavior_profile_snapshot(Some("/ws")).await.unwrap();
        assert_eq!(snap.profiles.len(), 1);
        assert_eq!(snap.profiles[0].health, ProfileHealth::Degraded);
        assert_eq!(snap.recommendations.len(), 1);
        let rec = &snap.recommendations[0];
        assert!(rec.proposed_overrides.format_repairs.is_some());

        // Apply recommendation -> persisted into AppSettings and live execution_policy.
        let rev = store
            .apply_calibration(
                scope.clone(),
                rec.proposed_overrides.clone(),
                rec.summary.clone(),
            )
            .await
            .unwrap();
        assert_eq!(rev.version, 1);
        assert_eq!(rev.status, CalibrationRevisionStatus::Active);
        let resolved_after = store.resolve_profile_for(
            &scope.model,
            Some("ollama"),
            scope.role,
            scope.transport,
        );
        assert_eq!(
            resolved_after.knobs.format_repairs,
            rec.proposed_knobs.format_repairs
        );

        // Simulate post-calibration regression: 5 turns with 4 format repairs (80% > baseline 33.3% + 10%).
        for i in 0..5 {
            store
                .record_behavior_event(BehaviorEventInput {
                    task_id,
                    workspace: "/ws".into(),
                    agent_id: None,
                    role: scope.role,
                    connection_id: "ollama".into(),
                    model: scope.model.clone(),
                    transport: scope.transport,
                    profile: PromptProfile::Local,
                    kind: BehaviorEventKind::Turn,
                    detail: None,
                })
                .await;
            if i < 4 {
                store
                    .record_behavior_event(BehaviorEventInput {
                        task_id,
                        workspace: "/ws".into(),
                        agent_id: None,
                        role: scope.role,
                        connection_id: "ollama".into(),
                        model: scope.model.clone(),
                        transport: scope.transport,
                        profile: PromptProfile::Local,
                        kind: BehaviorEventKind::FormatRepair,
                        detail: Some("parse_error".into()),
                    })
                    .await;
            }
        }

        // Guardrail must have automatically rolled back to previous (None).
        let settings = store.load_app_settings().await.unwrap();
        assert!(!settings.execution_overrides.contains_key(&scope.canonical_key()));
        let after = store.behavior_profile_snapshot(Some("/ws")).await.unwrap();
        let latest_rev = after.revisions.iter().find(|r| r.id == rev.id).unwrap();
        assert_eq!(latest_rev.status, CalibrationRevisionStatus::AutoRolledBack);
        assert!(latest_rev
            .rollback_reason
            .as_deref()
            .is_some_and(|r| r.contains("自动回滚保护")));
    }

    #[tokio::test]
    async fn manual_rollback_restores_previous_override_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let scope = ProfileScopeKey {
            model: "deepseek-chat".into(),
            role: AgentRole::QualityGate,
            transport: ExecutionTransport::Functions,
        };
        let v1 = store
            .apply_calibration(
                scope.clone(),
                ExecutionKnobOverrides {
                    review_receipt_kib: Some(32),
                    ..Default::default()
                },
                "v1".into(),
            )
            .await
            .unwrap();
        let v2 = store
            .apply_calibration(
                scope.clone(),
                ExecutionKnobOverrides {
                    review_receipt_kib: Some(64),
                    format_repairs: Some(5),
                    ..Default::default()
                },
                "v2".into(),
            )
            .await
            .unwrap();
        assert_eq!(v1.version, 1);
        assert_eq!(v2.version, 2);

        let rolled = store
            .rollback_calibration(&v2.id, Some("恢复 v1".into()))
            .await
            .unwrap();
        assert_eq!(rolled.status, CalibrationRevisionStatus::RolledBack);
        let settings = store.load_app_settings().await.unwrap();
        assert_eq!(
            settings.execution_overrides.get(&scope.canonical_key()),
            Some(&ExecutionKnobOverrides {
                review_receipt_kib: Some(32),
                ..Default::default()
            })
        );
    }

    #[tokio::test]
    async fn latest_agent_transport_preserves_json_scope_for_qa_rework_and_guardrail() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let task_id = seed_task(&store, "/ws-json").await;
        let agent_id = polaris_core::AgentId::new();
        let scope = ProfileScopeKey {
            model: "local-json-7b".into(),
            role: AgentRole::Assistant,
            transport: ExecutionTransport::Json,
        };

        // Executor turn runs on JSON transport.
        store
            .record_behavior_event(BehaviorEventInput {
                task_id,
                workspace: "/ws-json".into(),
                agent_id: Some(agent_id),
                role: scope.role,
                connection_id: "ollama".into(),
                model: scope.model.clone(),
                transport: ExecutionTransport::Json,
                profile: PromptProfile::Local,
                kind: BehaviorEventKind::Turn,
                detail: None,
            })
            .await;

        // QA publisher queries latest_agent_transport and gets Json instead of defaulting to Functions.
        let resolved_transport = store
            .latest_agent_transport(task_id, agent_id)
            .await
            .expect("must recover json transport from prior agent event");
        assert_eq!(resolved_transport, ExecutionTransport::Json);

        // Apply a calibration on (local-json-7b, assistant, json) with 0% QA rework baseline.
        let rev = store
            .apply_calibration(
                scope.clone(),
                ExecutionKnobOverrides {
                    compact_at_pct: Some(75),
                    ..Default::default()
                },
                "test json qa guardrail".into(),
            )
            .await
            .unwrap();

        // Record 3 QA reviews (2 reworks = 66.7%) using the resolved Json transport.
        for kind in [
            BehaviorEventKind::QaRework,
            BehaviorEventKind::QaRework,
            BehaviorEventKind::QaPass,
        ] {
            store
                .record_behavior_event(BehaviorEventInput {
                    task_id,
                    workspace: "/ws-json".into(),
                    agent_id: Some(agent_id),
                    role: scope.role,
                    connection_id: "ollama".into(),
                    model: scope.model.clone(),
                    transport: resolved_transport,
                    profile: PromptProfile::Local,
                    kind,
                    detail: None,
                })
                .await;
        }

        // Single Json profile (not split across Json + Functions) AND auto-rollback triggered.
        let snap = store.behavior_profile_snapshot(Some("/ws-json")).await.unwrap();
        assert_eq!(snap.profiles.len(), 1);
        assert_eq!(snap.profiles[0].scope.transport, ExecutionTransport::Json);
        assert_eq!(snap.profiles[0].metrics.qa_reviews, 3);
        assert_eq!(snap.profiles[0].metrics.qa_reworks, 2);
        let latest = snap.revisions.iter().find(|r| r.id == rev.id).unwrap();
        assert_eq!(latest.status, CalibrationRevisionStatus::AutoRolledBack);
    }

    #[tokio::test]
    async fn rollback_restores_previous_superseded_revision_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let scope = ProfileScopeKey {
            model: "gpt-5".into(),
            role: AgentRole::Executor,
            transport: ExecutionTransport::Functions,
        };
        let ov1 = ExecutionKnobOverrides {
            review_receipt_kib: Some(16),
            ..Default::default()
        };
        let ov2 = ExecutionKnobOverrides {
            review_receipt_kib: Some(32),
            ..Default::default()
        };

        let rev1 = store
            .apply_calibration(scope.clone(), ov1.clone(), "v1".into())
            .await
            .unwrap();
        let rev2 = store
            .apply_calibration(scope.clone(), ov2.clone(), "v2".into())
            .await
            .unwrap();
        assert_eq!(rev2.previous_overrides, Some(ov1.clone()));

        // Rollback v2 -> v1 must be restored to active and app_settings must match v1.
        let rolled = store
            .rollback_calibration(&rev2.id, Some("revert v2".into()))
            .await
            .unwrap();
        assert_eq!(rolled.status, CalibrationRevisionStatus::RolledBack);

        let snap = store.behavior_profile_snapshot(None).await.unwrap();
        let r1 = snap.revisions.iter().find(|r| r.id == rev1.id).unwrap();
        let r2 = snap.revisions.iter().find(|r| r.id == rev2.id).unwrap();
        assert_eq!(r1.status, CalibrationRevisionStatus::Active);
        assert_eq!(r2.status, CalibrationRevisionStatus::RolledBack);
        let settings = store.load_app_settings().await.unwrap();
        assert_eq!(
            settings.execution_overrides.get(&scope.canonical_key()),
            Some(&ov1)
        );

        // Concurrent/duplicate rollback of v2 is idempotent and leaves v1 active.
        let again = store
            .rollback_calibration(&rev2.id, Some("duplicate".into()))
            .await
            .unwrap();
        assert_eq!(again.status, CalibrationRevisionStatus::RolledBack);
        let snap2 = store.behavior_profile_snapshot(None).await.unwrap();
        let r1_after = snap2.revisions.iter().find(|r| r.id == rev1.id).unwrap();
        assert_eq!(r1_after.status, CalibrationRevisionStatus::Active);
    }
}
