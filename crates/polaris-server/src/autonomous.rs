//! Server-side autonomous assistance orchestration, objective provider billing facts,
//! onboarding launch, launchpad item actions, and cooperative background scheduling.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use polaris_core::{
    AutonomousDecisionSummary, AutonomousFeedbackKind, AutonomousItem, AutonomousItemKind,
    AutonomousItemStatus, AutonomousSettings, AutonomousSnapshot, BillingKind,
    HostTelemetrySample, ProviderProfile, ProviderUsageFact, TaskId,
};
use polaris_protocol::{AlertKind, PluginKind, ServerEvent};
use polaris_runtime::autonomous::{
    evaluate, is_git_workspace, sample_host_telemetry_if_enabled,
    store::format_host_telemetry_patterns, ActiveAutonomousItemRecord, AutonomousDecision,
    AutonomousRunRecord, AutonomousWorkspacePolicy, AutonomousWorkspaceStatus, KnownWorkspace,
    LongTermTaskRecord, RunningTaskBrief, SchedulerInput,
};
use polaris_runtime::chat::UserMessage;
use tokio::sync::{watch, Mutex};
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
    let Ok(url) = Url::parse(endpoint) else {
        let lower = endpoint.to_ascii_lowercase();
        return lower.contains("localhost") || lower.contains("127.0.0.1") || lower.contains("::1");
    };
    match url.host_str() {
        Some(host) => {
            let h = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
            matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
                || h.ends_with(".localhost")
        }
        None => false,
    }
}

fn classify_billing(profile: &ProviderProfile, plugin_kind: Option<PluginKind>) -> BillingKind {
    if matches!(plugin_kind, Some(PluginKind::Account | PluginKind::Agent)) {
        return BillingKind::Subscription;
    }
    if is_loopback_endpoint(&profile.endpoint) {
        return BillingKind::Local;
    }
    if !profile.endpoint.trim().is_empty() || !profile.protocol.trim().is_empty() {
        return BillingKind::PayAsYouGo;
    }
    BillingKind::Unknown
}

fn item_category(item: &AutonomousItem) -> &'static str {
    match item.kind {
        AutonomousItemKind::Ask => "ask",
        AutonomousItemKind::Preview => "preview",
        AutonomousItemKind::Topic => "topic",
        AutonomousItemKind::Done => "done",
    }
}

/// Build objective `ProviderUsageFact` entries from configured providers, plugin metadata,
/// live agent quota (with short timeout/graceful fallback), and Store 24h/7d stats.
pub async fn collect_provider_usage_facts(state: &AppState) -> Result<Vec<ProviderUsageFact>> {
    let profiles = state.store.list_providers().await?;
    let mut plugin_by_protocol: HashMap<String, (PluginKind, Option<String>)> = HashMap::new();
    if let Some(plugins) = &state.plugins {
        for info in plugins.list().await {
            if let Some(account) = info.manifest.account {
                let desc = (!account.cost_description.trim().is_empty())
                    .then_some(account.cost_description);
                plugin_by_protocol.insert(account.protocol, (info.manifest.kind, desc));
            }
        }
    }

    let mut facts = Vec::with_capacity(profiles.len());
    for profile in profiles {
        let plugin_meta = plugin_by_protocol.get(&profile.protocol);
        let plugin_kind = plugin_meta.map(|(kind, _)| *kind);
        let billing = classify_billing(&profile, plugin_kind);

        let cost_description = plugin_meta
            .and_then(|(_, desc)| desc.clone())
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
/// - Across distinct model groups (e.g. Claude vs Gemini vs Helium), an exhausted
///   bucket in one group must not hide 100% available quota in another group; take
///   the best available group's remaining fraction and prefer the earliest reset
///   time among groups that still have meaningful surplus (>15%).
fn summarize_usage_groups(
    groups: &[polaris_protocol::AgentUsageGroup],
) -> (Option<f64>, Option<DateTime<Utc>>) {
    let mut best_remaining: Option<f64> = None;
    let mut surplus_reset: Option<DateTime<Utc>> = None;
    let mut fallback_reset: Option<DateTime<Utc>> = None;

    for group in groups {
        let mut group_min: Option<f64> = None;
        let mut group_reset: Option<DateTime<Utc>> = None;
        for bucket in &group.buckets {
            if let Some(rem) = bucket.remaining_fraction {
                if rem.is_finite() {
                    let clamped = rem.clamp(0.0, 1.0);
                    group_min = Some(group_min.map_or(clamped, |cur| cur.min(clamped)));
                }
            }
            if let Some(reset) = bucket.reset_time {
                group_reset = Some(group_reset.map_or(reset, |cur| cur.min(reset)));
            }
        }
        if let Some(reset) = group_reset {
            fallback_reset = Some(fallback_reset.map_or(reset, |cur| cur.min(reset)));
        }
        if let Some(rem) = group_min {
            best_remaining = Some(best_remaining.map_or(rem, |cur| cur.max(rem)));
            if rem > 0.15 {
                if let Some(reset) = group_reset {
                    surplus_reset = Some(surplus_reset.map_or(reset, |cur| cur.min(reset)));
                }
            }
        }
    }

    (best_remaining, surplus_reset.or(fallback_reset))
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

    Ok(AutonomousSnapshot {
        settings,
        items,
        needs_onboarding,
        onboarding_task_id,
        host,
        providers,
        today_autonomous_tokens,
        last_decision,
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
             (1) autonomy comfort & whether to preview vs land verified work directly, \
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
         - `autonomous_update_settings`: persist any confirmed subset of (`enabled`, `host_telemetry_enabled`, `onboarding_dismissed`, `launchpad_style`, `daily_token_budget`).\n\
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
        },
    )
    .await
}

fn validate_commit_sha(sha: &str) -> Result<&str> {
    let trimmed = sha.trim();
    ensure!(
        !trimmed.is_empty()
            && trimmed.len() <= 64
            && !trimmed.starts_with('-')
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-')),
        "无效的提交哈希"
    );
    Ok(trimmed)
}

async fn run_safe_git_revert(workspace: &str, commit_sha: &str) -> Result<()> {
    let sha = validate_commit_sha(commit_sha)?;
    let dir = Path::new(workspace);
    ensure!(dir.is_dir(), "项目目录不存在，无法撤销提交");

    // Mechanical safety guardrail: never clobber uncommitted dirty work.
    let status = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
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

    let revert = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["revert", "--no-edit", sha])
        .output()
        .await
        .context("执行 git revert 失败")?;
    if !revert.status.success() {
        let stderr = String::from_utf8_lossy(&revert.stderr);
        let stdout = String::from_utf8_lossy(&revert.stdout);
        bail!(
            "git revert 失败: {} {}",
            stderr.trim(),
            stdout.trim()
        );
    }
    Ok(())
}

/// Record feedback calibration and execute the user's action on an `AutonomousItem`.
/// Returns `(updated_item, optional_started_or_resumed_task_id)`.
pub async fn act_on_autonomous_item(
    state: &AppState,
    id: Uuid,
    action: AutonomousFeedbackKind,
    note: Option<String>,
    request_id: Option<Uuid>,
) -> Result<(AutonomousItem, Option<TaskId>)> {
    let item = state
        .store
        .get_autonomous_item(id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("找不到该自主协作卡片"))?;

    state
        .store
        .record_autonomous_feedback(
            Some(item.id),
            action,
            item_category(&item),
            item.workspace.as_deref(),
        )
        .await?;

    let clean_note = note.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let mut started_task: Option<TaskId> = None;
    let updated = match action {
        AutonomousFeedbackKind::Open => state.store.mark_autonomous_item_read(item.id).await?,
        AutonomousFeedbackKind::Dismiss => {
            state
                .store
                .update_autonomous_item_status(item.id, AutonomousItemStatus::Dismissed, Some(false))
                .await?
        }
        AutonomousFeedbackKind::Accept => {
            let updated = state
                .store
                .update_autonomous_item_status(item.id, AutonomousItemStatus::Accepted, Some(false))
                .await?;

            if item.kind == AutonomousItemKind::Preview {
                let instruction = match clean_note {
                    Some(n) => format!(
                        "用户已在预览卡片「{}」中选择以下方案并确认：\n{n}\n\n请严格按用户的上述选择与说明继续落地实现并验证。",
                        item.title
                    ),
                    None => format!(
                        "用户已接受预览方案「{}」。请按该方案继续落地实现并验证。",
                        item.title
                    ),
                };
                if let Some(tid) = item.task_id {
                    if let Ok((_, task_ws)) = state.store.get_task(tid).await {
                        let hub_with_different_target =
                            state.store.is_autonomous_hub_workspace(&task_ws)
                                && item.workspace.as_deref().is_some_and(|w| {
                                    let trimmed = w.trim();
                                    !trimmed.is_empty()
                                        && !state.store.is_autonomous_hub_workspace(trimmed)
                                        && Path::new(trimmed).is_dir()
                                });
                        if !hub_with_different_target {
                            let admission = state.pool.maintenance.admission().await;
                            ensure!(
                                *admission == Phase::Open,
                                "Polaris 正在更新，请在更新完成后继续任务"
                            );
                            drop(admission);
                            state
                                .store
                                .submit_user_message(UserMessage {
                                    task: tid,
                                    id: request_id.unwrap_or_else(Uuid::new_v4),
                                    content: instruction.clone(),
                                    recipients: Vec::new(),
                                    broadcast: false,
                                    confirmation: None,
                                    private: false,
                                    quote: None,
                                    images: Vec::new(),
                                })
                                .await?;
                            crate::ws::dispatch_chat(state.clone(), tid);
                            started_task = Some(tid);
                        }
                    }
                }
                if started_task.is_none() {
                    if let Some(ws) = item.workspace.as_deref().filter(|w| Path::new(w).is_dir()) {
                        let req = request_id.unwrap_or_else(Uuid::new_v4);
                        let sig = serde_json::to_string(&("accept_preview", item.id, req))?;
                        let goal = format!(
                            "{instruction}\n\n预览摘要：\n{}",
                            item.summary
                        );
                        let tid = crate::ws::start_autonomous_task_with_options(
                            state,
                            (TaskId(req), &sig),
                            goal,
                            PathBuf::from(ws),
                            true,
                            false,
                            polaris_runtime::autonomous::AutonomousTaskOptions {
                                kind: None,
                                category: None,
                                opportunity_key: None,
                                initial_title: Some(item.title.as_str()),
                                display_goal: None,
                            },
                        )
                        .await?;
                        started_task = Some(tid);
                    }
                }
            } else if let (Some(n), Some(tid)) = (clean_note, item.task_id) {
                if state.store.get_task(tid).await.is_ok() {
                    let admission = state.pool.maintenance.admission().await;
                    if *admission == Phase::Open {
                        drop(admission);
                        state
                            .store
                            .submit_user_message(UserMessage {
                                task: tid,
                                id: request_id.unwrap_or_else(Uuid::new_v4),
                                content: n.to_owned(),
                                recipients: Vec::new(),
                                broadcast: false,
                                confirmation: None,
                                private: false,
                                quote: None,
                                images: Vec::new(),
                            })
                            .await?;
                        crate::ws::dispatch_chat(state.clone(), tid);
                        started_task = Some(tid);
                    }
                }
            }
            if let Some(tid) = started_task.or(item.task_id) {
                if started_task.is_some() || item.kind != AutonomousItemKind::Done {
                    let _ = state.store.promote_autonomous_task(tid).await;
                }
                let _ = state
                    .store
                    .resolve_active_autonomous_items_for_task(tid, AutonomousItemStatus::Accepted)
                    .await;
            }
            updated
        }
        AutonomousFeedbackKind::Reply => {
            let reply_text = clean_note.ok_or_else(|| anyhow::anyhow!("回复内容不能为空"))?;
            if let Some(tid) = item.task_id {
                if state.store.get_task(tid).await.is_ok() {
                    let admission = state.pool.maintenance.admission().await;
                    ensure!(
                        *admission == Phase::Open,
                        "Polaris 正在更新，请在更新完成后发送消息"
                    );
                    drop(admission);
                    state
                        .store
                        .submit_user_message(UserMessage {
                            task: tid,
                            id: request_id.unwrap_or_else(Uuid::new_v4),
                            content: reply_text.to_owned(),
                            recipients: Vec::new(),
                            broadcast: false,
                            confirmation: None,
                            private: false,
                            quote: None,
                            images: Vec::new(),
                        })
                        .await?;
                    crate::ws::dispatch_chat(state.clone(), tid);
                    started_task = Some(tid);
                }
            }
            if started_task.is_none() {
                if let Some(ws) = item.workspace.as_deref().filter(|w| Path::new(w).is_dir()) {
                    let req = request_id.unwrap_or_else(Uuid::new_v4);
                    let sig = serde_json::to_string(&("reply_item", item.id, req))?;
                    let goal = format!(
                        "用户在卡片「{}」中回复：\n{reply_text}\n\n卡片摘要：\n{}",
                        item.title, item.summary
                    );
                    let tid = crate::ws::start_autonomous_task_with_options(
                        state,
                        (TaskId(req), &sig),
                        goal,
                        PathBuf::from(ws),
                        true,
                        false,
                        polaris_runtime::autonomous::AutonomousTaskOptions {
                            initial_title: Some(item.title.as_str()),
                            display_goal: Some(reply_text),
                            ..Default::default()
                        },
                    )
                    .await?;
                    started_task = Some(tid);
                }
            }
            let updated = state
                .store
                .update_autonomous_item_status(
                    item.id,
                    AutonomousItemStatus::Accepted,
                    Some(false),
                )
                .await?;
            if let Some(tid) = started_task.or(item.task_id) {
                let _ = state
                    .store
                    .resolve_active_autonomous_items_for_task(
                        tid,
                        AutonomousItemStatus::Accepted,
                    )
                    .await;
            }
            updated
        }
        AutonomousFeedbackKind::Revert => {
            let sha = item
                .commit_sha
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("该卡片没有可撤销的提交哈希"))?;
            let ws = item
                .workspace
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("该卡片缺少工作区路径，无法撤销"))?;
            run_safe_git_revert(ws, sha).await?;
            state
                .store
                .update_autonomous_item_status(item.id, AutonomousItemStatus::Reverted, Some(false))
                .await?
        }
    };

    if matches!(
        action,
        AutonomousFeedbackKind::Accept
            | AutonomousFeedbackKind::Reply
            | AutonomousFeedbackKind::Dismiss
    ) {
        if let Ok(Some(opp_key)) = state.store.autonomous_item_opportunity_key(item.id).await {
            let sibling_status = if action == AutonomousFeedbackKind::Dismiss {
                AutonomousItemStatus::Dismissed
            } else {
                AutonomousItemStatus::Accepted
            };
            if let Ok(siblings) = state
                .store
                .resolve_active_autonomous_items_for_opportunity(
                    &opp_key,
                    Some(item.id),
                    sibling_status,
                )
                .await
            {
                for sibling in siblings {
                    state.broadcast_global(ServerEvent::AutonomousItemUpdated {
                        item: Box::new(sibling),
                    });
                }
            }
        }
    }

    Ok((updated, started_task))
}

/// Resolve any still-active Launchpad items attached to `task_id` once the user
/// directly sends a message to that task, recording reply engagement and broadcasting updates.
pub async fn resolve_active_items_on_user_message(state: &AppState, task_id: TaskId) {
    let resolved = match state
        .store
        .resolve_active_autonomous_items_for_task(task_id, AutonomousItemStatus::Accepted)
        .await
    {
        Ok(items) => items,
        Err(error) => {
            warn!(%error, %task_id, "failed to resolve active autonomous items on user message");
            return;
        }
    };
    if resolved.is_empty() {
        return;
    }
    for item in resolved {
        if let Err(error) = state
            .store
            .record_autonomous_feedback(
                Some(item.id),
                AutonomousFeedbackKind::Reply,
                item_category(&item),
                item.workspace.as_deref(),
            )
            .await
        {
            warn!(%error, item_id = %item.id, "failed to record implicit reply feedback");
        }
        state.broadcast_global(ServerEvent::AutonomousItemUpdated {
            item: Box::new(item),
        });
    }
    state.broadcast_global(ServerEvent::AutonomousChanged);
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
    known_workspaces: &'a [KnownWorkspace],
    workspace_policies: &'a [AutonomousWorkspacePolicy],
    active_workspaces: &'a HashSet<String>,
    running_tasks: &'a [RunningTaskBrief],
    long_term_tasks: &'a [LongTermTaskRecord],
    decision: &'a AutonomousDecision,
    providers: &'a [ProviderUsageFact],
    host: Option<&'a HostTelemetrySample>,
    host_patterns: &'a str,
    recent_feedback: &'a [polaris_runtime::autonomous::AutonomousFeedbackRecord],
    active_items: &'a [ActiveAutonomousItemRecord],
    recent_runs: &'a [AutonomousRunRecord],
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

fn build_autonomous_dossier(input: AutonomousDossierInput<'_>) -> String {
    let AutonomousDossierInput {
        now,
        known_workspaces,
        workspace_policies,
        active_workspaces,
        running_tasks,
        long_term_tasks,
        decision,
        providers,
        host,
        host_patterns,
        recent_feedback,
        active_items,
        recent_runs,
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
        if policy.is_some_and(|p| p.status == AutonomousWorkspaceStatus::Ignored) {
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

    let long_term_lines: Vec<String> = long_term_tasks
        .iter()
        .filter(|lt| {
            if ignored_ws_keys.contains(lt.workspace.as_str()) {
                return false;
            }
            if std::fs::canonicalize(&lt.workspace)
                .ok()
                .is_some_and(|c| ignored_ws_keys.contains(c.to_string_lossy().as_ref()))
            {
                return false;
            }
            Path::new(&lt.workspace).is_dir()
        })
        .take(16)
        .map(|lt| {
            let busy_tag = if active_workspaces.contains(&lt.workspace) {
                " | busy:foreground"
            } else {
                ""
            };
            let focus = if lt.focus.trim().is_empty() {
                "-".to_owned()
            } else {
                compact_snippet(&lt.focus, 160)
            };
            format!(
                "- [{}] task={} ({:?}{} | updated={}) key=long_term_task:{} — {} | focus: {}",
                lt.workspace,
                lt.task_id,
                lt.status,
                busy_tag,
                format_relative_age(now, lt.updated_at),
                lt.task_id,
                compact_snippet(&lt.title, 80),
                focus
            )
        })
        .collect();
    let long_term_block = if long_term_lines.is_empty() {
        "None.".into()
    } else {
        long_term_lines.join("\n")
    };

    let candidate_block = if decision.ranked_candidates.is_empty() {
        "No pending structured signals; you may still probe any workspace freely.".into()
    } else {
        decision
            .ranked_candidates
            .iter()
            .take(12)
            .map(|(c, _)| {
                format!(
                    "- ({}) [{}] key={} — {}{}",
                    c.category,
                    c.workspace,
                    c.opportunity_key(),
                    c.summary,
                    if c.is_dormant { " [dormant]" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let active_items_block = if active_items.is_empty() {
        "None.".into()
    } else {
        active_items
            .iter()
            .take(16)
            .map(|item| {
                let opp = item.opportunity_key.as_deref().unwrap_or("-");
                let task = item
                    .task_id
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| "-".into());
                let ws = item.workspace.as_deref().unwrap_or("global");
                format!(
                    "- [{:?}] [{}] {} (task={}, opportunity={}) — {}",
                    item.kind,
                    ws,
                    compact_snippet(&item.title, 80),
                    task,
                    opp,
                    compact_snippet(&item.summary, 140)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let recent_runs_block = if recent_runs.is_empty() {
        "None in the last 72h.".into()
    } else {
        recent_runs
            .iter()
            .take(12)
            .map(|run| {
                let at = DateTime::from_timestamp(run.updated_at.max(run.created_at), 0)
                    .map(|dt| dt.to_rfc3339())
                    .unwrap_or_else(|| "-".into());
                format!(
                    "- {} [{}] category={} opportunity={}",
                    at,
                    run.workspace,
                    run.category.as_deref().unwrap_or("-"),
                    run.opportunity_key.as_deref().unwrap_or("-")
                )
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
            "Current host snapshot (user opted in): {}\n\nHistorical weekday×hour patterns:\n{}",
            serde_json::to_string(sample).unwrap_or_default(),
            host_patterns
        ),
        None => "Host telemetry is disabled by user setting (not collected).".into(),
    };
    let feedback_block = if recent_feedback.is_empty() {
        "No recent user feedback recorded yet.".into()
    } else {
        recent_feedback
            .iter()
            .take(10)
            .map(|f| {
                format!(
                    "- {:?} category={} workspace={} opportunity={}",
                    f.kind,
                    f.category,
                    f.workspace.as_deref().unwrap_or("-"),
                    f.opportunity_key.as_deref().unwrap_or("-")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "[AUTONOMOUS_CYCLE]\n\
         You are the Global Autonomous Patrol Brain. You are running in a neutral hub and are NOT locked to any single pre-selected directory.\n\
         You have full autonomy to decide which workspace(s) or cross-project topics deserve attention right now, how deeply to act, or whether to finish quietly.\n\n\
         Known active workspaces (global overview):\n\
         {workspaces_block}\n\n\
         Workspaces marked ignored by prior patrol/user policy:\n\
         {ignored_block}\n\n\
         Currently running tasks across workspaces (do NOT duplicate in-flight work):\n\
         {running_tasks_block}\n\n\
         Active long-term tasks requiring proactive patrol attention (multi-stage work or delayed outcomes):\n\
         {long_term_block}\n\n\
         Open objective signals across workspaces (ordered reference pool, NOT a mandatory assignment):\n\
         {candidate_block}\n\n\
         All active Launchpad items across workspaces (do NOT duplicate):\n\
         {active_items_block}\n\n\
         Recent autonomous cycles across all workspaces (last 72h):\n\
         {recent_runs_block}\n\n\
         Objective provider billing & usage facts:\n\
         {provider_block}\n\n\
         Host context:\n\
         {host_block}\n\n\
         Recent user feedback:\n\
         {feedback_block}\n\n\
         Execution guidance:\n\
         - Proactively check active long-term tasks first: inspect their latest conversation state (`conversation_read`) and workspace evidence (`autonomous_probe_workspace`) to see whether remaining stages can advance or delayed effects/metrics/regressions have materialized.\n\
           * If actionable follow-up is ready (and the workspace is not `busy:foreground`), advance it via `conversation_send` into that task or a focused independent task, or surface concrete findings via `autonomous_publish_item` (using `opportunity_key: \"long_term_task:<task_id>\"`).\n\
           * If delayed effects are still soaking/pending, update `focus` via `autonomous_set_long_term_task` when new context appears without spamming duplicate cards.\n\
           * Once all remaining stages and delayed effects are verified, conclude tracking via `autonomous_set_long_term_task` (`task_id`, `enabled: false`).\n\
         - Use `autonomous_probe_workspace` (modes: `overview`, `list`, `search`, `read`) to inspect one or more workspaces read-only before deciding where to invest effort.\n\
         - Use `autonomous_set_workspace_policy` to mark non-project/ephemeral directories (e.g. build/test fixtures, scratch dirs) as `ignored` with a concise reason, or record useful project context notes on `active` workspaces.\n\
         - Weigh value, user preferences/memory, quota surplus, and host state yourself:\n\
           1) For deterministic bugs, CI/test failures, clear efficiency/resource/algorithm improvements without breaking behavior, or requirements already clearly known from user memory/feedback: dispatch a focused independent task into that workspace via `conversation_start_task` (`use_memory: true`), verify its completion via `conversation_await_task`, and either publish a concise `done` card (with `workspace`, `opportunity_key`, and `commit_sha` if committed) or keep subtle verified hygiene as a clean commit trace.\n\
           2) For new feature ideas, UX/UI trade-offs, or changes where user preference is still uncertain: publish an interactive `preview` or `topic` card via `autonomous_publish_item` (always include `workspace`, optional `opportunity_key` for deduplication, `quick_replies`, and `data-polaris-choice=\"...\"` in `preview_html`).\n\
           3) For Git repositories marked `busy:foreground (git worktree isolated)`, `conversation_start_task` automatically runs in an isolated temporary Git worktree and linearly integrates clean commits back without touching foreground edits — so foreground activity alone does not forbid starting independent work on a different topic. Never mutate a non-Git workspace marked `busy:foreground`, and never clobber uncommitted dirty files in a shared checkout.\n\
           4) When subscription/local quota is abundant (especially approaching `resets_at`) and valuable open todos, UX/memory improvements, or verified fixes exist, prefer making concrete progress rather than exiting empty-handed.\n\
         - Do NOT duplicate work already covered by a currently running task, an active Launchpad item, or a recent patrol unless concrete new evidence emerged.\n\
         - If nothing worthwhile needs action right now, finish concisely without noisy interruptions."
    )
}

/// Cooperative background service for host telemetry sampling and adaptive autonomous cycles.
pub struct AutonomousService {
    state: AppState,
    tick_interval: Duration,
    telemetry_interval: Duration,
    cycle_lock: Mutex<()>,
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
            cycle_lock: Mutex::new(()),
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
            cycle_lock: Mutex::new(()),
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
        let _cycle_guard = self.cycle_lock.lock().await;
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
        let long_term_tasks = self
            .state
            .store
            .list_active_long_term_tasks(None, 32)
            .await?;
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
            );
            if !hard_block {
                let prior = decision.reason.clone();
                decision.should_act = true;
                decision.reason = format!("manual_trigger ({prior})");
            }
        }

        self.record_decision(&decision, force).await;

        if decision.should_act {
            let hub_dir = self.state.store.ensure_autonomous_hub_dir().await?;
            let host_patterns = if settings.host_telemetry_enabled {
                let patterns = self.state.store.host_telemetry_patterns().await?;
                format_host_telemetry_patterns(&patterns)
            } else {
                String::new()
            };
            let dossier = build_autonomous_dossier(AutonomousDossierInput {
                now,
                known_workspaces: &known_workspaces,
                workspace_policies: &workspace_policies,
                active_workspaces: &active_workspaces,
                running_tasks: &running_tasks,
                long_term_tasks: &long_term_tasks,
                decision: &decision,
                providers: &providers,
                host: host.as_ref(),
                host_patterns: &host_patterns,
                recent_feedback: &recent_feedback,
                active_items: &active_items,
                recent_runs: &recent_autonomous_runs,
            });
            let request_id = Uuid::new_v4();
            let signature = serde_json::to_string(&(
                "autonomous_cycle",
                request_id,
                "global_patrol",
            ))?;
            match crate::ws::start_autonomous_task_with_options(
                &self.state,
                (TaskId(request_id), &signature),
                dossier,
                hub_dir.clone(),
                true,
                false,
                polaris_runtime::autonomous::AutonomousTaskOptions {
                    kind: Some(polaris_runtime::autonomous::AUTONOMOUS_KIND_CYCLE),
                    category: Some("global_patrol"),
                    opportunity_key: None,
                    initial_title: None,
                    display_goal: Some(""),
                },
            )
            .await
            {
                Ok(task_id) => {
                    info!(
                        %task_id,
                        hub = %hub_dir.display(),
                        forced = force,
                        trigger_reason = %decision.reason,
                        candidates = decision.ranked_candidates.len(),
                        "spawned global autonomous patrol brain"
                    );
                    self.state.broadcast_global(ServerEvent::TasksChanged);
                    self.state.broadcast_global(ServerEvent::AutonomousChanged);
                }
                Err(error) => {
                    warn!(%error, hub = %hub_dir.display(), "failed to start global autonomous patrol task");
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

    #[test]
    fn billing_classification_is_objective() {
        let sub = ProviderProfile {
            id: "codex".into(),
            name: "Codex".into(),
            protocol: "codex".into(),
            endpoint: "".into(),
            model_catalog_url: None,
            default_model: "gpt-5".into(),
        };
        assert_eq!(
            classify_billing(&sub, Some(PluginKind::Agent)),
            BillingKind::Subscription
        );
        assert_eq!(
            classify_billing(&sub, Some(PluginKind::Account)),
            BillingKind::Subscription
        );

        let local = ProviderProfile {
            id: "ollama".into(),
            name: "Ollama".into(),
            protocol: "openai".into(),
            endpoint: "http://127.0.0.1:11434/v1".into(),
            model_catalog_url: None,
            default_model: "qwen".into(),
        };
        assert_eq!(classify_billing(&local, None), BillingKind::Local);

        let payg = ProviderProfile {
            id: "openai".into(),
            name: "OpenAI".into(),
            protocol: "openai".into(),
            endpoint: "https://api.openai.com/v1".into(),
            model_catalog_url: None,
            default_model: "gpt-5".into(),
        };
        assert_eq!(classify_billing(&payg, None), BillingKind::PayAsYouGo);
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

        // Dirty tree must be refused without clobbering uncommitted work!
        std::fs::write(dir.path().join("dirty.txt"), "uncommitted").unwrap();
        let err = run_safe_git_revert(ws, &sha).await.unwrap_err();
        assert!(err.to_string().contains("未提交改动"));
        assert_eq!(std::fs::read_to_string(dir.path().join("dirty.txt")).unwrap(), "uncommitted");

        // Clean tree reverts cleanly.
        std::fs::remove_file(dir.path().join("dirty.txt")).unwrap();
        run_safe_git_revert(ws, &sha).await.unwrap();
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
        let decision = AutonomousDecision {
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
            workspace: ws_polaris_s.clone(),
            category: Some("global_patrol".into()),
            opportunity_key: Some("open_todo:wait-status".into()),
            created_at: 1_699_999_000,
            updated_at: 1_699_999_500,
        }];

        let long_term_task_id = TaskId::new();
        let ignored_long_term_id = TaskId::new();
        let long_term_tasks = vec![
            LongTermTaskRecord {
                task_id: long_term_task_id,
                workspace: ws_polaris_s.clone(),
                title: "缓存淘汰策略灰度观察".into(),
                status: polaris_core::TaskStatus::Succeeded,
                focus: "持续观察命中率与内存趋势，确认无退化后再结束关注".into(),
                updated_at: Utc::now() - chrono::Duration::hours(4),
                task_updated_at: Utc::now() - chrono::Duration::hours(4),
            },
            LongTermTaskRecord {
                task_id: ignored_long_term_id,
                workspace: ws_fixture_s.clone(),
                title: "夹具长期任务".into(),
                status: polaris_core::TaskStatus::Succeeded,
                focus: "不应出现在活跃长期任务列表中".into(),
                updated_at: Utc::now() - chrono::Duration::hours(2),
                task_updated_at: Utc::now() - chrono::Duration::hours(2),
            },
        ];

        let dossier = build_autonomous_dossier(AutonomousDossierInput {
            now: Utc::now(),
            known_workspaces: &known_workspaces,
            workspace_policies: &policies,
            active_workspaces: &active_workspaces,
            running_tasks: &[],
            long_term_tasks: &long_term_tasks,
            decision: &decision,
            providers: &[],
            host: None,
            host_patterns: "",
            recent_feedback: &[],
            active_items: &active_items,
            recent_runs: &recent_runs,
        });
        assert!(dossier.contains("Global Autonomous Patrol Brain"));
        assert!(dossier.contains(&format!("key=open_todo:{todo_id}")));
        assert!(dossier.contains("long_term=1"));
        assert!(dossier.contains(&format!("key=long_term_task:{long_term_task_id}")));
        assert!(dossier.contains("缓存淘汰策略灰度观察"));
        assert!(dossier.contains("持续观察命中率与内存趋势"));
        assert!(!dossier.contains(&format!("key=long_term_task:{ignored_long_term_id}")));
        assert!(dossier.contains("autonomous_set_long_term_task"));
        assert!(dossier.contains("主项目，重点关注记忆与交互体验"));
        assert!(dossier.contains("一次性测试夹具"));
        assert!(dossier.contains("busy:foreground"));
        assert!(dossier.contains("等待状态方案预览"));
        assert!(dossier.contains("其他仓库话题"));
        assert!(dossier.contains("autonomous_probe_workspace"));
        assert!(dossier.contains("autonomous_set_workspace_policy"));
        assert!(!dossier.contains("Adaptive intensity hint:"));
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
}
