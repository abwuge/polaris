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

/// How autonomously Polaris should execute improvements vs ask the user before acting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutonomousCollaborationMode {
    /// Execute and verify safe, reversible improvements directly and notify via `done`;
    /// escalate with `ask`/`preview` only when a decision genuinely requires the user.
    #[default]
    Auto,
    /// Land clear fixes and focused optimizations directly; preview major or multi-option changes.
    Balanced,
    /// Prepare previews or ask before modifying project code/files.
    Preview,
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
    pub collaboration_mode: AutonomousCollaborationMode,
    #[serde(default)]
    pub launchpad_style: AutonomousLaunchpadStyle,
    /// Optional user-selected daily token soft ceiling. None means adaptive pacing only.
    #[serde(default)]
    pub daily_token_budget: Option<u64>,
    /// Optional HTTP(S) webhook URL for offline mobile/chat notifications (e.g. Bark, Feishu,
    /// Slack, Discord, DingTalk, WeCom, ntfy, or generic JSON webhook).
    #[serde(default)]
    pub notification_webhook_url: Option<String>,
    /// When true and `notification_webhook_url` is set, also forward terminal non-autonomous
    /// task completions (succeeded/failed/aborted/halted) to the configured webhook.
    #[serde(default)]
    pub task_completion_webhook: bool,
}

impl Default for AutonomousSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host_telemetry_enabled: false,
            onboarding_dismissed: false,
            collaboration_mode: AutonomousCollaborationMode::Auto,
            launchpad_style: AutonomousLaunchpadStyle::Orbit,
            daily_token_budget: None,
            notification_webhook_url: None,
            task_completion_webhook: false,
        }
    }
}

/// Validate an optional autonomous notification webhook URL.
/// Returns `Ok(None)` for empty/whitespace-only input, `Ok(Some(normalized))` for valid `http(s)`
/// URLs with a non-empty host (and valid IPv6 literal / port when present), or `Err(reason)` for
/// malformed or unsupported URLs.
pub fn validate_notification_webhook_url(raw: &str) -> Result<Option<String>, &'static str> {
    if raw.chars().any(char::is_control) {
        return Err("Notification webhook URL cannot contain control characters");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 2048 {
        return Err("Notification webhook URL must be at most 2048 characters");
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Notification webhook URL cannot contain whitespace");
    }
    let (scheme, rest) = if trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        ("https://", &trimmed[8..])
    } else if trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        ("http://", &trimmed[7..])
    } else {
        return Err("Notification webhook URL must start with http:// or https://");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let port_str = if host_port.starts_with('[') {
        let Some(end_bracket) = host_port.find(']') else {
            return Err("Notification webhook URL has an unclosed IPv6 host bracket");
        };
        let ipv6_host = &host_port[1..end_bracket];
        if ipv6_host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err("Notification webhook URL has an invalid IPv6 host");
        }
        let remainder = &host_port[end_bracket + 1..];
        if remainder.is_empty() {
            None
        } else if let Some(port) = remainder.strip_prefix(':') {
            Some(port)
        } else {
            return Err("Notification webhook URL has invalid characters after IPv6 host");
        }
    } else {
        if host_port.contains('[') || host_port.contains(']') {
            return Err("Notification webhook URL has invalid host brackets");
        }
        let (host, port) = match host_port.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        };
        if host.is_empty() || host.contains('\\') {
            return Err("Notification webhook URL must include a valid host");
        }
        port
    };
    if let Some(port_raw) = port_str {
        if port_raw.is_empty() || !port_raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Notification webhook URL has an invalid port");
        }
        let port: u16 = port_raw
            .parse()
            .map_err(|_| "Notification webhook URL has an invalid port")?;
        if port == 0 {
            return Err("Notification webhook URL port must be between 1 and 65535");
        }
    }
    Ok(Some(format!("{scheme}{rest}")))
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
    /// Closed via controlled resolution because the proposal already landed on mainline,
    /// was superseded by newer work, or was authorized to close as obsolete (never records
    /// negative user dismissal feedback).
    Superseded,
}

/// Auditable record attached when an active Launchpad item is closed as `Superseded`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AutonomousItemResolution {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub superseded_by_task_id: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub resolved_by_task_id: Option<TaskId>,
    pub resolved_at: DateTime<Utc>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub resolution: Option<AutonomousItemResolution>,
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
    pub last_rate_limit_at: Option<DateTime<Utc>>,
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
pub struct AutonomousDecisionSummary {
    pub evaluated_at: DateTime<Utc>,
    pub should_act: bool,
    pub forced: bool,
    pub reason: String,
    pub gain: f64,
    pub cost: f64,
    pub candidate_count: usize,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PendingSigningIntegration {
    pub task_id: TaskId,
    pub title: String,
    pub workspace: String,
    pub repo_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub target_branch: Option<String>,
    pub subject: String,
    pub detail: String,
    pub autonomous: bool,
    pub queued_at: DateTime<Utc>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_decision: Option<AutonomousDecisionSummary>,
    #[serde(default)]
    pub pending_signing: Vec<PendingSigningIntegration>,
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
        assert_eq!(settings.collaboration_mode, AutonomousCollaborationMode::Auto);
        assert_eq!(settings.launchpad_style, AutonomousLaunchpadStyle::Orbit);
        assert_eq!(settings.daily_token_budget, None);
        assert_eq!(settings.notification_webhook_url, None);
        assert!(!settings.task_completion_webhook);

        // Existing saved settings without collaboration_mode deserialize to Auto.
        let decoded: AutonomousSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(decoded.collaboration_mode, AutonomousCollaborationMode::Auto);
    }

    #[test]
    fn validates_notification_webhook_urls() {
        assert_eq!(validate_notification_webhook_url("   "), Ok(None));
        assert_eq!(
            validate_notification_webhook_url(" https://api.day.app/abc/ "),
            Ok(Some("https://api.day.app/abc/".to_string()))
        );
        assert_eq!(
            validate_notification_webhook_url("http://127.0.0.1:8080/hook"),
            Ok(Some("http://127.0.0.1:8080/hook".to_string()))
        );
        assert_eq!(
            validate_notification_webhook_url("HTTPS://api.day.app/abc/"),
            Ok(Some("https://api.day.app/abc/".to_string()))
        );
        assert_eq!(
            validate_notification_webhook_url("HTTP://[::1]:8080/hook"),
            Ok(Some("http://[::1]:8080/hook".to_string()))
        );
        assert_eq!(
            validate_notification_webhook_url("https://[2001:db8::1]/hook"),
            Ok(Some("https://[2001:db8::1]/hook".to_string()))
        );
        assert!(validate_notification_webhook_url("ftp://example.com/hook").is_err());
        assert!(validate_notification_webhook_url("https://").is_err());
        assert!(validate_notification_webhook_url("https://example.com/has space").is_err());
        assert!(validate_notification_webhook_url("https://example.com/hook\r\nX-Test: 1").is_err());
        assert!(validate_notification_webhook_url("https://example.com/hook\x00").is_err());
        assert!(validate_notification_webhook_url("https://example.com/hook\x1f").is_err());
        assert!(validate_notification_webhook_url("https://[::1/hook").is_err());
        assert!(validate_notification_webhook_url("https://[]/hook").is_err());
        assert!(validate_notification_webhook_url("https://[not-an-ip]/hook").is_err());
        assert!(validate_notification_webhook_url("https://[::1]extra/hook").is_err());
        assert!(validate_notification_webhook_url("https://example.com:abc/hook").is_err());
        assert!(validate_notification_webhook_url("https://example.com:0/hook").is_err());
        assert!(validate_notification_webhook_url("https://example.com:99999/hook").is_err());
        assert!(validate_notification_webhook_url("https://example.com:/hook").is_err());
        assert!(validate_notification_webhook_url("https://[::1]:0/hook").is_err());
        assert!(validate_notification_webhook_url("https://[::1]:99999/hook").is_err());
    }

    #[test]
    fn superseded_status_and_resolution_preserve_legacy_deserialization() {
        assert_eq!(
            serde_json::to_string(&AutonomousItemStatus::Superseded).unwrap(),
            "\"superseded\""
        );
        assert_eq!(
            serde_json::from_str::<AutonomousItemStatus>("\"superseded\"").unwrap(),
            AutonomousItemStatus::Superseded
        );

        let now = Utc::now();
        let id = Uuid::new_v4();
        let legacy_json = serde_json::json!({
            "id": id,
            "kind": "preview",
            "status": "active",
            "title": "Legacy card",
            "summary": "Serialized before resolution existed",
            "quick_replies": [],
            "unread": true,
            "created_at": now,
            "updated_at": now,
        });
        let legacy: AutonomousItem = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(legacy.resolution, None);
        assert!(
            serde_json::to_value(&legacy).unwrap().get("resolution").is_none(),
            "active items without resolution should omit the field"
        );

        let resolution = AutonomousItemResolution {
            reason: "Already landed on mainline".into(),
            evidence: Some("Verified in crates/polaris-runtime".into()),
            commit_sha: Some("abcdef1".into()),
            superseded_by_task_id: Some(TaskId::new()),
            resolved_by_task_id: Some(TaskId::new()),
            resolved_at: now,
        };
        let superseded = AutonomousItem {
            status: AutonomousItemStatus::Superseded,
            resolution: Some(resolution.clone()),
            unread: false,
            ..legacy
        };
        let roundtrip: AutonomousItem =
            serde_json::from_str(&serde_json::to_string(&superseded).unwrap()).unwrap();
        assert_eq!(roundtrip.status, AutonomousItemStatus::Superseded);
        assert_eq!(roundtrip.resolution, Some(resolution));
    }
}
