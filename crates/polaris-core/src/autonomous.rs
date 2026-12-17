//! Autonomous assistance settings, launchpad items, telemetry facts and feedback.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::TaskId;

/// Launchpad presentation style for autonomous assistance bubbles and floating windows.
/// All three styles are user-selectable; `Orbit` (organic floating bubbles) is the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutonomousLaunchpadStyle {
    /// Organic floating bubbles scattered around Launchpad whitespace (default).
    #[default]
    Orbit,
    /// Compact centered bubble dock beneath the composer.
    Dock,
    /// Minimal corner dot tray with collapsible floating drawer.
    Tray,
}

/// Autonomous assistance settings. Both autonomous execution and host telemetry
/// default to OFF for privacy and pay-as-you-go safety; the AI initiates a natural
/// onboarding conversation to learn each user's preferences and boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AutonomousSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub host_telemetry_enabled: bool,
    #[serde(default)]
    pub onboarding_dismissed: bool,
    #[serde(default)]
    pub launchpad_style: AutonomousLaunchpadStyle,
    /// Optional user-selected daily token soft ceiling. None means adaptive pacing only.
    #[serde(default)]
    pub daily_token_budget: Option<u64>,
}

impl Default for AutonomousSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host_telemetry_enabled: false,
            onboarding_dismissed: false,
            launchpad_style: AutonomousLaunchpadStyle::Orbit,
            daily_token_budget: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutonomousItemKind {
    /// Proactive question (onboarding alignment or ongoing boundary clarification).
    Ask,
    /// Interactive Artifact preview awaiting user decision.
    Preview,
    /// Proactive conversation starter (including dormant or older projects).
    Topic,
    /// Silently completed, verified autonomous work.
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutonomousItemStatus {
    Active,
    Accepted,
    Dismissed,
    Reverted,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AutonomousItem {
    pub id: Uuid,
    pub kind: AutonomousItemKind,
    pub status: AutonomousItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub task_id: Option<TaskId>,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cost_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub preview_artifact_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub preview_html: Option<String>,
    #[serde(default)]
    pub quick_replies: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub commit_sha: Option<String>,
    pub unread: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BillingKind {
    Subscription,
    PayAsYouGo,
    Local,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ProviderUsageFact {
    pub provider_id: String,
    pub provider_name: String,
    pub billing: BillingKind,
    pub recent_tokens_24h: u64,
    pub recent_tokens_7d: u64,
    pub recent_rate_limits_24h: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub remaining_fraction: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reset_time: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cost_description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct HostTelemetrySample {
    pub sampled_at: DateTime<Utc>,
    /// Local weekday: 0 = Monday .. 6 = Sunday.
    pub weekday: u8,
    /// Local hour: 0..=23.
    pub hour: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub battery_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub on_ac_power: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cpu_load_1m: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub memory_used_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub user_idle_secs: Option<u64>,
    pub active_tasks: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct AutonomousSnapshot {
    pub settings: AutonomousSettings,
    pub items: Vec<AutonomousItem>,
    pub needs_onboarding: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub onboarding_task_id: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub host: Option<HostTelemetrySample>,
    pub providers: Vec<ProviderUsageFact>,
    pub today_autonomous_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutonomousFeedbackKind {
    Accept,
    Dismiss,
    Revert,
    Reply,
    Open,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_autonomous_and_telemetry_off_with_orbit_style() {
        let settings = AutonomousSettings::default();
        assert!(!settings.enabled);
        assert!(!settings.host_telemetry_enabled);
        assert!(!settings.onboarding_dismissed);
        assert_eq!(settings.launchpad_style, AutonomousLaunchpadStyle::Orbit);
        assert_eq!(settings.daily_token_budget, None);
    }
}
