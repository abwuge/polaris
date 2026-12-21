//! Generalized adaptive opportunity pool and scheduler.
//!
//! Directly reuses `crate::adaptive::{Signal, independent_support, Opportunity}`.
//! Never hardcodes personal restrictions (no banning commits/pushes, no requiring
//! AC power, no pausing whenever an unrelated foreground task runs, no filtering
//! out dormant/months-old projects).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use polaris_core::{
    AutonomousCollaborationMode, AutonomousFeedbackKind, AutonomousItemKind, AutonomousSettings,
    BillingKind, HostTelemetrySample, ProviderUsageFact, TaskId, TaskStatus,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::adaptive::{independent_support, Opportunity, Signal};
use crate::autonomous::sensors::is_critical_battery;
use crate::autonomous::store::{
    ActiveAutonomousItemRecord, AutonomousFeedbackRecord, AutonomousRunRecord,
    AutonomousWorkspacePolicy, AutonomousWorkspaceStatus, GLOBAL_PATROL,
};
use crate::store::Result;
use crate::Store;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OpportunityKind {
    LongTermTask {
        task_id: TaskId,
        title: String,
        focus: String,
        status: TaskStatus,
    },
    OpenTodo {
        todo_id: Uuid,
        title: String,
        description: String,
    },
    FailedTask {
        task_id: TaskId,
        title: String,
    },
    UncertainMemory {
        memory_id: String,
        title: String,
        status: String,
    },
    DormantProjectScout {
        last_activity_days: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateOpportunity {
    pub kind: OpportunityKind,
    pub category: String,
    pub workspace: String,
    pub observed_at: i64,
    pub summary: String,
    pub is_dormant: bool,
}

impl CandidateOpportunity {
    /// Canonical deduplication key for this specific opportunity across patrol runs,
    /// active Launchpad items, and targeted feedback.
    pub fn opportunity_key(&self) -> String {
        match &self.kind {
            OpportunityKind::LongTermTask { task_id, .. } => format!("long_term_task:{task_id}"),
            OpportunityKind::OpenTodo { todo_id, .. } => format!("open_todo:{todo_id}"),
            OpportunityKind::FailedTask { task_id, .. } => format!("failed_task:{task_id}"),
            OpportunityKind::UncertainMemory { memory_id, .. } => {
                format!("uncertain_memory:{memory_id}")
            }
            OpportunityKind::DormantProjectScout { .. } => format!("scout:{}", self.workspace),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SchedulerInput {
    pub now: i64,
    pub settings: AutonomousSettings,
    pub host: Option<HostTelemetrySample>,
    pub providers: Vec<ProviderUsageFact>,
    pub today_autonomous_tokens: u64,
    pub active_workspaces: HashSet<String>,
    pub active_autonomous_tasks: u32,
    pub active_items: Vec<ActiveAutonomousItemRecord>,
    pub recent_feedback: Vec<AutonomousFeedbackRecord>,
    pub candidates: Vec<CandidateOpportunity>,
    pub recent_autonomous_runs: Vec<AutonomousRunRecord>,
    pub workspace_policies: Vec<AutonomousWorkspacePolicy>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutonomousDecision {
    pub should_act: bool,
    pub intensity: f64,
    pub gain: f64,
    pub cost: f64,
    pub reason: String,
    pub selected: Option<CandidateOpportunity>,
    pub ranked_candidates: Vec<(CandidateOpportunity, f64)>,
}

impl AutonomousDecision {
    fn skip(reason: impl Into<String>) -> Self {
        Self {
            should_act: false,
            intensity: 0.0,
            gain: 0.0,
            cost: 0.0,
            reason: reason.into(),
            selected: None,
            ranked_candidates: Vec::new(),
        }
    }
}

/// Returns true when `workspace` lies inside a Git repository checkout, meaning
/// concurrent tasks dispatched into it automatically receive an isolated Git worktree.
pub fn is_git_workspace(workspace: &str) -> bool {
    let mut dir = Some(Path::new(workspace));
    while let Some(current) = dir {
        if current.join(".git").exists() {
            return true;
        }
        dir = current.parent();
    }
    false
}

/// Allow up to 2 concurrent autonomous patrol cycles when an abundant subscription
/// or local provider is available; stay conservative (1) for pay-as-you-go only.
pub fn max_concurrent_autonomous(providers: &[ProviderUsageFact]) -> u32 {
    let has_abundant = providers.iter().any(|p| match p.billing {
        BillingKind::Local => true,
        BillingKind::Subscription => p.remaining_fraction.unwrap_or(1.0) >= 0.15,
        BillingKind::PayAsYouGo | BillingKind::Unknown => false,
    });
    if has_abundant { 2 } else { 1 }
}

fn normalize_workspace_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.trim_end_matches(['/', '\\']);
    if stripped.is_empty() && !trimmed.is_empty() {
        trimmed.chars().next().unwrap().to_string()
    } else {
        stripped.to_owned()
    }
}

fn workspace_match_keys(raw: &str) -> Vec<String> {
    let normalized = normalize_workspace_key(raw);
    let mut keys = vec![normalized.clone()];
    if let Ok(canon) = std::fs::canonicalize(&normalized) {
        let canon_key = normalize_workspace_key(&canon.to_string_lossy());
        if canon_key != normalized {
            keys.push(canon_key);
        }
    }
    keys
}

fn workspace_in_set(workspace: &str, normalized_set: &HashSet<String>) -> bool {
    workspace_match_keys(workspace)
        .iter()
        .any(|key| normalized_set.contains(key))
}

/// Evaluate all candidate opportunities using `crate::adaptive::{Signal, independent_support, Opportunity}`.
pub fn evaluate(input: &SchedulerInput) -> AutonomousDecision {
    if !input.settings.enabled {
        return AutonomousDecision::skip("autonomous_disabled");
    }
    if input.host.as_ref().is_some_and(is_critical_battery) {
        return AutonomousDecision::skip("critical_battery_guard");
    }
    if input
        .settings
        .daily_token_budget
        .is_some_and(|cap| input.today_autonomous_tokens >= cap)
    {
        return AutonomousDecision::skip("daily_token_budget_reached");
    }
    let max_concurrent = max_concurrent_autonomous(&input.providers);
    if input.active_autonomous_tasks >= max_concurrent {
        return AutonomousDecision::skip("autonomous_task_already_running");
    }
    if input.candidates.is_empty() {
        return AutonomousDecision::skip("no_candidates");
    }

    // Respect workspaces explicitly marked ignored by the AI patrol brain or user.
    let ignored_workspaces: HashSet<String> = input
        .workspace_policies
        .iter()
        .filter(|p| p.status == AutonomousWorkspaceStatus::Ignored)
        .flat_map(|p| workspace_match_keys(&p.workspace))
        .collect();
    let non_ignored_candidates: Vec<&CandidateOpportunity> = input
        .candidates
        .iter()
        .filter(|candidate| !workspace_in_set(&candidate.workspace, &ignored_workspaces))
        .collect();
    if non_ignored_candidates.is_empty() {
        return AutonomousDecision::skip("all_workspaces_ignored");
    }

    // Hard-avoid non-Git workspaces that currently have an active foreground task.
    // Normalize both sides (trailing slashes + canonicalize) so symlinked paths
    // such as macOS /var vs /private/var still protect busy non-Git directories.
    // Git repositories remain eligible because concurrent tasks automatically receive
    // isolated temporary worktrees without touching the foreground checkout.
    let active_workspaces: HashSet<String> = input
        .active_workspaces
        .iter()
        .flat_map(|ws| workspace_match_keys(ws))
        .collect();
    let idle_workspace_candidates: Vec<&CandidateOpportunity> = non_ignored_candidates
        .into_iter()
        .filter(|candidate| {
            !workspace_in_set(&candidate.workspace, &active_workspaces)
                || is_git_workspace(&candidate.workspace)
        })
        .collect();
    if idle_workspace_candidates.is_empty() {
        return AutonomousDecision::skip("active_workspace_busy");
    }

    // Hard-avoid opportunities that already have an active, unresolved Launchpad item
    // waiting on the user so background patrols never re-discover or spam duplicates.
    let surfaced_keys: HashSet<&str> = input
        .active_items
        .iter()
        .filter_map(|item| item.opportunity_key.as_deref())
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .collect();
    let unsurfaced: Vec<&CandidateOpportunity> = idle_workspace_candidates
        .into_iter()
        .filter(|candidate| !surfaced_keys.contains(candidate.opportunity_key().as_str()))
        .collect();
    if unsurfaced.is_empty() {
        return AutonomousDecision::skip("all_candidates_already_surfaced");
    }

    // An independent cycle may work on a sibling, never the same active
    // trigger or a preview already being implemented in the foreground.
    let in_progress: HashSet<&str> = input
        .recent_autonomous_runs
        .iter()
        .filter(|run| matches!(run.status, TaskStatus::Pending | TaskStatus::Running))
        .filter_map(|run| run.opportunity_key.as_deref())
        .collect();
    let eligible: Vec<_> = unsurfaced
        .into_iter()
        .filter(|candidate| !in_progress.contains(candidate.opportunity_key().as_str()))
        .collect();
    if eligible.is_empty() {
        return AutonomousDecision::skip("all_candidates_in_progress");
    }

    // Global patrols execute in the hub, not in the project whose signal woke
    // them. Recover that signal for rotation while keeping task history intact.
    let signals: HashMap<_, _> = input
        .candidates
        .iter()
        .map(|candidate| (candidate.opportunity_key(), candidate))
        .collect();
    let mut scored: Vec<(CandidateOpportunity, f64, f64, f64)> = eligible
        .into_iter()
        .map(|candidate| {
            let (gain, cost) = score_candidate(input, candidate, &signals, &active_workspaces);
            let intensity = Opportunity { gain, cost }.intensity();
            (candidate.clone(), intensity, gain, cost)
        })
        .collect();

    scored.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| a.0.workspace.cmp(&b.0.workspace))
            .then_with(|| a.0.category.cmp(&b.0.category))
            .then_with(|| a.0.summary.cmp(&b.0.summary))
    });

    let ranked_candidates: Vec<(CandidateOpportunity, f64)> = scored
        .iter()
        .map(|(candidate, intensity, _, _)| (candidate.clone(), *intensity))
        .collect();

    let (best, intensity, gain, cost) = scored.into_iter().next().expect("non-empty candidates");
    if intensity > 0.0 {
        AutonomousDecision {
            should_act: true,
            intensity,
            gain,
            cost,
            reason: format!(
                "selected {} in {} (intensity={:.3}, gain={:.2}, cost={:.2})",
                best.category, best.workspace, intensity, gain, cost
            ),
            selected: Some(best),
            ranked_candidates,
        }
    } else {
        AutonomousDecision {
            should_act: false,
            intensity: 0.0,
            gain,
            cost,
            reason: format!(
                "cost_exceeds_gain (top {} in {}: gain={:.2}, cost={:.2})",
                best.category, best.workspace, gain, cost
            ),
            selected: None,
            ranked_candidates,
        }
    }
}

fn score_candidate(
    input: &SchedulerInput,
    candidate: &CandidateOpportunity,
    signals: &HashMap<String, &CandidateOpportunity>,
    active_workspaces: &HashSet<String>,
) -> (f64, f64) {
    let mut gain_signals: Vec<(String, Signal)> = Vec::new();
    let mut pos_feedback_signals: Vec<(String, Signal)> = Vec::new();
    let mut cost_signals: Vec<(String, Signal)> = Vec::new();
    let candidate_key = candidate.opportunity_key();

    // 1. Primary objective evidence signal for this candidate.
    let (evidence_weight, evidence_half_life, evidence_time) = match &candidate.kind {
        OpportunityKind::LongTermTask { .. } => {
            // Long-term tasks span multiple sessions or have delayed effects;
            // keep them elevated above routine candidates so patrol proactively checks back.
            (1.95, Duration::from_secs(30 * 86_400), input.now)
        }
        OpportunityKind::OpenTodo { .. } => {
            // Explicit user todos (features, UX, experience requests) rank immediately
            // behind long-term tasks and decisively above failures, memories, and scouts.
            (1.65, Duration::from_secs(30 * 86_400), candidate.observed_at)
        }
        OpportunityKind::FailedTask { .. } => {
            (1.25, Duration::from_secs(3 * 86_400), candidate.observed_at)
        }
        OpportunityKind::UncertainMemory { status, .. } => {
            // Only conflicting memories warrant moderate priority; routine tentative memories
            // stay low so they never crowd out user todos or product/UX exploration.
            let weight = if status == "conflict" { 1.10 } else { 0.70 };
            (weight, Duration::from_secs(14 * 86_400), candidate.observed_at)
        }
        OpportunityKind::DormantProjectScout { last_activity_days } => {
            // Dormant / months-old projects stay eligible for periodic scout work;
            // longer dormancy gently raises fresh-eyes exploration value up to a cap.
            let dormancy_bonus = ((*last_activity_days as f64) / 90.0).clamp(0.0, 0.35);
            (0.95 + dormancy_bonus, Duration::from_secs(7 * 86_400), input.now)
        }
    };
    gain_signals.push((
        format!("evidence:{}:{}", candidate.workspace, candidate.category),
        Signal {
            weight: evidence_weight,
            observed_at: evidence_time,
            half_life: evidence_half_life,
        },
    ));

    // 2. Subscription / local quota surplus awareness (objective provider facts).
    if let Some(surplus_weight) = provider_surplus_weight(input.now, &input.providers) {
        gain_signals.push((
            "provider_surplus".into(),
            Signal {
                weight: surplus_weight,
                observed_at: input.now,
                half_life: Duration::from_secs(86_400),
            },
        ));
    }

    // 2b. Sustained host idle bonus (when telemetry is opted in) so prolonged idle
    // windows are steadily utilized instead of stalling after an initial burst.
    if let Some(idle_secs) = input.host.as_ref().and_then(|h| h.user_idle_secs) {
        if idle_secs >= 300 {
            let frac = ((idle_secs - 300) as f64 / 1800.0).clamp(0.0, 1.0);
            if frac > 0.0 {
                gain_signals.push((
                    "host_idle_surplus".into(),
                    Signal {
                        weight: 0.50 * frac,
                        observed_at: input.now,
                        half_life: Duration::from_secs(3600),
                    },
                ));
            }
        }
    }

    // 3. Feedback calibration:
    // - Positive feedback is deduplicated per item and smoothly saturated (capped at +0.75)
    //   so sustained engagement lifts willingness without ever defeating cadence/recency pacing.
    // - Negative feedback on a specific opportunity_key applies targeted decaying resistance
    //   to that exact opportunity while keeping unrelated sibling items eligible.
    for fb in &input.recent_feedback {
        let opp_match = fb
            .opportunity_key
            .as_deref()
            .is_some_and(|key| key == candidate_key);
        let ws_match = fb.workspace.as_deref() == Some(candidate.workspace.as_str());
        let cat_match = fb.category == candidate.category;
        let relevance = if opp_match {
            1.0
        } else if fb.opportunity_key.is_some() {
            if ws_match { 0.25 } else { 0.10 }
        } else {
            match (ws_match, cat_match) {
                (true, true) => 1.0,
                (true, false) | (false, true) => 0.55,
                (false, false) => 0.20,
            }
        };
        let group_id = fb
            .item_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| format!("fb:{}", fb.id));

        match fb.kind {
            AutonomousFeedbackKind::Accept => {
                pos_feedback_signals.push((
                    format!("pos:{group_id}"),
                    Signal {
                        weight: 0.65 * relevance,
                        observed_at: fb.created_at,
                        half_life: Duration::from_secs(14 * 86_400),
                    },
                ));
            }
            AutonomousFeedbackKind::Reply => {
                pos_feedback_signals.push((
                    format!("pos:{group_id}"),
                    Signal {
                        weight: 0.45 * relevance,
                        observed_at: fb.created_at,
                        half_life: Duration::from_secs(14 * 86_400),
                    },
                ));
            }
            AutonomousFeedbackKind::Open => {
                pos_feedback_signals.push((
                    format!("pos:{group_id}"),
                    Signal {
                        weight: 0.20 * relevance,
                        observed_at: fb.created_at,
                        half_life: Duration::from_secs(7 * 86_400),
                    },
                ));
            }
            AutonomousFeedbackKind::Dismiss => {
                let (weight, half_life, prefix) = if opp_match {
                    (2.60, Duration::from_secs(7 * 86_400), "neg:opp_dismiss")
                } else {
                    (
                        1.35 * relevance,
                        Duration::from_secs(3 * 86_400),
                        "neg:dismiss",
                    )
                };
                cost_signals.push((
                    format!("{prefix}:{group_id}"),
                    Signal {
                        weight,
                        observed_at: fb.created_at,
                        half_life,
                    },
                ));
            }
            AutonomousFeedbackKind::Revert => {
                let (weight, half_life, prefix) = if opp_match {
                    (3.40, Duration::from_secs(14 * 86_400), "neg:opp_revert")
                } else {
                    (
                        2.40 * relevance,
                        Duration::from_secs(7 * 86_400),
                        "neg:revert",
                    )
                };
                cost_signals.push((
                    format!("{prefix}:{group_id}"),
                    Signal {
                        weight,
                        observed_at: fb.created_at,
                        half_life,
                    },
                ));
            }
        }
    }

    let raw_positive_feedback = independent_support(input.now, pos_feedback_signals);
    let bounded_positive_feedback = 0.85 * (1.0 - (-raw_positive_feedback).exp());
    let gain = independent_support(input.now, gain_signals) + bounded_positive_feedback;

    // 4. Mechanical & objective cost components.
    let mut cost = 0.50_f64;

    // Slight tie-break nudge when a Git repo also has a foreground task active
    // (still fully eligible thanks to isolated worktrees).
    if workspace_in_set(&candidate.workspace, active_workspaces) {
        cost += 0.15;
    }

    // Pay-as-you-go caution (gentle cost nudge when no subscription/local provider is available; never a ban).
    let has_sub_or_local = input
        .providers
        .iter()
        .any(|p| matches!(p.billing, BillingKind::Subscription | BillingKind::Local));
    if !input.providers.is_empty() && !has_sub_or_local {
        cost += 0.45;
    }

    // Rate-limit backoff:
    // - Do not let an unused pay-as-you-go provider's rate limits penalize a subscription/local setup.
    // - Do not block the whole machine if another healthy subscription/local provider has surplus quota.
    // - Apply a short time-decaying backoff (20m half-life) using `last_rate_limit_at` instead of a
    //   flat 24-hour brick wall.
    let has_healthy_sub_or_local = input.providers.iter().any(|p| {
        matches!(p.billing, BillingKind::Subscription | BillingKind::Local)
            && p.recent_rate_limits_24h == 0
            && p.remaining_fraction.unwrap_or(1.0) >= 0.15
    });
    if !has_healthy_sub_or_local {
        for provider in &input.providers {
            if has_sub_or_local
                && !matches!(provider.billing, BillingKind::Subscription | BillingKind::Local)
            {
                continue;
            }
            if provider.recent_rate_limits_24h == 0 {
                continue;
            }
            if let Some(last_at) = provider.last_rate_limit_at {
                cost_signals.push((
                    format!("rate_limit:{}", provider.provider_id),
                    Signal {
                        weight: (f64::from(provider.recent_rate_limits_24h).min(4.0)) * 0.45,
                        observed_at: last_at.timestamp(),
                        half_life: Duration::from_secs(20 * 60),
                    },
                ));
            } else {
                cost += (f64::from(provider.recent_rate_limits_24h).min(3.0)) * 0.25;
            }
        }
    }

    // Smooth optional daily token budget pressure.
    if let Some(cap) = input.settings.daily_token_budget {
        if cap > 0 {
            let ratio = (input.today_autonomous_tokens as f64 / cap as f64).clamp(0.0, 1.0);
            cost += 1.20 * ratio * ratio;
        }
    }

    // Smooth time-decaying cadence pacing:
    // - Short-term anti-burst spacing strictly prevents back-to-back 5-minute spam
    //   even with saturated positive feedback, then decays swiftly (~10m half-life)
    //   so steady 15-20 minute progress utilizes abundant subscription quota naturally.
    // - Gentle rolling fatigue (4h half-life, capped softly at 0.30) avoids stalling
    //   prolonged idle sessions.
    // - Per-opportunity, per-(workspace, category), and per-workspace recency signals
    //   naturally rotate consecutive cycles across distinct todos/tasks/workspaces.
    if let Some(latest_run_at) = input
        .recent_autonomous_runs
        .iter()
        .map(|run| run.updated_at.max(run.created_at))
        .max()
    {
        cost_signals.push((
            "cadence:burst".into(),
            Signal {
                // After half of the ten-minute half-life the weight is
                // divided by sqrt(2). Even a full quota and an idle host
                // should not trigger another cycle on the very next tick.
                weight: 4.20_f64.max(gain * std::f64::consts::SQRT_2),
                observed_at: latest_run_at,
                half_life: Duration::from_secs(10 * 60),
            },
        ));
    }

    if !input.recent_autonomous_runs.is_empty() {
        let rolling_fatigue: f64 = input
            .recent_autonomous_runs
            .iter()
            .map(|run| {
                let at = run.updated_at.max(run.created_at);
                Signal {
                    weight: 0.03,
                    observed_at: at,
                    half_life: Duration::from_secs(4 * 3600),
                }
                .at(input.now)
            })
            .sum::<f64>()
            .min(0.30);
        cost += rolling_fatigue;

        let mut opp_repeat_count = 0u32;
        let mut opp_repeat_extra = 0.0_f64;

        for run in &input.recent_autonomous_runs {
            let at = run.updated_at.max(run.created_at);
            let trigger = run
                .opportunity_key
                .as_ref()
                .filter(|_| run.category.as_deref() == Some(GLOBAL_PATROL))
                .and_then(|key| signals.get(key));
            let (workspace, category) = match trigger {
                Some(signal) => (&signal.workspace, Some(&signal.category)),
                None => (&run.workspace, run.category.as_ref()),
            };
            if workspace == &candidate.workspace {
                cost_signals.push((
                    format!("recency:ws:{}", candidate.workspace),
                    Signal {
                        weight: 0.25,
                        observed_at: at,
                        half_life: Duration::from_secs(45 * 60),
                    },
                ));
                if category == Some(&candidate.category) {
                    let (ws_cat_weight, ws_cat_half_life) = match candidate.kind {
                        // A workspace can hold many distinct user todos; keep category-wide
                        // rotation gentle so sibling open todos are not crowded out by
                        // lower-priority signals in other repositories.
                        OpportunityKind::OpenTodo { .. } => (0.35, Duration::from_secs(60 * 60)),
                        _ => (0.65, Duration::from_secs(90 * 60)),
                    };
                    cost_signals.push((
                        format!("recency:ws_cat:{}:{}", candidate.workspace, candidate.category),
                        Signal {
                            weight: ws_cat_weight,
                            observed_at: at,
                            half_life: ws_cat_half_life,
                        },
                    ));
                }
            }
            if run.opportunity_key.as_deref() == Some(candidate_key.as_str()) {
                let is_global_patrol_trigger = run.category.as_deref() == Some(GLOBAL_PATROL);
                let (opp_weight, opp_half_life) = match candidate.kind {
                    OpportunityKind::LongTermTask { .. } => (0.90, Duration::from_secs(2 * 3600)),
                    OpportunityKind::OpenTodo { .. } if is_global_patrol_trigger => {
                        // A global patrol's trigger key is only a scheduling hint; the cycle may
                        // have worked on a different topic and left this todo open. Apply a
                        // moderate rotation nudge instead of suppressing it to score <= 0.
                        (0.55, Duration::from_secs(90 * 60))
                    }
                    OpportunityKind::OpenTodo { .. } => (1.05, Duration::from_secs(3 * 3600)),
                    OpportunityKind::DormantProjectScout { .. } => {
                        (0.95, Duration::from_secs(2 * 3600))
                    }
                    _ => (1.40, Duration::from_secs(4 * 3600)),
                };
                cost_signals.push((
                    format!("recency:opp:{candidate_key}"),
                    Signal {
                        weight: opp_weight,
                        observed_at: at,
                        half_life: opp_half_life,
                    },
                ));
                opp_repeat_count += 1;
                if opp_repeat_count > 1 {
                    let (extra_weight, extra_half_life) = match candidate.kind {
                        OpportunityKind::LongTermTask { .. } => {
                            (0.15, Duration::from_secs(6 * 3600))
                        }
                        OpportunityKind::OpenTodo { .. } if is_global_patrol_trigger => {
                            (0.12, Duration::from_secs(4 * 3600))
                        }
                        OpportunityKind::OpenTodo { .. } => {
                            (0.18, Duration::from_secs(8 * 3600))
                        }
                        _ => (0.25, Duration::from_secs(12 * 3600)),
                    };
                    opp_repeat_extra += Signal {
                        weight: extra_weight,
                        observed_at: at,
                        half_life: extra_half_life,
                    }
                    .at(input.now);
                }
            }
        }
        let repeat_cap = match candidate.kind {
            OpportunityKind::LongTermTask { .. } => 0.45,
            OpportunityKind::OpenTodo { .. } => 0.40,
            _ => 0.75,
        };
        cost += opp_repeat_extra.min(repeat_cap);
    }

    // Gentle anti-interruption backpressure when multiple unresolved decision cards
    // (`ask` / `preview` / `topic`) are already waiting on the user. Completed `done`
    // cards never count as pending decisions, and due `LongTermTask` follow-ups stay exempt.
    if !matches!(candidate.kind, OpportunityKind::LongTermTask { .. }) {
        let pending_decisions = input
            .active_items
            .iter()
            .filter(|item| {
                matches!(
                    item.kind,
                    AutonomousItemKind::Ask
                        | AutonomousItemKind::Preview
                        | AutonomousItemKind::Topic
                )
            })
            .count();
        if pending_decisions >= 2 {
            let extra = (pending_decisions - 1) as f64;
            let (per_card, cap) = match input.settings.collaboration_mode {
                AutonomousCollaborationMode::Auto => (0.15, 0.45),
                AutonomousCollaborationMode::Balanced => (0.30, 1.00),
                AutonomousCollaborationMode::Preview => (0.45, 1.60),
            };
            cost += (extra * per_card).min(cap);
        }
    }

    // Mild objective host resource pressure (only if telemetry is enabled & present; never requires AC power!).
    if let Some(host) = &input.host {
        if let Some(load) = host.cpu_load_1m {
            if load > 8.0 {
                cost += ((f64::from(load) - 8.0) / 8.0).min(0.60);
            }
        }
        if let Some(mem) = host.memory_used_pct {
            if mem > 90 {
                cost += 0.40;
            }
        }
    }

    let total_cost = cost + independent_support(input.now, cost_signals);
    (gain, total_cost)
}

fn provider_surplus_weight(now: i64, providers: &[ProviderUsageFact]) -> Option<f64> {
    let mut best: f64 = 0.0;
    for provider in providers {
        let w = match provider.billing {
            BillingKind::Subscription => match provider.remaining_fraction {
                Some(rem) if rem.is_finite() => {
                    let rem = rem.clamp(0.0, 1.0);
                    let base = rem * 1.15;
                    let reset_bonus = match provider.reset_time {
                        Some(reset) if rem > 0.15 && reset.timestamp() > now => {
                            let secs_left = (reset.timestamp() - now) as f64;
                            const URGENCY_WINDOW_SECS: f64 = 6.0 * 3600.0;
                            if secs_left <= URGENCY_WINDOW_SECS {
                                let urgency = (1.0 - secs_left / URGENCY_WINDOW_SECS).clamp(0.0, 1.0);
                                rem * urgency * 0.75
                            } else {
                                0.0
                            }
                        }
                        _ => 0.0,
                    };
                    base + reset_bonus
                }
                _ => {
                    if provider.recent_rate_limits_24h == 0 && provider.recent_tokens_24h < 50_000_000
                    {
                        0.70
                    } else {
                        0.35
                    }
                }
            },
            BillingKind::Local => 0.85,
            BillingKind::PayAsYouGo | BillingKind::Unknown => 0.0,
        };
        best = best.max(w);
    }
    (best > 0.0).then_some(best)
}

impl Store {
    /// Discover candidate opportunities across ALL known workspaces (both recent and dormant/months-old).
    pub async fn discover_autonomous_candidates(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<CandidateOpportunity>> {
        let mut candidates = Vec::new();
        let now_ts = now.timestamp();

        // 0. Active long-term tasks across ALL workspaces (multi-stage work or delayed effects).
        // Rank the full pool before limiting the dossier. Otherwise recently
        // updated but busy or ignored tasks can starve older follow-ups.
        for lt in self.list_active_long_term_tasks(None, usize::MAX).await? {
            if matches!(lt.status, TaskStatus::Pending | TaskStatus::Running)
                || !Path::new(&lt.workspace).is_dir()
            {
                continue;
            }
            let focus_excerpt: String = lt.focus.chars().take(120).collect();
            let summary = if focus_excerpt.is_empty() {
                format!("Long-term task [{:?}]: {}", lt.status, lt.title)
            } else {
                format!(
                    "Long-term task [{:?}]: {} — {}",
                    lt.status, lt.title, focus_excerpt
                )
            };
            candidates.push(CandidateOpportunity {
                kind: OpportunityKind::LongTermTask {
                    task_id: lt.task_id,
                    title: lt.title,
                    focus: lt.focus,
                    status: lt.status,
                },
                category: "long_term_task".into(),
                workspace: lt.workspace,
                observed_at: lt.updated_at.max(lt.task_updated_at).timestamp(),
                summary,
                is_dormant: false,
            });
        }

        // 1. Open ProjectTodos across ALL workspaces (never restricted to recently active projects).
        for todo in self.list_open_project_todos_all_workspaces().await? {
            if !Path::new(&todo.workspace).is_dir()
                || self.is_autonomous_hub_workspace(&todo.workspace)
            {
                continue;
            }
            candidates.push(CandidateOpportunity {
                kind: OpportunityKind::OpenTodo {
                    todo_id: todo.id,
                    title: todo.title.clone(),
                    description: todo.description.clone(),
                },
                category: "open_todo".into(),
                workspace: todo.workspace,
                observed_at: now_ts,
                summary: format!("Open todo: {}", todo.title),
                is_dormant: false,
            });
        }

        // 2. Recent failed/aborted tasks (last 7 days).
        let since_7d = (now - chrono::Duration::days(7)).to_rfc3339();
        for (task_id, workspace, label, updated_at) in
            self.list_recent_failed_tasks(&since_7d, 16).await?
        {
            if !Path::new(&workspace).is_dir() {
                continue;
            }
            candidates.push(CandidateOpportunity {
                kind: OpportunityKind::FailedTask {
                    task_id,
                    title: label.clone(),
                },
                category: "failed_task".into(),
                workspace,
                observed_at: updated_at.timestamp(),
                summary: format!("Recent interrupted/failed task: {label}"),
                is_dormant: false,
            });
        }

        // 3. Conflicting or tentative memories across ALL known workspaces.
        for mem in self.list_uncertain_memories(24).await? {
            if !Path::new(&mem.workspace).is_dir()
                || self.is_autonomous_hub_workspace(&mem.workspace)
            {
                continue;
            }
            candidates.push(CandidateOpportunity {
                kind: OpportunityKind::UncertainMemory {
                    memory_id: mem.memory_id,
                    title: mem.title.clone(),
                    status: mem.status.clone(),
                },
                category: "uncertain_memory".into(),
                workspace: mem.workspace,
                observed_at: mem.observed_at,
                summary: format!("Uncertain ({}) memory: {}", mem.status, mem.title),
                is_dormant: false,
            });
        }

        // 4. Periodic open-ended Scout exploration across ALL known workspaces (including months-old dormant ones!).
        for ws in self.list_known_workspaces().await? {
            if !Path::new(&ws.workspace).is_dir() {
                continue;
            }
            let days_since = ws
                .last_activity_at
                .map(|at| (now - at).num_days().max(0) as u64)
                .unwrap_or(30);
            let is_dormant = days_since >= 14;
            candidates.push(CandidateOpportunity {
                kind: OpportunityKind::DormantProjectScout {
                    last_activity_days: days_since,
                },
                category: if is_dormant {
                    "dormant_scout".into()
                } else {
                    "project_scout".into()
                },
                workspace: ws.workspace.clone(),
                observed_at: now_ts,
                summary: if is_dormant {
                    format!(
                        "Product & UX value scout of dormant project (last active {} days ago; focus on features, interaction & experience over minor bug audits)",
                        days_since
                    )
                } else {
                    format!(
                        "Product & UX value scout of workspace (last active {} days ago; focus on features, interaction & experience over minor bug audits)",
                        days_since
                    )
                },
                is_dormant,
            });
        }

        Ok(candidates)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input(now: i64) -> SchedulerInput {
        SchedulerInput {
            now,
            settings: AutonomousSettings {
                enabled: true,
                host_telemetry_enabled: true,
                onboarding_dismissed: true,
                collaboration_mode: Default::default(),
                launchpad_style: Default::default(),
                daily_token_budget: None,
                notification_webhook_url: None,
                task_completion_webhook: false,
            },
            host: Some(HostTelemetrySample {
                sampled_at: Utc::now(),
                weekday: 3,
                hour: 21,
                battery_pct: Some(35),
                on_ac_power: Some(false), // Unplugged battery MUST NOT be banned!
                cpu_load_1m: Some(1.5),
                memory_used_pct: Some(55),
                user_idle_secs: Some(10),
                active_tasks: 1,
            }),
            providers: vec![ProviderUsageFact {
                provider_id: "sub-1".into(),
                provider_name: "Subscription".into(),
                billing: BillingKind::Subscription,
                recent_tokens_24h: 10_000,
                recent_tokens_7d: 50_000,
                recent_rate_limits_24h: 0,
                last_rate_limit_at: None,
                remaining_fraction: Some(0.85),
                reset_time: None,
                cost_description: Some("Included in subscription".into()),
            }],
            today_autonomous_tokens: 0,
            active_workspaces: HashSet::new(),
            active_autonomous_tasks: 0,
            active_items: Vec::new(),
            recent_feedback: Vec::new(),
            candidates: vec![CandidateOpportunity {
                kind: OpportunityKind::OpenTodo {
                    todo_id: Uuid::new_v4(),
                    title: "Fix flaky test".into(),
                    description: "Stabilize timing".into(),
                },
                category: "open_todo".into(),
                workspace: "/repo/a".into(),
                observed_at: now - 3600,
                summary: "Open todo: Fix flaky test".into(),
                is_dormant: false,
            }],
            recent_autonomous_runs: Vec::new(),
            workspace_policies: Vec::new(),
        }
    }

    #[test]
    fn disabled_or_critical_battery_or_budget_exhausted_blocks_mechanically() {
        let now = 1_700_000_000;

        let mut disabled = base_input(now);
        disabled.settings.enabled = false;
        assert!(!evaluate(&disabled).should_act);
        assert_eq!(evaluate(&disabled).reason, "autonomous_disabled");

        let mut crit = base_input(now);
        crit.host.as_mut().unwrap().battery_pct = Some(3);
        crit.host.as_mut().unwrap().on_ac_power = Some(false);
        assert!(!evaluate(&crit).should_act);
        assert_eq!(evaluate(&crit).reason, "critical_battery_guard");

        // 3% while plugged in is NOT critical.
        crit.host.as_mut().unwrap().on_ac_power = Some(true);
        assert!(evaluate(&crit).should_act);

        let mut budgeted = base_input(now);
        budgeted.settings.daily_token_budget = Some(10_000);
        budgeted.today_autonomous_tokens = 10_000;
        assert!(!evaluate(&budgeted).should_act);
        assert_eq!(evaluate(&budgeted).reason, "daily_token_budget_reached");
    }

    #[test]
    fn unplugged_battery_and_other_workspace_foreground_tasks_do_not_blindly_block() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        // Active foreground task on a DIFFERENT workspace (/repo/other) must not block /repo/a!
        input.active_workspaces.insert("/repo/other".into());
        let decision = evaluate(&input);
        assert!(decision.should_act);
        assert!(decision.intensity > 0.0);

        // Same-workspace active task DOES raise conflict cost high enough to avoid colliding.
        input.active_workspaces.insert("/repo/a".into());
        let collision = evaluate(&input);
        assert!(!collision.should_act);
    }

    #[test]
    fn dormant_months_old_projects_remain_eligible_and_scored() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        input.candidates = vec![CandidateOpportunity {
            kind: OpportunityKind::DormantProjectScout {
                last_activity_days: 150,
            },
            category: "dormant_scout".into(),
            workspace: "/repo/dormant".into(),
            observed_at: now - 150 * 86_400,
            summary: "Periodic scout of dormant project (last active 150 days ago)".into(),
            is_dormant: true,
        }];
        let decision = evaluate(&input);
        assert!(decision.should_act);
        assert_eq!(decision.selected.unwrap().workspace, "/repo/dormant");
    }

    #[test]
    fn negative_feedback_cools_down_over_time_and_never_permanently_bans() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        input.providers.clear(); // neutral surplus so revert clearly suppresses immediately
        input.recent_feedback.push(AutonomousFeedbackRecord {
            id: 1,
            item_id: Some(Uuid::new_v4()),
            kind: AutonomousFeedbackKind::Revert,
            category: "open_todo".into(),
            workspace: Some("/repo/a".into()),
            opportunity_key: None,
            created_at: now - 60,
        });
        let right_after = evaluate(&input);
        assert!(!right_after.should_act);

        // After 28 days (4 half-lives of 7 days), the penalty has decayed and the category is eligible again.
        input.now = now + 28 * 86_400;
        input.candidates[0].observed_at = input.now - 3600;
        let after_cooldown = evaluate(&input);
        assert!(after_cooldown.should_act);
        assert!(after_cooldown.intensity > 0.0);
    }

    #[test]
    fn subscription_surplus_increases_intensity_compared_to_pay_as_you_go() {
        let now = 1_700_000_000;
        let sub_input = base_input(now);
        let sub_decision = evaluate(&sub_input);

        let mut payg_input = base_input(now);
        payg_input.providers = vec![ProviderUsageFact {
            provider_id: "api-1".into(),
            provider_name: "API".into(),
            billing: BillingKind::PayAsYouGo,
            recent_tokens_24h: 10_000,
            recent_tokens_7d: 50_000,
            recent_rate_limits_24h: 0,
            last_rate_limit_at: None,
            remaining_fraction: None,
            reset_time: None,
            cost_description: Some("Pay per token".into()),
        }];
        let payg_decision = evaluate(&payg_input);

        assert!(sub_decision.intensity > payg_decision.intensity);
        // Pay-as-you-go is disciplined, not banned when evidence is strong.
        assert!(payg_decision.should_act);
    }

    #[test]
    fn active_workspace_is_hard_avoided_even_with_strong_positive_feedback() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        for i in 1..=5 {
            input.recent_feedback.push(AutonomousFeedbackRecord {
                id: i,
                item_id: Some(Uuid::new_v4()),
                kind: AutonomousFeedbackKind::Accept,
                category: "open_todo".into(),
                workspace: Some("/repo/a".into()),
                opportunity_key: None,
                created_at: now - 600 * i,
            });
        }
        input.active_workspaces.insert("/repo/a".into());
        let decision = evaluate(&input);
        assert!(!decision.should_act);
        assert_eq!(decision.reason, "active_workspace_busy");
    }

    #[test]
    fn decaying_cadence_prevents_immediate_burst_and_continues_over_long_idle() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        input.candidates.push(CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: Uuid::new_v4(),
                title: "Audit repo B".into(),
                description: "Check tests".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/b".into(),
            observed_at: now - 3600,
            summary: "Open todo: Audit repo B".into(),
            is_dormant: false,
        });

        // 5 minutes after a patrol run on /repo/a, anti-burst spacing prevents back-to-back spam.
        input.recent_autonomous_runs.push(AutonomousRunRecord {
            title: None,
            status: TaskStatus::Succeeded,
            workspace: "/repo/a".into(),
            category: Some("open_todo".into()),
            opportunity_key: None,
            created_at: now - 600,
            updated_at: now - 300,
        });
        let right_after = evaluate(&input);
        assert!(!right_after.should_act);

        // 45 minutes later, anti-burst has decayed and the scheduler rotates to /repo/b.
        input.now = now + 45 * 60;
        let after_spacing = evaluate(&input);
        assert!(after_spacing.should_act);
        assert_eq!(after_spacing.selected.as_ref().unwrap().workspace, "/repo/b");

        // Even after 10 runs spread across the last 12 hours, a prolonged idle window
        // continues steadily instead of hitting a flat 24h brick wall.
        let long_idle_now = now + 12 * 3600;
        let mut steady = base_input(long_idle_now);
        steady.host.as_mut().unwrap().user_idle_secs = Some(3600);
        steady.recent_autonomous_runs = (1..=10)
            .map(|i| AutonomousRunRecord {
                title: None,
                status: TaskStatus::Succeeded,
                workspace: format!("/repo/ws-{i}"),
                category: Some("project_scout".into()),
                opportunity_key: None,
                created_at: long_idle_now - i * 4200 - 300,
                updated_at: long_idle_now - i * 4200,
            })
            .collect();
        let steady_decision = evaluate(&steady);
        assert!(steady_decision.should_act);
        assert!(steady_decision.intensity > 0.0);
    }

    #[test]
    fn heavy_positive_feedback_saturates_and_never_defeats_anti_burst_pacing() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        // Simulate 20 recent positive interactions (Accept + Reply + Open on the same workspace)
        // that previously inflated gain past 5.6 and caused back-to-back 5-minute bursts.
        for i in 1..=20 {
            let item_id = Uuid::new_v4();
            for kind in [
                AutonomousFeedbackKind::Accept,
                AutonomousFeedbackKind::Reply,
                AutonomousFeedbackKind::Open,
            ] {
                input.recent_feedback.push(AutonomousFeedbackRecord {
                    id: i * 10,
                    item_id: Some(item_id),
                    kind,
                    category: "preview".into(),
                    workspace: Some("/repo/a".into()),
                    opportunity_key: None,
                    created_at: now - 3600 * i,
                });
            }
        }
        input.recent_autonomous_runs.push(AutonomousRunRecord {
            title: None,
            status: TaskStatus::Succeeded,
            workspace: "/repo/b".into(),
            category: Some("open_todo".into()),
            opportunity_key: Some("open_todo:other".into()),
            created_at: now - 600,
            updated_at: now - 300,
        });

        let right_after = evaluate(&input);
        assert!(
            !right_after.should_act,
            "saturated positive feedback must not override 5-minute anti-burst spacing (gain={}, cost={})",
            right_after.gain,
            right_after.cost
        );
        assert!(right_after.gain <= 3.5, "gain should remain bounded, got {}", right_after.gain);
    }

    #[test]
    fn active_launchpad_item_hard_deduplicates_its_opportunity_and_rotates_to_sibling() {
        let now = 1_700_000_000;
        let todo_wait_id = Uuid::new_v4();
        let todo_qa_id = Uuid::new_v4();
        let todo_wait = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: todo_wait_id,
                title: "优化：现在等待时都叫等待子任务".into(),
                description: "区分等待原因".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now,
            summary: "Open todo: 优化：现在等待时都叫等待子任务".into(),
            is_dormant: false,
        };
        let todo_qa = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: todo_qa_id,
                title: "优化：质检输出精简".into(),
                description: "精简质检日志".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now,
            summary: "Open todo: 优化：质检输出精简".into(),
            is_dormant: false,
        };

        let mut input = base_input(now);
        input.candidates = vec![todo_wait.clone(), todo_qa.clone()];
        input.active_items = vec![ActiveAutonomousItemRecord {
            item_id: Uuid::new_v4(),
            kind: polaris_core::AutonomousItemKind::Preview,
            workspace: Some("/repo/polaris".into()),
            task_id: Some(TaskId::new()),
            opportunity_key: Some(todo_wait.opportunity_key()),
            title: "等待状态方案预览".into(),
            summary: "A/B/C 方案".into(),
            created_at: now - 300,
        }];

        let decision = evaluate(&input);
        assert!(decision.should_act);
        assert_eq!(
            decision.selected.as_ref().unwrap().opportunity_key(),
            todo_qa.opportunity_key(),
            "already-surfaced todo must be skipped in favor of sibling open todo"
        );

        // When ALL candidates already have active Launchpad items, skip cleanly.
        input.active_items.push(ActiveAutonomousItemRecord {
            item_id: Uuid::new_v4(),
            kind: polaris_core::AutonomousItemKind::Preview,
            workspace: Some("/repo/polaris".into()),
            task_id: Some(TaskId::new()),
            opportunity_key: Some(todo_qa.opportunity_key()),
            title: "质检精简预览".into(),
            summary: "方案预览".into(),
            created_at: now - 60,
        });
        let all_surfaced = evaluate(&input);
        assert!(!all_surfaced.should_act);
        assert_eq!(all_surfaced.reason, "all_candidates_already_surfaced");
    }

    #[test]
    fn per_opportunity_recency_rotates_across_same_workspace_open_todos_instead_of_repeating_first() {
        let now = 1_700_000_000;
        let todo_first = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: Uuid::new_v4(),
                title: "A: 等待状态优化".into(),
                description: "first alphabetically".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now,
            summary: "Open todo: A: 等待状态优化".into(),
            is_dormant: false,
        };
        let todo_second = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: Uuid::new_v4(),
                title: "B: 质检输出优化".into(),
                description: "second alphabetically".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now,
            summary: "Open todo: B: 质检输出优化".into(),
            is_dormant: false,
        };

        let mut input = base_input(now);
        input.candidates = vec![todo_first.clone(), todo_second.clone()];
        // 3 hours ago, todo_first was already inspected (no active card left).
        input.recent_autonomous_runs.push(AutonomousRunRecord {
            title: None,
            status: TaskStatus::Succeeded,
            workspace: "/repo/polaris".into(),
            category: Some("open_todo".into()),
            opportunity_key: Some(todo_first.opportunity_key()),
            created_at: now - 3 * 3600 - 120,
            updated_at: now - 3 * 3600,
        });

        let decision = evaluate(&input);
        assert!(decision.should_act);
        assert_eq!(
            decision.selected.as_ref().unwrap().opportunity_key(),
            todo_second.opportunity_key(),
            "scheduler must rotate to unvisited sibling todo instead of repeating todo_first"
        );
    }

    #[test]
    fn targeted_dismiss_cools_down_that_opportunity_without_silencing_siblings() {
        let now = 1_700_000_000;
        let dismissed_todo = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: Uuid::new_v4(),
                title: "A: Dismissed todo".into(),
                description: "user dismissed".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now,
            summary: "Open todo: A: Dismissed todo".into(),
            is_dormant: false,
        };
        let sibling_todo = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: Uuid::new_v4(),
                title: "B: Fresh sibling todo".into(),
                description: "untouched".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now,
            summary: "Open todo: B: Fresh sibling todo".into(),
            is_dormant: false,
        };

        let mut input = base_input(now);
        input.candidates = vec![dismissed_todo.clone(), sibling_todo.clone()];
        input.recent_feedback.push(AutonomousFeedbackRecord {
            id: 1,
            item_id: Some(Uuid::new_v4()),
            kind: AutonomousFeedbackKind::Dismiss,
            category: "preview".into(),
            workspace: Some("/repo/polaris".into()),
            opportunity_key: Some(dismissed_todo.opportunity_key()),
            created_at: now - 1800,
        });

        let decision = evaluate(&input);
        assert!(decision.should_act);
        assert_eq!(
            decision.selected.as_ref().unwrap().opportunity_key(),
            sibling_todo.opportunity_key()
        );

        // If only the dismissed todo exists, it stays cooled down right after dismissal.
        input.candidates = vec![dismissed_todo];
        assert!(!evaluate(&input).should_act);
    }

    #[test]
    fn ignored_workspace_policies_are_skipped_without_blocking_active_workspaces() {
        let now = 1_700_000_000;
        let fixture = CandidateOpportunity {
            kind: OpportunityKind::DormantProjectScout {
                last_activity_days: 5,
            },
            category: "project_scout".into(),
            workspace: "/repo/polaris/target/audit/after-fixture-2".into(),
            observed_at: now,
            summary: "Periodic scout".into(),
            is_dormant: false,
        };
        let real_repo = CandidateOpportunity {
            kind: OpportunityKind::DormantProjectScout {
                last_activity_days: 1,
            },
            category: "project_scout".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now,
            summary: "Periodic scout".into(),
            is_dormant: false,
        };

        let mut input = base_input(now);
        input.candidates = vec![fixture.clone()];
        input.workspace_policies.push(AutonomousWorkspacePolicy {
            workspace: fixture.workspace.clone(),
            status: AutonomousWorkspaceStatus::Ignored,
            note: "测试夹具目录".into(),
            updated_by: "ai".into(),
            updated_at: now,
        });
        let skipped = evaluate(&input);
        assert!(!skipped.should_act);
        assert_eq!(skipped.reason, "all_workspaces_ignored");

        input.candidates.push(real_repo.clone());
        let picked = evaluate(&input);
        assert!(picked.should_act);
        assert_eq!(picked.selected.as_ref().unwrap().workspace, real_repo.workspace);
        assert!(picked
            .ranked_candidates
            .iter()
            .all(|(c, _)| c.workspace != fixture.workspace));
    }

    #[test]
    fn busy_git_workspace_stays_eligible_for_worktree_isolation_while_non_git_stays_blocked() {
        let now = 1_700_000_000;
        let dir = tempfile::tempdir().unwrap();
        let git_ws = dir.path().join("git-repo");
        std::fs::create_dir_all(git_ws.join(".git")).unwrap();
        let git_ws_s = git_ws.to_string_lossy().into_owned();
        let non_git_ws = dir.path().join("plain-dir");
        std::fs::create_dir_all(&non_git_ws).unwrap();
        let non_git_ws_s = non_git_ws.to_string_lossy().into_owned();

        let mut git_input = base_input(now);
        git_input.candidates[0].workspace = git_ws_s.clone();
        git_input.active_workspaces.insert(git_ws_s.clone());
        let git_decision = evaluate(&git_input);
        assert!(git_decision.should_act, "Git repo should stay eligible via worktree isolation");
        assert_eq!(git_decision.selected.unwrap().workspace, git_ws_s);

        let mut plain_input = base_input(now);
        plain_input.candidates[0].workspace = non_git_ws_s.clone();
        plain_input.active_workspaces.insert(non_git_ws_s);
        let plain_decision = evaluate(&plain_input);
        assert!(!plain_decision.should_act);
        assert_eq!(plain_decision.reason, "active_workspace_busy");
    }

    #[test]
    fn abundant_subscription_allows_two_concurrent_cycles_while_payg_caps_at_one() {
        let now = 1_700_000_000;
        let mut sub_input = base_input(now);
        sub_input.active_autonomous_tasks = 1;
        assert!(evaluate(&sub_input).should_act);

        sub_input.active_autonomous_tasks = 2;
        assert!(!evaluate(&sub_input).should_act);
        assert_eq!(evaluate(&sub_input).reason, "autonomous_task_already_running");

        let mut payg_input = base_input(now);
        payg_input.providers = vec![ProviderUsageFact {
            provider_id: "payg".into(),
            provider_name: "API".into(),
            billing: BillingKind::PayAsYouGo,
            recent_tokens_24h: 0,
            recent_tokens_7d: 0,
            recent_rate_limits_24h: 0,
            last_rate_limit_at: None,
            remaining_fraction: None,
            reset_time: None,
            cost_description: None,
        }];
        payg_input.active_autonomous_tasks = 1;
        assert!(!evaluate(&payg_input).should_act);
        assert_eq!(evaluate(&payg_input).reason, "autonomous_task_already_running");
    }

    #[test]
    fn near_reset_subscription_surplus_boosts_gain_and_rate_limit_decays_swiftly() {
        let now = 1_700_000_000;
        let base = base_input(now);
        let base_decision = evaluate(&base);

        let mut urgent = base_input(now);
        urgent.providers[0].reset_time = DateTime::from_timestamp(now + 3600, 0);
        let urgent_decision = evaluate(&urgent);
        assert!(
            urgent_decision.gain > base_decision.gain + 0.3,
            "near-reset surplus should visibly raise gain ({} vs {})",
            urgent_decision.gain,
            base_decision.gain
        );

        // Rate limits on an unused pay-as-you-go provider must not penalize a healthy subscription.
        let mut mixed = base_input(now);
        mixed.providers.push(ProviderUsageFact {
            provider_id: "payg-limited".into(),
            provider_name: "API".into(),
            billing: BillingKind::PayAsYouGo,
            recent_tokens_24h: 0,
            recent_tokens_7d: 0,
            recent_rate_limits_24h: 5,
            last_rate_limit_at: DateTime::from_timestamp(now - 60, 0),
            remaining_fraction: None,
            reset_time: None,
            cost_description: None,
        });
        let mixed_decision = evaluate(&mixed);
        assert!((mixed_decision.cost - base_decision.cost).abs() < 1e-9);

        // Rate limits on the subscription itself back off right away, then decay within 90 minutes.
        let mut limited = base_input(now);
        limited.providers[0].recent_rate_limits_24h = 4;
        limited.providers[0].last_rate_limit_at = DateTime::from_timestamp(now - 60, 0);
        let immediately = evaluate(&limited);
        limited.now = now + 90 * 60;
        let recovered = evaluate(&limited);
        assert!(
            recovered.cost < immediately.cost - 1.0,
            "rate-limit backoff must decay over 90 minutes ({} -> {})",
            immediately.cost,
            recovered.cost
        );
        assert!(recovered.should_act);
    }

    #[test]
    fn subscription_cadence_resumes_within_twenty_minutes_without_allowing_five_minute_spam() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        input.candidates = vec![CandidateOpportunity {
            kind: OpportunityKind::DormantProjectScout {
                last_activity_days: 0,
            },
            category: "project_scout".into(),
            workspace: "/repo/b".into(),
            observed_at: now,
            summary: "Periodic open-ended scout".into(),
            is_dormant: false,
        }];
        input.recent_autonomous_runs.push(AutonomousRunRecord {
            title: None,
            status: TaskStatus::Succeeded,
            workspace: "/repo/a".into(),
            category: Some("global_patrol".into()),
            opportunity_key: None,
            created_at: now - 400,
            updated_at: now - 300,
        });
        assert!(!evaluate(&input).should_act, "5m after a run must stay quiet");

        input.now = now + 15 * 60; // 20m after updated_at
        let after_20m = evaluate(&input);
        assert!(
            after_20m.should_act,
            "project_scout with abundant subscription quota should resume by 20m (gain={}, cost={})",
            after_20m.gain,
            after_20m.cost
        );
    }

    #[test]
    fn long_term_tasks_outrank_routine_candidates_and_recheck_sooner() {
        let now = 1_700_000_000;
        let lt_id = TaskId::new();
        let todo_id = Uuid::new_v4();
        let lt = CandidateOpportunity {
            kind: OpportunityKind::LongTermTask {
                task_id: lt_id,
                title: "缓存淘汰策略灰度观察".into(),
                focus: "观察 24h 命中率与内存趋势".into(),
                status: TaskStatus::Succeeded,
            },
            category: "long_term_task".into(),
            workspace: "/repo/a".into(),
            observed_at: now - 10 * 86_400, // Even older long-term tasks stay prominently prioritized
            summary: "Long-term task [Succeeded]: 缓存淘汰策略灰度观察".into(),
            is_dormant: false,
        };
        let todo = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id,
                title: "顺手清理旧注释".into(),
                description: "minor cleanup".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/b".into(),
            observed_at: now,
            summary: "Open todo: 顺手清理旧注释".into(),
            is_dormant: false,
        };

        let mut input = base_input(now);
        input.candidates = vec![todo.clone(), lt.clone()];
        let decision = evaluate(&input);
        assert!(decision.should_act);
        assert_eq!(
            decision.selected.as_ref().unwrap().opportunity_key(),
            format!("long_term_task:{lt_id}")
        );

        // After 5 hours since checking both opportunities, the long-term task recovers eligibility
        // sooner than a routine open_todo with a 12-hour repeat half-life.
        let mut lt_recheck = base_input(now);
        lt_recheck.providers.clear();
        lt_recheck.candidates = vec![lt.clone()];
        lt_recheck.recent_autonomous_runs.push(AutonomousRunRecord {
            title: None,
            status: TaskStatus::Succeeded,
            workspace: "/repo/a".into(),
            category: Some("long_term_task".into()),
            opportunity_key: Some(lt.opportunity_key()),
            created_at: now - 5 * 3600,
            updated_at: now - 5 * 3600,
        });

        let mut todo_recheck = base_input(now);
        todo_recheck.providers.clear();
        todo_recheck.candidates = vec![todo.clone()];
        todo_recheck.recent_autonomous_runs.push(AutonomousRunRecord {
            title: None,
            status: TaskStatus::Succeeded,
            workspace: "/repo/b".into(),
            category: Some("open_todo".into()),
            opportunity_key: Some(todo.opportunity_key()),
            created_at: now - 5 * 3600,
            updated_at: now - 5 * 3600,
        });

        let lt_decision = evaluate(&lt_recheck);
        let todo_decision = evaluate(&todo_recheck);
        assert!(lt_decision.should_act);
        assert!(
            lt_decision.intensity > todo_decision.intensity,
            "long-term task ({}) should outscore routine todo ({}) after repeat check",
            lt_decision.intensity,
            todo_decision.intensity
        );
    }

    #[test]
    fn hub_rotation_recovers_the_project_from_the_trigger() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        let trigger = input.candidates[0].opportunity_key();
        let sibling = base_input(now).candidates.remove(0);
        let mut other = base_input(now).candidates.remove(0);
        other.workspace = "/repo/b".into();
        let other_key = other.opportunity_key();
        input.candidates.extend([sibling, other]);
        input.recent_autonomous_runs.push(AutonomousRunRecord {
            title: None,
            status: TaskStatus::Succeeded,
            workspace: "/hub".into(),
            category: Some("global_patrol".into()),
            opportunity_key: Some(trigger),
            created_at: now - 3600,
            updated_at: now - 3600,
        });
        // Equal-priority todos should rotate to the unvisited project rather
        // than forever preferring the first workspace by name.
        assert_eq!(evaluate(&input).selected.unwrap().opportunity_key(), other_key);
    }

    #[test]
    fn a_busy_trigger_reserves_its_opportunity_only_until_the_run_finishes() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        let trigger = input.candidates[0].opportunity_key();
        input.recent_autonomous_runs.push(AutonomousRunRecord {
            title: None,
            status: TaskStatus::Running,
            workspace: "/hub".into(),
            category: Some("global_patrol".into()),
            opportunity_key: Some(trigger.clone()),
            created_at: now - 3 * 3600,
            updated_at: now - 3 * 3600,
        });
        input.active_autonomous_tasks = 1;
        let blocked = evaluate(&input);
        assert_eq!(blocked.reason, "all_candidates_in_progress");
        input.candidates.push(base_input(now).candidates.remove(0));
        let next = evaluate(&input);
        assert_eq!(next.ranked_candidates.len(), 1);
        assert_ne!(next.selected.unwrap().opportunity_key(), trigger);

        input.active_autonomous_tasks = 0;
        input.recent_autonomous_runs[0].status = TaskStatus::Succeeded;
        let rotated = evaluate(&input);
        assert_eq!(rotated.ranked_candidates.len(), 2);
        assert_ne!(rotated.selected.unwrap().opportunity_key(), trigger);
        input.candidates.pop();
        assert_eq!(evaluate(&input).selected.unwrap().opportunity_key(), trigger);
    }

    #[test]
    fn near_reset_quota_and_an_idle_host_do_not_cancel_anti_burst_spacing() {
        let now = 1_700_000_000;
        let mut input = base_input(now);
        input.providers[0].remaining_fraction = Some(1.0);
        input.providers[0].reset_time = DateTime::from_timestamp(now + 60, 0);
        input.host.as_mut().unwrap().user_idle_secs = Some(3600);
        input.recent_autonomous_runs.push(AutonomousRunRecord {
            title: None,
            status: TaskStatus::Succeeded,
            workspace: "/repo/b".into(),
            category: Some("global_patrol".into()),
            opportunity_key: None,
            created_at: now - 600,
            updated_at: now - 300,
        });
        assert!(!evaluate(&input).should_act);
        input.now += 15 * 60;
        assert!(evaluate(&input).should_act);
    }

    #[tokio::test]
    async fn long_term_follow_up_survives_busy_rows_and_has_only_one_opportunity() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_string_lossy();
        let store = Store::open(dir.path().join("state.db")).await.unwrap();
        let tracked = store
            .queue_task("Verify after rollout".into(), &workspace, true)
            .await
            .unwrap();
        store.set_task_status(tracked, TaskStatus::Failed).await.unwrap();
        store.set_task_long_term(tracked, true, Some("Watch rollout")).await.unwrap();
        let archived = store.queue_task("Archived".into(), &workspace, true).await.unwrap();
        store.set_task_status(archived, TaskStatus::Failed).await.unwrap();
        store.set_task_archived(archived, true).await.unwrap();
        for i in 0..35 {
            let busy = store.queue_task(format!("Running {i}"), &workspace, true).await.unwrap();
            store.set_task_long_term(busy, true, None).await.unwrap();
        }
        let candidates = store.discover_autonomous_candidates(Utc::now()).await.unwrap();
        let keys: Vec<_> = candidates.iter().map(CandidateOpportunity::opportunity_key).collect();
        assert!(keys.contains(&format!("long_term_task:{tracked}")), "{keys:?}");
        assert!(!keys.contains(&format!("failed_task:{tracked}")));
        assert!(!keys.contains(&format!("failed_task:{archived}")));
    }

    #[tokio::test]
    async fn discover_autonomous_candidates_surfaces_active_non_running_long_term_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("project");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().into_owned();
        let store = Store::open(dir.path().join("state.db")).await.unwrap();

        let done_lt = store
            .queue_task("观察缓存调整后的延迟表现".into(), &ws_str, true)
            .await
            .unwrap();
        store
            .set_task_status(done_lt, TaskStatus::Succeeded)
            .await
            .unwrap();
        store
            .set_task_long_term(done_lt, true, Some("观察 24h P99 延迟与内存占用"))
            .await
            .unwrap();

        let running_lt = store
            .queue_task("正在执行中的长期任务".into(), &ws_str, true)
            .await
            .unwrap();
        store
            .set_task_status(running_lt, TaskStatus::Running)
            .await
            .unwrap();
        store
            .set_task_long_term(running_lt, true, Some("仍在执行阶段一"))
            .await
            .unwrap();

        let archived_lt = store
            .queue_task("已归档长期任务".into(), &ws_str, true)
            .await
            .unwrap();
        store
            .set_task_status(archived_lt, TaskStatus::Succeeded)
            .await
            .unwrap();
        store
            .set_task_long_term(archived_lt, true, Some("归档后不应再被巡查"))
            .await
            .unwrap();
        store.set_task_archived(archived_lt, true).await.unwrap();

        let known = store.list_known_workspaces().await.unwrap();
        let ws_entry = known.iter().find(|w| w.workspace == ws_str).unwrap();
        assert_eq!(ws_entry.long_term_tasks, 2);

        let candidates = store.discover_autonomous_candidates(Utc::now()).await.unwrap();
        let lt_keys: Vec<String> = candidates
            .iter()
            .filter(|c| c.category == "long_term_task")
            .map(CandidateOpportunity::opportunity_key)
            .collect();
        assert_eq!(lt_keys, vec![format!("long_term_task:{done_lt}")]);
    }

    #[test]
    fn pending_decision_backlog_scales_by_mode_and_ignores_done_cards() {
        let now = 1_700_000_000;
        let scout = CandidateOpportunity {
            kind: OpportunityKind::DormantProjectScout {
                last_activity_days: 10,
            },
            category: "dormant_scout".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now - 3600,
            summary: "Routine scout".into(),
            is_dormant: false,
        };

        let make_card = |kind: AutonomousItemKind, idx: usize| ActiveAutonomousItemRecord {
            item_id: Uuid::new_v4(),
            kind,
            workspace: Some("/repo/polaris".into()),
            task_id: None,
            opportunity_key: Some(format!("open_todo:other-{idx}")),
            title: format!("Card {idx}"),
            summary: "Summary".into(),
            created_at: now - 300,
        };

        let mut baseline = base_input(now);
        baseline.candidates = vec![scout.clone()];
        let base_decision = evaluate(&baseline);

        // Multiple completed `done` cards must not add decision-backlog cost.
        let mut with_done = baseline.clone();
        with_done.active_items = (0..4)
            .map(|i| make_card(AutonomousItemKind::Done, i))
            .collect();
        let done_decision = evaluate(&with_done);
        assert!((done_decision.cost - base_decision.cost).abs() < 1e-9);

        // Multiple unresolved decision cards add stronger cost in Preview than Auto.
        let pending_cards: Vec<_> = vec![
            make_card(AutonomousItemKind::Preview, 1),
            make_card(AutonomousItemKind::Ask, 2),
            make_card(AutonomousItemKind::Topic, 3),
        ];
        let mut auto_backlog = baseline.clone();
        auto_backlog.settings.collaboration_mode = AutonomousCollaborationMode::Auto;
        auto_backlog.active_items = pending_cards.clone();
        let auto_decision = evaluate(&auto_backlog);

        let mut balanced_backlog = baseline.clone();
        balanced_backlog.settings.collaboration_mode = AutonomousCollaborationMode::Balanced;
        balanced_backlog.active_items = pending_cards.clone();
        let balanced_decision = evaluate(&balanced_backlog);

        let mut preview_backlog = baseline;
        preview_backlog.settings.collaboration_mode = AutonomousCollaborationMode::Preview;
        preview_backlog.active_items = pending_cards;
        let preview_decision = evaluate(&preview_backlog);

        assert!(auto_decision.cost > base_decision.cost);
        assert!(balanced_decision.cost > auto_decision.cost);
        assert!(preview_decision.cost > balanced_decision.cost);
    }

    #[test]
    fn busy_non_git_workspace_matches_trailing_slashes_and_symlinks() {
        let now = 1_700_000_000;
        let dir = tempfile::tempdir().unwrap();
        let real_ws = dir.path().join("plain-dir");
        std::fs::create_dir_all(&real_ws).unwrap();
        let real_ws_s = real_ws.to_string_lossy().into_owned();

        // Trailing slash difference must still protect the busy non-Git workspace.
        let mut slash_input = base_input(now);
        slash_input.candidates[0].workspace = format!("{real_ws_s}/");
        slash_input.active_workspaces.insert(real_ws_s.clone());
        let slash_decision = evaluate(&slash_input);
        assert!(!slash_decision.should_act);
        assert_eq!(slash_decision.reason, "active_workspace_busy");

        // Symlinked path pointing to the same directory (e.g. macOS /var vs /private/var).
        #[cfg(unix)]
        {
            let link_ws = dir.path().join("plain-link");
            std::os::unix::fs::symlink(&real_ws, &link_ws).unwrap();
            let link_ws_s = link_ws.to_string_lossy().into_owned();

            let mut link_input = base_input(now);
            link_input.candidates[0].workspace = format!("{link_ws_s}/");
            link_input.active_workspaces.insert(real_ws_s);
            let link_decision = evaluate(&link_input);
            assert!(!link_decision.should_act);
            assert_eq!(link_decision.reason, "active_workspace_busy");
        }
    }

    #[test]
    fn expired_reset_time_does_not_inflate_provider_surplus_weight() {
        let now = 1_700_000_000;
        let make_provider = |reset_time: Option<DateTime<Utc>>| ProviderUsageFact {
            provider_id: "sub".into(),
            provider_name: "Sub".into(),
            billing: BillingKind::Subscription,
            recent_tokens_24h: 0,
            recent_tokens_7d: 0,
            recent_rate_limits_24h: 0,
            last_rate_limit_at: None,
            remaining_fraction: Some(0.8),
            reset_time,
            cost_description: None,
        };

        let no_reset = provider_surplus_weight(now, &[make_provider(None)]).unwrap();
        let expired = provider_surplus_weight(
            now,
            &[make_provider(DateTime::from_timestamp(now - 600, 0))],
        )
        .unwrap();
        let exact_now = provider_surplus_weight(
            now,
            &[make_provider(DateTime::from_timestamp(now, 0))],
        )
        .unwrap();
        let soon_future = provider_surplus_weight(
            now,
            &[make_provider(DateTime::from_timestamp(now + 1800, 0))],
        )
        .unwrap();

        assert!(
            (expired - no_reset).abs() < 1e-9,
            "expired reset_time ({expired}) must not add urgency bonus over baseline ({no_reset})"
        );
        assert!(
            (exact_now - no_reset).abs() < 1e-9,
            "reset_time == now ({exact_now}) must not add urgency bonus over baseline ({no_reset})"
        );
        assert!(
            soon_future > no_reset + 0.4,
            "future reset_time within urgency window ({soon_future}) should boost surplus weight over ({no_reset})"
        );
    }

    #[test]
    fn open_todo_outranks_failed_task_uncertain_memory_and_scout() {
        let now = 1_700_000_000;
        let dir = tempfile::tempdir().unwrap();
        let git_ws = dir.path().join("polaris");
        std::fs::create_dir_all(git_ws.join(".git")).unwrap();
        let git_ws_s = git_ws.to_string_lossy().into_owned();

        let lt = CandidateOpportunity {
            kind: OpportunityKind::LongTermTask {
                task_id: TaskId::new(),
                title: "长期观察".into(),
                focus: "持续验证体验改动".into(),
                status: TaskStatus::Succeeded,
            },
            category: "long_term_task".into(),
            workspace: git_ws_s.clone(),
            observed_at: now,
            summary: "Long-term task".into(),
            is_dormant: false,
        };
        let todo = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: Uuid::new_v4(),
                title: "优化对话交互体验".into(),
                description: "提升日常输入与反馈流畅度".into(),
            },
            category: "open_todo".into(),
            workspace: git_ws_s.clone(),
            observed_at: now,
            summary: "Open todo: 优化对话交互体验".into(),
            is_dormant: false,
        };
        let failed = CandidateOpportunity {
            kind: OpportunityKind::FailedTask {
                task_id: TaskId::new(),
                title: "失败任务".into(),
            },
            category: "failed_task".into(),
            workspace: "/repo/other".into(),
            observed_at: now,
            summary: "Recent interrupted/failed task: 失败任务".into(),
            is_dormant: false,
        };
        let conflict_mem = CandidateOpportunity {
            kind: OpportunityKind::UncertainMemory {
                memory_id: "mem-conflict".into(),
                title: "冲突记忆".into(),
                status: "conflict".into(),
            },
            category: "uncertain_memory".into(),
            workspace: "/repo/other".into(),
            observed_at: now,
            summary: "Uncertain (conflict) memory: 冲突记忆".into(),
            is_dormant: false,
        };
        let scout = CandidateOpportunity {
            kind: OpportunityKind::DormantProjectScout {
                last_activity_days: 0,
            },
            category: "project_scout".into(),
            workspace: "/repo/other".into(),
            observed_at: now,
            summary: "Product & UX value scout".into(),
            is_dormant: false,
        };
        let tentative_mem = CandidateOpportunity {
            kind: OpportunityKind::UncertainMemory {
                memory_id: "mem-tentative".into(),
                title: "普通暂定记忆".into(),
                status: "tentative".into(),
            },
            category: "uncertain_memory".into(),
            workspace: "/repo/other".into(),
            observed_at: now,
            summary: "Uncertain (tentative) memory: 普通暂定记忆".into(),
            is_dormant: false,
        };

        let mut input = base_input(now);
        input.candidates = vec![
            tentative_mem.clone(),
            scout.clone(),
            conflict_mem.clone(),
            failed.clone(),
            todo.clone(),
            lt.clone(),
        ];
        let decision = evaluate(&input);
        assert!(decision.should_act);
        let ordered_keys: Vec<String> = decision
            .ranked_candidates
            .iter()
            .map(|(c, _)| c.opportunity_key())
            .collect();
        assert_eq!(
            ordered_keys,
            vec![
                lt.opportunity_key(),
                todo.opportunity_key(),
                failed.opportunity_key(),
                conflict_mem.opportunity_key(),
                scout.opportunity_key(),
                tentative_mem.opportunity_key(),
            ]
        );

        // Even when the todo's Git repo has an active foreground task (+0.15 tie-break cost),
        // it still decisively outranks tentative uncertain memories in another idle repo.
        let mut busy_vs_mem = base_input(now);
        busy_vs_mem.active_workspaces.insert(git_ws_s);
        busy_vs_mem.candidates = vec![tentative_mem.clone(), todo.clone()];
        let busy_decision = evaluate(&busy_vs_mem);
        assert!(busy_decision.should_act);
        assert_eq!(
            busy_decision.selected.as_ref().unwrap().opportunity_key(),
            todo.opportunity_key()
        );
    }

    #[test]
    fn open_todo_used_as_global_patrol_trigger_stays_visible_while_rotating_behind_siblings() {
        let now = 1_700_000_000;
        let triggered_todo = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: Uuid::new_v4(),
                title: "优化交互体验".into(),
                description: "核心体验待办".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now - 3600,
            summary: "Open todo: 优化交互体验".into(),
            is_dormant: false,
        };
        let sibling_todo = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: Uuid::new_v4(),
                title: "新增快捷操作".into(),
                description: "同伴待办".into(),
            },
            category: "open_todo".into(),
            workspace: "/repo/polaris".into(),
            observed_at: now - 3600,
            summary: "Open todo: 新增快捷操作".into(),
            is_dormant: false,
        };

        let mut input = base_input(now);
        input.candidates = vec![triggered_todo.clone(), sibling_todo.clone()];
        // Simulate two prior global patrol cycles that carried triggered_todo as trigger
        // (even though the patrols may have handled other topics and left this todo open).
        input.recent_autonomous_runs = vec![
            AutonomousRunRecord {
                title: Some("处理了另一个话题".into()),
                status: TaskStatus::Succeeded,
                workspace: "/hub".into(),
                category: Some(GLOBAL_PATROL.into()),
                opportunity_key: Some(triggered_todo.opportunity_key()),
                created_at: now - 90 * 60,
                updated_at: now - 85 * 60,
            },
            AutonomousRunRecord {
                title: Some("又处理了别的工作".into()),
                status: TaskStatus::Succeeded,
                workspace: "/hub".into(),
                category: Some(GLOBAL_PATROL.into()),
                opportunity_key: Some(triggered_todo.opportunity_key()),
                created_at: now - 35 * 60,
                updated_at: now - 30 * 60,
            },
        ];

        // 5m after the latest run anti-burst spacing still holds.
        let mut burst = input.clone();
        burst.now = now - 25 * 60;
        assert!(!evaluate(&burst).should_act);

        // 30m after the latest run, the untouched sibling rotates first, AND the triggered
        // todo still retains a positive score so it is NOT hidden from the patrol dossier.
        let decision = evaluate(&input);
        assert!(decision.should_act);
        assert_eq!(
            decision.selected.as_ref().unwrap().opportunity_key(),
            sibling_todo.opportunity_key()
        );
        let triggered_score = decision
            .ranked_candidates
            .iter()
            .find(|(c, _)| c.opportunity_key() == triggered_todo.opportunity_key())
            .map(|(_, score)| *score)
            .unwrap();
        assert!(
            triggered_score > 0.0,
            "open_todo used only as a global patrol trigger should stay visible (score={triggered_score})"
        );
    }

    #[tokio::test]
    async fn discover_autonomous_candidates_guides_project_scout_toward_product_and_ux_value() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("product-repo");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().into_owned();
        let store = Store::open(dir.path().join("state.db")).await.unwrap();
        let task_id = store
            .queue_task("Initial user task".into(), &ws_str, true)
            .await
            .unwrap();
        store
            .set_task_status(task_id, TaskStatus::Succeeded)
            .await
            .unwrap();

        let candidates = store
            .discover_autonomous_candidates(Utc::now())
            .await
            .unwrap();
        let scout = candidates
            .iter()
            .find(|c| {
                c.workspace == ws_str
                    && matches!(c.kind, OpportunityKind::DormantProjectScout { .. })
            })
            .expect("workspace scout candidate should be discovered");
        assert!(
            scout.summary.contains("Product & UX value scout")
                && scout.summary.contains("features, interaction & experience"),
            "unexpected scout summary: {}",
            scout.summary
        );
    }
}
