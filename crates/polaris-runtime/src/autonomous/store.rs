//! SQLite persistence for autonomous items, feedback calibration, host telemetry
//! routines, usage metrics, and cross-workspace candidate discovery.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use polaris_core::{
    AppSettings, AutonomousFeedbackKind, AutonomousItem, AutonomousItemKind, AutonomousItemStatus,
    AutonomousLaunchpadStyle, AutonomousSettings, HostTelemetrySample, ProjectTodo, TaskId,
    TaskStatus,
};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection};
use uuid::Uuid;

use crate::store::{Result, StoreError};
use crate::Store;

const TELEMETRY_RETENTION_DAYS: i64 = 60;

pub const AUTONOMOUS_KIND_ONBOARDING: &str = "onboarding";
pub const AUTONOMOUS_KIND_CYCLE: &str = "cycle";
pub(crate) const GLOBAL_PATROL: &str = "global_patrol";
pub const AUTONOMOUS_ONBOARDING_MARKER: &str = "[AUTONOMOUS_ONBOARDING]";
pub const AUTONOMOUS_CYCLE_MARKER: &str = "[AUTONOMOUS_CYCLE]";
pub const AUTONOMOUS_HUB_DIR_NAME: &str = "autonomous-hub";
pub const DEFAULT_ONBOARDING_TITLE: &str = "Align autonomous preferences";
pub const DEFAULT_CYCLE_TITLE: &str = "Autonomous assistance cycle";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomousWorkspaceStatus {
    Active,
    Ignored,
}

impl AutonomousWorkspaceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Ignored => "ignored",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim() {
            "active" => Ok(Self::Active),
            "ignored" => Ok(Self::Ignored),
            other => Err(StoreError::Invalid(format!(
                "unknown autonomous workspace status: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutonomousWorkspacePolicy {
    pub workspace: String,
    pub status: AutonomousWorkspaceStatus,
    pub note: String,
    pub updated_by: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct AutonomousTaskOptions<'a> {
    pub kind: Option<&'a str>,
    pub category: Option<&'a str>,
    pub opportunity_key: Option<&'a str>,
    pub initial_title: Option<&'a str>,
    pub display_goal: Option<&'a str>,
}

impl<'a> AutonomousTaskOptions<'a> {
    pub fn global_patrol(trigger: Option<&'a str>) -> Self {
        Self {
            kind: Some(AUTONOMOUS_KIND_CYCLE),
            category: Some(GLOBAL_PATROL),
            opportunity_key: trigger,
            display_goal: Some(""),
            initial_title: None,
        }
    }
}

/// Returns true while a task is an unpromoted background autonomous patrol cycle
/// that should live in the Launchpad history drawer instead of the primary sidebar.
pub fn is_background_autonomous(
    autonomous: bool,
    promoted: bool,
    autonomous_kind: Option<&str>,
    raw_goal: &str,
) -> bool {
    autonomous
        && !promoted
        && detect_autonomous_kind(autonomous, autonomous_kind, raw_goal)
            == Some(AUTONOMOUS_KIND_CYCLE)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomousRunRecord {
    pub title: Option<String>,
    pub status: TaskStatus,
    pub workspace: String,
    pub category: Option<String>,
    pub opportunity_key: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveAutonomousItemRecord {
    pub item_id: Uuid,
    pub kind: AutonomousItemKind,
    pub workspace: Option<String>,
    pub task_id: Option<TaskId>,
    pub opportunity_key: Option<String>,
    pub title: String,
    pub summary: String,
    pub created_at: i64,
}

pub fn detect_autonomous_kind(
    autonomous: bool,
    autonomous_kind: Option<&str>,
    raw_goal: &str,
) -> Option<&'static str> {
    match autonomous_kind.map(str::trim) {
        Some(AUTONOMOUS_KIND_ONBOARDING) => return Some(AUTONOMOUS_KIND_ONBOARDING),
        Some(AUTONOMOUS_KIND_CYCLE) => return Some(AUTONOMOUS_KIND_CYCLE),
        _ => {}
    }
    let trimmed = raw_goal.trim_start();
    if trimmed.starts_with(AUTONOMOUS_ONBOARDING_MARKER) {
        return Some(AUTONOMOUS_KIND_ONBOARDING);
    }
    if trimmed.starts_with(AUTONOMOUS_CYCLE_MARKER) {
        return Some(AUTONOMOUS_KIND_CYCLE);
    }
    let _ = autonomous;
    None
}

fn extract_legacy_onboarding_user_note(raw_goal: &str) -> String {
    const PREFIX: &str = "The user started this alignment conversation with:\n> ";
    const SUFFIX: &str = "\n\nRespond directly and naturally";
    let Some(start) = raw_goal.find(PREFIX) else {
        return String::new();
    };
    let rest = &raw_goal[start + PREFIX.len()..];
    let body = match rest.find(SUFFIX) {
        Some(end) => &rest[..end],
        None => rest,
    };
    body.trim().to_owned()
}

pub fn user_visible_goal_text(
    autonomous: bool,
    autonomous_kind: Option<&str>,
    display_goal: Option<&str>,
    raw_goal: &str,
) -> String {
    if let Some(display) = display_goal {
        return display.to_owned();
    }
    match detect_autonomous_kind(autonomous, autonomous_kind, raw_goal) {
        Some(AUTONOMOUS_KIND_ONBOARDING) => extract_legacy_onboarding_user_note(raw_goal),
        Some(AUTONOMOUS_KIND_CYCLE) => String::new(),
        _ => raw_goal.to_owned(),
    }
}

pub fn fallback_autonomous_title(
    autonomous: bool,
    autonomous_kind: Option<&str>,
    raw_goal: &str,
) -> Option<String> {
    match detect_autonomous_kind(autonomous, autonomous_kind, raw_goal) {
        Some(AUTONOMOUS_KIND_ONBOARDING) => Some(DEFAULT_ONBOARDING_TITLE.to_owned()),
        Some(AUTONOMOUS_KIND_CYCLE) => Some(DEFAULT_CYCLE_TITLE.to_owned()),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutonomousSettingsPatch {
    pub enabled: Option<bool>,
    pub host_telemetry_enabled: Option<bool>,
    pub onboarding_dismissed: Option<bool>,
    pub launchpad_style: Option<AutonomousLaunchpadStyle>,
    /// `None` = leave unchanged; `Some(None)` = clear to unlimited; `Some(Some(n))` = set cap.
    pub daily_token_budget: Option<Option<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutonomousFeedbackRecord {
    pub id: i64,
    pub item_id: Option<Uuid>,
    pub kind: AutonomousFeedbackKind,
    pub category: String,
    pub workspace: Option<String>,
    #[serde(default)]
    pub opportunity_key: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderUsageWindowStats {
    pub tokens_24h: u64,
    pub tokens_7d: u64,
    pub rate_limits_24h: u32,
    pub last_rate_limit_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningTaskBrief {
    pub task_id: TaskId,
    pub workspace: String,
    pub label: String,
    pub autonomous: bool,
}

/// Aggregated historical host telemetry for one local `(weekday, hour)` slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostTelemetrySlotPattern {
    /// Local weekday: 0 = Monday .. 6 = Sunday.
    pub weekday: u8,
    /// Local hour: 0..=23.
    pub hour: u8,
    pub sample_count: u32,
    pub ac_power_ratio: Option<f32>,
    pub avg_battery_pct: Option<f32>,
    pub avg_cpu_load_1m: Option<f32>,
    pub avg_memory_used_pct: Option<f32>,
    pub avg_user_idle_secs: Option<u64>,
    pub avg_active_tasks: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownWorkspace {
    pub workspace: String,
    pub last_activity_at: Option<DateTime<Utc>>,
    pub total_tasks: u32,
    pub open_todos: u32,
    pub uncertain_memories: u32,
    pub long_term_tasks: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LongTermTaskRecord {
    pub task_id: TaskId,
    pub workspace: String,
    pub title: String,
    pub status: TaskStatus,
    pub focus: String,
    pub updated_at: DateTime<Utc>,
    pub task_updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncertainMemoryCandidate {
    pub memory_id: String,
    pub workspace: String,
    pub title: String,
    pub status: String,
    pub observed_at: i64,
}

fn kind_str(kind: AutonomousItemKind) -> &'static str {
    match kind {
        AutonomousItemKind::Ask => "ask",
        AutonomousItemKind::Preview => "preview",
        AutonomousItemKind::Topic => "topic",
        AutonomousItemKind::Done => "done",
    }
}

fn status_str(status: AutonomousItemStatus) -> &'static str {
    match status {
        AutonomousItemStatus::Active => "active",
        AutonomousItemStatus::Accepted => "accepted",
        AutonomousItemStatus::Dismissed => "dismissed",
        AutonomousItemStatus::Reverted => "reverted",
        AutonomousItemStatus::Expired => "expired",
    }
}

fn feedback_str(kind: AutonomousFeedbackKind) -> &'static str {
    match kind {
        AutonomousFeedbackKind::Accept => "accept",
        AutonomousFeedbackKind::Dismiss => "dismiss",
        AutonomousFeedbackKind::Revert => "revert",
        AutonomousFeedbackKind::Reply => "reply",
        AutonomousFeedbackKind::Open => "open",
    }
}

fn parse_feedback_kind(raw: &str) -> Result<AutonomousFeedbackKind> {
    match raw {
        "accept" => Ok(AutonomousFeedbackKind::Accept),
        "dismiss" => Ok(AutonomousFeedbackKind::Dismiss),
        "revert" => Ok(AutonomousFeedbackKind::Revert),
        "reply" => Ok(AutonomousFeedbackKind::Reply),
        "open" => Ok(AutonomousFeedbackKind::Open),
        other => Err(StoreError::Invalid(format!(
            "unknown autonomous feedback kind: {other}"
        ))),
    }
}

fn looks_like_rate_limit(summary: &str) -> bool {
    let lower = summary.to_ascii_lowercase();
    lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("quota")
        || lower.contains("throttl")
        || summary.contains("限流")
        || summary.contains("频率限制")
        || summary.contains("额度不足")
}

fn weekday_short(weekday: u8) -> &'static str {
    match weekday {
        0 => "Mon",
        1 => "Tue",
        2 => "Wed",
        3 => "Thu",
        4 => "Fri",
        5 => "Sat",
        6 => "Sun",
        _ => "?",
    }
}

/// Format compact weekday×hour patterns so the AI can learn host routines
/// (e.g. unplugged Thursday evenings -> plugged in Friday mornings).
pub fn format_host_telemetry_patterns(patterns: &[HostTelemetrySlotPattern]) -> String {
    if patterns.is_empty() {
        return "No historical host telemetry patterns collected yet.".to_owned();
    }
    let mut lines = Vec::with_capacity(patterns.len().min(48));
    for slot in patterns.iter().take(48) {
        let mut parts = vec![format!(
            "{} {:02}:00 (n={})",
            weekday_short(slot.weekday),
            slot.hour,
            slot.sample_count
        )];
        if let Some(ac) = slot.ac_power_ratio {
            parts.push(format!("AC={:.0}%", ac * 100.0));
        }
        if let Some(batt) = slot.avg_battery_pct {
            parts.push(format!("batt={:.0}%", batt));
        }
        if let Some(load) = slot.avg_cpu_load_1m {
            parts.push(format!("load={:.2}", load));
        }
        if let Some(mem) = slot.avg_memory_used_pct {
            parts.push(format!("mem={:.0}%", mem));
        }
        if let Some(idle) = slot.avg_user_idle_secs {
            parts.push(format!("idle={}s", idle));
        }
        parts.push(format!("tasks={:.1}", slot.avg_active_tasks));
        lines.push(parts.join(", "));
    }
    lines.join("\n")
}

impl Store {
    pub(crate) async fn initialize_autonomous_schema(&self) -> Result<()> {
        // Safe migration for existing databases: add tasks.autonomous if missing.
        let columns = sqlx::query("PRAGMA table_info(tasks)")
            .fetch_all(&self.pool)
            .await?;
        let has_autonomous = columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "autonomous")
        });
        if !has_autonomous {
            sqlx::query("ALTER TABLE tasks ADD COLUMN autonomous INTEGER NOT NULL DEFAULT 0")
                .execute(&self.pool)
                .await?;
        }
        let has_autonomous_kind = columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "autonomous_kind")
        });
        if !has_autonomous_kind {
            sqlx::query("ALTER TABLE tasks ADD COLUMN autonomous_kind TEXT")
                .execute(&self.pool)
                .await?;
        }
        let has_display_goal = columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "display_goal")
        });
        if !has_display_goal {
            sqlx::query("ALTER TABLE tasks ADD COLUMN display_goal TEXT")
                .execute(&self.pool)
                .await?;
        }
        let has_autonomous_promoted = columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "autonomous_promoted")
        });
        if !has_autonomous_promoted {
            sqlx::query(
                "ALTER TABLE tasks ADD COLUMN autonomous_promoted INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&self.pool)
            .await?;
        }
        let has_autonomous_category = columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "autonomous_category")
        });
        if !has_autonomous_category {
            sqlx::query("ALTER TABLE tasks ADD COLUMN autonomous_category TEXT")
                .execute(&self.pool)
                .await?;
        }
        let has_autonomous_opportunity_key = columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "autonomous_opportunity_key")
        });
        if !has_autonomous_opportunity_key {
            sqlx::query("ALTER TABLE tasks ADD COLUMN autonomous_opportunity_key TEXT")
                .execute(&self.pool)
                .await?;
        }

        let stmts = [
            "CREATE INDEX IF NOT EXISTS idx_tasks_autonomous ON tasks(autonomous, updated_at)",
            "CREATE INDEX IF NOT EXISTS idx_tasks_autonomous_opp
             ON tasks(autonomous_opportunity_key, updated_at DESC)",
            "CREATE TABLE IF NOT EXISTS autonomous_items (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                workspace TEXT,
                task_id TEXT,
                opportunity_key TEXT,
                unread INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                body TEXT NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_autonomous_items_status_updated
             ON autonomous_items(status, updated_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_autonomous_items_task
             ON autonomous_items(task_id)",
            "CREATE TABLE IF NOT EXISTS autonomous_feedback (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                item_id TEXT,
                kind TEXT NOT NULL,
                category TEXT NOT NULL,
                workspace TEXT,
                opportunity_key TEXT,
                created_at INTEGER NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_autonomous_feedback_created
             ON autonomous_feedback(created_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_autonomous_feedback_ws_cat
             ON autonomous_feedback(workspace, category, created_at DESC)",
            "CREATE TABLE IF NOT EXISTS host_telemetry_samples (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                sampled_at INTEGER NOT NULL,
                weekday INTEGER NOT NULL,
                hour INTEGER NOT NULL,
                body TEXT NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_host_telemetry_sampled
             ON host_telemetry_samples(sampled_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_host_telemetry_slot
             ON host_telemetry_samples(weekday, hour, sampled_at DESC)",
            "CREATE TABLE IF NOT EXISTS autonomous_workspaces (
                workspace TEXT PRIMARY KEY,
                status TEXT NOT NULL DEFAULT 'active',
                note TEXT NOT NULL DEFAULT '',
                updated_by TEXT NOT NULL DEFAULT 'ai',
                updated_at INTEGER NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_autonomous_workspaces_status
             ON autonomous_workspaces(status, updated_at DESC)",
        ];
        for stmt in stmts {
            sqlx::query(stmt).execute(&self.pool).await?;
        }
        let item_columns = sqlx::query("PRAGMA table_info(autonomous_items)")
            .fetch_all(&self.pool)
            .await?;
        let has_item_opp = item_columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "opportunity_key")
        });
        if !has_item_opp {
            sqlx::query("ALTER TABLE autonomous_items ADD COLUMN opportunity_key TEXT")
                .execute(&self.pool)
                .await?;
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_autonomous_items_status_opp
             ON autonomous_items(status, opportunity_key)",
        )
        .execute(&self.pool)
        .await?;
        let feedback_columns = sqlx::query("PRAGMA table_info(autonomous_feedback)")
            .fetch_all(&self.pool)
            .await?;
        let has_feedback_opp = feedback_columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "opportunity_key")
        });
        if !has_feedback_opp {
            sqlx::query("ALTER TABLE autonomous_feedback ADD COLUMN opportunity_key TEXT")
                .execute(&self.pool)
                .await?;
        }
        // Promote onboarding chats, user-accepted fallback tasks, and any patrol task
        // where the user already replied so only untouched background cycles stay isolated.
        sqlx::query(
            "UPDATE tasks
             SET autonomous_promoted = 1
             WHERE autonomous = 1
               AND COALESCE(autonomous_promoted, 0) = 0
               AND (
                   autonomous_kind = 'onboarding'
                   OR (
                       autonomous_kind IS NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM goals g
                           WHERE g.id = tasks.goal_id AND LTRIM(g.text) LIKE '[AUTONOMOUS_CYCLE]%'
                       )
                   )
                   OR EXISTS (
                       SELECT 1 FROM chat_messages m
                       WHERE m.task_id = tasks.id AND m.sender_type = 'user'
                   )
               )",
        )
        .execute(&self.pool)
        .await?;
        // Background patrol cycles notify via Launchpad items rather than sidebar unread dots.
        sqlx::query(
            "DELETE FROM task_outcomes
             WHERE read_at IS NULL
               AND task_id IN (
                   SELECT id FROM tasks
                   WHERE autonomous = 1 AND COALESCE(autonomous_promoted, 0) = 0
               )",
        )
        .execute(&self.pool)
        .await?;
        self.reconcile_resolved_autonomous_items().await?;
        Ok(())
    }

    pub(crate) async fn promote_autonomous_task_tx(
        conn: &mut SqliteConnection,
        task_id: TaskId,
    ) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE tasks
             SET autonomous_promoted = 1
             WHERE id = ? AND autonomous = 1 AND COALESCE(autonomous_promoted, 0) = 0",
        )
        .bind(task_id.to_string())
        .execute(&mut *conn)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn promote_autonomous_task(&self, task_id: TaskId) -> Result<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let promoted = Self::promote_autonomous_task_tx(&mut tx, task_id).await?;
        tx.commit().await?;
        if promoted {
            self.notify_task_metadata();
            self.notify_autonomous_changed();
        }
        Ok(promoted)
    }

    pub async fn set_task_autonomous(&self, task_id: TaskId, autonomous: bool) -> Result<()> {
        let result = sqlx::query("UPDATE tasks SET autonomous = ? WHERE id = ?")
            .bind(i32::from(autonomous))
            .bind(task_id.to_string())
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!("task {task_id}")));
        }
        self.notify_autonomous_changed();
        Ok(())
    }

    pub async fn is_task_autonomous(&self, task_id: TaskId) -> Result<bool> {
        let flag: Option<i64> = sqlx::query_scalar("SELECT autonomous FROM tasks WHERE id = ?")
            .bind(task_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        Ok(flag.unwrap_or(0) != 0)
    }

    /// Returns `true` only for silent background autonomous tasks that have NOT
    /// been promoted into the user's regular sidebar task list.
    pub async fn is_task_autonomous_background(&self, task_id: TaskId) -> Result<bool> {
        let row: Option<(i64, i64)> = sqlx::query_as(
            "SELECT autonomous, COALESCE(autonomous_promoted, 0) FROM tasks WHERE id = ?",
        )
        .bind(task_id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        Ok(matches!(row, Some((autonomous, promoted)) if autonomous != 0 && promoted == 0))
    }

    /// Transactionally update a partial subset of `AppSettings.autonomous` and return verified values.
    pub async fn update_autonomous_settings(
        &self,
        patch: AutonomousSettingsPatch,
    ) -> Result<AutonomousSettings> {
        if let Some(Some(0)) = patch.daily_token_budget {
            return Err(StoreError::Invalid(
                "每日自主 token 上限必须大于 0；留空表示不设限".into(),
            ));
        }
        let _guard = self.settings_writer.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let saved: Option<String> =
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'app'")
                .fetch_optional(&mut *tx)
                .await?;
        let mut settings: AppSettings = match saved {
            Some(raw) => serde_json::from_str(&raw)?,
            None => AppSettings::default(),
        };
        if let Some(enabled) = patch.enabled {
            settings.autonomous.enabled = enabled;
        }
        if let Some(host_telemetry_enabled) = patch.host_telemetry_enabled {
            settings.autonomous.host_telemetry_enabled = host_telemetry_enabled;
        }
        if let Some(onboarding_dismissed) = patch.onboarding_dismissed {
            settings.autonomous.onboarding_dismissed = onboarding_dismissed;
        }
        if let Some(launchpad_style) = patch.launchpad_style {
            settings.autonomous.launchpad_style = launchpad_style;
        }
        if let Some(daily_token_budget) = patch.daily_token_budget {
            settings.autonomous.daily_token_budget = daily_token_budget;
        }
        let encoded = serde_json::to_string(&settings)?;
        sqlx::query(
            "INSERT INTO app_settings(key, value) VALUES('app', ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(&encoded)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.notify_autonomous_changed();

        let verified = self.load_app_settings().await?.autonomous;
        if verified != settings.autonomous {
            return Err(StoreError::Invalid("自主协作设置回读不一致".into()));
        }
        Ok(verified)
    }

    /// The scheduler may have woken a global patrol for one signal while it
    /// ultimately addressed others. Only a project task supplies a default key.
    pub async fn task_autonomous_opportunity_key(&self, task_id: TaskId) -> Result<Option<String>> {
        let key: Option<Option<String>> = sqlx::query_scalar(
            "SELECT autonomous_opportunity_key FROM tasks
             WHERE id = ? AND autonomous_category IS NOT ?",
        )
        .bind(task_id.to_string())
        .bind(GLOBAL_PATROL)
        .fetch_optional(&self.pool)
        .await?;
        Ok(key
            .flatten()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()))
    }

    pub async fn autonomous_item_opportunity_key(&self, item_id: Uuid) -> Result<Option<String>> {
        let key: Option<Option<String>> = sqlx::query_scalar(
            "SELECT opportunity_key FROM autonomous_items WHERE id = ?",
        )
        .bind(item_id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        Ok(key
            .flatten()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()))
    }

    pub async fn put_autonomous_item(&self, item: &AutonomousItem) -> Result<()> {
        self.put_autonomous_item_with_opportunity(item, None).await
    }

    pub async fn put_autonomous_item_with_opportunity(
        &self,
        item: &AutonomousItem,
        opportunity_key: Option<&str>,
    ) -> Result<()> {
        let resolved_opp = match opportunity_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(key) => Some(key.to_owned()),
            None => match item.task_id {
                Some(tid) => self.task_autonomous_opportunity_key(tid).await?,
                None => None,
            },
        };
        let body = serde_json::to_string(item)?;
        sqlx::query(
            "INSERT INTO autonomous_items(
                id, kind, status, workspace, task_id, opportunity_key, unread, created_at, updated_at, body
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                status = excluded.status,
                workspace = excluded.workspace,
                task_id = excluded.task_id,
                opportunity_key = COALESCE(excluded.opportunity_key, autonomous_items.opportunity_key),
                unread = excluded.unread,
                updated_at = excluded.updated_at,
                body = excluded.body",
        )
        .bind(item.id.to_string())
        .bind(kind_str(item.kind))
        .bind(status_str(item.status))
        .bind(item.workspace.as_deref())
        .bind(item.task_id.map(|t| t.to_string()))
        .bind(resolved_opp.as_deref())
        .bind(i32::from(item.unread))
        .bind(item.created_at.to_rfc3339())
        .bind(item.updated_at.to_rfc3339())
        .bind(&body)
        .execute(&self.pool)
        .await?;
        self.notify_autonomous_changed();
        Ok(())
    }

    pub async fn find_active_autonomous_item_by_opportunity(
        &self,
        opportunity_key: &str,
        exclude_task: Option<TaskId>,
    ) -> Result<Option<AutonomousItem>> {
        let key = opportunity_key.trim();
        if key.is_empty() {
            return Ok(None);
        }
        let body: Option<String> = sqlx::query_scalar(
            "SELECT body FROM autonomous_items
             WHERE status = 'active' AND opportunity_key = ?1
               AND (?2 IS NULL OR task_id IS NOT ?2)
             ORDER BY updated_at DESC, created_at DESC
             LIMIT 1",
        )
        .bind(key)
        .bind(exclude_task.map(|id| id.to_string()))
        .fetch_optional(&self.pool)
        .await?;
        body.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
            .transpose()
    }

    pub async fn list_active_autonomous_item_records(
        &self,
    ) -> Result<Vec<ActiveAutonomousItemRecord>> {
        let rows = sqlx::query(
            "SELECT body, opportunity_key
             FROM autonomous_items
             WHERE status = 'active'
             ORDER BY updated_at DESC, created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let raw: String = row.try_get("body")?;
            let item: AutonomousItem = serde_json::from_str(&raw)?;
            let opportunity_key = row
                .try_get::<Option<String>, _>("opportunity_key")?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            out.push(ActiveAutonomousItemRecord {
                item_id: item.id,
                kind: item.kind,
                workspace: item.workspace,
                task_id: item.task_id,
                opportunity_key,
                title: item.title,
                summary: item.summary,
                created_at: item.created_at.timestamp(),
            });
        }
        Ok(out)
    }

    pub async fn resolve_active_autonomous_items_for_opportunity(
        &self,
        opportunity_key: &str,
        exclude_item: Option<Uuid>,
        status: AutonomousItemStatus,
    ) -> Result<Vec<AutonomousItem>> {
        let key = opportunity_key.trim();
        if key.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM autonomous_items
             WHERE status = 'active' AND opportunity_key = ? AND id IS NOT ?
             ORDER BY updated_at DESC, created_at DESC",
        )
        .bind(key)
        .bind(exclude_item.map(|id| id.to_string()))
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }
        let now = Utc::now();
        let now_rfc3339 = now.to_rfc3339();
        let next_status = status_str(status);
        let mut resolved = Vec::with_capacity(rows.len());
        for raw in rows {
            let mut item: AutonomousItem = serde_json::from_str(&raw)?;
            item.status = status;
            item.unread = false;
            item.updated_at = now;
            let body = serde_json::to_string(&item)?;
            sqlx::query(
                "UPDATE autonomous_items
                 SET status = ?, unread = 0, updated_at = ?, body = ?
                 WHERE id = ?",
            )
            .bind(next_status)
            .bind(&now_rfc3339)
            .bind(&body)
            .bind(item.id.to_string())
            .execute(&mut *tx)
            .await?;
            resolved.push(item);
        }
        tx.commit().await?;
        if !resolved.is_empty() {
            self.notify_autonomous_changed();
        }
        Ok(resolved)
    }

    pub async fn get_autonomous_item(&self, id: Uuid) -> Result<Option<AutonomousItem>> {
        let body: Option<String> =
            sqlx::query_scalar("SELECT body FROM autonomous_items WHERE id = ?")
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
        body.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
            .transpose()
    }

    pub async fn list_active_autonomous_items(&self) -> Result<Vec<AutonomousItem>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM autonomous_items
             WHERE status = 'active'
             ORDER BY updated_at DESC, created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
            .collect()
    }

    pub async fn list_unread_autonomous_items(&self) -> Result<Vec<AutonomousItem>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM autonomous_items
             WHERE status = 'active' AND unread = 1
             ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
            .collect()
    }

    pub async fn update_autonomous_item_status(
        &self,
        id: Uuid,
        status: AutonomousItemStatus,
        unread: Option<bool>,
    ) -> Result<AutonomousItem> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let raw: Option<String> =
            sqlx::query_scalar("SELECT body FROM autonomous_items WHERE id = ?")
                .bind(id.to_string())
                .fetch_optional(&mut *tx)
                .await?;
        let Some(raw) = raw else {
            return Err(StoreError::NotFound(format!("autonomous item {id}")));
        };
        let mut item: AutonomousItem = serde_json::from_str(&raw)?;
        item.status = status;
        if let Some(u) = unread {
            item.unread = u;
        }
        item.updated_at = Utc::now();
        let body = serde_json::to_string(&item)?;
        sqlx::query(
            "UPDATE autonomous_items
             SET status = ?, unread = ?, updated_at = ?, body = ?
             WHERE id = ?",
        )
        .bind(status_str(item.status))
        .bind(i32::from(item.unread))
        .bind(item.updated_at.to_rfc3339())
        .bind(&body)
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.notify_autonomous_changed();
        Ok(item)
    }

    pub async fn mark_autonomous_item_read(&self, id: Uuid) -> Result<AutonomousItem> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let raw: Option<String> =
            sqlx::query_scalar("SELECT body FROM autonomous_items WHERE id = ?")
                .bind(id.to_string())
                .fetch_optional(&mut *tx)
                .await?;
        let Some(raw) = raw else {
            return Err(StoreError::NotFound(format!("autonomous item {id}")));
        };
        let mut item: AutonomousItem = serde_json::from_str(&raw)?;
        item.unread = false;
        item.updated_at = Utc::now();
        let body = serde_json::to_string(&item)?;
        sqlx::query("UPDATE autonomous_items SET unread = 0, updated_at = ?, body = ? WHERE id = ?")
            .bind(item.updated_at.to_rfc3339())
            .bind(&body)
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.notify_autonomous_changed();
        Ok(item)
    }

    pub(crate) async fn resolve_active_autonomous_items_for_task_in_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        task_id: &str,
        status: AutonomousItemStatus,
    ) -> Result<Vec<AutonomousItem>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM autonomous_items
             WHERE task_id = ? AND status = 'active'
             ORDER BY updated_at DESC, created_at DESC",
        )
        .bind(task_id)
        .fetch_all(&mut **tx)
        .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let now = Utc::now();
        let now_rfc3339 = now.to_rfc3339();
        let next_status = status_str(status);
        let mut resolved = Vec::with_capacity(rows.len());
        for raw in rows {
            let mut item: AutonomousItem = serde_json::from_str(&raw)?;
            item.status = status;
            item.unread = false;
            item.updated_at = now;
            let body = serde_json::to_string(&item)?;
            sqlx::query(
                "UPDATE autonomous_items
                 SET status = ?, unread = 0, updated_at = ?, body = ?
                 WHERE id = ?",
            )
            .bind(next_status)
            .bind(&now_rfc3339)
            .bind(&body)
            .bind(item.id.to_string())
            .execute(&mut **tx)
            .await?;
            resolved.push(item);
        }
        Ok(resolved)
    }

    pub async fn resolve_active_autonomous_items_for_task(
        &self,
        task_id: TaskId,
        status: AutonomousItemStatus,
    ) -> Result<Vec<AutonomousItem>> {
        let tid = task_id.to_string();
        let has_active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM autonomous_items WHERE task_id = ? AND status = 'active')",
        )
        .bind(&tid)
        .fetch_one(&self.pool)
        .await?;
        if !has_active {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let resolved =
            Self::resolve_active_autonomous_items_for_task_in_tx(&mut tx, &tid, status).await?;
        tx.commit().await?;
        if !resolved.is_empty() {
            self.notify_autonomous_changed();
        }
        Ok(resolved)
    }

    /// Reconcile stale `active` Launchpad items that were already replied to or whose
    /// backing task has since been progressed by a user message or deleted.
    pub async fn reconcile_resolved_autonomous_items(&self) -> Result<usize> {
        let active_items = self.list_active_autonomous_items().await?;
        if active_items.is_empty() {
            return Ok(0);
        }
        let mut reconciled = 0usize;
        for item in active_items {
            let has_reply_feedback: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT 1 FROM autonomous_feedback
                    WHERE item_id = ? AND kind = 'reply'
                )",
            )
            .bind(item.id.to_string())
            .fetch_one(&self.pool)
            .await?;

            let target_status = if has_reply_feedback {
                Some(AutonomousItemStatus::Accepted)
            } else if let Some(tid) = item.task_id {
                let tid_str = tid.to_string();
                let task_exists: bool =
                    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks WHERE id = ?)")
                        .bind(&tid_str)
                        .fetch_one(&self.pool)
                        .await?;
                if !task_exists {
                    Some(AutonomousItemStatus::Dismissed)
                } else {
                    let user_timestamps: Vec<Option<String>> = sqlx::query_scalar(
                        "SELECT json_extract(body, '$.timestamp')
                         FROM chat_messages
                         WHERE task_id = ? AND sender_type = 'user'",
                    )
                    .bind(&tid_str)
                    .fetch_all(&self.pool)
                    .await?;
                    let progressed_after_publish = user_timestamps
                        .into_iter()
                        .flatten()
                        .filter_map(|raw| chrono::DateTime::parse_from_rfc3339(&raw).ok())
                        .any(|ts| ts.with_timezone(&Utc) > item.created_at);
                    progressed_after_publish.then_some(AutonomousItemStatus::Accepted)
                }
            } else {
                None
            };

            if let Some(status) = target_status {
                self.update_autonomous_item_status(item.id, status, Some(false))
                    .await?;
                reconciled += 1;
            }
        }
        Ok(reconciled)
    }

    pub async fn record_autonomous_feedback(
        &self,
        item_id: Option<Uuid>,
        kind: AutonomousFeedbackKind,
        category: &str,
        workspace: Option<&str>,
    ) -> Result<()> {
        self.record_autonomous_feedback_at(
            item_id,
            kind,
            category,
            workspace,
            Utc::now().timestamp(),
        )
        .await
    }

    pub async fn record_autonomous_feedback_at(
        &self,
        item_id: Option<Uuid>,
        kind: AutonomousFeedbackKind,
        category: &str,
        workspace: Option<&str>,
        created_at: i64,
    ) -> Result<()> {
        let opportunity_key = match item_id {
            Some(id) => self.autonomous_item_opportunity_key(id).await?,
            None => None,
        };
        sqlx::query(
            "INSERT INTO autonomous_feedback(item_id, kind, category, workspace, opportunity_key, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(item_id.map(|u| u.to_string()))
        .bind(feedback_str(kind))
        .bind(category)
        .bind(workspace)
        .bind(opportunity_key.as_deref())
        .bind(created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_recent_autonomous_feedback(
        &self,
        since_epoch: i64,
        limit: usize,
    ) -> Result<Vec<AutonomousFeedbackRecord>> {
        let rows = sqlx::query(
            "SELECT id, item_id, kind, category, workspace, opportunity_key, created_at
             FROM autonomous_feedback
             WHERE created_at >= ?
             ORDER BY created_at DESC, id DESC
             LIMIT ?",
        )
        .bind(since_epoch)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let item_id = row
                .try_get::<Option<String>, _>("item_id")?
                .map(|s| Uuid::parse_str(&s))
                .transpose()
                .map_err(|e| StoreError::Invalid(format!("invalid feedback item_id: {e}")))?;
            let kind_raw: String = row.try_get("kind")?;
            let opportunity_key = row
                .try_get::<Option<String>, _>("opportunity_key")?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            out.push(AutonomousFeedbackRecord {
                id: row.try_get("id")?,
                item_id,
                kind: parse_feedback_kind(&kind_raw)?,
                category: row.try_get("category")?,
                workspace: row.try_get("workspace")?,
                opportunity_key,
                created_at: row.try_get("created_at")?,
            });
        }
        Ok(out)
    }

    /// Sum autonomous task tokens recorded today (UTC) via `task_request_costs`
    /// joined with `tasks WHERE autonomous = 1`.
    pub async fn today_autonomous_tokens(&self) -> Result<u64> {
        let today_start = Utc::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .expect("valid midnight")
            .and_utc()
            .to_rfc3339();
        let total: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(c.tokens), 0)
             FROM task_request_costs c
             JOIN tasks t ON t.id = c.task_id
             WHERE t.autonomous = 1 AND t.updated_at >= ?",
        )
        .bind(&today_start)
        .fetch_one(&self.pool)
        .await?;
        Ok(total.max(0) as u64)
    }

    /// Count autonomous tasks created in the last 24 hours.
    pub async fn count_recent_autonomous_runs_24h(&self) -> Result<u32> {
        let since = (Utc::now() - Duration::hours(24)).to_rfc3339();
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tasks WHERE autonomous = 1 AND created_at >= ?",
        )
        .bind(&since)
        .fetch_one(&self.pool)
        .await?;
        Ok(count.max(0) as u32)
    }

    /// In-flight jobs still reserve their opportunity even outside the history window.
    /// Completed runs drive decaying cadence and opportunity rotation.
    pub async fn list_recent_autonomous_runs(
        &self,
        since_rfc3339: &str,
        limit: usize,
    ) -> Result<Vec<AutonomousRunRecord>> {
        let rows = sqlx::query(
            "SELECT title, status, workspace, autonomous_category, autonomous_opportunity_key,
                    created_at, updated_at
             FROM tasks
             WHERE autonomous = 1
               AND COALESCE(autonomous_kind, 'cycle') = 'cycle'
               AND (status IN ('pending', 'running') OR created_at >= ? OR updated_at >= ?)
             ORDER BY (status IN ('pending', 'running')) DESC, updated_at DESC, created_at DESC
             LIMIT ?",
        )
        .bind(since_rfc3339)
        .bind(since_rfc3339)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let workspace: String = row.try_get("workspace")?;
            let category: Option<String> = row.try_get("autonomous_category")?;
            let opportunity_key = row
                .try_get::<Option<String>, _>("autonomous_opportunity_key")?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let created_raw: String = row.try_get("created_at")?;
            let updated_raw: String = row.try_get("updated_at")?;
            let created_at = DateTime::parse_from_rfc3339(&created_raw)
                .map(|dt| dt.with_timezone(&Utc).timestamp())
                .unwrap_or(0);
            let updated_at = DateTime::parse_from_rfc3339(&updated_raw)
                .map(|dt| dt.with_timezone(&Utc).timestamp())
                .unwrap_or(created_at);
            out.push(AutonomousRunRecord {
                title: row.try_get("title")?,
                status: crate::store::parse_task_status(row.try_get("status")?)?,
                workspace,
                category,
                opportunity_key,
                created_at,
                updated_at,
            });
        }
        Ok(out)
    }

    /// Query 24h/7d token usage and 24h rate-limit counts for a specific provider.
    pub async fn provider_usage_stats(&self, provider_id: &str) -> Result<ProviderUsageWindowStats> {
        let now = Utc::now();
        let since_24h = (now - Duration::hours(24)).to_rfc3339();
        let since_7d = (now - Duration::days(7)).to_rfc3339();

        let rows = sqlx::query(
            "SELECT e.timestamp, e.input_tokens, e.output_tokens, e.kind_type, e.kind_json
             FROM events e
             LEFT JOIN agent_nodes a ON a.id = e.agent_id
             LEFT JOIN tasks t ON t.id = e.task_id
             WHERE e.timestamp >= ?
               AND COALESCE(
                   json_extract(a.body, '$.model_binding.profile_id'),
                   json_extract(t.model_plan_json, '$.assistant.profile_id')
               ) = ?",
        )
        .bind(&since_7d)
        .bind(provider_id)
        .fetch_all(&self.pool)
        .await?;

        let mut stats = ProviderUsageWindowStats::default();
        for row in rows {
            let ts: String = row.try_get("timestamp")?;
            let input: i64 = row.try_get("input_tokens")?;
            let output: i64 = row.try_get("output_tokens")?;
            let tokens = input.max(0).saturating_add(output.max(0)) as u64;
            stats.tokens_7d = stats.tokens_7d.saturating_add(tokens);
            let in_24h = ts >= since_24h;
            if in_24h {
                stats.tokens_24h = stats.tokens_24h.saturating_add(tokens);
                let kind_type: String = row.try_get("kind_type")?;
                if kind_type == "role_activity" {
                    let kind_json: String = row.try_get("kind_json")?;
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&kind_json) {
                        if val.get("status").and_then(|s| s.as_str()) == Some("failed") {
                            let summary = val
                                .get("summary")
                                .and_then(|s| s.as_str())
                                .unwrap_or_default();
                            if looks_like_rate_limit(summary) {
                                stats.rate_limits_24h = stats.rate_limits_24h.saturating_add(1);
                                if let Ok(parsed) = DateTime::parse_from_rfc3339(&ts) {
                                    let utc = parsed.with_timezone(&Utc);
                                    stats.last_rate_limit_at = Some(
                                        stats
                                            .last_rate_limit_at
                                            .map_or(utc, |prev| prev.max(utc)),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(stats)
    }

    pub async fn save_host_telemetry_sample(&self, sample: &HostTelemetrySample) -> Result<()> {
        let sampled_at = sample.sampled_at.timestamp();
        let cutoff = sampled_at - TELEMETRY_RETENTION_DAYS * 86_400;
        let body = serde_json::to_string(sample)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT INTO host_telemetry_samples(sampled_at, weekday, hour, body)
             VALUES (?, ?, ?, ?)",
        )
        .bind(sampled_at)
        .bind(i64::from(sample.weekday))
        .bind(i64::from(sample.hour))
        .bind(&body)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM host_telemetry_samples WHERE sampled_at < ?")
            .bind(cutoff)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn latest_host_telemetry_sample(&self) -> Result<Option<HostTelemetrySample>> {
        let body: Option<String> = sqlx::query_scalar(
            "SELECT body FROM host_telemetry_samples ORDER BY sampled_at DESC, id DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        body.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
            .transpose()
    }

    /// Compute compact weekday×hour historical patterns over stored samples (up to 60 days).
    pub async fn host_telemetry_patterns(&self) -> Result<Vec<HostTelemetrySlotPattern>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM host_telemetry_samples ORDER BY weekday ASC, hour ASC, sampled_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;

        #[derive(Default)]
        struct Acc {
            count: u32,
            ac_yes: u32,
            ac_total: u32,
            batt_sum: f64,
            batt_count: u32,
            load_sum: f64,
            load_count: u32,
            mem_sum: f64,
            mem_count: u32,
            idle_sum: u128,
            idle_count: u32,
            tasks_sum: u64,
        }

        let mut buckets: BTreeMap<(u8, u8), Acc> = BTreeMap::new();
        for raw in rows {
            let Ok(sample) = serde_json::from_str::<HostTelemetrySample>(&raw) else {
                continue;
            };
            let entry = buckets.entry((sample.weekday, sample.hour)).or_default();
            entry.count += 1;
            if let Some(ac) = sample.on_ac_power {
                entry.ac_total += 1;
                if ac {
                    entry.ac_yes += 1;
                }
            }
            if let Some(batt) = sample.battery_pct {
                entry.batt_sum += f64::from(batt);
                entry.batt_count += 1;
            }
            if let Some(load) = sample.cpu_load_1m {
                entry.load_sum += f64::from(load);
                entry.load_count += 1;
            }
            if let Some(mem) = sample.memory_used_pct {
                entry.mem_sum += f64::from(mem);
                entry.mem_count += 1;
            }
            if let Some(idle) = sample.user_idle_secs {
                entry.idle_sum += u128::from(idle);
                entry.idle_count += 1;
            }
            entry.tasks_sum += u64::from(sample.active_tasks);
        }

        Ok(buckets
            .into_iter()
            .map(|((weekday, hour), acc)| HostTelemetrySlotPattern {
                weekday,
                hour,
                sample_count: acc.count,
                ac_power_ratio: (acc.ac_total > 0)
                    .then(|| acc.ac_yes as f32 / acc.ac_total as f32),
                avg_battery_pct: (acc.batt_count > 0)
                    .then(|| (acc.batt_sum / f64::from(acc.batt_count)) as f32),
                avg_cpu_load_1m: (acc.load_count > 0)
                    .then(|| (acc.load_sum / f64::from(acc.load_count)) as f32),
                avg_memory_used_pct: (acc.mem_count > 0)
                    .then(|| (acc.mem_sum / f64::from(acc.mem_count)) as f32),
                avg_user_idle_secs: (acc.idle_count > 0)
                    .then(|| (acc.idle_sum / u128::from(acc.idle_count)) as u64),
                avg_active_tasks: acc.tasks_sum as f32 / acc.count.max(1) as f32,
            })
            .collect())
    }

    pub async fn count_active_tasks(&self) -> Result<u32> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tasks WHERE status IN ('pending', 'running')",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(count.max(0) as u32)
    }

    pub async fn count_active_autonomous_tasks(&self) -> Result<u32> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tasks
             WHERE autonomous = 1
               AND COALESCE(autonomous_promoted, 0) = 0
               AND status IN ('pending', 'running')",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(count.max(0) as u32)
    }

    /// Count active unpromoted autonomous patrol cycles (excluding dispatched child tasks),
    /// so a single patrol brain awaiting its dispatched task counts as 1 cycle.
    pub async fn count_active_autonomous_cycles(&self) -> Result<u32> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tasks
             WHERE autonomous = 1
               AND COALESCE(autonomous_promoted, 0) = 0
               AND COALESCE(autonomous_kind, 'cycle') = 'cycle'
               AND COALESCE(autonomous_category, '') != 'dispatched'
               AND status IN ('pending', 'running')",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(count.max(0) as u32)
    }

    /// Summarize currently active tasks across workspaces so concurrent patrol brains
    /// avoid duplicating work already in flight.
    pub async fn list_running_task_briefs(&self, limit: usize) -> Result<Vec<RunningTaskBrief>> {
        let rows = sqlx::query(
            "SELECT t.id, t.workspace, COALESCE(t.title, g.text, '') AS label,
                    COALESCE(t.autonomous, 0) AS autonomous
             FROM tasks t
             LEFT JOIN goals g ON g.id = t.goal_id
             WHERE t.status IN ('pending', 'running')
             ORDER BY t.updated_at DESC
             LIMIT ?",
        )
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id_raw: String = row.try_get("id")?;
            let Ok(uuid) = Uuid::parse_str(&id_raw) else {
                continue;
            };
            let workspace: String = row.try_get("workspace")?;
            if self.is_autonomous_hub_workspace(&workspace) {
                continue;
            }
            out.push(RunningTaskBrief {
                task_id: TaskId(uuid),
                workspace,
                label: row.try_get("label")?,
                autonomous: row.try_get::<i64, _>("autonomous")? != 0,
            });
        }
        Ok(out)
    }

    pub async fn active_task_workspaces(&self) -> Result<HashSet<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT workspace FROM tasks WHERE status IN ('pending', 'running')",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    pub async fn task_autonomous_display(
        &self,
        task_id: TaskId,
    ) -> Result<(bool, Option<String>, Option<String>)> {
        let row = sqlx::query(
            "SELECT COALESCE(autonomous, 0) AS autonomous, autonomous_kind, display_goal
             FROM tasks WHERE id = ?",
        )
        .bind(task_id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok((false, None, None));
        };
        Ok((
            row.try_get::<i64, _>("autonomous")? != 0,
            row.try_get("autonomous_kind")?,
            row.try_get("display_goal")?,
        ))
    }

    /// Find the most recent autonomous onboarding task, if any.
    pub async fn latest_onboarding_task_id(&self) -> Result<Option<TaskId>> {
        let item_task: Option<String> = sqlx::query_scalar(
            "SELECT task_id FROM autonomous_items
             WHERE kind = 'ask' AND status = 'active' AND task_id IS NOT NULL
             ORDER BY updated_at DESC, rowid DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        if let Some(raw) = item_task {
            if let Ok(uuid) = Uuid::parse_str(&raw) {
                return Ok(Some(TaskId(uuid)));
            }
        }
        let task_id: Option<String> = sqlx::query_scalar(
            "SELECT t.id FROM tasks t
             JOIN goals g ON g.id = t.goal_id
             WHERE t.autonomous_kind = 'onboarding'
                OR (t.autonomous = 1 AND g.text LIKE '%[AUTONOMOUS_ONBOARDING]%')
             ORDER BY t.updated_at DESC, t.rowid DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        task_id
            .map(|raw| {
                Uuid::parse_str(&raw)
                    .map(TaskId)
                    .map_err(|e| StoreError::Invalid(format!("invalid task_id: {e}")))
            })
            .transpose()
    }

    /// Neutral hub directory where the global autonomous patrol brain runs
    /// so it is never trapped inside a single pre-selected project directory.
    pub fn autonomous_hub_dir(&self) -> PathBuf {
        self.credentials_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join(AUTONOMOUS_HUB_DIR_NAME))
            .unwrap_or_else(|| std::env::temp_dir().join("polaris-autonomous-hub"))
    }

    pub async fn ensure_autonomous_hub_dir(&self) -> Result<PathBuf> {
        let dir = self.autonomous_hub_dir();
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| StoreError::Invalid(format!("无法创建全局巡检目录: {e}")))?;
        Ok(tokio::fs::canonicalize(&dir).await.unwrap_or(dir))
    }

    pub fn is_autonomous_hub_workspace(&self, workspace: &str) -> bool {
        let hub = self.autonomous_hub_dir();
        let hub_canon = std::fs::canonicalize(&hub).unwrap_or_else(|_| hub.clone());
        let ws_path = Path::new(workspace.trim());
        if ws_path == hub || ws_path == hub_canon {
            return true;
        }
        std::fs::canonicalize(ws_path).is_ok_and(|c| c == hub_canon)
    }

    fn normalize_workspace_key(workspace: &str) -> Result<String> {
        let trimmed = workspace.trim();
        if trimmed.is_empty() {
            return Err(StoreError::Invalid("workspace 路径不能为空".into()));
        }
        let path = Path::new(trimmed);
        if !path.is_absolute() {
            return Err(StoreError::Invalid("workspace 必须是绝对路径".into()));
        }
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Ok(resolved.to_string_lossy().into_owned())
    }

    pub async fn set_autonomous_workspace_policy(
        &self,
        workspace: &str,
        status: AutonomousWorkspaceStatus,
        note: &str,
        updated_by: &str,
    ) -> Result<AutonomousWorkspacePolicy> {
        let key = Self::normalize_workspace_key(workspace)?;
        let clean_note = note.trim();
        if clean_note.len() > 2048 {
            return Err(StoreError::Invalid("工作区巡检备注不能超过 2048 字节".into()));
        }
        let clean_actor = match updated_by.trim() {
            "" => "ai",
            other => other,
        };
        let now = Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO autonomous_workspaces(workspace, status, note, updated_by, updated_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(workspace) DO UPDATE SET
                 status = excluded.status,
                 note = excluded.note,
                 updated_by = excluded.updated_by,
                 updated_at = excluded.updated_at",
        )
        .bind(&key)
        .bind(status.as_str())
        .bind(clean_note)
        .bind(clean_actor)
        .bind(now)
        .execute(&self.pool)
        .await?;
        let saved = self
            .get_autonomous_workspace_policy(&key)
            .await?
            .ok_or_else(|| StoreError::Invalid("工作区巡检策略回读失败".into()))?;
        self.notify_autonomous_changed();
        Ok(saved)
    }

    pub async fn get_autonomous_workspace_policy(
        &self,
        workspace: &str,
    ) -> Result<Option<AutonomousWorkspacePolicy>> {
        let trimmed = workspace.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let normalized = Self::normalize_workspace_key(trimmed).unwrap_or_else(|_| trimmed.to_owned());
        let row = sqlx::query(
            "SELECT workspace, status, note, updated_by, updated_at
             FROM autonomous_workspaces
             WHERE workspace = ? OR workspace = ?
             ORDER BY updated_at DESC
             LIMIT 1",
        )
        .bind(&normalized)
        .bind(trimmed)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            let status_raw: String = r.try_get("status")?;
            Ok(AutonomousWorkspacePolicy {
                workspace: r.try_get("workspace")?,
                status: AutonomousWorkspaceStatus::parse(&status_raw)?,
                note: r.try_get("note")?,
                updated_by: r.try_get("updated_by")?,
                updated_at: r.try_get("updated_at")?,
            })
        })
        .transpose()
    }

    pub async fn list_autonomous_workspace_policies(&self) -> Result<Vec<AutonomousWorkspacePolicy>> {
        let rows = sqlx::query(
            "SELECT workspace, status, note, updated_by, updated_at
             FROM autonomous_workspaces
             ORDER BY workspace ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let status_raw: String = row.try_get("status")?;
            out.push(AutonomousWorkspacePolicy {
                workspace: row.try_get("workspace")?,
                status: AutonomousWorkspaceStatus::parse(&status_raw)?,
                note: row.try_get("note")?,
                updated_by: row.try_get("updated_by")?,
                updated_at: row.try_get("updated_at")?,
            });
        }
        Ok(out)
    }

    /// Discover ALL known workspaces across `tasks`, `project_todos`, and `memory_records`
    /// without excluding older or dormant projects.
    pub async fn list_known_workspaces(&self) -> Result<Vec<KnownWorkspace>> {
        let mut map: HashMap<String, KnownWorkspace> = HashMap::new();

        let task_rows = sqlx::query(
            "SELECT t.workspace, MAX(t.updated_at) AS last_at, COUNT(*) AS cnt,
                    SUM(CASE WHEN COALESCE(t.long_term, 0) != 0 AND a.archived_at IS NULL THEN 1 ELSE 0 END) AS long_term_cnt
             FROM tasks t
             LEFT JOIN task_archives a ON a.task_id = t.id
             WHERE t.workspace IS NOT NULL
               AND TRIM(t.workspace) != ''
               AND (COALESCE(a.temporary, 0) = 0 OR COALESCE(t.long_term, 0) != 0)
             GROUP BY t.workspace",
        )
        .fetch_all(&self.pool)
        .await?;
        for row in task_rows {
            let workspace: String = row.try_get("workspace")?;
            if self.is_autonomous_hub_workspace(&workspace) {
                continue;
            }
            let last_at: Option<String> = row.try_get("last_at")?;
            let cnt: i64 = row.try_get("cnt")?;
            let long_term_cnt: i64 = row.try_get("long_term_cnt")?;
            let last_activity_at = last_at.and_then(|s| {
                DateTime::parse_from_rfc3339(&s)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc))
            });
            map.insert(
                workspace.clone(),
                KnownWorkspace {
                    workspace,
                    last_activity_at,
                    total_tasks: cnt.max(0) as u32,
                    open_todos: 0,
                    uncertain_memories: 0,
                    long_term_tasks: long_term_cnt.max(0) as u32,
                },
            );
        }

        let todo_rows: Vec<(String, String)> =
            sqlx::query_as("SELECT workspace, body FROM project_todos")
                .fetch_all(&self.pool)
                .await?;
        for (workspace, body) in todo_rows {
            if self.is_autonomous_hub_workspace(&workspace) {
                continue;
            }
            let is_open = serde_json::from_str::<ProjectTodo>(&body)
                .map(|t| !t.closed)
                .unwrap_or(false);
            let entry = map.entry(workspace.clone()).or_insert_with(|| KnownWorkspace {
                workspace,
                last_activity_at: None,
                total_tasks: 0,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            });
            if is_open {
                entry.open_todos += 1;
            }
        }

        // Resolve each project path once, even with thousands of memories.
        let mem_rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT scope, SUM(status IN ('tentative', 'conflict')) FROM memory_records
             WHERE status IN ('active', 'tentative', 'conflict')
             GROUP BY scope",
        )
        .fetch_all(&self.pool)
        .await?;
        for (scope, uncertain) in mem_rows {
            // Project memory scopes are stored as absolute canonical paths (unlike "global"/"user").
            if !Path::new(&scope).is_absolute() || self.is_autonomous_hub_workspace(&scope) {
                continue;
            }
            let entry = map.entry(scope.clone()).or_insert_with(|| KnownWorkspace {
                workspace: scope,
                last_activity_at: None,
                total_tasks: 0,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            });
            entry.uncertain_memories = uncertain as u32;
        }

        let mut out: Vec<_> = map.into_values().collect();
        out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
        Ok(out)
    }

    /// List active (non-archived) long-term tasks across all workspaces or for one workspace.
    pub async fn list_active_long_term_tasks(
        &self,
        workspace_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<LongTermTaskRecord>> {
        let rows = sqlx::query(
            "SELECT t.id, t.workspace, t.status, t.title, g.text AS goal_text,
                    t.long_term_focus, t.long_term_updated_at, t.updated_at
             FROM tasks t
             LEFT JOIN goals g ON g.id = t.goal_id
             LEFT JOIN task_archives a ON a.task_id = t.id
             WHERE COALESCE(t.long_term, 0) != 0
               AND a.archived_at IS NULL
             ORDER BY COALESCE(t.long_term_updated_at, t.updated_at) DESC, t.updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;

        let filter_keys: Option<HashSet<String>> = workspace_filter.map(|raw| {
            let trimmed = raw.trim().to_owned();
            let mut keys = HashSet::new();
            if !trimmed.is_empty() {
                keys.insert(trimmed.clone());
                if let Ok(canon) = std::fs::canonicalize(&trimmed) {
                    keys.insert(canon.to_string_lossy().into_owned());
                }
            }
            keys
        });

        let mut out = Vec::new();
        for row in rows {
            if out.len() >= limit {
                break;
            }
            let workspace: String = row.try_get("workspace")?;
            if workspace.trim().is_empty() || self.is_autonomous_hub_workspace(&workspace) {
                continue;
            }
            if let Some(ref keys) = filter_keys {
                let direct_match = keys.contains(workspace.as_str());
                let canon_match = std::fs::canonicalize(&workspace)
                    .ok()
                    .is_some_and(|c| keys.contains(c.to_string_lossy().as_ref()));
                if !direct_match && !canon_match {
                    continue;
                }
            }
            let id_raw: String = row.try_get("id")?;
            let Ok(uuid) = Uuid::parse_str(&id_raw) else {
                continue;
            };
            let status_raw: String = row.try_get("status")?;
            let status = crate::store::parse_task_status(&status_raw)?;
            let title = row
                .try_get::<Option<String>, _>("title")?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    row.try_get::<Option<String>, _>("goal_text")
                        .ok()
                        .flatten()
                        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| format!("Task {id_raw}"));
            let focus = row
                .try_get::<Option<String>, _>("long_term_focus")?
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            let task_updated_raw: String = row.try_get("updated_at")?;
            let task_updated_at = DateTime::parse_from_rfc3339(&task_updated_raw)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            let updated_at = row
                .try_get::<Option<String>, _>("long_term_updated_at")?
                .and_then(|raw| DateTime::parse_from_rfc3339(&raw).ok())
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or(task_updated_at);
            out.push(LongTermTaskRecord {
                task_id: TaskId(uuid),
                workspace,
                title,
                status,
                focus,
                updated_at,
                task_updated_at,
            });
        }
        Ok(out)
    }

    pub async fn list_open_project_todos_all_workspaces(&self) -> Result<Vec<ProjectTodo>> {
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT body FROM project_todos ORDER BY rowid DESC")
                .fetch_all(&self.pool)
                .await?;
        let mut out = Vec::new();
        for raw in rows {
            if let Ok(todo) = serde_json::from_str::<ProjectTodo>(&raw) {
                if !todo.closed {
                    out.push(todo);
                }
            }
        }
        Ok(out)
    }

    pub async fn list_recent_failed_tasks(
        &self,
        since_rfc3339: &str,
        limit: usize,
    ) -> Result<Vec<(TaskId, String, String, DateTime<Utc>)>> {
        let rows = sqlx::query(
            "SELECT t.id, t.workspace, COALESCE(t.title, g.text, '') AS label, t.updated_at
             FROM tasks t
             LEFT JOIN goals g ON g.id = t.goal_id
             LEFT JOIN task_archives a ON a.task_id = t.id
             WHERE t.status IN ('failed', 'aborted')
               AND a.archived_at IS NULL
               AND t.long_term = 0
               AND COALESCE(t.autonomous, 0) = 0
               AND COALESCE(a.temporary, 0) = 0
               AND t.updated_at >= ?
             ORDER BY t.updated_at DESC
             LIMIT ?",
        )
        .bind(since_rfc3339)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id_raw: String = row.try_get("id")?;
            let workspace: String = row.try_get("workspace")?;
            let label: String = row.try_get("label")?;
            let updated_raw: String = row.try_get("updated_at")?;
            let updated_at = DateTime::parse_from_rfc3339(&updated_raw)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            if let Ok(uuid) = Uuid::parse_str(&id_raw) {
                out.push((TaskId(uuid), workspace, label, updated_at));
            }
        }
        Ok(out)
    }

    pub async fn list_uncertain_memories(
        &self,
        limit: usize,
    ) -> Result<Vec<UncertainMemoryCandidate>> {
        let rows = sqlx::query(
            "SELECT id, scope, status, body FROM memory_records
             WHERE status IN ('conflict', 'tentative')
               AND scope != 'global'
             ORDER BY rowid DESC
             LIMIT ?",
        )
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::new();
        for row in rows {
            let id: String = row.try_get("id")?;
            let scope: String = row.try_get("scope")?;
            if !Path::new(&scope).is_absolute() {
                continue;
            }
            let status: String = row.try_get("status")?;
            let body: String = row.try_get("body")?;
            let parsed = serde_json::from_str::<serde_json::Value>(&body).ok();
            let title = parsed
                .as_ref()
                .and_then(|v| v.get("title").and_then(|t| t.as_str()))
                .unwrap_or(&id)
                .to_owned();
            let observed_at = parsed
                .as_ref()
                .and_then(|v| v.get("updated_at").and_then(|t| t.as_str()))
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp())
                .unwrap_or_else(|| Utc::now().timestamp());
            out.push(UncertainMemoryCandidate {
                memory_id: id,
                workspace: scope,
                title,
                status,
                observed_at,
            });
        }
        Ok(out)
    }

    /// Return the most recently updated existing workspace directory from task history.
    pub async fn latest_existing_workspace(&self) -> Result<Option<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT workspace FROM tasks ORDER BY updated_at DESC LIMIT 20",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().find(|ws| Path::new(ws).is_dir()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::{Goal, GoalId, ProjectTodo, TaskState, TaskStatus};

    #[tokio::test]
    async fn schema_migrates_existing_db_without_tasks_autonomous_column() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("legacy.db");

        // Create a legacy database containing a `tasks` table without `autonomous`.
        {
            let opts = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&db_path)
                .create_if_missing(true);
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(opts)
                .await
                .unwrap();
            sqlx::query(
                "CREATE TABLE goals (id TEXT PRIMARY KEY, text TEXT NOT NULL, created_at TEXT NOT NULL)",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "CREATE TABLE tasks (
                    id TEXT PRIMARY KEY,
                    goal_id TEXT NOT NULL,
                    status TEXT NOT NULL,
                    workspace TEXT NOT NULL,
                    owner_task_id TEXT,
                    owner_agent_id TEXT,
                    title TEXT,
                    round_json TEXT,
                    initial_images_json TEXT,
                    model_plan_json TEXT,
                    memory_enabled INTEGER NOT NULL DEFAULT 1,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                )",
            )
            .execute(&pool)
            .await
            .unwrap();
            pool.close().await;
        }

        let store = Store::open(&db_path).await.unwrap();
        let cols: Vec<String> = sqlx::query("PRAGMA table_info(tasks)")
            .fetch_all(&store.pool)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get("name"))
            .collect();
        assert!(cols.iter().any(|c| c == "autonomous"));
    }

    #[tokio::test]
    async fn autonomous_items_feedback_tokens_and_telemetry_patterns_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_str().unwrap().to_owned();
        let store = Store::open(dir.path().join("test.db")).await.unwrap();

        let mut rx = store.subscribe_autonomous_changed();

        // Update settings transactionally.
        let updated = store
            .update_autonomous_settings(AutonomousSettingsPatch {
                enabled: Some(true),
                host_telemetry_enabled: Some(true),
                launchpad_style: Some(AutonomousLaunchpadStyle::Dock),
                daily_token_budget: Some(Some(50_000)),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(updated.enabled);
        assert!(updated.host_telemetry_enabled);
        assert_eq!(updated.launchpad_style, AutonomousLaunchpadStyle::Dock);
        assert_eq!(updated.daily_token_budget, Some(50_000));
        assert!(rx.has_changed().unwrap());
        rx.borrow_and_update();

        // Reject zero daily budget.
        assert!(store
            .update_autonomous_settings(AutonomousSettingsPatch {
                daily_token_budget: Some(Some(0)),
                ..Default::default()
            })
            .await
            .is_err());

        // Clear daily budget back to None.
        let cleared = store
            .update_autonomous_settings(AutonomousSettingsPatch {
                daily_token_budget: Some(None),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(cleared.daily_token_budget, None);

        // Task autonomous flag + today autonomous tokens.
        let t1 = store.queue_task("auto task".into(), &workspace, true).await.unwrap();
        let t2 = store.queue_task("normal task".into(), &workspace, true).await.unwrap();
        store.set_task_autonomous(t1, true).await.unwrap();
        assert!(store.is_task_autonomous(t1).await.unwrap());
        assert!(!store.is_task_autonomous(t2).await.unwrap());

        sqlx::query(
            "INSERT INTO task_request_costs(task_id, attempt, state, tokens) VALUES (?, 'a1', 'billed', 1200), (?, 'a1', 'billed', 9000)",
        )
        .bind(t1.to_string())
        .bind(t2.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
        assert_eq!(store.today_autonomous_tokens().await.unwrap(), 1200);

        let summaries = store.list_task_summaries().await.unwrap();
        let s1 = summaries.iter().find(|s| s.id == t1).unwrap();
        let s2 = summaries.iter().find(|s| s.id == t2).unwrap();
        assert!(s1.autonomous);
        assert!(!s2.autonomous);

        // Autonomous item CRUD.
        let now = Utc::now();
        let item = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Preview,
            status: AutonomousItemStatus::Active,
            workspace: Some(workspace.clone()),
            task_id: Some(t1),
            title: "Optimize build cache".into(),
            summary: "Draft ready".into(),
            cost_summary: Some("1.2k tokens".into()),
            preview_artifact_id: None,
            preview_html: Some("<p>Preview</p>".into()),
            quick_replies: vec!["Ship it".into(), "Skip".into()],
            commit_sha: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&item).await.unwrap();
        assert_eq!(store.list_active_autonomous_items().await.unwrap().len(), 1);
        assert_eq!(store.list_unread_autonomous_items().await.unwrap().len(), 1);

        let read_item = store.mark_autonomous_item_read(item.id).await.unwrap();
        assert!(!read_item.unread);
        assert_eq!(store.list_unread_autonomous_items().await.unwrap().len(), 0);

        let accepted = store
            .update_autonomous_item_status(item.id, AutonomousItemStatus::Accepted, Some(false))
            .await
            .unwrap();
        assert_eq!(accepted.status, AutonomousItemStatus::Accepted);
        assert!(store.list_active_autonomous_items().await.unwrap().is_empty());

        // Feedback.
        store
            .record_autonomous_feedback(
                Some(item.id),
                AutonomousFeedbackKind::Accept,
                "preview",
                Some(&workspace),
            )
            .await
            .unwrap();
        let feedback = store.list_recent_autonomous_feedback(0, 10).await.unwrap();
        assert_eq!(feedback.len(), 1);
        assert_eq!(feedback[0].kind, AutonomousFeedbackKind::Accept);

        // Host telemetry samples + 60-day pruning + weekday×hour patterns.
        let old_sample = HostTelemetrySample {
            sampled_at: now - Duration::days(65),
            weekday: 3,
            hour: 20,
            battery_pct: Some(25),
            on_ac_power: Some(false),
            cpu_load_1m: Some(1.0),
            memory_used_pct: Some(40),
            user_idle_secs: Some(120),
            active_tasks: 0,
        };
        let thu_sample = HostTelemetrySample {
            sampled_at: now - Duration::hours(2),
            weekday: 3,
            hour: 20,
            battery_pct: Some(45),
            on_ac_power: Some(false),
            cpu_load_1m: Some(2.0),
            memory_used_pct: Some(60),
            user_idle_secs: Some(600),
            active_tasks: 1,
        };
        let fri_sample = HostTelemetrySample {
            sampled_at: now,
            weekday: 4,
            hour: 9,
            battery_pct: Some(100),
            on_ac_power: Some(true),
            cpu_load_1m: Some(0.5),
            memory_used_pct: Some(50),
            user_idle_secs: Some(30),
            active_tasks: 0,
        };
        store.save_host_telemetry_sample(&old_sample).await.unwrap();
        store.save_host_telemetry_sample(&thu_sample).await.unwrap();
        store.save_host_telemetry_sample(&fri_sample).await.unwrap();

        let latest = store.latest_host_telemetry_sample().await.unwrap().unwrap();
        assert_eq!(latest.weekday, 4);
        let patterns = store.host_telemetry_patterns().await.unwrap();
        assert_eq!(patterns.len(), 2);
        // Old 65-day sample must have been pruned, leaving only 1 sample for Thu 20:00.
        let thu = patterns.iter().find(|p| p.weekday == 3 && p.hour == 20).unwrap();
        assert_eq!(thu.sample_count, 1);
        assert_eq!(thu.ac_power_ratio, Some(0.0));
        let fri = patterns.iter().find(|p| p.weekday == 4 && p.hour == 9).unwrap();
        assert_eq!(fri.ac_power_ratio, Some(1.0));
        assert!(format_host_telemetry_patterns(&patterns).contains("Thu 20:00"));

        // Dormant workspace discovery (task from 120 days ago + open todo).
        let old_dir = tempfile::tempdir().unwrap();
        let old_ws = old_dir.path().canonicalize().unwrap().to_string_lossy().into_owned();
        let old_goal = Goal {
            id: GoalId::new(),
            text: "Old project goal".into(),
        };
        store.put_goal(&old_goal).await.unwrap();
        let old_task = TaskState {
            id: TaskId::new(),
            goal_id: old_goal.id,
            status: TaskStatus::Succeeded,
        };
        store.put_task(&old_task, &old_ws).await.unwrap();
        sqlx::query("UPDATE tasks SET updated_at = ?, created_at = ? WHERE id = ?")
            .bind((now - Duration::days(120)).to_rfc3339())
            .bind((now - Duration::days(120)).to_rfc3339())
            .bind(old_task.id.to_string())
            .execute(&store.pool)
            .await
            .unwrap();
        store
            .create_project_todo(ProjectTodo {
                id: Uuid::new_v4(),
                workspace: old_ws.clone(),
                title: "Refresh dormant project deps".into(),
                description: "Update crate versions".into(),
                source: None,
                closed: false,
            })
            .await
            .unwrap();
        let known = store.list_known_workspaces().await.unwrap();
        let dormant = known.iter().find(|w| w.workspace == old_ws).unwrap();
        assert_eq!(dormant.open_todos, 1);
        assert_eq!(dormant.total_tasks, 1);
    }

    #[tokio::test]
    async fn autonomous_display_separation_and_legacy_fallback_hide_internal_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("polaris.db")).await.unwrap();
        let ws = dir.path().to_string_lossy().into_owned();

        // 1. Structured onboarding task without user initial message.
        let req_proactive = TaskId::new();
        let onboard_proactive = store
            .create_submitted_autonomous_task_with_options(
                req_proactive,
                "digest-onboard-proactive",
                "[AUTONOMOUS_ONBOARDING]\nInternal prompt".into(),
                &ws,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                AutonomousTaskOptions {
                    kind: Some(AUTONOMOUS_KIND_ONBOARDING),
                    category: None,
                    opportunity_key: None,
                    initial_title: Some(DEFAULT_ONBOARDING_TITLE),
                    display_goal: Some(""),
                },
            )
            .await
            .unwrap();

        // 2. Structured onboarding task with user initial message.
        let onboard_with_note = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-onboard-note",
                "[AUTONOMOUS_ONBOARDING]\nInternal prompt\n\nThe user started this alignment conversation with:\n> 帮我先出预览\n\nRespond directly and naturally".into(),
                &ws,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                AutonomousTaskOptions {
                    kind: Some(AUTONOMOUS_KIND_ONBOARDING),
                    category: None,
                    opportunity_key: None,
                    initial_title: Some(DEFAULT_ONBOARDING_TITLE),
                    display_goal: Some("帮我先出预览"),
                },
            )
            .await
            .unwrap();

        // 3. Legacy onboarding task (autonomous = 1, autonomous_kind = NULL, display_goal = NULL, title = NULL).
        let legacy_onboard = store
            .create_submitted_autonomous_task_with_digest(
                TaskId::new(),
                "digest-legacy-onboard",
                "[AUTONOMOUS_ONBOARDING]\nLegacy internal prompt".into(),
                &ws,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
            )
            .await
            .unwrap();

        // 4. Legacy cycle task without title uses neutral cycle title instead of scraping candidate summary.
        let legacy_cycle = store
            .create_submitted_autonomous_task_with_digest(
                TaskId::new(),
                "digest-legacy-cycle",
                "[AUTONOMOUS_CYCLE]\nPrimary selected opportunity:\n- Summary: Open todo: Fix quota refresh\n".into(),
                &ws,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
            )
            .await
            .unwrap();

        // Verify raw goals remain intact for LLM execution while summaries stay clean for UI.
        assert!(store
            .get_goal(store.get_task(onboard_proactive).await.unwrap().0.goal_id)
            .await
            .unwrap()
            .text
            .starts_with(AUTONOMOUS_ONBOARDING_MARKER));

        let summaries = store.list_task_summaries().await.unwrap();
        let row_proactive = summaries.iter().find(|t| t.id == onboard_proactive).unwrap();
        assert_eq!(row_proactive.title.as_deref(), Some(DEFAULT_ONBOARDING_TITLE));
        assert_eq!(row_proactive.goal_text, "");

        let row_note = summaries.iter().find(|t| t.id == onboard_with_note).unwrap();
        assert_eq!(row_note.title.as_deref(), Some(DEFAULT_ONBOARDING_TITLE));
        assert_eq!(row_note.goal_text, "帮我先出预览");

        let row_legacy_onboard = summaries.iter().find(|t| t.id == legacy_onboard).unwrap();
        assert_eq!(row_legacy_onboard.title.as_deref(), Some(DEFAULT_ONBOARDING_TITLE));
        assert_eq!(row_legacy_onboard.goal_text, "");

        let row_legacy_cycle = summaries.iter().find(|t| t.id == legacy_cycle).unwrap();
        assert_eq!(row_legacy_cycle.title.as_deref(), Some(DEFAULT_CYCLE_TITLE));
        assert_eq!(row_legacy_cycle.goal_text, "");

        // Replay must not overwrite an updated title.
        sqlx::query("UPDATE tasks SET title = ? WHERE id = ?")
            .bind("自定义引导标题")
            .bind(onboard_proactive.to_string())
            .execute(&store.pool)
            .await
            .unwrap();
        let replayed = store
            .create_submitted_autonomous_task_with_options(
                req_proactive,
                "digest-onboard-proactive",
                "[AUTONOMOUS_ONBOARDING]\nInternal prompt".into(),
                &ws,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                AutonomousTaskOptions {
                    kind: Some(AUTONOMOUS_KIND_ONBOARDING),
                    category: None,
                    opportunity_key: None,
                    initial_title: Some(DEFAULT_ONBOARDING_TITLE),
                    display_goal: Some(""),
                },
            )
            .await
            .unwrap();
        assert_eq!(replayed, onboard_proactive);
        assert_eq!(
            store.task_title(onboard_proactive).await.unwrap().as_deref(),
            Some("自定义引导标题")
        );

        // Structured autonomous_kind is discovered by latest_onboarding_task_id.
        assert!(store.latest_onboarding_task_id().await.unwrap().is_some());
    }

    #[tokio::test]
    async fn resolve_and_reconcile_autonomous_items_cover_reply_user_message_and_deleted_task() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let store = Store::open(&db).await.unwrap();
        let ws = dir.path().to_string_lossy().into_owned();

        async fn make_task(store: &Store, ws: &str, goal: &str) -> TaskId {
            let tid = store.queue_task(goal.to_owned(), ws, true).await.unwrap();
            store
                .put_agent(&polaris_core::AgentNode {
                    id: polaris_core::AgentId(Uuid::new_v4()),
                    task_id: tid,
                    parent_id: None,
                    role: polaris_core::AgentRole::Assistant,
                    model_binding: None,
                    title: String::new(),
                    instruction: String::new(),
                    verification: None,
                    status: polaris_core::AgentStatus::Succeeded,
                    wait_reason: None,
                    wait_target: None,
                    result: String::new(),
                })
                .await
                .unwrap();
            store.set_task_status(tid, TaskStatus::Succeeded).await.unwrap();
            tid
        }

        let make_item = |kind: AutonomousItemKind,
                         task_id: Option<TaskId>,
                         created_at: chrono::DateTime<Utc>,
                         title: &str| AutonomousItem {
            id: Uuid::new_v4(),
            kind,
            status: AutonomousItemStatus::Active,
            workspace: Some(ws.clone()),
            task_id,
            title: title.into(),
            summary: title.into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: Vec::new(),
            commit_sha: None,
            unread: true,
            created_at,
            updated_at: created_at,
        };

        // 1. resolve_active_autonomous_items_for_task resolves only the targeted task.
        let t_resolve = make_task(&store, &ws, "target").await;
        let t_other = make_task(&store, &ws, "other").await;
        let now = Utc::now();
        let target_item = make_item(AutonomousItemKind::Preview, Some(t_resolve), now, "target preview");
        let other_item = make_item(AutonomousItemKind::Topic, Some(t_other), now, "other topic");
        store.put_autonomous_item(&target_item).await.unwrap();
        store.put_autonomous_item(&other_item).await.unwrap();

        let resolved = store
            .resolve_active_autonomous_items_for_task(t_resolve, AutonomousItemStatus::Accepted)
            .await
            .unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].id, target_item.id);
        assert_eq!(resolved[0].status, AutonomousItemStatus::Accepted);
        assert!(!resolved[0].unread);
        assert_eq!(
            store.get_autonomous_item(other_item.id).await.unwrap().unwrap().status,
            AutonomousItemStatus::Active
        );

        // 2. delete_task dismisses active autonomous items belonging to the deleted task.
        store.delete_task(t_other).await.unwrap();
        let dismissed_other = store.get_autonomous_item(other_item.id).await.unwrap().unwrap();
        assert_eq!(dismissed_other.status, AutonomousItemStatus::Dismissed);
        assert!(!dismissed_other.unread);

        // 3. Startup reconciliation across Store::open handles legacy stale active items accurately.
        let t_replied_feedback = make_task(&store, &ws, "ask feedback").await;
        let t_user_progressed = make_task(&store, &ws, "preview progressed").await;
        let t_new_card_after_msg = make_task(&store, &ws, "new card after msg").await;
        let t_untouched = make_task(&store, &ws, "untouched topic").await;

        let past = Utc::now() - Duration::minutes(10);
        let future = Utc::now() + Duration::minutes(10);

        let item_feedback = make_item(AutonomousItemKind::Ask, Some(t_replied_feedback), now, "replied ask");
        store.put_autonomous_item(&item_feedback).await.unwrap();
        store
            .record_autonomous_feedback(
                Some(item_feedback.id),
                AutonomousFeedbackKind::Reply,
                "ask",
                Some(&ws),
            )
            .await
            .unwrap();

        let item_progressed = make_item(AutonomousItemKind::Preview, Some(t_user_progressed), past, "progressed preview");
        store.put_autonomous_item(&item_progressed).await.unwrap();
        store
            .submit_user_message(crate::chat::UserMessage {
                task: t_user_progressed,
                id: Uuid::new_v4(),
                content: "按方案B实现".into(),
                recipients: Vec::new(),
                broadcast: false,
                confirmation: None,
                private: false,
                quote: None,
                images: Vec::new(),
            })
            .await
            .unwrap();

        // Card published AFTER an earlier user message must stay active.
        store
            .submit_user_message(crate::chat::UserMessage {
                task: t_new_card_after_msg,
                id: Uuid::new_v4(),
                content: "earlier message".into(),
                recipients: Vec::new(),
                broadcast: false,
                confirmation: None,
                private: false,
                quote: None,
                images: Vec::new(),
            })
            .await
            .unwrap();
        let item_newer = make_item(AutonomousItemKind::Ask, Some(t_new_card_after_msg), future, "newer ask");
        store.put_autonomous_item(&item_newer).await.unwrap();

        let item_untouched = make_item(AutonomousItemKind::Topic, Some(t_untouched), past, "fresh topic");
        store.put_autonomous_item(&item_untouched).await.unwrap();

        let item_standalone = make_item(AutonomousItemKind::Topic, None, past, "standalone topic");
        store.put_autonomous_item(&item_standalone).await.unwrap();

        let item_orphan = make_item(AutonomousItemKind::Preview, Some(TaskId(Uuid::new_v4())), past, "orphan preview");
        store.put_autonomous_item(&item_orphan).await.unwrap();

        drop(store);

        // Reopening runs initialize_autonomous_schema -> reconcile_resolved_autonomous_items.
        let reopened = Store::open(&db).await.unwrap();
        let fb_after = reopened.get_autonomous_item(item_feedback.id).await.unwrap().unwrap();
        assert_eq!(fb_after.status, AutonomousItemStatus::Accepted);
        assert!(!fb_after.unread);

        let prog_after = reopened.get_autonomous_item(item_progressed.id).await.unwrap().unwrap();
        assert_eq!(prog_after.status, AutonomousItemStatus::Accepted);
        assert!(!prog_after.unread);

        let orphan_after = reopened.get_autonomous_item(item_orphan.id).await.unwrap().unwrap();
        assert_eq!(orphan_after.status, AutonomousItemStatus::Dismissed);
        assert!(!orphan_after.unread);

        assert_eq!(
            reopened.get_autonomous_item(item_newer.id).await.unwrap().unwrap().status,
            AutonomousItemStatus::Active
        );
        assert_eq!(
            reopened.get_autonomous_item(item_untouched.id).await.unwrap().unwrap().status,
            AutonomousItemStatus::Active
        );
        assert_eq!(
            reopened.get_autonomous_item(item_standalone.id).await.unwrap().unwrap().status,
            AutonomousItemStatus::Active
        );

        let active_ids: Vec<Uuid> = reopened
            .list_active_autonomous_items()
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(active_ids.len(), 3);
        assert!(active_ids.contains(&item_newer.id));
        assert!(active_ids.contains(&item_untouched.id));
        assert!(active_ids.contains(&item_standalone.id));
    }

    #[tokio::test]
    async fn background_autonomous_cycles_stay_isolated_until_promoted_and_never_self_breed() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let store = Store::open(&db).await.unwrap();
        let ws = dir.path().to_string_lossy().into_owned();

        // 1. Patrol cycle task starts as autonomous_background = true.
        let cycle_id = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-cycle-1",
                "[AUTONOMOUS_CYCLE]\nPrimary selected opportunity:\n- Summary: Open todo: Audit cache\n"
                    .into(),
                &ws,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                AutonomousTaskOptions {
                    kind: Some(AUTONOMOUS_KIND_CYCLE),
                    category: Some("open_todo"),
                    opportunity_key: Some("open_todo:audit-cache"),
                    initial_title: None,
                    display_goal: Some(""),
                },
            )
            .await
            .unwrap();
        store
            .put_agent(&polaris_core::AgentNode {
                id: polaris_core::AgentId(Uuid::new_v4()),
                task_id: cycle_id,
                parent_id: None,
                role: polaris_core::AgentRole::Assistant,
                model_binding: None,
                title: String::new(),
                instruction: String::new(),
                verification: None,
                status: polaris_core::AgentStatus::Succeeded,
                wait_reason: None,
                wait_target: None,
                result: String::new(),
            })
            .await
            .unwrap();

        // 2. Onboarding task is user-initiated, so autonomous_background = false.
        let onboard_id = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-onboard-1",
                "[AUTONOMOUS_ONBOARDING]\nInternal prompt".into(),
                &ws,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                AutonomousTaskOptions {
                    kind: Some(AUTONOMOUS_KIND_ONBOARDING),
                    category: None,
                    opportunity_key: None,
                    initial_title: Some(DEFAULT_ONBOARDING_TITLE),
                    display_goal: Some(""),
                },
            )
            .await
            .unwrap();

        // Finishing a background cycle must NOT create a sidebar unread outcome,
        // and a failed autonomous cycle must NOT feed back into list_recent_failed_tasks.
        store
            .finish_task_and_pending_chat(cycle_id, TaskStatus::Failed)
            .await
            .unwrap();

        let summaries = store.list_task_summaries().await.unwrap();
        let cycle_row = summaries.iter().find(|t| t.id == cycle_id).unwrap();
        assert!(cycle_row.autonomous);
        assert!(cycle_row.autonomous_background);
        assert!(cycle_row.unread.is_none());

        let onboard_row = summaries.iter().find(|t| t.id == onboard_id).unwrap();
        assert!(onboard_row.autonomous);
        assert!(!onboard_row.autonomous_background);

        let since = (Utc::now() - Duration::hours(1)).to_rfc3339();
        let failed = store.list_recent_failed_tasks(&since, 16).await.unwrap();
        assert!(
            failed.iter().all(|(id, _, _, _)| *id != cycle_id),
            "failed autonomous cycle must not self-breed into FailedTask candidates"
        );

        let runs = store.list_recent_autonomous_runs(&since, 16).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].workspace, ws);
        assert_eq!(runs[0].category.as_deref(), Some("open_todo"));
        assert_eq!(
            runs[0].opportunity_key.as_deref(),
            Some("open_todo:audit-cache")
        );

        // 3. Sending a user message automatically promotes the background cycle into main sidebar.
        store
            .submit_user_message(crate::chat::UserMessage {
                task: cycle_id,
                id: Uuid::new_v4(),
                content: "继续细化这个方案".into(),
                recipients: Vec::new(),
                broadcast: false,
                confirmation: None,
                private: false,
                quote: None,
                images: Vec::new(),
            })
            .await
            .unwrap();
        let promoted_summaries = store.list_task_summaries().await.unwrap();
        let promoted_row = promoted_summaries.iter().find(|t| t.id == cycle_id).unwrap();
        assert!(promoted_row.autonomous);
        assert!(!promoted_row.autonomous_background);
    }

    #[tokio::test]
    async fn opportunity_key_propagates_across_tasks_items_feedback_and_sibling_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("opp.db")).await.unwrap();
        let ws = dir.path().to_string_lossy().into_owned();
        let opp_key = "open_todo:wait-reason";

        let t1 = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-opp-1",
                "[AUTONOMOUS_CYCLE]\nInspect wait reason".into(),
                &ws,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                AutonomousTaskOptions {
                    kind: Some(AUTONOMOUS_KIND_CYCLE),
                    category: Some("open_todo"),
                    opportunity_key: Some(opp_key),
                    initial_title: None,
                    display_goal: Some(""),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store.task_autonomous_opportunity_key(t1).await.unwrap().as_deref(),
            Some(opp_key)
        );

        let now = Utc::now();
        let item1 = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Preview,
            status: AutonomousItemStatus::Active,
            workspace: Some(ws.clone()),
            task_id: Some(t1),
            title: "等待状态预览 1".into(),
            summary: "方案 A/B".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: vec![],
            commit_sha: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        // put_autonomous_item automatically inherits opportunity_key from task t1.
        store.put_autonomous_item(&item1).await.unwrap();
        assert_eq!(
            store.autonomous_item_opportunity_key(item1.id).await.unwrap().as_deref(),
            Some(opp_key)
        );

        let active_records = store.list_active_autonomous_item_records().await.unwrap();
        assert_eq!(active_records.len(), 1);
        assert_eq!(active_records[0].opportunity_key.as_deref(), Some(opp_key));

        // Cross-task lookup finds item1 when queried from another task, but excludes t1 itself.
        let other_task = TaskId::new();
        assert!(store
            .find_active_autonomous_item_by_opportunity(opp_key, Some(t1))
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            store
                .find_active_autonomous_item_by_opportunity(opp_key, Some(other_task))
                .await
                .unwrap()
                .map(|i| i.id),
            Some(item1.id)
        );

        // Feedback automatically records the item's opportunity_key.
        store
            .record_autonomous_feedback(
                Some(item1.id),
                AutonomousFeedbackKind::Dismiss,
                "preview",
                Some(&ws),
            )
            .await
            .unwrap();
        let feedback = store.list_recent_autonomous_feedback(0, 10).await.unwrap();
        assert_eq!(feedback.len(), 1);
        assert_eq!(feedback[0].opportunity_key.as_deref(), Some(opp_key));

        // Sibling active item for the same opportunity_key gets resolved together.
        let item2 = AutonomousItem {
            id: Uuid::new_v4(),
            task_id: None,
            title: "等待状态预览 2".into(),
            ..item1.clone()
        };
        store
            .put_autonomous_item_with_opportunity(&item2, Some(opp_key))
            .await
            .unwrap();
        let resolved = store
            .resolve_active_autonomous_items_for_opportunity(
                opp_key,
                Some(item1.id),
                AutonomousItemStatus::Dismissed,
            )
            .await
            .unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].id, item2.id);
        assert_eq!(
            store.get_autonomous_item(item2.id).await.unwrap().unwrap().status,
            AutonomousItemStatus::Dismissed
        );
    }

    #[tokio::test]
    async fn global_trigger_rotates_independently_from_what_the_patrol_publishes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("patrol.db")).await.unwrap();
        let hub = store.ensure_autonomous_hub_dir().await.unwrap();
        let trigger = "open_todo:reported-failure";
        let task = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "global-patrol",
                AUTONOMOUS_CYCLE_MARKER.into(),
                &hub.to_string_lossy(),
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                AutonomousTaskOptions {
                    initial_title: Some("Check stale guidance"),
                    ..AutonomousTaskOptions::global_patrol(Some(trigger))
                },
            )
            .await
            .unwrap();
        let after = (Utc::now() + Duration::hours(1)).to_rfc3339();
        let runs = store.list_recent_autonomous_runs(&after, 16).await.unwrap();
        assert_eq!(runs.len(), 1, "a running patrol reserves even an older trigger");
        assert_eq!(runs[0].status, TaskStatus::Running);
        assert_eq!(runs[0].title.as_deref(), Some("Check stale guidance"));
        assert_eq!(runs[0].opportunity_key.as_deref(), Some(trigger));
        assert_eq!(store.task_autonomous_opportunity_key(task).await.unwrap(), None);

        let now = Utc::now();
        let item = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Topic,
            status: AutonomousItemStatus::Active,
            workspace: Some(dir.path().to_string_lossy().into_owned()),
            task_id: Some(task),
            title: "Guidance".into(),
            summary: "Verify a procedure".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: vec![],
            commit_sha: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&item).await.unwrap();
        assert_eq!(store.autonomous_item_opportunity_key(item.id).await.unwrap(), None);
        assert!(store
            .find_active_autonomous_item_by_opportunity(trigger, None)
            .await
            .unwrap()
            .is_none());
        let actual = "uncertain_memory:guide";
        store.put_autonomous_item_with_opportunity(&item, Some(actual)).await.unwrap();
        let cards = store.list_active_autonomous_item_records().await.unwrap();
        assert_eq!(cards[0].opportunity_key.as_deref(), Some(actual));
        store
            .record_autonomous_feedback(
                Some(item.id),
                AutonomousFeedbackKind::Reply,
                "topic",
                item.workspace.as_deref(),
            )
            .await
            .unwrap();
        let feedback = store.list_recent_autonomous_feedback(0, 1).await.unwrap();
        assert_eq!(feedback[0].opportunity_key.as_deref(), Some(actual));
    }

    #[tokio::test]
    async fn workspace_policies_and_hub_filtering_work() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("ws-policy.db")).await.unwrap();
        let real_ws = dir.path().join("real-repo");
        let temp_ws = dir.path().join("temp-scratch");
        let fixture_ws = dir.path().join("fixture");
        std::fs::create_dir_all(&real_ws).unwrap();
        std::fs::create_dir_all(&temp_ws).unwrap();
        std::fs::create_dir_all(&fixture_ws).unwrap();
        let hub_dir = store.ensure_autonomous_hub_dir().await.unwrap();
        assert!(store.is_autonomous_hub_workspace(&hub_dir.to_string_lossy()));

        // Normal task -> discovered; hub task & temporary task -> excluded.
        store
            .create_submitted_task_with_digest(
                TaskId::new(),
                "d-real",
                "real task".into(),
                &real_ws.to_string_lossy(),
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
            )
            .await
            .unwrap();
        store
            .create_submitted_task_with_digest(
                TaskId::new(),
                "d-temp",
                "temp task".into(),
                &temp_ws.to_string_lossy(),
                false,
                true,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
            )
            .await
            .unwrap();
        store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "d-hub",
                "[AUTONOMOUS_CYCLE]\nGlobal patrol".into(),
                &hub_dir.to_string_lossy(),
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                AutonomousTaskOptions::global_patrol(None),
            )
            .await
            .unwrap();

        // Global entries never displace project memory from the bounded candidate query.
        for (id, scope, status) in [
            ("active", real_ws.as_path(), "active"),
            ("pending", real_ws.as_path(), "tentative"),
            ("conflict", real_ws.as_path(), "conflict"),
            ("global", Path::new("global"), "tentative"),
        ] {
            sqlx::query(
                "INSERT INTO memory_records(id, scope, status, version, body)
                 VALUES(?1, ?2, ?3, 1, json_object('title',?1))",
            )
            .bind(id)
            .bind(scope.to_string_lossy().as_ref())
            .bind(status)
            .execute(&store.pool)
            .await
            .unwrap();
        }
        let pending = store.list_uncertain_memories(1).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].title, "conflict");

        let known = store.list_known_workspaces().await.unwrap();
        assert_eq!(known.len(), 1);
        assert_eq!(known[0].workspace, real_ws.to_string_lossy());
        assert_eq!(known[0].uncertain_memories, 2);

        // AI can mark a fixture directory ignored and later reactivate or update notes.
        let saved = store
            .set_autonomous_workspace_policy(
                &fixture_ws.to_string_lossy(),
                AutonomousWorkspaceStatus::Ignored,
                "审计测试夹具，非真实项目",
                "ai",
            )
            .await
            .unwrap();
        assert_eq!(saved.status, AutonomousWorkspaceStatus::Ignored);
        assert_eq!(saved.note, "审计测试夹具，非真实项目");
        assert_eq!(saved.updated_by, "ai");

        let fetched = store
            .get_autonomous_workspace_policy(&fixture_ws.to_string_lossy())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fetched, saved);

        let updated = store
            .set_autonomous_workspace_policy(
                &fixture_ws.to_string_lossy(),
                AutonomousWorkspaceStatus::Active,
                "已恢复关注",
                "user",
            )
            .await
            .unwrap();
        assert_eq!(updated.status, AutonomousWorkspaceStatus::Active);
        assert_eq!(store.list_autonomous_workspace_policies().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn dispatched_owned_task_from_background_cycle_inherits_autonomous_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("dispatch-auto.db")).await.unwrap();
        let hub_dir = store.ensure_autonomous_hub_dir().await.unwrap();
        let target_ws = dir.path().join("target-project");
        std::fs::create_dir_all(&target_ws).unwrap();
        let target_ws_s = target_ws.to_string_lossy().into_owned();

        let hub_task = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-hub-dispatch",
                "[AUTONOMOUS_CYCLE]\nGlobal patrol brain".into(),
                &hub_dir.to_string_lossy(),
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                AutonomousTaskOptions::global_patrol(None),
            )
            .await
            .unwrap();
        let mut root_node = store.agents(hub_task).await.unwrap().remove(0);
        root_node.status = polaris_core::AgentStatus::Running;
        store.put_agent(&root_node).await.unwrap();
        let root_agent = root_node.id;
        let child_task = store
            .queue_owned_task(
                TaskId::new(),
                polaris_core::TaskOwner {
                    task_id: hub_task,
                    agent_id: root_agent,
                },
                "Fix deterministic bug in target-project".into(),
                &target_ws_s,
                true,
            )
            .await
            .unwrap();

        let summaries = store.list_task_summaries().await.unwrap();
        let child_row = summaries.iter().find(|t| t.id == child_task).unwrap();
        assert!(child_row.autonomous);
        assert!(child_row.autonomous_background);
        assert_eq!(store.count_active_autonomous_tasks().await.unwrap(), 2);
        // One patrol brain awaiting its dispatched child counts as 1 active patrol cycle.
        assert_eq!(store.count_active_autonomous_cycles().await.unwrap(), 1);

        // Promoting a task into the regular sidebar excludes it from background autonomous counts.
        store.promote_autonomous_task(hub_task).await.unwrap();
        assert_eq!(store.count_active_autonomous_tasks().await.unwrap(), 1);
        assert_eq!(store.count_active_autonomous_cycles().await.unwrap(), 0);

        let since = (Utc::now() - Duration::hours(1)).to_rfc3339();
        let runs = store.list_recent_autonomous_runs(&since, 16).await.unwrap();
        assert!(runs.iter().any(|r| {
            r.workspace == target_ws_s && r.category.as_deref() == Some("dispatched")
        }));
    }
}
