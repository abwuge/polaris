//! Server-side autonomous assistance orchestration, objective provider billing facts,
//! onboarding launch, launchpad item actions, and cooperative background scheduling.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use polaris_core::{
    AutonomousCollaborationMode, AutonomousDecisionSummary, AutonomousFeedbackKind,
    AutonomousItem, AutonomousItemKind, AutonomousItemStatus, AutonomousSettings,
    AutonomousSnapshot, BillingKind, HostTelemetrySample, PendingSigningIntegration,
    ProviderProfile, ProviderUsageFact, TaskId,
};
use polaris_protocol::{AlertKind, PluginKind, ServerEvent};
use polaris_runtime::autonomous::{
    evaluate, is_git_workspace, sample_host_telemetry_if_enabled,
    store::format_host_telemetry_patterns, ActiveAutonomousItemRecord, AutonomousDecision,
    AutonomousRunRecord, AutonomousWorkspacePolicy, AutonomousWorkspaceStatus, KnownWorkspace,
    OpportunityKind, RunningTaskBrief, SchedulerInput,
};
use polaris_runtime::autonomous::CardResponse;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use url::Url;
use uuid::Uuid;

use crate::app::AppState;
use crate::maintenance::Phase;

const AGENT_USAGE_TIMEOUT: Duration = Duration::from_secs(12);
const AGENT_USAGE_CACHE_TTL: Duration = Duration::from_secs(60);
const AGENT_USAGE_STALE_FALLBACK_TTL: Duration = Duration::from_secs(15 * 60);
const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(300);
const DEFAULT_TELEMETRY_INTERVAL: Duration = Duration::from_secs(300);

fn is_loopback_endpoint(endpoint: &str) -> bool {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        return is_local_ip(ip);
    }
    let parsed = if trimmed.contains("://") {
        Url::parse(trimmed).ok()
    } else {
        Url::parse(&format!("http://{trimmed}")).ok()
    };
    let Some(url) = parsed else {
        return false;
    };
    match url.host() {
        Some(url::Host::Domain(domain)) => {
            let h = domain.trim_end_matches('.').to_ascii_lowercase();
            h == "localhost" || h.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => is_local_ip(std::net::IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => is_local_ip(std::net::IpAddr::V6(ip)),
        None => false,
    }
}

fn is_local_ip(ip: std::net::IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    match ip {
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified()),
        std::net::IpAddr::V4(_) => false,
    }
}

fn classify_billing(
    profile: &ProviderProfile,
    declared_billing: Option<BillingKind>,
    has_live_quota: bool,
) -> BillingKind {
    if let Some(kind) = declared_billing.filter(|k| *k != BillingKind::Unknown) {
        return kind;
    }
    if is_loopback_endpoint(&profile.endpoint) {
        return BillingKind::Local;
    }
    if has_live_quota {
        return BillingKind::Subscription;
    }
    if !profile.endpoint.trim().is_empty() {
        return BillingKind::PayAsYouGo;
    }
    BillingKind::Unknown
}

/// Build objective `ProviderUsageFact` entries from configured providers, plugin metadata,
/// live agent quota (with short timeout/graceful fallback), and Store 24h/7d stats.
pub async fn collect_provider_usage_facts(state: &AppState) -> Result<Vec<ProviderUsageFact>> {
    let profiles = state.store.list_providers().await?;
    let mut plugin_by_protocol: HashMap<String, (PluginKind, Option<String>, Option<BillingKind>)> =
        HashMap::new();
    if let Some(plugins) = &state.plugins {
        for info in plugins.list().await {
            if info.incompatible {
                continue;
            }
            if let Some(agent) = info.manifest.agent {
                let desc = (!agent.cost_description.trim().is_empty())
                    .then_some(agent.cost_description);
                plugin_by_protocol.insert(
                    agent.protocol,
                    (info.manifest.kind, desc, agent.billing_kind),
                );
            } else if let Some(account) = info.manifest.account {
                let desc = (!account.cost_description.trim().is_empty())
                    .then_some(account.cost_description);
                plugin_by_protocol.insert(
                    account.protocol,
                    (info.manifest.kind, desc, account.billing_kind),
                );
            }
        }
    }

    let mut facts = Vec::with_capacity(profiles.len());
    for profile in profiles {
        let plugin_meta = plugin_by_protocol.get(&profile.protocol);
        let plugin_kind = plugin_meta.map(|(kind, _, _)| *kind);
        let declared_billing = plugin_meta.and_then(|(_, _, billing)| *billing);

        let cost_description = plugin_meta
            .and_then(|(_, desc, _)| desc.clone())
            .or_else(|| {
                state
                    .models
                    .provider(&profile.protocol)
                    .ok()
                    .map(|p| p.cost_description(&profile))
                    .filter(|s| !s.trim().is_empty())
            });

        let stats = state
            .store
            .provider_usage_stats(&profile.id)
            .await
            .unwrap_or_default();

        let (remaining_fraction, reset_time) = if plugin_kind == Some(PluginKind::Agent) {
            if let Some(plugins) = &state.plugins {
                match tokio::time::timeout(
                    AGENT_USAGE_TIMEOUT,
                    plugins.agent_usage_cached(&profile, AGENT_USAGE_CACHE_TTL),
                )
                .await
                {
                    Ok(Ok(groups)) => summarize_usage_groups(&groups),
                    Ok(Err(err)) => {
                        debug!(provider = %profile.id, %err, "agent_usage unavailable; checking stale cache");
                        match plugins
                            .cached_agent_usage(&profile, AGENT_USAGE_STALE_FALLBACK_TTL)
                            .await
                        {
                            Some(groups) => summarize_usage_groups(&groups),
                            None => (None, None),
                        }
                    }
                    Err(_) => {
                        debug!(provider = %profile.id, "agent_usage timed out; checking stale cache");
                        match plugins
                            .cached_agent_usage(&profile, AGENT_USAGE_STALE_FALLBACK_TTL)
                            .await
                        {
                            Some(groups) => summarize_usage_groups(&groups),
                            None => (None, None),
                        }
                    }
                }
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        let billing = classify_billing(&profile, declared_billing, remaining_fraction.is_some());

        facts.push(ProviderUsageFact {
            provider_id: profile.id,
            provider_name: profile.name,
            billing,
            recent_tokens_24h: stats.tokens_24h,
            recent_tokens_7d: stats.tokens_7d,
            recent_rate_limits_24h: stats.rate_limits_24h,
            last_rate_limit_at: stats.last_rate_limit_at,
            remaining_fraction,
            reset_time,
            cost_description,
        });
    }

    Ok(facts)
}

/// Summarize multi-group agent usage quotas:
/// - Within a single model group (e.g. 5h + 7d windows for the same model family),
///   the effective available quota is the minimum across its buckets.
/// - Across distinct model groups (e.g. group A vs group B), an exhausted
///   bucket in one group must not hide 100% available quota in another group; take
///   the best available group's remaining fraction and prefer the earliest reset
///   time among groups that still have meaningful surplus (>15%).
fn summarize_usage_groups(
    groups: &[polaris_protocol::AgentUsageGroup],
) -> (Option<f64>, Option<DateTime<Utc>>) {
    summarize_usage_groups_at(groups, Utc::now())
}

fn summarize_usage_groups_at(
    groups: &[polaris_protocol::AgentUsageGroup],
    now: DateTime<Utc>,
) -> (Option<f64>, Option<DateTime<Utc>>) {
    let mut best_remaining: Option<f64> = None;
    let mut surplus_future_reset: Option<DateTime<Utc>> = None;
    let mut fallback_future_reset: Option<DateTime<Utc>> = None;
    let mut surplus_any_reset: Option<DateTime<Utc>> = None;
    let mut fallback_any_reset: Option<DateTime<Utc>> = None;

    for group in groups {
        let mut group_min: Option<f64> = None;
        let mut group_future_reset: Option<DateTime<Utc>> = None;
        let mut group_any_reset: Option<DateTime<Utc>> = None;
        for bucket in &group.buckets {
            if let Some(rem) = bucket.remaining_fraction {
                if rem.is_finite() {
                    let clamped = rem.clamp(0.0, 1.0);
                    group_min = Some(group_min.map_or(clamped, |cur| cur.min(clamped)));
                }
            }
            if let Some(reset) = bucket.reset_time {
                group_any_reset = Some(group_any_reset.map_or(reset, |cur| cur.min(reset)));
                if reset > now {
                    group_future_reset =
                        Some(group_future_reset.map_or(reset, |cur| cur.min(reset)));
                }
            }
        }
        if let Some(reset) = group_future_reset {
            fallback_future_reset = Some(fallback_future_reset.map_or(reset, |cur| cur.min(reset)));
        }
        if let Some(reset) = group_any_reset {
            fallback_any_reset = Some(fallback_any_reset.map_or(reset, |cur| cur.min(reset)));
        }
        if let Some(rem) = group_min {
            best_remaining = Some(best_remaining.map_or(rem, |cur| cur.max(rem)));
            if rem > 0.15 {
                if let Some(reset) = group_future_reset {
                    surplus_future_reset =
                        Some(surplus_future_reset.map_or(reset, |cur| cur.min(reset)));
                }
                if let Some(reset) = group_any_reset {
                    surplus_any_reset = Some(surplus_any_reset.map_or(reset, |cur| cur.min(reset)));
                }
            }
        }
    }

    (
        best_remaining,
        surplus_future_reset
            .or(fallback_future_reset)
            .or(surplus_any_reset)
            .or(fallback_any_reset),
    )
}

pub async fn build_autonomous_snapshot(state: &AppState) -> Result<AutonomousSnapshot> {
    let app_settings = state.store.load_app_settings().await?;
    let settings = app_settings.autonomous;
    let items = state.store.list_active_autonomous_items().await?;
    let has_ready = crate::ws::has_ready_provider(state).await.unwrap_or(false);
    let needs_onboarding = !settings.enabled && !settings.onboarding_dismissed && has_ready;
    let onboarding_task_id = state.store.latest_onboarding_task_id().await?;

    // Strictly respect host_telemetry_enabled: never collect or expose host telemetry when OFF.
    let host = if settings.host_telemetry_enabled {
        match state.store.latest_host_telemetry_sample().await? {
            Some(sample) => Some(sample),
            None => {
                let active_tasks = state.store.count_active_tasks().await.unwrap_or(0);
                if let Some(sample) = sample_host_telemetry_if_enabled(true, active_tasks).await {
                    let _ = state.store.save_host_telemetry_sample(&sample).await;
                    Some(sample)
                } else {
                    None
                }
            }
        }
    } else {
        None
    };

    let providers = collect_provider_usage_facts(state).await?;
    let today_autonomous_tokens = state.store.today_autonomous_tokens().await?;
    let last_decision = state.pool.last_autonomous_decision().await;
    let pending_signing = state.store.list_pending_signing_integrations().await?;

    Ok(AutonomousSnapshot {
        settings,
        items,
        needs_onboarding,
        onboarding_task_id,
        host,
        providers,
        today_autonomous_tokens,
        last_decision,
        pending_signing,
    })
}

async fn resolve_workspace(state: &AppState, requested: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = requested {
        if path.is_dir() {
            return Ok(path);
        }
    }
    let settings = state.store.load_app_settings().await?;
    if !settings.default_workspace.trim().is_empty() {
        let p = PathBuf::from(settings.default_workspace.trim());
        if p.is_dir() {
            return Ok(p);
        }
    }
    if let Some(ws) = state.store.latest_existing_workspace().await? {
        return Ok(PathBuf::from(ws));
    }
    if let Some(home) = dirs::home_dir() {
        if home.is_dir() {
            return Ok(home);
        }
    }
    Ok(std::env::current_dir()?)
}

fn format_provider_facts(providers: &[ProviderUsageFact]) -> String {
    if providers.is_empty() {
        return "No model providers configured yet.".into();
    }
    providers
        .iter()
        .map(|p| {
            let mut parts = vec![
                format!("{} ({})", p.provider_name, p.provider_id),
                format!("billing={:?}", p.billing),
                format!("24h_tokens={}", p.recent_tokens_24h),
                format!("7d_tokens={}", p.recent_tokens_7d),
            ];
            if p.recent_rate_limits_24h > 0 {
                parts.push(format!("rate_limits_24h={}", p.recent_rate_limits_24h));
            }
            if let Some(rem) = p.remaining_fraction {
                parts.push(format!("remaining_quota={:.0}%", rem * 100.0));
            }
            if let Some(reset) = p.reset_time {
                parts.push(format!("resets_at={}", reset.to_rfc3339()));
            }
            if let Some(desc) = &p.cost_description {
                parts.push(format!("cost_note={desc}"));
            }
            format!("- {}", parts.join(" | "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Start (or reuse via `request_id`) a first-class autonomous onboarding conversation.
pub async fn start_autonomous_onboarding(
    state: &AppState,
    request_id: Uuid,
    workspace: Option<PathBuf>,
    initial_message: Option<String>,
) -> Result<TaskId> {
    let resolved_workspace = resolve_workspace(state, workspace).await?;
    let settings = state.store.load_app_settings().await?.autonomous;
    let providers = collect_provider_usage_facts(state).await?;
    let provider_facts = format_provider_facts(&providers);
    let settings_json = serde_json::to_string_pretty(&settings)?;

    let user_note = initial_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let opening_instruction = match user_note {
        Some(msg) => format!(
            "The user started this alignment conversation with:\n> {msg}\n\n\
             Respond directly and naturally to their message, confirm any concrete preferences by calling \
             `autonomous_update_settings`, and briefly ask only what still needs clarification."
        ),
        None => "Open with a concise, friendly first message tailored to the user's real provider setup above. \
             Ask naturally (never a wall of checkboxes!) how they'd like Polaris to collaborate proactively: \
             (1) collaboration mode (`auto` default: land safe verified improvements directly and report via `done`, asking only for genuine decisions; `balanced`: land clear fixes directly and preview major changes; `preview`: preview/ask before editing code), \
             (2) billing comfort / optional daily token budget based on their actual providers, \
             (3) whether they want to opt into local host telemetry (`host_telemetry_enabled`, currently OFF) so scheduling can learn their device patterns, and \
             (4) Launchpad bubble style (`orbit`, `dock`, or `tray`). \
             As the user clarifies any preference, call `autonomous_update_settings` to persist it immediately."
            .to_owned(),
    };

    let goal = format!(
        "[AUTONOMOUS_ONBOARDING]\n\
         You are conducting a natural alignment conversation to set up Polaris autonomous assistance.\n\n\
         Objective provider billing & usage facts:\n\
         {provider_facts}\n\n\
         Current autonomous settings:\n\
         {settings_json}\n\n\
         Available native tools:\n\
         - `autonomous_update_settings`: persist any confirmed subset of (`enabled`, `host_telemetry_enabled`, `onboarding_dismissed`, `collaboration_mode`, `launchpad_style`, `daily_token_budget`).\n\
         - `autonomous_publish_item`: optionally publish a Launchpad card (`ask`, `preview`, `topic`, `done`).\n\n\
         Principles:\n\
         - Respect privacy and pay-as-you-go safety: never enable `enabled` or `host_telemetry_enabled` without the user's clear agreement.\n\
         - Do NOT impose arbitrary hardcoded restrictions; adapt to what THIS user actually wants.\n\n\
         {opening_instruction}"
    );

    let signature = serde_json::to_string(&(
        "start_autonomous_onboarding",
        request_id,
        &resolved_workspace,
        &initial_message,
    ))?;

    let display_goal = user_note.unwrap_or("");
    crate::ws::start_autonomous_task_with_options(
        state,
        (TaskId(request_id), &signature),
        goal,
        resolved_workspace,
        true,
        false,
        polaris_runtime::autonomous::AutonomousTaskOptions {
            kind: Some(polaris_runtime::autonomous::AUTONOMOUS_KIND_ONBOARDING),
            category: None,
            opportunity_key: None,
            initial_title: Some(polaris_runtime::autonomous::DEFAULT_ONBOARDING_TITLE),
            display_goal: Some(display_goal),
            ..Default::default()
        },
    )
    .await
}

fn git_command(dir: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn run_safe_git_revert(workspace: &str, commit_sha: &str) -> Result<()> {
    let sha = commit_sha.trim();
    ensure!(polaris_runtime::worktree::is_commit_hash(sha), "需要明确的提交哈希");
    let dir = Path::new(workspace);
    ensure!(dir.is_dir(), "项目目录不存在，无法撤销提交");
    let _repo_guard = polaris_runtime::worktree::lock_repository(dir)
        .await
        .context("无法锁定 Git 仓库，请确认该项目为有效 Git 仓库")?;
    ensure!(
        !polaris_runtime::worktree::git_in_progress(dir).await?,
        "项目中已有 Git 操作，请完成后再撤销"
    );
    // Resolve once. A branch name, a tag or a different branch's commit
    // must not retarget a previously displayed card.
    let resolved = git_command(dir)
        .args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{sha}^{{commit}}"),
        ])
        .output()
        .await
        .context("无法核对要撤销的提交")?;
    let full = String::from_utf8_lossy(&resolved.stdout);
    let full = full.trim();
    ensure!(
        resolved.status.success() && full.starts_with(&sha.to_ascii_lowercase()),
        "无法唯一定位卡片中的提交，请在项目中核对"
    );
    let ancestor = git_command(dir)
        .args(["merge-base", "--is-ancestor", full, "HEAD"])
        .output()
        .await
        .context("无法核对当前分支的历史")?;
    ensure!(
        ancestor.status.success(),
        "该提交不在当前分支历史中，请切回原分支再撤销"
    );

    // Mechanical safety guardrail: never clobber uncommitted dirty work.
    let status = git_command(dir)
        .args(["status", "--porcelain"])
        .output()
        .await
        .context("检查 Git 工作区状态失败")?;
    ensure!(
        status.status.success(),
        "无法读取 Git 状态: {}",
        String::from_utf8_lossy(&status.stderr).trim()
    );
    let dirty = String::from_utf8_lossy(&status.stdout);
    ensure!(
        dirty.trim().is_empty(),
        "工作区存在未提交改动，已阻止自动 git revert 以免覆盖当前工作"
    );

    let revert = git_command(dir)
        .args(["revert", "--no-edit", full])
        .output()
        .await
        .context("执行 git revert 失败")?;
    if !revert.status.success() {
        let stderr = String::from_utf8_lossy(&revert.stderr);
        let stdout = String::from_utf8_lossy(&revert.stdout);
        let abort_note = if polaris_runtime::worktree::git_in_progress(dir)
            .await
            .unwrap_or(true)
        {
            match git_command(dir).args(["revert", "--abort"]).output().await {
                Ok(abort_out) if abort_out.status.success() => {
                    "（已自动执行 git revert --abort 清理冲突状态）".to_string()
                }
                Ok(abort_out) => format!(
                    "（自动清理 git revert --abort 失败: {}）",
                    String::from_utf8_lossy(&abort_out.stderr).trim()
                ),
                Err(err) => format!("（自动清理 git revert --abort 失败: {err}）"),
            }
        } else {
            String::new()
        };
        bail!(
            "git revert 失败{}: {} {}",
            abort_note,
            stderr.trim(),
            stdout.trim()
        );
    }
    Ok(())
}

/// Acknowledge a card only when the requested effect is durable.
pub async fn act_on_autonomous_item(
    state: &AppState,
    id: Uuid,
    action: AutonomousFeedbackKind,
    note: Option<String>,
    request_id: Option<Uuid>,
) -> Result<(AutonomousItem, Option<TaskId>)> {
    use AutonomousFeedbackKind as Action;
    let _guard = state.pool.lock_card(id).await;
    let item = state.store.get_autonomous_item(id).await?
        .ok_or_else(|| anyhow::anyhow!("找不到该自主协作卡片"))?;
    let note = note.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let response = match action {
        Action::Reply => {
            let text = note.ok_or_else(|| anyhow::anyhow!("回复内容不能为空"))?;
            Some((CardResponse::Reply(id), text.to_owned()))
        }
        Action::Accept if item.kind == AutonomousItemKind::Preview => {
            let instruction = match note {
                Some(choice) => format!("用户确认了预览中的以下选择与说明，请据此实施并验证。\n{choice}"),
                None => "用户已接受预览方案，请实施并验证。".into(),
            };
            Some((CardResponse::Accept(id), instruction))
        }
        Action::Accept => note.map(|text| (CardResponse::Accept(id), text.to_owned())),
        Action::Open | Action::Dismiss | Action::Revert => None,
    };

    if let Some((response, text)) = response {
        // An identical request can recover the original submission receipt
        // after a lost WebSocket reply. New requests must win the active-row
        // check in the same transaction as the message or task.
        let req = request_id.unwrap_or_else(Uuid::new_v4);
        let started = submit_card_response(state, &item, response, text, req).await?;
        let updated = state.store.get_autonomous_item(id).await?
            .ok_or_else(|| anyhow::anyhow!("找不到该自主协作卡片"))?;
        ensure!(updated.status == AutonomousItemStatus::Accepted, "该请求编号已用于其他操作");
        return Ok((updated, Some(started)));
    }

    let admission = state.pool.maintenance.admission().await;
    ensure!(*admission == Phase::Open, "Polaris 正在更新，请在更新完成后重试");
    if action == Action::Revert {
        ensure!(item.status == AutonomousItemStatus::Active, "该卡片已处理");
        ensure!(item.kind == AutonomousItemKind::Done, "只能撤销完成卡片中的提交");
        let sha = item.commit_sha.as_deref().context("该卡片没有可撤销的提交")?;
        let ws = item.workspace.as_deref().context("该卡片缺少工作区路径，无法撤销")?;
        let _activity = state.pool.maintenance.activity();
        drop(admission);
        run_safe_git_revert(ws, sha).await?;
        return Ok((state.store.act_on_card(id, action).await?, None));
    }
    Ok((state.store.act_on_card(id, action).await?, None))
}

/// Resolve an active obsolete/already-landed Launchpad card into `Superseded`
/// with auditable reason and evidence, without recording negative dismissal feedback.
pub async fn resolve_autonomous_item(
    state: &AppState,
    id: Uuid,
    reason: String,
    evidence: Option<String>,
    commit_sha: Option<String>,
    superseded_by_task_id: Option<TaskId>,
) -> Result<AutonomousItem> {
    let _guard = state.pool.lock_card(id).await;
    let admission = state.pool.maintenance.admission().await;
    ensure!(
        *admission == Phase::Open,
        "Polaris 正在更新，请在更新完成后重试"
    );
    let item = state
        .store
        .resolve_autonomous_item(
            id,
            polaris_runtime::autonomous::ResolveAutonomousItemInput {
                reason,
                evidence,
                commit_sha,
                superseded_by_task_id,
                resolved_by_task_id: None,
            },
        )
        .await?;
    Ok(item)
}

fn canonicalize_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn same_workspace_path(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    canonicalize_or_raw(Path::new(a)) == canonicalize_or_raw(Path::new(b))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PatrolWorkspace {
    workspace: PathBuf,
    /// `true` when executing directly in a target project workspace;
    /// `false` when falling back to the neutral autonomous hub directory.
    is_direct_project: bool,
}

/// Resolve the launch workspace for an autonomous patrol cycle:
/// 1. Scheduler-selected candidate workspace
/// 2. Ranked candidates in scheduler order
/// 3. Most recently active eligible known workspace
/// 4. Neutral autonomous hub fallback when no eligible project workspace exists
///
/// Automatically skips missing paths, the hub directory itself, ignored workspaces
/// (and their subdirectories), and busy non-Git directories.
fn resolve_patrol_workspace(
    decision: &AutonomousDecision,
    known_workspaces: &[KnownWorkspace],
    workspace_policies: &[AutonomousWorkspacePolicy],
    active_workspaces: &HashSet<String>,
    hub_dir: &Path,
) -> PatrolWorkspace {
    let hub_canon = canonicalize_or_raw(hub_dir);
    let ignored_roots: Vec<PathBuf> = workspace_policies
        .iter()
        .filter(|p| p.status == AutonomousWorkspaceStatus::Ignored)
        .flat_map(|p| {
            let raw = PathBuf::from(p.workspace.trim());
            let canon = canonicalize_or_raw(&raw);
            if canon == raw {
                vec![raw]
            } else {
                vec![raw, canon]
            }
        })
        .collect();
    let active_canon: HashSet<PathBuf> = active_workspaces
        .iter()
        .map(|w| canonicalize_or_raw(Path::new(w.trim())))
        .collect();

    let try_candidate = |raw: &str| -> Option<PatrolWorkspace> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let path = Path::new(trimmed);
        if !path.is_absolute() || !path.is_dir() {
            return None;
        }
        let canon = canonicalize_or_raw(path);
        if canon == hub_canon || canon.starts_with(&hub_canon) {
            return None;
        }
        if ignored_roots
            .iter()
            .any(|ignored| canon == *ignored || canon.starts_with(ignored))
        {
            return None;
        }
        let is_busy = active_workspaces.contains(trimmed) || active_canon.contains(&canon);
        if is_busy && !is_git_workspace(canon.to_string_lossy().as_ref()) {
            return None;
        }
        Some(PatrolWorkspace {
            workspace: canon,
            is_direct_project: true,
        })
    };

    if let Some(selected) = decision.selected.as_ref() {
        if let Some(target) = try_candidate(&selected.workspace) {
            return target;
        }
    }

    for (candidate, _) in &decision.ranked_candidates {
        if let Some(target) = try_candidate(&candidate.workspace) {
            return target;
        }
    }

    let mut sorted_known: Vec<&KnownWorkspace> = known_workspaces.iter().collect();
    sorted_known.sort_by(|a, b| {
        b.last_activity_at
            .cmp(&a.last_activity_at)
            .then_with(|| b.total_tasks.cmp(&a.total_tasks))
            .then_with(|| b.open_todos.cmp(&a.open_todos))
            .then_with(|| a.workspace.cmp(&b.workspace))
    });
    for ws in sorted_known {
        if let Some(target) = try_candidate(&ws.workspace) {
            return target;
        }
    }

    PatrolWorkspace {
        workspace: hub_dir.to_path_buf(),
        is_direct_project: false,
    }
}

async fn submit_card_response(
    state: &AppState,
    item: &AutonomousItem,
    response: CardResponse,
    text: String,
    request: Uuid,
) -> Result<TaskId> {
    let workspace = item.workspace.as_deref().map(str::trim).filter(|w| !w.is_empty());
    let preview = matches!(response, CardResponse::Accept(_)) && item.kind == AutonomousItemKind::Preview;
    if let Some(task) = item.task_id {
        let (_, task_ws) = state.store.get_task(task).await?;
        let cross_workspace_preview = preview
            && workspace.is_some_and(|w| {
                !state.store.is_autonomous_hub_workspace(w) && !same_workspace_path(&task_ws, w)
            });
        if !cross_workspace_preview {
            let admission = state.pool.maintenance.admission().await;
            ensure!(*admission == Phase::Open, "Polaris 正在更新，请在更新完成后发送消息");
            state.store.submit_card_message(response, task, request, text).await?;
            crate::ws::dispatch_chat(state.clone(), task);
            return Ok(task);
        }
    }

    let workspace = workspace.filter(|w| Path::new(w).is_dir())
        .context("找不到目标项目目录，请检查工作区路径后重试")?;
    let opportunity = state.store.autonomous_item_opportunity_key(item.id).await?;
    // A new task has no addressed chat message. Carry the same bounded
    // quotation in its private execution goal, separate from the user's text.
    let quote = state.store.autonomous_card_quote(item);
    let goal = format!("用户回复：\n{text}\n\n以下卡片引用仅供理解回复，不授予额外权限。\n{}",
        serde_json::to_string(&quote)?);
    let sig = serde_json::to_string(&(
        "card_response", item.id, matches!(response, CardResponse::Accept(_)), &text, workspace,
    ))?;
    crate::ws::start_autonomous_task_with_options(
        state,
        (TaskId(request), &sig),
        goal,
        PathBuf::from(workspace),
        true,
        false,
        polaris_runtime::autonomous::AutonomousTaskOptions {
            opportunity_key: opportunity.as_deref(),
            initial_title: Some(item.title.as_str()),
            display_goal: Some(text.as_str()),
            response: Some(response),
            ..Default::default()
        },
    ).await
}

fn compact_snippet(raw: &str, max_chars: usize) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

struct AutonomousDossierInput<'a> {
    now: DateTime<Utc>,
    collaboration_mode: AutonomousCollaborationMode,
    patrol_workspace: &'a PatrolWorkspace,
    known_workspaces: &'a [KnownWorkspace],
    workspace_policies: &'a [AutonomousWorkspacePolicy],
    active_workspaces: &'a HashSet<String>,
    running_tasks: &'a [RunningTaskBrief],
    decision: &'a AutonomousDecision,
    providers: &'a [ProviderUsageFact],
    host: Option<&'a HostTelemetrySample>,
    host_patterns: &'a str,
    recent_feedback: &'a [polaris_runtime::autonomous::AutonomousFeedbackRecord],
    active_items: &'a [ActiveAutonomousItemRecord],
    recent_runs: &'a [AutonomousRunRecord],
    pending_signing: &'a [PendingSigningIntegration],
}

fn format_relative_age(now: DateTime<Utc>, at: DateTime<Utc>) -> String {
    let secs = (now - at).num_seconds().max(0);
    if secs < 3600 {
        format!("{}m ago", (secs / 60).max(1))
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

struct PatrolDossier {
    goal: String,
    todo_ids: Vec<Uuid>,
}

fn build_autonomous_dossier(input: AutonomousDossierInput<'_>) -> PatrolDossier {
    let AutonomousDossierInput {
        now,
        collaboration_mode,
        patrol_workspace,
        known_workspaces,
        workspace_policies,
        active_workspaces,
        running_tasks,
        decision,
        providers,
        host,
        host_patterns,
        recent_feedback,
        active_items,
        recent_runs,
        pending_signing,
    } = input;

    let policy_by_ws: HashMap<&str, &AutonomousWorkspacePolicy> = workspace_policies
        .iter()
        .map(|p| (p.workspace.as_str(), p))
        .collect();
    let ignored_ws_keys: HashSet<String> = workspace_policies
        .iter()
        .filter(|p| p.status == AutonomousWorkspaceStatus::Ignored)
        .flat_map(|p| {
            let raw = p.workspace.trim().to_owned();
            let mut keys = vec![raw.clone()];
            if let Ok(canon) = std::fs::canonicalize(&raw) {
                keys.push(canon.to_string_lossy().into_owned());
            }
            keys
        })
        .collect();
    let mut active_item_counts: HashMap<&str, usize> = HashMap::new();
    for item in active_items {
        if let Some(ws) = item.workspace.as_deref() {
            *active_item_counts.entry(ws).or_insert(0) += 1;
        }
    }

    let mut active_ws_lines = Vec::new();
    let mut ignored_ws_lines = Vec::new();
    for ws in known_workspaces {
        let policy = policy_by_ws.get(ws.workspace.as_str()).copied();
        if ignored_ws_keys.contains(ws.workspace.as_str())
            || std::fs::canonicalize(&ws.workspace)
                .is_ok_and(|p| ignored_ws_keys.contains(p.to_string_lossy().as_ref()))
        {
            let note = policy.map(|p| p.note.as_str()).unwrap_or("");
            ignored_ws_lines.push(if note.is_empty() {
                format!("- {}", ws.workspace)
            } else {
                format!("- {} — {}", ws.workspace, compact_snippet(note, 100))
            });
            continue;
        }
        let exists = Path::new(&ws.workspace).is_dir();
        if !exists {
            continue;
        }
        let busy = active_workspaces.contains(&ws.workspace);
        let busy_label = if busy {
            if is_git_workspace(&ws.workspace) {
                "busy:foreground (git worktree isolated)"
            } else {
                "busy:foreground (non-git: avoid mutating)"
            }
        } else {
            "idle"
        };
        let days_str = ws
            .last_activity_at
            .map(|at| format!("{}d ago", (now - at).num_days().max(0)))
            .unwrap_or_else(|| "unknown".into());
        let cards = active_item_counts
            .get(ws.workspace.as_str())
            .copied()
            .unwrap_or(0);
        let note_suffix = policy
            .map(|p| p.note.trim())
            .filter(|n| !n.is_empty())
            .map(|n| format!(" | note: {}", compact_snippet(n, 100)))
            .unwrap_or_default();
        active_ws_lines.push(format!(
            "- {} [{} | last_active={} | tasks={} | long_term={} | open_todos={} | uncertain_mem={} | active_cards={}]{}",
            ws.workspace,
            busy_label,
            days_str,
            ws.total_tasks,
            ws.long_term_tasks,
            ws.open_todos,
            ws.uncertain_memories,
            cards,
            note_suffix
        ));
    }
    // Also surface any ignored policies for paths not currently in known_workspaces.
    for policy in workspace_policies {
        if policy.status == AutonomousWorkspaceStatus::Ignored
            && !known_workspaces.iter().any(|w| w.workspace == policy.workspace)
        {
            ignored_ws_lines.push(if policy.note.trim().is_empty() {
                format!("- {}", policy.workspace)
            } else {
                format!(
                    "- {} — {}",
                    policy.workspace,
                    compact_snippet(&policy.note, 100)
                )
            });
        }
    }

    let workspaces_block = if active_ws_lines.is_empty() {
        "No existing active workspaces discovered yet.".into()
    } else {
        active_ws_lines.into_iter().take(24).collect::<Vec<_>>().join("\n")
    };
    let ignored_block = if ignored_ws_lines.is_empty() {
        "None.".into()
    } else {
        ignored_ws_lines.into_iter().take(12).collect::<Vec<_>>().join("\n")
    };

    // A cycle's trigger is a scheduling hint. Its work may have addressed
    // another project. Only flag positive changes to the triggering signal.
    let mut last_trigger = HashMap::new();
    for run in recent_runs {
        if let Some(key) = run.opportunity_key.as_deref() {
            let start = last_trigger.entry(key).or_insert(run.created_at);
            *start = (*start).max(run.created_at);
        }
    }

    // Reuse the ranked pool so running, surfaced and cooling tasks do not slip
    // back into the dossier via a second query. Manual triggers can bypass pacing.
    let eligible = decision
        .ranked_candidates
        .iter()
        .filter(|(_, score)| *score > 0.0 || decision.selected.is_none())
        .map(|(candidate, _)| candidate);
    let long_term_lines: Vec<String> = eligible
        .clone()
        .filter_map(|candidate| {
            let OpportunityKind::LongTermTask {
                task_id, title, status, focus,
            } = &candidate.kind else {
                return None;
            };
            let updated = DateTime::from_timestamp(candidate.observed_at, 0)
                .map(|at| format_relative_age(now, at))
                .unwrap_or_else(|| "-".into());
            Some(format!(
                "- [{}] task={} ({status:?} | updated={updated}) key={} — {} | focus: {}",
                candidate.workspace,
                task_id,
                candidate.opportunity_key(),
                compact_snippet(title, 80),
                compact_snippet(focus, 160)
            ))
        })
        .take(16)
        .collect();
    let long_term_block = if long_term_lines.is_empty() {
        "None due.".into()
    } else {
        long_term_lines.join("\n")
    };

    const MAX_OPEN_TODO_SIGNALS: usize = 16;
    const MAX_OBJECTIVE_SIGNALS: usize = 12;
    const MAX_UNCERTAIN_MEMORY_SIGNALS: usize = 4;

    let mut todo_ids = Vec::new();
    let open_todo_lines: Vec<String> = eligible
        .clone()
        .filter(|c| matches!(c.kind, OpportunityKind::OpenTodo { .. }))
        .take(MAX_OPEN_TODO_SIGNALS)
        .map(|c| {
            let details = match &c.kind {
                OpportunityKind::OpenTodo {
                    todo_id,
                    description,
                    ..
                } => {
                    todo_ids.push(*todo_id);
                    if description.trim().is_empty() {
                        String::new()
                    } else {
                        format!(" | {}", compact_snippet(description, 180))
                    }
                }
                _ => String::new(),
            };
            let key = c.opportunity_key();
            format!(
                "- [{}] key={key} — {}{}",
                c.workspace,
                compact_snippet(&c.summary, 160),
                details,
            )
        })
        .collect();
    let open_todo_block = if open_todo_lines.is_empty() {
        "None open.".into()
    } else {
        open_todo_lines.join("\n")
    };

    let mut uncertain_memory_count = 0usize;
    let candidate_lines: Vec<String> = eligible
        .filter(|c| {
            !matches!(
                c.kind,
                OpportunityKind::LongTermTask { .. } | OpportunityKind::OpenTodo { .. }
            )
        })
        .filter(|c| {
            if matches!(c.kind, OpportunityKind::UncertainMemory { .. }) {
                if uncertain_memory_count >= MAX_UNCERTAIN_MEMORY_SIGNALS {
                    return false;
                }
                uncertain_memory_count += 1;
            }
            true
        })
        .take(MAX_OBJECTIVE_SIGNALS)
        .map(|c| {
            let key = c.opportunity_key();
            // Dormant/project scouts carry the scan time, not an edit time.
            let changed = matches!(
                c.kind,
                OpportunityKind::FailedTask { .. } | OpportunityKind::UncertainMemory { .. }
            ) && last_trigger
                .get(key.as_str())
                .is_some_and(|&at| c.observed_at > at);
            format!(
                "- ({}) [{}] key={key} — {}{}{}",
                c.category,
                c.workspace,
                compact_snippet(&c.summary, 160),
                if c.is_dormant { " [dormant]" } else { "" },
                if changed { " [updated since trigger]" } else { "" }
            )
        })
        .collect();
    let candidate_block = if candidate_lines.is_empty() {
        "None due.".into()
    } else {
        candidate_lines.join("\n")
    };

    let active_items_block = if active_items.is_empty() {
        "None.".into()
    } else {
        active_items
            .iter()
            .take(16)
            .map(|item| {
                let mut ids = vec![format!("item={}", item.item_id)];
                if let Some(t) = item.task_id {
                    ids.push(format!("task={t}"));
                }
                if let Some(k) = item.opportunity_key.as_deref() {
                    ids.push(format!("opportunity={k}"));
                }
                let ids = if ids.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", ids.join(", "))
                };
                let age = DateTime::from_timestamp(item.created_at, 0)
                    .map(|at| format_relative_age(now, at))
                    .unwrap_or_else(|| "-".into());
                format!(
                    "- [{:?}] [{}] {}{} {} — {}",
                    item.kind,
                    item.workspace.as_deref().unwrap_or("global"),
                    compact_snippet(&item.title, 80),
                    ids,
                    age,
                    compact_snippet(&item.summary, 140)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let recent_runs_block = if recent_runs.is_empty() {
        "None in the last 72h.".into()
    } else {
        // Collapse repeated identical runs into one line with a count and latest age.
        let mut groups: Vec<(&AutonomousRunRecord, usize, i64)> = Vec::new();
        for run in recent_runs {
            let at = run.updated_at.max(run.created_at);
            if let Some(g) = groups.iter_mut().find(|(r, _, _)| {
                !matches!(run.status, polaris_core::TaskStatus::Running | polaris_core::TaskStatus::Pending)
                    && r.workspace == run.workspace
                    && r.category == run.category
                    && r.status == run.status
                    && r.opportunity_key == run.opportunity_key
                    && r.title == run.title
            }) {
                g.1 += 1;
                g.2 = g.2.max(at);
            } else {
                groups.push((run, 1, at));
            }
        }
        groups
            .iter()
            .take(12)
            .map(|(run, count, at)| {
                let age = DateTime::from_timestamp(*at, 0)
                    .map(|dt| format_relative_age(now, dt))
                    .unwrap_or_else(|| "-".into());
                let mut line = if run.category.as_deref() == Some("global_patrol") {
                    format!("- {age} [global] {:?}", run.status)
                } else {
                    let mut line = format!("- {age} [{}] {:?}", run.workspace, run.status);
                    if let Some(c) = run.category.as_deref() {
                        line.push_str(&format!(" category={c}"));
                    }
                    line
                };
                if let Some(k) = run.opportunity_key.as_deref() {
                    line.push_str(&format!(" trigger={k}"));
                }
                if *count > 1 {
                    line.push_str(&format!(" x{count}"));
                }
                line.push_str(&format!(
                    " — {}",
                    compact_snippet(run.title.as_deref().unwrap_or("-"), 100)
                ));
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let running_tasks_block = if running_tasks.is_empty() {
        "None.".into()
    } else {
        running_tasks
            .iter()
            .take(12)
            .map(|t| {
                format!(
                    "- [{}] [{}] {} (task={})",
                    if t.autonomous { "autonomous" } else { "foreground" },
                    t.workspace,
                    compact_snippet(&t.label, 100),
                    t.task_id
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let provider_block = format_provider_facts(providers);
    let host_block = match host {
        Some(sample) => format!(
            "Current host snapshot (user opted in): {}\n\nLocal history (previous hour through next 3h):\n{}",
            serde_json::to_string(sample).unwrap_or_default(),
            host_patterns
        ),
        None => "No host measurements available.".into(),
    };
    let feedback_block = if recent_feedback.is_empty() {
        "No recent user feedback recorded yet.".into()
    } else {
        recent_feedback
            .iter()
            .take(10)
            .map(|f| {
                format!(
                    "- {:?} category={}{}{}",
                    f.kind,
                    f.category,
                    f.workspace
                        .as_deref()
                        .map(|w| format!(" workspace={w}"))
                        .unwrap_or_default(),
                    f.opportunity_key
                        .as_deref()
                        .map(|k| format!(" opportunity={k}"))
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let pending_decision_cards = active_items
        .iter()
        .filter(|item| {
            matches!(
                item.kind,
                AutonomousItemKind::Ask | AutonomousItemKind::Preview | AutonomousItemKind::Topic
            )
        })
        .count();
    let mode_summary = match collaboration_mode {
        AutonomousCollaborationMode::Auto => {
            "auto (low-interruption default: implement & verify safe reversible improvements directly, notify via `done` with commit_sha; escalate `ask`/`preview` ONLY when a decision genuinely requires the user)"
        }
        AutonomousCollaborationMode::Balanced => {
            "balanced (land clear fixes and focused optimizations directly via `done`; preview only large or genuinely multi-direction changes)"
        }
        AutonomousCollaborationMode::Preview => {
            "preview (prepare focused `preview` or `ask` before mutating project code/files; keep background actions mostly read-only)"
        }
    };
    let collaboration_block = if pending_decision_cards > 0 {
        format!(
            "{mode_summary}\nPending unresolved decision cards (ask/preview/topic) already on Launchpad: {pending_decision_cards} (avoid adding more unless urgent/blocking)."
        )
    } else {
        mode_summary.to_owned()
    };

    let pending_signing_block = if pending_signing.is_empty() {
        "None.".into()
    } else {
        pending_signing
            .iter()
            .take(16)
            .map(|entry| {
                let age = format_relative_age(now, entry.queued_at);
                let branch = entry
                    .target_branch
                    .as_deref()
                    .map(|b| format!(" branch={b}"))
                    .unwrap_or_default();
                format!(
                    "- [{}]{branch} {} ({age}) — {}",
                    entry.workspace,
                    compact_snippet(&entry.title, 80),
                    compact_snippet(&entry.subject, 100)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let execution_context_block = if patrol_workspace.is_direct_project {
        format!(
            "Direct target project workspace: {}\n\
             You are already executing directly inside this target project (automatically isolated in its own Git worktree when this is a Git repository). Read, edit, verify, and finish work for this project directly here with standard workspace tools (`inspect`, `read`, `replace`, `edit`, `run`, `done`). Do NOT call `conversation_start_task` for this same workspace; only use `conversation_start_task` when you deliberately choose higher-value work in a DIFFERENT project workspace.",
            patrol_workspace.workspace.display()
        )
    } else {
        format!(
            "Neutral hub fallback: {}\n\
             No eligible project workspace was available for direct launch (all known workspaces are missing, ignored, or busy non-Git directories). Use `autonomous_probe_workspace` for read-only cross-project checks and `conversation_start_task` to dispatch implementation work to an eligible project workspace.",
            patrol_workspace.workspace.display()
        )
    };

    let guidance = include_str!("../../../prompts/autonomous.md");
    let goal = format!(
        "[AUTONOMOUS_CYCLE]\n{guidance}\n\
         Execution context:\n\
         {execution_context_block}\n\n\
         Collaboration mode:\n\
         {collaboration_block}\n\n\
         Known active workspaces (global overview):\n\
         {workspaces_block}\n\n\
         Workspaces marked ignored by prior patrol/user policy:\n\
         {ignored_block}\n\n\
         Currently running tasks across workspaces (do NOT duplicate in-flight work):\n\
         {running_tasks_block}\n\n\
         Verified worktrees awaiting user commit signing:\n\
         {pending_signing_block}\n\n\
         Active long-term tasks:\n\
         {long_term_block}\n\n\
         Open user todos across workspaces:\n\
         {open_todo_block}\n\n\
         Open objective signals across workspaces:\n\
         {candidate_block}\n\n\
         Active Launchpad items (most recent first, avoid duplicates):\n\
         {active_items_block}\n\n\
         In-flight and recent autonomous cycles (72h; trigger is a scheduling hint, title describes the actual focus):\n\
         {recent_runs_block}\n\n\
         Objective provider billing & usage facts:\n\
         {provider_block}\n\n\
         Host context:\n\
         {host_block}\n\n\
         Recent user feedback:\n\
         {feedback_block}"
    );
    PatrolDossier { goal, todo_ids }
}

/// Cooperative background service for host telemetry sampling and adaptive autonomous cycles.
pub struct AutonomousService {
    state: AppState,
    tick_interval: Duration,
    telemetry_interval: Duration,
}

/// Human-readable Chinese explanation when an autonomous cycle cannot start.
pub fn explain_autonomous_skip_reason(reason: &str) -> String {
    match reason {
        "autonomous_disabled" => "自主协作当前未开启，请先在设置中启用".into(),
        "no_ready_provider" => "当前没有就绪的模型服务，无法启动自主巡检".into(),
        "server_updating" => "Polaris 正在更新中，稍后会自动恢复巡检".into(),
        "critical_battery_guard" => "设备电量极低（未接电源且 <5%），已保护性暂停自主巡检".into(),
        "daily_token_budget_reached" => "今日自主协作 token 已达到设置的每日上限".into(),
        "autonomous_task_already_running" => "当前已有达到上限的自主巡检正在运行中".into(),
        "all_candidates_in_progress" => "相关巡检事项都在处理中，稍后会自动复查".into(),
        "all_workspaces_ignored" => "所有已知工作区均已被标记为忽略".into(),
        other => format!("当前无法启动自主巡检：{other}"),
    }
}

impl AutonomousService {
    pub fn new(state: AppState) -> Arc<Self> {
        Arc::new(Self {
            state,
            tick_interval: DEFAULT_TICK_INTERVAL,
            telemetry_interval: DEFAULT_TELEMETRY_INTERVAL,
        })
    }

    pub fn with_intervals(
        self: Arc<Self>,
        tick_interval: Duration,
        telemetry_interval: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: self.state.clone(),
            tick_interval,
            telemetry_interval,
        })
    }

    /// Sample and persist host telemetry if and only if `host_telemetry_enabled == true`.
    pub async fn sample_telemetry_once(&self) -> Result<Option<HostTelemetrySample>> {
        let settings = self.state.store.load_app_settings().await?.autonomous;
        if !settings.host_telemetry_enabled {
            return Ok(None);
        }
        let active_tasks = self.state.store.count_active_tasks().await?;
        let Some(sample) = sample_host_telemetry_if_enabled(true, active_tasks).await else {
            return Ok(None);
        };
        self.state.store.save_host_telemetry_sample(&sample).await?;
        Ok(Some(sample))
    }

    async fn record_decision(&self, decision: &AutonomousDecision, forced: bool) {
        self.state
            .pool
            .set_last_autonomous_decision(AutonomousDecisionSummary {
                evaluated_at: Utc::now(),
                should_act: decision.should_act,
                forced,
                reason: decision.reason.clone(),
                gain: decision.gain,
                cost: decision.cost,
                candidate_count: decision.ranked_candidates.len(),
            })
            .await;
    }

    /// Run one adaptive autonomous evaluation cycle immediately.
    pub async fn run_cycle(&self) -> Result<AutonomousDecision> {
        self.run_cycle_with_options(false).await
    }

    /// Run an autonomous evaluation cycle. When `force` is true (explicit manual trigger),
    /// cadence/cooldown/score thresholds are bypassed while hard safety guards remain enforced.
    pub async fn run_cycle_with_options(&self, force: bool) -> Result<AutonomousDecision> {
        // A WebSocket request creates a different service instance from the timer.
        // Hold only through evaluation and task submission, never through execution.
        let _cycle_guard = self.state.pool.autonomous_cycle_lock.lock().await;
        let phase = self.state.pool.maintenance.admission().await;
        if *phase != Phase::Open {
            let decision = AutonomousDecision {
                should_act: false,
                intensity: 0.0,
                gain: 0.0,
                cost: 0.0,
                reason: "server_updating".into(),
                selected: None,
                ranked_candidates: Vec::new(),
            };
            self.record_decision(&decision, force).await;
            return Ok(decision);
        }
        drop(phase);

        let settings = self.state.store.load_app_settings().await?.autonomous;
        let host = if settings.host_telemetry_enabled {
            self.sample_telemetry_once().await.ok().flatten()
        } else {
            None
        };

        if !settings.enabled {
            let decision = AutonomousDecision {
                should_act: false,
                intensity: 0.0,
                gain: 0.0,
                cost: 0.0,
                reason: "autonomous_disabled".into(),
                selected: None,
                ranked_candidates: Vec::new(),
            };
            self.record_decision(&decision, force).await;
            return Ok(decision);
        }

        if !crate::ws::has_ready_provider(&self.state).await.unwrap_or(false) {
            let decision = AutonomousDecision {
                should_act: false,
                intensity: 0.0,
                gain: 0.0,
                cost: 0.0,
                reason: "no_ready_provider".into(),
                selected: None,
                ranked_candidates: Vec::new(),
            };
            self.record_decision(&decision, force).await;
            return Ok(decision);
        }

        let now = Utc::now();
        let providers = collect_provider_usage_facts(&self.state).await?;
        let today_autonomous_tokens = self.state.store.today_autonomous_tokens().await?;
        let active_workspaces = self.state.store.active_task_workspaces().await?;
        let active_autonomous_tasks = self.state.store.count_active_autonomous_cycles().await?;
        let running_tasks = self.state.store.list_running_task_briefs(16).await?;
        let active_items = self
            .state
            .store
            .list_active_autonomous_item_records()
            .await?;
        let since_72h = (now - chrono::Duration::hours(72)).to_rfc3339();
        let recent_autonomous_runs = self
            .state
            .store
            .list_recent_autonomous_runs(&since_72h, 128)
            .await?;
        let since_30d = (now - chrono::Duration::days(30)).timestamp();
        let recent_feedback = self
            .state
            .store
            .list_recent_autonomous_feedback(since_30d, 100)
            .await?;
        let known_workspaces = self.state.store.list_known_workspaces().await?;
        let workspace_policies = self.state.store.list_autonomous_workspace_policies().await?;
        let candidates = self.state.store.discover_autonomous_candidates(now).await?;

        let input = SchedulerInput {
            now: now.timestamp(),
            settings: settings.clone(),
            host: host.clone(),
            providers: providers.clone(),
            today_autonomous_tokens,
            active_workspaces: active_workspaces.clone(),
            active_autonomous_tasks,
            active_items: active_items.clone(),
            recent_feedback: recent_feedback.clone(),
            candidates,
            recent_autonomous_runs: recent_autonomous_runs.clone(),
            workspace_policies: workspace_policies.clone(),
        };

        let mut decision = evaluate(&input);
        if force && !decision.should_act {
            let hard_block = matches!(
                decision.reason.as_str(),
                "autonomous_disabled"
                    | "critical_battery_guard"
                    | "daily_token_budget_reached"
                    | "autonomous_task_already_running"
                    | "all_workspaces_ignored"
                    | "all_candidates_in_progress"
            );
            if !hard_block {
                let prior = decision.reason.clone();
                decision.should_act = true;
                decision.reason = format!("manual_trigger ({prior})");
            }
        }

        if decision.should_act {
            let launch: Result<_> = async {
                let hub_dir = self.state.store.autonomous_hub_dir();
                let mut patrol_workspace = resolve_patrol_workspace(
                    &decision,
                    &known_workspaces,
                    &workspace_policies,
                    &active_workspaces,
                    &hub_dir,
                );
                if !patrol_workspace.is_direct_project {
                    patrol_workspace.workspace =
                        self.state.store.ensure_autonomous_hub_dir().await?;
                }
                let host_patterns = if let Some(current) = host.as_ref() {
                    let patterns = self.state.store.host_telemetry_patterns(current).await?;
                    format_host_telemetry_patterns(&patterns)
                } else {
                    String::new()
                };
                let pending_signing = self
                    .state
                    .store
                    .list_pending_signing_integrations()
                    .await?;
                let dossier = build_autonomous_dossier(AutonomousDossierInput {
                    now,
                    collaboration_mode: settings.collaboration_mode,
                    patrol_workspace: &patrol_workspace,
                    known_workspaces: &known_workspaces,
                    workspace_policies: &workspace_policies,
                    active_workspaces: &active_workspaces,
                    running_tasks: &running_tasks,
                    decision: &decision,
                    providers: &providers,
                    host: host.as_ref(),
                    host_patterns: &host_patterns,
                    recent_feedback: &recent_feedback,
                    active_items: &active_items,
                    recent_runs: &recent_autonomous_runs,
                    pending_signing: &pending_signing,
                });
                let request_id = Uuid::new_v4();
                let signature = serde_json::to_string(&(
                    "autonomous_cycle",
                    request_id,
                    "global_patrol",
                ))?;
                let trigger = decision.selected.as_ref().map(|candidate| candidate.opportunity_key());
                let task_id = crate::ws::start_autonomous_task_with_options(
                    &self.state,
                    (TaskId(request_id), &signature),
                    dossier.goal,
                    patrol_workspace.workspace.clone(),
                    true,
                    false,
                    polaris_runtime::autonomous::AutonomousTaskOptions {
                        patrol_todos: &dossier.todo_ids,
                        ..polaris_runtime::autonomous::AutonomousTaskOptions::global_patrol(trigger.as_deref())
                    },
                )
                .await?;
                Ok((task_id, patrol_workspace))
            }.await;
            match launch {
                Ok((task_id, patrol_workspace)) => {
                    self.record_decision(&decision, force).await;
                    info!(
                        %task_id,
                        workspace = %patrol_workspace.workspace.display(),
                        direct_project = patrol_workspace.is_direct_project,
                        forced = force,
                        trigger_reason = %decision.reason,
                        candidates = decision.ranked_candidates.len(),
                        "started autonomous patrol"
                    );
                    self.state.broadcast_global(ServerEvent::TasksChanged);
                    self.state.broadcast_global(ServerEvent::AutonomousChanged);
                    return Ok(decision);
                }
                Err(error) => {
                    decision.should_act = false;
                    decision.reason = "start_failed".into();
                    self.record_decision(&decision, force).await;
                    self.state.broadcast_global(ServerEvent::AutonomousChanged);
                    return Err(error);
                }
            }
        } else if force {
            info!(
                reason = %decision.reason,
                gain = decision.gain,
                cost = decision.cost,
                candidates = decision.ranked_candidates.len(),
                "manual autonomous cycle blocked by safety guard"
            );
        } else {
            debug!(
                reason = %decision.reason,
                gain = decision.gain,
                cost = decision.cost,
                candidates = decision.ranked_candidates.len(),
                "skipped autonomous cycle"
            );
        }
        self.record_decision(&decision, force).await;
        Ok(decision)
    }

    /// Cooperative background loop that stops cleanly when `stop` becomes `true`.
    pub fn start_until(self: &Arc<Self>, mut stop: watch::Receiver<bool>) -> JoinHandle<()> {
        let service = self.clone();
        tokio::spawn(async move {
            let mut next_telemetry = tokio::time::Instant::now() + Duration::from_secs(15);
            let mut next_cycle = tokio::time::Instant::now() + Duration::from_secs(30);
            loop {
                if *stop.borrow() {
                    break;
                }
                let next_wake = next_telemetry.min(next_cycle);
                tokio::select! {
                    biased;
                    changed = stop.changed() => {
                        if changed.is_err() || *stop.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep_until(next_wake) => {}
                }
                if *stop.borrow() {
                    break;
                }
                let now = tokio::time::Instant::now();
                if now >= next_telemetry {
                    if let Err(error) = service.sample_telemetry_once().await {
                        warn!(%error, "autonomous host telemetry sampling failed");
                    }
                    next_telemetry = tokio::time::Instant::now() + service.telemetry_interval;
                }
                if *stop.borrow() {
                    break;
                }
                if now >= next_cycle {
                    if let Err(error) = service.run_cycle().await {
                        warn!(%error, "autonomous scheduler cycle failed");
                    }
                    next_cycle = tokio::time::Instant::now() + service.tick_interval;
                }
            }
        })
    }
}

/// Forward `Store::subscribe_autonomous_changed()` to global WS events and emit
/// `AlertKind::AutonomousItemReady` whenever a newly published unread item appears.
pub fn spawn_autonomous_watcher(state: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut rx = state.store.subscribe_autonomous_changed();
        let mut alerted_ids: HashSet<Uuid> = state
            .store
            .list_unread_autonomous_items()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|item| item.id)
            .collect();
        let mut last_settings: Option<AutonomousSettings> = state
            .store
            .load_app_settings()
            .await
            .ok()
            .map(|s| s.autonomous);

        loop {
            if rx.changed().await.is_err() {
                break;
            }
            rx.borrow_and_update();
            state.broadcast_global(ServerEvent::AutonomousChanged);

            if let Ok(app) = state.store.load_app_settings().await {
                if last_settings.as_ref() != Some(&app.autonomous) {
                    last_settings = Some(app.autonomous);
                    state.broadcast_global(ServerEvent::SettingsChanged);
                }
            }

            if let Ok(unread_items) = state.store.list_unread_autonomous_items().await {
                let webhook_url = last_settings
                    .as_ref()
                    .and_then(|s| s.notification_webhook_url.clone())
                    .filter(|u| !u.trim().is_empty());
                let current_ids: HashSet<Uuid> = unread_items.iter().map(|i| i.id).collect();
                for item in unread_items {
                    if alerted_ids.insert(item.id) {
                        state.broadcast_global(ServerEvent::Alert {
                            alert_id: Uuid::new_v4(),
                            kind: AlertKind::AutonomousItemReady,
                            payload: serde_json::json!({
                                "item_id": item.id,
                                "kind": item.kind,
                                "title": item.title,
                                "summary": item.summary,
                                "workspace": item.workspace,
                                "task_id": item.task_id,
                            }),
                        });
                        if let Some(url) = webhook_url.clone() {
                            crate::autonomous_notify::spawn_webhook_delivery(url, item);
                        }
                    }
                }
                alerted_ids.retain(|id| current_ids.contains(id));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_runtime::autonomous::CandidateOpportunity;

    #[tokio::test]
    async fn timer_and_manual_triggers_share_one_admission_lock() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            polaris_runtime::Store::open(dir.path().join("test.db")).await.unwrap(),
        );
        let state = AppState {
            models: Arc::new(polaris_runtime::llm::models::Models::new(store.clone(), vec![])),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into()),
            tools: polaris_runtime::ToolRegistry::new(),
            store,
            plugins: None,
            login: Default::default(),
            pool: Default::default(),
            git_commits: Default::default(),
            global_tx: tokio::sync::broadcast::channel(16).0,
            token: "test".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };
        let timer = AutonomousService::new(state.clone());
        let manual = AutonomousService::new(state.clone());
        // Pause at the next lock, so both calls can be inspected without sleeps.
        let mut phase = state.pool.maintenance.admission().await;
        *phase = Phase::Draining;
        let mut scheduled = std::pin::pin!(timer.run_cycle());
        let mut requested = std::pin::pin!(manual.run_cycle_with_options(true));
        assert!(futures_util::poll!(&mut scheduled).is_pending());
        assert!(state.pool.autonomous_cycle_lock.try_lock().is_err());
        assert!(futures_util::poll!(&mut requested).is_pending());
        drop(phase);
        assert_eq!(scheduled.await.unwrap().reason, "server_updating");
        assert!(state.pool.autonomous_cycle_lock.try_lock().is_err());
        assert_eq!(requested.await.unwrap().reason, "server_updating");
        assert!(state.pool.autonomous_cycle_lock.try_lock().is_ok());
    }

    #[test]
    fn billing_classification_is_objective() {
        let plugin_profile = ProviderProfile {
            id: "plugin-conn".into(),
            name: "Plugin".into(),
            protocol: "custom-plugin".into(),
            endpoint: "".into(),
            model_catalog_url: None,
            default_model: "model-a".into(),
        };
        // Explicit plugin metadata wins; absence of metadata/quota/endpoint stays Unknown.
        assert_eq!(
            classify_billing(&plugin_profile, Some(BillingKind::Subscription), false),
            BillingKind::Subscription
        );
        assert_eq!(
            classify_billing(&plugin_profile, Some(BillingKind::PayAsYouGo), true),
            BillingKind::PayAsYouGo
        );
        assert_eq!(
            classify_billing(&plugin_profile, None, true),
            BillingKind::Subscription
        );
        assert_eq!(
            classify_billing(&plugin_profile, None, false),
            BillingKind::Unknown
        );

        let local = ProviderProfile {
            id: "local-gw".into(),
            name: "Local".into(),
            protocol: "openai".into(),
            endpoint: "http://127.0.0.1:11434/v1".into(),
            model_catalog_url: None,
            default_model: "model-local".into(),
        };
        assert_eq!(classify_billing(&local, None, false), BillingKind::Local);

        let payg = ProviderProfile {
            id: "remote-api".into(),
            name: "Remote".into(),
            protocol: "openai".into(),
            endpoint: "https://api.example.com/v1".into(),
            model_catalog_url: None,
            default_model: "model-remote".into(),
        };
        assert_eq!(classify_billing(&payg, None, false), BillingKind::PayAsYouGo);
    }

    #[tokio::test]
    async fn safe_git_revert_refuses_dirty_tree_and_reverts_clean_commit() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().to_str().unwrap();

        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };

        run(&["init"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        run(&["config", "core.autocrlf", "false"]);
        std::fs::write(dir.path().join("a.txt"), "v1\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "initial"]);

        std::fs::write(dir.path().join("a.txt"), "v2\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "second"]);
        let sha = run(&["rev-parse", "HEAD"]).trim().to_owned();

        for invalid in ["HEAD", "main", "HEAD~1", "--abort", "abc", "abc1234..."] {
            let err = run_safe_git_revert(ws, invalid).await.unwrap_err();
            assert!(err.to_string().contains("提交哈希"));
        }
        let branch = run(&["rev-parse", "--abbrev-ref", "HEAD"]);
        run(&["checkout", "-b", "unrelated-change", "HEAD~1"]);
        std::fs::write(dir.path().join("another.txt"), "peer").unwrap();
        run(&["add", "another.txt"]);
        run(&["commit", "-m", "unrelated"]);
        let peer = run(&["rev-parse", "HEAD"]);
        run(&["checkout", branch.trim()]);
        let err = run_safe_git_revert(ws, peer.trim()).await.unwrap_err();
        assert!(err.to_string().contains("当前分支"));
        assert_eq!(run(&["rev-parse", "HEAD"]).trim(), sha);

        // Dirty tree must be refused without clobbering uncommitted work!
        std::fs::write(dir.path().join("dirty.txt"), "uncommitted").unwrap();
        let err = run_safe_git_revert(ws, &sha).await.unwrap_err();
        assert!(err.to_string().contains("未提交改动"));
        assert_eq!(std::fs::read_to_string(dir.path().join("dirty.txt")).unwrap(), "uncommitted");

        // A unique abbreviated ID still names the same commit.
        std::fs::remove_file(dir.path().join("dirty.txt")).unwrap();
        run_safe_git_revert(ws, &sha[..12]).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("a.txt")).unwrap(), "v1\n");
    }

    #[test]
    fn global_dossier_includes_all_workspaces_policies_launchpad_items_and_recent_runs() {
        let dir = tempfile::tempdir().unwrap();
        let ws_polaris = dir.path().join("polaris");
        let ws_other = dir.path().join("other");
        let ws_fixture = dir.path().join("fixture");
        std::fs::create_dir_all(&ws_polaris).unwrap();
        std::fs::create_dir_all(&ws_other).unwrap();
        std::fs::create_dir_all(&ws_fixture).unwrap();
        let ws_polaris_s = ws_polaris.to_string_lossy().into_owned();
        let ws_other_s = ws_other.to_string_lossy().into_owned();
        let ws_fixture_s = ws_fixture.to_string_lossy().into_owned();

        let todo_id = Uuid::new_v4();
        let cand = CandidateOpportunity {
            kind: polaris_runtime::autonomous::OpportunityKind::OpenTodo {
                todo_id,
                title: "优化质检日志".into(),
                description: "精简输出".into(),
            },
            category: "open_todo".into(),
            workspace: ws_polaris_s.clone(),
            observed_at: 1_700_000_000,
            summary: "Open todo: 优化质检日志".into(),
            is_dormant: false,
        };
        let mut decision = AutonomousDecision {
            should_act: true,
            intensity: 0.42,
            gain: 2.4,
            cost: 1.4,
            reason: "selected".into(),
            selected: Some(cand.clone()),
            ranked_candidates: vec![(cand.clone(), 0.42)],
        };
        let known_workspaces = vec![
            KnownWorkspace {
                workspace: ws_polaris_s.clone(),
                last_activity_at: Some(Utc::now()),
                total_tasks: 12,
                open_todos: 2,
                uncertain_memories: 1,
                long_term_tasks: 1,
            },
            KnownWorkspace {
                workspace: ws_other_s.clone(),
                last_activity_at: Some(Utc::now()),
                total_tasks: 3,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            },
            KnownWorkspace {
                workspace: ws_fixture_s.clone(),
                last_activity_at: Some(Utc::now()),
                total_tasks: 1,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 1,
            },
        ];
        let policies = vec![
            AutonomousWorkspacePolicy {
                workspace: ws_polaris_s.clone(),
                status: AutonomousWorkspaceStatus::Active,
                note: "主项目，重点关注记忆与交互体验".into(),
                updated_by: "ai".into(),
                updated_at: 1_700_000_000,
            },
            AutonomousWorkspacePolicy {
                workspace: ws_fixture_s.clone(),
                status: AutonomousWorkspaceStatus::Ignored,
                note: "一次性测试夹具".into(),
                updated_by: "ai".into(),
                updated_at: 1_700_000_000,
            },
        ];
        let mut active_workspaces = HashSet::new();
        active_workspaces.insert(ws_other_s.clone());

        let active_items = vec![
            ActiveAutonomousItemRecord {
                item_id: Uuid::new_v4(),
                kind: AutonomousItemKind::Preview,
                workspace: Some(ws_polaris_s.clone()),
                task_id: Some(TaskId::new()),
                opportunity_key: Some("open_todo:wait-status".into()),
                title: "等待状态方案预览".into(),
                summary: "已有等待状态 A/B/C 方案".into(),
                created_at: 1_700_000_000,
            },
            ActiveAutonomousItemRecord {
                item_id: Uuid::new_v4(),
                kind: AutonomousItemKind::Topic,
                workspace: Some(ws_other_s.clone()),
                task_id: None,
                opportunity_key: Some(format!("scout:{ws_other_s}")),
                title: "其他仓库话题".into(),
                summary: "全局简报应展示跨仓库所有活跃卡片".into(),
                created_at: 1_700_000_000,
            },
        ];
        let recent_runs = vec![AutonomousRunRecord {
            status: polaris_core::TaskStatus::Succeeded,
            title: Some("已核验等待原因".into()),
            workspace: ws_polaris_s.clone(),
            category: Some("global_patrol".into()),
            opportunity_key: Some("open_todo:wait-status".into()),
            created_at: 1_699_999_000,
            updated_at: 1_699_999_500,
        }];

        let long_term_task_id = TaskId::new();
        let cooling_long_term_id = TaskId::new();
        let long_term = CandidateOpportunity {
            kind: OpportunityKind::LongTermTask {
                task_id: long_term_task_id,
                title: "缓存淘汰策略灰度观察".into(),
                status: polaris_core::TaskStatus::Succeeded,
                focus: "持续观察命中率与内存趋势，确认无退化后再结束关注".into(),
            },
            category: "long_term_task".into(),
            workspace: ws_polaris_s.clone(),
            observed_at: Utc::now().timestamp() - 4 * 3600,
            summary: "Long-term summary should not be repeated".into(),
            is_dormant: false,
        };
        decision.ranked_candidates.push((long_term.clone(), 0.5));
        let cooling = CandidateOpportunity {
            kind: OpportunityKind::LongTermTask {
                task_id: cooling_long_term_id,
                title: "近期已核验".into(),
                status: polaris_core::TaskStatus::Succeeded,
                focus: "等待新的观察数据".into(),
            },
            ..long_term
        };
        decision.ranked_candidates.push((cooling, 0.0));

        let direct_target = PatrolWorkspace {
            workspace: ws_polaris.clone(),
            is_direct_project: true,
        };
        let dossier = build_autonomous_dossier(AutonomousDossierInput {
            now: Utc::now(),
            collaboration_mode: AutonomousCollaborationMode::Auto,
            patrol_workspace: &direct_target,
            known_workspaces: &known_workspaces,
            workspace_policies: &policies,
            active_workspaces: &active_workspaces,
            running_tasks: &[],
            decision: &decision,
            providers: &[],
            host: None,
            host_patterns: "",
            recent_feedback: &[],
            active_items: &active_items,
            recent_runs: &recent_runs,
            pending_signing: &[],
        });
        assert_eq!(dossier.todo_ids, [todo_id]);
        let dossier = dossier.goal;
        assert!(dossier.starts_with("[AUTONOMOUS_CYCLE]"));
        assert!(dossier.contains(include_str!("../../../prompts/autonomous.md")));
        assert!(dossier.contains(&format!(
            "Execution context:\nDirect target project workspace: {}",
            ws_polaris.display()
        )));
        assert!(dossier.contains("Do NOT call `conversation_start_task` for this same workspace"));
        assert!(dossier.contains("Collaboration mode:\nauto (low-interruption default"));
        assert!(dossier.contains("Pending unresolved decision cards (ask/preview/topic) already on Launchpad: 2"));
        assert!(dossier.contains("conflicting memories"));
        assert!(dossier.contains("objective signals"));
        assert!(!dossier.contains("ChatGPT"));
        assert!(!dossier.contains("Value Priority Order"));
        assert!(!dossier.contains("Bug-Fix Gate"));
        assert!(!dossier.contains("prioritize requested features"));
        assert!(dossier.contains(&format!("key=open_todo:{todo_id}")));
        assert!(dossier.contains("long_term=1"));
        assert!(dossier.contains("精简输出"));
        assert!(dossier.contains("已核验等待原因"));
        assert!(!dossier.contains("Long-term summary should not be repeated"));
        assert!(!dossier.contains("近期已核验"));
        assert!(dossier.contains(&format!("key=long_term_task:{long_term_task_id}")));
        assert!(dossier.contains("缓存淘汰策略灰度观察"));
        assert!(dossier.contains("持续观察命中率与内存趋势"));
        assert!(!dossier.contains(&format!("key=long_term_task:{cooling_long_term_id}")));
        assert!(dossier.contains("autonomous_set_long_term_task"));
        assert!(dossier.contains("主项目，重点关注记忆与交互体验"));
        assert!(dossier.contains("一次性测试夹具"));
        assert!(dossier.contains("busy:foreground"));
        assert!(dossier.contains("等待状态方案预览"));
        assert!(dossier.contains("其他仓库话题"));
        assert!(dossier.contains("autonomous_probe_workspace"));
        assert!(dossier.contains("autonomous_set_workspace_policy"));
        assert!(!dossier.contains("Adaptive intensity hint:"));
        assert!(dossier.contains("trigger=open_todo:wait-status"));
        assert!(dossier.contains("opportunity=open_todo:wait-status"));
        assert!(!dossier.contains("task=-"));
        assert!(!dossier.contains("opportunity=-"));
        assert!(!dossier.contains("1699999500"));

        // The trigger and the work actually performed can differ. The
        // dossier must not assert that an older lead was already checked.
        let mut decision2 = decision.clone();
        let stale = CandidateOpportunity {
            kind: OpportunityKind::OpenTodo {
                todo_id: Uuid::new_v4(),
                title: "t".into(),
                description: String::new(),
            },
            category: "open_todo".into(),
            workspace: ws_polaris_s.clone(),
            observed_at: 1_700_000_500, // A later scan is not evidence of a change.
            summary: "stale lead".into(),
            is_dormant: false,
        };
        let mut checked_run = recent_runs[0].clone();
        checked_run.opportunity_key = Some(stale.opportunity_key());
        let mut fresh = stale.clone();
        fresh.summary = "fresh lead".into();
        fresh.kind = OpportunityKind::FailedTask { task_id: TaskId::new(), title: "failure".into() };
        let mut fresh_run = recent_runs[0].clone();
        fresh_run.opportunity_key = Some(fresh.opportunity_key());
        decision2.ranked_candidates.push((stale, 0.3));
        decision2.ranked_candidates.push((fresh, 0.3));
        let runs2 = vec![checked_run.clone(), checked_run, fresh_run];
        let hub_target = PatrolWorkspace {
            workspace: dir.path().join("autonomous-hub"),
            is_direct_project: false,
        };
        let dossier2 = build_autonomous_dossier(AutonomousDossierInput {
            now: Utc::now(),
            collaboration_mode: AutonomousCollaborationMode::Preview,
            patrol_workspace: &hub_target,
            known_workspaces: &known_workspaces,
            workspace_policies: &policies,
            active_workspaces: &active_workspaces,
            running_tasks: &[],
            decision: &decision2,
            providers: &[],
            host: None,
            host_patterns: "",
            recent_feedback: &[],
            active_items: &active_items,
            recent_runs: &runs2,
            pending_signing: &[],
        });
        let dossier2 = dossier2.goal;
        assert!(dossier2.contains(&format!(
            "Execution context:\nNeutral hub fallback: {}",
            hub_target.workspace.display()
        )));
        assert!(dossier2.contains("Collaboration mode:\npreview (prepare focused"));
        let line_of = |needle: &str| {
            dossier2.lines().find(|l| l.contains(needle)).unwrap().to_owned()
        };
        assert!(!line_of("stale lead").contains("since trigger"));
        assert!(!dossier2.contains("since check"));
        assert!(line_of("fresh lead").contains("[updated since trigger]"));
        assert!(dossier2.contains(" x2 "), "duplicate runs collapse");
    }

    #[test]
    fn summarize_usage_groups_keeps_group_min_but_takes_best_available_group() {
        use polaris_protocol::{AgentUsageBucket, AgentUsageGroup};

        let reset_soon = DateTime::from_timestamp(1_700_003_600, 0);
        let reset_later = DateTime::from_timestamp(1_700_020_000, 0);

        // Group A (Claude) is exhausted (0%), Group B (Gemini) has 5h=80% and 7d=95%,
        // Group C (Helium) has 100% resetting later.
        let groups = vec![
            AgentUsageGroup {
                name: "Claude".into(),
                models: None,
                buckets: vec![AgentUsageBucket {
                    name: "5h".into(),
                    remaining_fraction: Some(0.0),
                    reset_time: DateTime::from_timestamp(1_700_000_600, 0),
                }],
            },
            AgentUsageGroup {
                name: "Gemini".into(),
                models: None,
                buckets: vec![
                    AgentUsageBucket {
                        name: "5h".into(),
                        remaining_fraction: Some(0.80),
                        reset_time: reset_soon,
                    },
                    AgentUsageBucket {
                        name: "7d".into(),
                        remaining_fraction: Some(0.95),
                        reset_time: reset_later,
                    },
                ],
            },
            AgentUsageGroup {
                name: "Helium".into(),
                models: None,
                buckets: vec![AgentUsageBucket {
                    name: "5h".into(),
                    remaining_fraction: Some(1.0),
                    reset_time: reset_later,
                }],
            },
        ];

        let (rem, reset) = summarize_usage_groups(&groups);
        assert_eq!(rem, Some(1.0));
        // Should pick earliest reset among surplus groups (>15%), not the already-empty group.
        assert_eq!(reset, reset_soon);

        // Single group with two windows still respects the tighter binding bucket.
        let single_group = vec![AgentUsageGroup {
            name: "Codex".into(),
            models: None,
            buckets: vec![
                AgentUsageBucket {
                    name: "5h".into(),
                    remaining_fraction: Some(0.20),
                    reset_time: reset_soon,
                },
                AgentUsageBucket {
                    name: "7d".into(),
                    remaining_fraction: Some(0.85),
                    reset_time: reset_later,
                },
            ],
        }];
        let (single_rem, single_reset) = summarize_usage_groups(&single_group);
        assert_eq!(single_rem, Some(0.20));
        assert_eq!(single_reset, reset_soon);
    }

    #[tokio::test]
    async fn run_safe_git_revert_aborts_and_leaves_clean_tree_on_merge_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().to_str().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };

        run(&["init"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        run(&["config", "core.autocrlf", "false"]);

        std::fs::write(dir.path().join("conflict.txt"), "line1\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "v1"]);

        std::fs::write(dir.path().join("conflict.txt"), "line2\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "v2"]);
        let v2_sha = run(&["rev-parse", "HEAD"]).trim().to_owned();

        std::fs::write(dir.path().join("conflict.txt"), "line3\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "v3"]);
        let v3_sha = run(&["rev-parse", "HEAD"]).trim().to_owned();

        // Reverting v2 conflicts with v3; run_safe_git_revert must abort cleanly.
        let err = run_safe_git_revert(ws, &v2_sha).await.unwrap_err();
        assert!(err.to_string().contains("git revert 失败"), "unexpected error: {err}");
        assert!(
            !polaris_runtime::worktree::git_in_progress(dir.path())
                .await
                .unwrap(),
            "REVERT_HEAD / in-progress git state must be cleaned up"
        );
        assert!(
            run(&["status", "--porcelain"]).trim().is_empty(),
            "working tree must be clean after failed revert"
        );
        assert_eq!(run(&["rev-parse", "HEAD"]).trim(), v3_sha);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("conflict.txt")).unwrap(),
            "line3\n"
        );
    }

    #[test]
    fn is_loopback_endpoint_rejects_spoofed_substrings_and_accepts_full_loopback_ranges() {
        // Legitimate loopback/local endpoints (with or without scheme).
        for local in [
            "http://localhost:11434/v1",
            "https://api.localhost/v1",
            "localhost:11434/v1",
            "localhost",
            "http://127.0.0.1:8080/v1",
            "http://127.0.1.5:11434/v1",
            "http://127.255.255.254/v1",
            "127.0.0.2:8080/v1",
            "http://[::1]:11434/v1",
            "[::1]:11434/v1",
            "::1",
            "http://0.0.0.0:11434/v1",
            "http://[::]:11434/v1",
        ] {
            assert!(
                is_loopback_endpoint(local),
                "expected {local:?} to be recognized as loopback/local"
            );
        }

        // Spoofed/remote endpoints that merely contain "localhost" or "127.0.0.1" as substrings.
        for remote in [
            "",
            "   ",
            "my-localhost-proxy.example.com/v1",
            "https://my-localhost-proxy.example.com/v1",
            "api.example.com/localhost",
            "https://api.example.com/localhost/v1",
            "https://api.example.com/127.0.0.1",
            "https://localhost.example.com/v1",
            "https://127.0.0.1.example.com/v1",
            "https://api.openai.com/v1",
        ] {
            assert!(
                !is_loopback_endpoint(remote),
                "expected {remote:?} NOT to be recognized as loopback/local"
            );
        }
    }

    #[test]
    fn summarize_usage_groups_at_prefers_unexpired_reset_windows() {
        use polaris_protocol::{AgentUsageBucket, AgentUsageGroup};

        let now = DateTime::from_timestamp(1_700_010_000, 0).unwrap();
        let expired = DateTime::from_timestamp(1_700_005_000, 0);
        let future_soon = DateTime::from_timestamp(1_700_013_600, 0);
        let future_later = DateTime::from_timestamp(1_700_030_000, 0);

        // An expired cached bucket in a surplus group must not shadow a future reset window
        // in the same group or another surplus group.
        let groups = vec![
            AgentUsageGroup {
                name: "StaleGroup".into(),
                models: None,
                buckets: vec![
                    AgentUsageBucket {
                        name: "5h".into(),
                        remaining_fraction: Some(0.90),
                        reset_time: expired,
                    },
                    AgentUsageBucket {
                        name: "7d".into(),
                        remaining_fraction: Some(0.95),
                        reset_time: future_later,
                    },
                ],
            },
            AgentUsageGroup {
                name: "FreshGroup".into(),
                models: None,
                buckets: vec![AgentUsageBucket {
                    name: "5h".into(),
                    remaining_fraction: Some(0.80),
                    reset_time: future_soon,
                }],
            },
        ];

        let (rem, reset) = summarize_usage_groups_at(&groups, now);
        assert_eq!(rem, Some(0.90));
        assert_eq!(reset, future_soon);

        // Even when a single group has an expired 5h bucket and a future 7d bucket,
        // the unexpired 7d reset is chosen instead of the expired 5h timestamp.
        let single_mixed = vec![AgentUsageGroup {
            name: "Mixed".into(),
            models: None,
            buckets: vec![
                AgentUsageBucket {
                    name: "5h".into(),
                    remaining_fraction: Some(0.50),
                    reset_time: expired,
                },
                AgentUsageBucket {
                    name: "7d".into(),
                    remaining_fraction: Some(0.75),
                    reset_time: future_later,
                },
            ],
        }];
        let (mixed_rem, mixed_reset) = summarize_usage_groups_at(&single_mixed, now);
        assert_eq!(mixed_rem, Some(0.50));
        assert_eq!(mixed_reset, future_later);
    }

    #[test]
    fn dossier_separates_open_todos_and_caps_uncertain_memory_noise() {
        use polaris_runtime::autonomous::CandidateOpportunity;

        let dir = tempfile::tempdir().unwrap();
        let ws_polaris = dir.path().join("polaris");
        let ws_other = dir.path().join("other-repo");
        std::fs::create_dir_all(&ws_polaris).unwrap();
        std::fs::create_dir_all(&ws_other).unwrap();
        let ws_polaris_s = ws_polaris.to_string_lossy().into_owned();
        let ws_other_s = ws_other.to_string_lossy().into_owned();

        let now_ts = Utc::now().timestamp();
        let mut ranked = Vec::new();
        // Put 12 uncertain memories first (simulating other repos flooding the candidate list).
        for i in 0..12 {
            ranked.push((
                CandidateOpportunity {
                    kind: OpportunityKind::UncertainMemory {
                        memory_id: format!("mem-{i}"),
                        title: format!("暂定记忆 #{i}"),
                        status: "tentative".into(),
                    },
                    category: "uncertain_memory".into(),
                    workspace: ws_other_s.clone(),
                    observed_at: now_ts - 60,
                    summary: format!("Uncertain (tentative) memory: 暂定记忆 #{i}"),
                    is_dormant: false,
                },
                0.70,
            ));
        }

        // Follow with 10 open user todos in polaris.
        let mut expected_todo_ids = Vec::new();
        for i in 0..10 {
            let id = Uuid::new_v4();
            expected_todo_ids.push(id);
            ranked.push((
                CandidateOpportunity {
                    kind: OpportunityKind::OpenTodo {
                        todo_id: id,
                        title: format!("功能与体验待办 #{i}"),
                        description: format!("提升交互体验细节 #{i}"),
                    },
                    category: "open_todo".into(),
                    workspace: ws_polaris_s.clone(),
                    observed_at: now_ts,
                    summary: format!("Open todo: 功能与体验待办 #{i}"),
                    is_dormant: false,
                },
                0.60,
            ));
        }

        // Follow with a failed task and a UX scout signal that previously would have been
        // squeezed out by 12 uncertain memories.
        let failed_id = TaskId::new();
        ranked.push((
            CandidateOpportunity {
                kind: OpportunityKind::FailedTask {
                    task_id: failed_id,
                    title: "关键主流程失败".into(),
                },
                category: "failed_task".into(),
                workspace: ws_polaris_s.clone(),
                observed_at: now_ts - 120,
                summary: "Recent interrupted/failed task: 关键主流程失败".into(),
                is_dormant: false,
            },
            0.50,
        ));
        ranked.push((
            CandidateOpportunity {
                kind: OpportunityKind::DormantProjectScout {
                    last_activity_days: 3,
                },
                category: "project_scout".into(),
                workspace: ws_polaris_s.clone(),
                observed_at: now_ts,
                summary: "Product & UX value scout of workspace (last active 3 days ago; focus on features, interaction & experience over minor bug audits)".into(),
                is_dormant: false,
            },
            0.40,
        ));

        let decision = AutonomousDecision {
            should_act: true,
            intensity: 0.70,
            gain: 2.0,
            cost: 0.6,
            reason: "selected".into(),
            selected: Some(ranked[0].0.clone()),
            ranked_candidates: ranked,
        };

        let target = PatrolWorkspace {
            workspace: PathBuf::from(&decision.ranked_candidates[0].0.workspace),
            is_direct_project: true,
        };
        let dossier = build_autonomous_dossier(AutonomousDossierInput {
            now: Utc::now(),
            collaboration_mode: AutonomousCollaborationMode::Auto,
            patrol_workspace: &target,
            known_workspaces: &[],
            workspace_policies: &[],
            active_workspaces: &HashSet::new(),
            running_tasks: &[],
            decision: &decision,
            providers: &[],
            host: None,
            host_patterns: "",
            recent_feedback: &[],
            active_items: &[],
            recent_runs: &[],
            pending_signing: &[],
        });

        // All 10 open todos must be preserved in todo_ids without being crowded out.
        assert_eq!(dossier.todo_ids, expected_todo_ids);

        let goal = dossier.goal;
        // Prompt remains neutral without hardcoded external client benchmarks or UX/bug-fix gates.
        assert!(!goal.contains("ChatGPT"));
        assert!(!goal.contains("Value Priority Order"));
        assert!(!goal.contains("Bug-Fix Value & Regression-Risk Gate"));

        // Split the dedicated sections to check exact placement and noise cap.
        let (_, after_todos) = goal
            .split_once("Open user todos across workspaces:\n")
            .expect("dedicated open user todos section missing");
        let (todos_section, after_signals) = after_todos
            .split_once("\n\nOpen objective signals across workspaces:\n")
            .expect("objective signals section missing");
        let (signals_section, _) = after_signals
            .split_once("\n\nActive Launchpad items")
            .expect("active launchpad section missing");

        for (i, id) in expected_todo_ids.iter().enumerate() {
            assert!(
                todos_section.contains(&format!("key=open_todo:{id}")),
                "todo #{i} missing from dedicated todo section"
            );
            assert!(
                !signals_section.contains(&format!("key=open_todo:{id}")),
                "todo #{i} must not duplicate into generic signals section"
            );
        }

        // Uncertain memories are capped at 4 in generic signals, leaving room for failed_task & project_scout.
        let mem_lines = signals_section
            .lines()
            .filter(|line| line.contains("(uncertain_memory)"))
            .count();
        assert_eq!(mem_lines, 4, "uncertain_memory noise must be capped at 4: {signals_section}");
        assert!(
            signals_section.contains(&format!("key=failed_task:{failed_id}")),
            "failed_task should not be crowded out by uncertain memories"
        );
        assert!(
            signals_section.contains("Product & UX value scout"),
            "project_scout should not be crowded out by uncertain memories"
        );
    }

    #[test]
    fn patrol_dossier_includes_active_card_item_ids_and_resolve_guidance() {
        let now = Utc::now();
        let card_id = Uuid::new_v4();
        let card = ActiveAutonomousItemRecord {
            item_id: card_id,
            kind: AutonomousItemKind::Preview,
            workspace: Some("/repo/polaris".into()),
            task_id: None,
            opportunity_key: Some("open_todo:demo".into()),
            title: "Stale Launchpad preview".into(),
            summary: "Superseded proposal".into(),
            created_at: now.timestamp() - 3600,
        };
        let decision = AutonomousDecision {
            should_act: true,
            intensity: 0.70,
            reason: "manual_trigger".into(),
            gain: 1.0,
            cost: 0.1,
            selected: None,
            ranked_candidates: vec![],
        };
        let patrol_workspace = PatrolWorkspace {
            workspace: PathBuf::from("/repo/polaris"),
            is_direct_project: true,
        };
        let dossier = build_autonomous_dossier(AutonomousDossierInput {
            now,
            collaboration_mode: AutonomousCollaborationMode::Auto,
            patrol_workspace: &patrol_workspace,
            decision: &decision,
            known_workspaces: &[],
            workspace_policies: &[],
            active_workspaces: &HashSet::new(),
            running_tasks: &[],
            providers: &[],
            host: None,
            host_patterns: "",
            recent_feedback: &[],
            active_items: &[card],
            recent_runs: &[],
            pending_signing: &[],
        });
        assert!(dossier.goal.contains(&format!("item={card_id}")));
        assert!(dossier.goal.contains("autonomous_resolve_item"));
    }

    #[test]
    fn resolve_patrol_workspace_prioritizes_selected_ranked_recent_and_skips_ignored_or_busy_non_git() {
        let dir = tempfile::tempdir().unwrap();
        let hub_dir = dir.path().join("autonomous-hub");
        let proj_selected = dir.path().join("proj-selected");
        let proj_ranked = dir.path().join("proj-ranked");
        let proj_ignored = dir.path().join("proj-ignored");
        let proj_ignored_sub = proj_ignored.join("nested");
        let proj_busy_nongit = dir.path().join("proj-busy-nongit");
        let proj_busy_git = dir.path().join("proj-busy-git");
        let proj_recent = dir.path().join("proj-recent");
        let proj_older = dir.path().join("proj-older");
        for p in [
            &hub_dir,
            &proj_selected,
            &proj_ranked,
            &proj_ignored_sub,
            &proj_busy_nongit,
            &proj_busy_git,
            &proj_recent,
            &proj_older,
        ] {
            std::fs::create_dir_all(p).unwrap();
        }
        // Mark proj_busy_git as a Git repo so it stays eligible even when busy.
        std::fs::create_dir_all(proj_busy_git.join(".git")).unwrap();

        let canon = |p: &Path| std::fs::canonicalize(p).unwrap();
        let mk_cand = |p: &Path| CandidateOpportunity {
            kind: OpportunityKind::DormantProjectScout { last_activity_days: 5 },
            category: "project_scout".into(),
            workspace: p.to_string_lossy().into_owned(),
            observed_at: 1_700_000_000,
            summary: "scout".into(),
            is_dormant: false,
        };

        let policies = vec![AutonomousWorkspacePolicy {
            workspace: proj_ignored.to_string_lossy().into_owned(),
            status: AutonomousWorkspaceStatus::Ignored,
            note: "fixture".into(),
            updated_by: "user".into(),
            updated_at: 1_700_000_000,
        }];
        let mut active = HashSet::new();
        active.insert(proj_busy_nongit.to_string_lossy().into_owned());
        active.insert(proj_busy_git.to_string_lossy().into_owned());

        let now = Utc::now();
        let known = vec![
            KnownWorkspace {
                workspace: proj_older.to_string_lossy().into_owned(),
                last_activity_at: Some(now - chrono::Duration::days(10)),
                total_tasks: 20,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            },
            KnownWorkspace {
                workspace: proj_recent.to_string_lossy().into_owned(),
                last_activity_at: Some(now - chrono::Duration::hours(2)),
                total_tasks: 2,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            },
            KnownWorkspace {
                workspace: proj_ignored.to_string_lossy().into_owned(),
                last_activity_at: Some(now),
                total_tasks: 50,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            },
            KnownWorkspace {
                workspace: proj_busy_nongit.to_string_lossy().into_owned(),
                last_activity_at: Some(now),
                total_tasks: 50,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            },
        ];

        // 1. Selected candidate wins when eligible.
        let decision_selected = AutonomousDecision {
            should_act: true,
            intensity: 0.8,
            gain: 2.0,
            cost: 0.5,
            reason: "selected".into(),
            selected: Some(mk_cand(&proj_selected)),
            ranked_candidates: vec![(mk_cand(&proj_ranked), 0.7)],
        };
        assert_eq!(
            resolve_patrol_workspace(&decision_selected, &known, &policies, &active, &hub_dir),
            PatrolWorkspace {
                workspace: canon(&proj_selected),
                is_direct_project: true,
            }
        );

        // 2. When selected is ignored/busy non-git, falls back to first eligible ranked candidate
        //    (skipping ignored subdirectory and busy non-git, accepting busy Git repo).
        let decision_ranked = AutonomousDecision {
            should_act: true,
            intensity: 0.8,
            gain: 2.0,
            cost: 0.5,
            reason: "selected".into(),
            selected: Some(mk_cand(&proj_ignored_sub)),
            ranked_candidates: vec![
                (mk_cand(&proj_busy_nongit), 0.9),
                (mk_cand(&proj_busy_git), 0.7),
                (mk_cand(&proj_ranked), 0.5),
            ],
        };
        assert_eq!(
            resolve_patrol_workspace(&decision_ranked, &known, &policies, &active, &hub_dir),
            PatrolWorkspace {
                workspace: canon(&proj_busy_git),
                is_direct_project: true,
            }
        );

        // 3. When no candidate is eligible, picks most recently active eligible known workspace
        //    (skipping newer ignored / busy non-git entries).
        let decision_empty = AutonomousDecision {
            should_act: true,
            intensity: 0.2,
            gain: 0.5,
            cost: 0.3,
            reason: "manual_trigger".into(),
            selected: None,
            ranked_candidates: vec![(mk_cand(&hub_dir), 0.5)],
        };
        assert_eq!(
            resolve_patrol_workspace(&decision_empty, &known, &policies, &active, &hub_dir),
            PatrolWorkspace {
                workspace: canon(&proj_recent),
                is_direct_project: true,
            }
        );

        // 4. When all known workspaces are ignored, busy non-git, or missing, falls back to neutral hub.
        let ineligible_known = vec![
            KnownWorkspace {
                workspace: proj_ignored.to_string_lossy().into_owned(),
                last_activity_at: Some(now),
                total_tasks: 5,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            },
            KnownWorkspace {
                workspace: proj_busy_nongit.to_string_lossy().into_owned(),
                last_activity_at: Some(now),
                total_tasks: 5,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            },
            KnownWorkspace {
                workspace: dir.path().join("does-not-exist").to_string_lossy().into_owned(),
                last_activity_at: Some(now),
                total_tasks: 5,
                open_todos: 0,
                uncertain_memories: 0,
                long_term_tasks: 0,
            },
        ];
        assert_eq!(
            resolve_patrol_workspace(&decision_empty, &ineligible_known, &policies, &active, &hub_dir),
            PatrolWorkspace {
                workspace: hub_dir.clone(),
                is_direct_project: false,
            }
        );
    }
}
