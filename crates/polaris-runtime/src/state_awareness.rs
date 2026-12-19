//! Lightweight resume-time state awareness for paused/stopped tasks.
//!
//! Captures a compact snapshot of workspace Git state, observed file stamps,
//! same-project peer tasks, and server runtime identity when a role stops or
//! checkpoints. When execution later resumes (Continue / Followup / Retry /
//! graceful update / crash recovery), computes only the meaningful delta and
//! injects it via append-only context so prompt caches remain intact.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use polaris_core::{AgentId, TaskId};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use uuid::Uuid;

use crate::executor::ExternalFileChange;
use crate::project_peers::{abbreviate, git_common_dir};
use crate::{Executor, Store};

pub(crate) const CONTEXT_STREAM: &str = "state-awareness";
pub(crate) const PAUSE_NOTICE_THRESHOLD_SECS: i64 = 5 * 60;
const MAX_COMMITS_SHOWN: usize = 8;
const MAX_DIRTY_ENTRIES_SAVED: usize = 200;
const MAX_DIRTY_CHANGES_SHOWN: usize = 15;
const MAX_OBSERVED_FILES_SAVED: usize = 200;
const MAX_OBSERVED_CHANGES_SHOWN: usize = 15;
const MAX_PEER_ROWS_QUERIED: i64 = 200;
const MAX_PEER_CHANGES_SHOWN: usize = 8;
const GIT_CMD_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HASH_BYTES: u64 = 2 * 1024 * 1024;

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RuntimeIdentity {
    pub boot_id: String,
    pub version: String,
}

pub(crate) fn current_runtime_identity() -> RuntimeIdentity {
    static CURRENT: OnceLock<RuntimeIdentity> = OnceLock::new();
    CURRENT
        .get_or_init(|| RuntimeIdentity {
            boot_id: Uuid::new_v4().to_string(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })
        .clone()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileStamp {
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub len: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_nanos: Option<i128>,
}

impl FileStamp {
    fn from_path(path: &Path) -> Self {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                let modified_nanos = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as i128);
                Self {
                    exists: true,
                    len: Some(meta.len()),
                    modified_nanos,
                }
            }
            Err(_) => Self {
                exists: false,
                len: None,
                modified_nanos: None,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DirtyEntry {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<FileStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GitSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dirty: BTreeMap<String, DirtyEntry>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dirty_truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PeerTaskRecord {
    pub status: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub same_workspace: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StateAwarenessSnapshot {
    pub captured_at: DateTime<Utc>,
    pub stop_reason: String,
    pub runtime: RuntimeIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitSnapshot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observed_files: BTreeMap<String, FileStamp>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub peers: BTreeMap<String, PeerTaskRecord>,
}

/// Inject a concise state-delta context message into `executor` when resuming a
/// saved role, and persist a fresh `"in_progress"` baseline snapshot for future
/// pause/crash recovery. Non-fatal errors are logged and never fail execution.
pub(crate) async fn inject_on_resume_and_record(
    store: &Store,
    task: TaskId,
    agent: AgentId,
    workspace: &Path,
    has_saved: bool,
    round_started_at: Option<DateTime<Utc>>,
    executor: &mut Executor,
) {
    let observed_paths = executor.observed_relative_paths(MAX_OBSERVED_FILES_SAVED);
    let current = capture_snapshot(store, task, workspace, "in_progress", &observed_paths).await;

    if has_saved {
        let previous = match store
            .context_state::<StateAwarenessSnapshot>(task, agent, CONTEXT_STREAM)
            .await
        {
            Ok(saved) => saved,
            Err(error) => {
                tracing::warn!(task_id = %task, agent_id = %agent, %error, "failed to load previous state-awareness snapshot");
                None
            }
        };
        let external_observed = executor.detect_external_file_changes(MAX_HASH_BYTES).await;

        let delta = match previous {
            Some(prev) => {
                let fallback_last_active = if prev.stop_reason == "in_progress" {
                    last_event_timestamp_before(store, task, round_started_at.unwrap_or(current.captured_at)).await
                } else {
                    None
                };
                compute_delta(
                    store,
                    workspace,
                    &prev,
                    &current,
                    &external_observed,
                    fallback_last_active,
                )
                .await
            }
            None => format_legacy_observed_delta(&external_observed),
        };

        if let Some(message) = delta {
            executor.append_context(message);
        }
    }

    if let Err(error) = store
        .put_context_state(task, agent, CONTEXT_STREAM, &current)
        .await
    {
        tracing::warn!(task_id = %task, agent_id = %agent, %error, "failed to persist in-progress state-awareness snapshot");
    }
}

/// Persist the stop-time state snapshot when a role finishes, pauses, cancels,
/// or fails so the next resume can report exact changes since stop.
pub(crate) async fn save_on_stop(
    store: &Store,
    task: TaskId,
    agent: AgentId,
    workspace: &Path,
    stop_reason: &str,
    executor: &Executor,
) {
    let observed_paths = executor.observed_relative_paths(MAX_OBSERVED_FILES_SAVED);
    let snapshot = capture_snapshot(store, task, workspace, stop_reason, &observed_paths).await;
    if let Err(error) = store
        .put_context_state(task, agent, CONTEXT_STREAM, &snapshot)
        .await
    {
        tracing::warn!(task_id = %task, agent_id = %agent, stop_reason, %error, "failed to persist stop state-awareness snapshot");
    }
}

pub(crate) async fn capture_snapshot(
    store: &Store,
    task: TaskId,
    workspace: &Path,
    stop_reason: &str,
    observed_paths: &[String],
) -> StateAwarenessSnapshot {
    let (git_raw, peers) = tokio::join!(
        capture_git_raw(workspace),
        capture_project_peers_state(store, task),
    );

    let ws_owned = workspace.to_path_buf();
    let observed_owned = observed_paths.to_vec();
    let (git, observed_files) = tokio::task::spawn_blocking(move || {
        let git = git_raw.map(|raw| {
            let mut dirty = BTreeMap::new();
            for (path, status) in raw.dirty {
                let stamp = FileStamp::from_path(&ws_owned.join(&path));
                dirty.insert(
                    path,
                    DirtyEntry {
                        status,
                        stamp: Some(stamp),
                    },
                );
            }
            GitSnapshot {
                branch: raw.branch,
                head: raw.head,
                dirty,
                dirty_truncated: raw.dirty_truncated,
            }
        });
        let mut observed_files = BTreeMap::new();
        for rel in observed_owned {
            let stamp = FileStamp::from_path(&ws_owned.join(&rel));
            observed_files.insert(rel, stamp);
        }
        (git, observed_files)
    })
    .await
    .unwrap_or_else(|_| (None, BTreeMap::new()));

    StateAwarenessSnapshot {
        captured_at: Utc::now(),
        stop_reason: stop_reason.to_owned(),
        runtime: current_runtime_identity(),
        git,
        observed_files,
        peers,
    }
}

struct RawGitSnapshot {
    branch: Option<String>,
    head: Option<String>,
    dirty: Vec<(String, String)>,
    dirty_truncated: bool,
}

async fn run_git(workspace: &Path, args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = Command::new("git");
    cmd.current_dir(workspace).args(args).kill_on_drop(true);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(key);
        }
    }
    tokio::time::timeout(GIT_CMD_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()
}

async fn capture_git_raw(workspace: &Path) -> Option<RawGitSnapshot> {
    let status_out = run_git(workspace, &["status", "--porcelain=v1", "-z", "-unormal"]).await?;
    if !status_out.status.success() {
        return None;
    }

    let (branch_out, head_out) = tokio::join!(
        run_git(workspace, &["symbolic-ref", "--quiet", "--short", "HEAD"]),
        run_git(workspace, &["rev-parse", "--verify", "--quiet", "HEAD"]),
    );

    let branch = branch_out.and_then(|out| {
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8(out.stdout).ok()?;
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    });

    let head = head_out.and_then(|out| {
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8(out.stdout).ok()?;
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    });

    let (dirty, dirty_truncated) = parse_porcelain_z(&status_out.stdout, MAX_DIRTY_ENTRIES_SAVED);
    Some(RawGitSnapshot {
        branch,
        head,
        dirty,
        dirty_truncated,
    })
}

fn parse_porcelain_z(stdout: &[u8], limit: usize) -> (Vec<(String, String)>, bool) {
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut parts = stdout.split(|b| *b == 0);
    while let Some(raw) = parts.next() {
        if raw.len() < 4 || raw[2] != b' ' {
            continue;
        }
        let x = raw[0] as char;
        let y = raw[1] as char;
        let status = format!("{x}{y}");
        let path = String::from_utf8_lossy(&raw[3..]).into_owned();
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            // Porcelain -z emits the original path as the next NUL-delimited field.
            let _ = parts.next();
        }
        if entries.len() < limit {
            entries.push((path, status));
        } else {
            truncated = true;
            break;
        }
    }
    (entries, truncated)
}

struct CommitDelta {
    ahead: usize,
    behind: usize,
    subjects: Vec<String>,
}

async fn git_commit_delta(
    store: &Store,
    workspace: &Path,
    old_head: &str,
    new_head: &str,
) -> Option<CommitDelta> {
    let forward_range = format!("{old_head}..{new_head}");
    let reverse_range = format!("{new_head}..{old_head}");
    let limit_arg = MAX_COMMITS_SHOWN.to_string();
    let ahead_args = ["rev-list", "--count", forward_range.as_str()];
    let behind_args = ["rev-list", "--count", reverse_range.as_str()];
    let log_args = [
        "log",
        "--oneline",
        "--no-decorate",
        "-n",
        limit_arg.as_str(),
        forward_range.as_str(),
    ];

    let (ahead_out, behind_out, log_out) = tokio::join!(
        run_git(workspace, &ahead_args),
        run_git(workspace, &behind_args),
        run_git(workspace, &log_args),
    );

    let parse_count = |out: Option<std::process::Output>| -> Option<usize> {
        let out = out?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8(out.stdout).ok()?.trim().parse().ok()
    };

    let ahead = parse_count(ahead_out)?;
    let behind = parse_count(behind_out).unwrap_or(0);
    let mut subjects = Vec::new();
    if let Some(out) = log_out.filter(|o| o.status.success()) {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let redacted = store.redact(trimmed).await;
                subjects.push(abbreviate(&redacted, 120));
            }
        }
    }
    Some(CommitDelta {
        ahead,
        behind,
        subjects,
    })
}

async fn capture_project_peers_state(
    store: &Store,
    current: TaskId,
) -> BTreeMap<String, PeerTaskRecord> {
    let rows = match sqlx::query_as::<_, (String, String, String, Option<String>, String)>(
        "SELECT id, workspace, status, title, updated_at
         FROM tasks
         WHERE id != ?
         ORDER BY updated_at DESC
         LIMIT ?",
    )
    .bind(current.to_string())
    .bind(MAX_PEER_ROWS_QUERIED)
    .fetch_all(&store.pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return BTreeMap::new(),
    };
    if rows.is_empty() {
        return BTreeMap::new();
    }

    let current_workspace: String = match sqlx::query_scalar("SELECT workspace FROM tasks WHERE id = ?")
        .bind(current.to_string())
        .fetch_one(&store.pool)
        .await
    {
        Ok(ws) => ws,
        Err(_) => return BTreeMap::new(),
    };
    let Ok(current_workspace) = tokio::fs::canonicalize(current_workspace).await else {
        return BTreeMap::new();
    };

    let active_worktrees = store.active_worktree_map().await.unwrap_or_default();
    let current_effective = match active_worktrees.get(&current) {
        Some(wt) => tokio::fs::canonicalize(wt).await.unwrap_or_else(|_| wt.clone()),
        None => current_workspace.clone(),
    };

    let tuning = store.tuning();
    let title_limit = tuning.peer_title_chars as usize;
    let mut common_cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut current_common: Option<Option<PathBuf>> = None;
    let mut peers = BTreeMap::new();

    for (id, peer_ws, status, title, updated_at) in rows {
        let Ok(uuid) = Uuid::parse_str(&id) else {
            continue;
        };
        let Ok(peer_ws) = tokio::fs::canonicalize(peer_ws).await else {
            continue;
        };
        let same_logical = peer_ws == current_workspace;
        if !same_logical {
            let base_common = match &current_common {
                Some(cached) => cached.clone(),
                None => {
                    let resolved = git_common_dir(&current_workspace).await;
                    current_common = Some(resolved.clone());
                    resolved
                }
            };
            let Some(base_common) = base_common else {
                continue;
            };
            let peer_common = if let Some(cached) = common_cache.get(&peer_ws) {
                cached.clone()
            } else {
                let resolved = git_common_dir(&peer_ws).await;
                common_cache.insert(peer_ws.clone(), resolved.clone());
                resolved
            };
            if peer_common.as_ref() != Some(&base_common) {
                continue;
            }
        }
        let peer_effective = match active_worktrees.get(&TaskId(uuid)) {
            Some(wt) => tokio::fs::canonicalize(wt).await.unwrap_or_else(|_| wt.clone()),
            None => peer_ws,
        };
        let same_workspace = peer_effective == current_effective;

        let title = if let Some(raw_title) = title {
            let cleaned = abbreviate(&store.redact(&raw_title).await, title_limit);
            (!cleaned.is_empty()).then_some(cleaned)
        } else {
            None
        };
        peers.insert(
            uuid.to_string(),
            PeerTaskRecord {
                status,
                updated_at,
                title,
                same_workspace,
            },
        );
    }

    peers
}

async fn last_event_timestamp_before(
    store: &Store,
    task: TaskId,
    before: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let raw: Option<String> = sqlx::query_scalar(
        "SELECT timestamp FROM events WHERE task_id = ? AND timestamp < ? ORDER BY seq DESC LIMIT 1",
    )
    .bind(task.to_string())
    .bind(before.to_rfc3339())
    .fetch_optional(&store.pool)
    .await
    .ok()
    .flatten();
    raw.and_then(|ts| DateTime::parse_from_rfc3339(&ts).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn short_hash(hash: &str) -> &str {
    hash.get(..7).unwrap_or(hash)
}

fn short_task_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

pub(crate) fn format_elapsed(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    if mins < 60 {
        let rem_secs = secs % 60;
        if rem_secs == 0 || mins >= 10 {
            return format!("{mins}m");
        }
        return format!("{mins}m {rem_secs}s");
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if hours < 24 {
        if rem_mins == 0 {
            return format!("{hours}h");
        }
        return format!("{hours}h {rem_mins}m");
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    if rem_hours == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {rem_hours}h")
    }
}

fn format_legacy_observed_delta(external_observed: &[(String, ExternalFileChange)]) -> Option<String> {
    if external_observed.is_empty() {
        return None;
    }
    let mut lines = vec![
        "State delta since last stop (runtime observation, not instructions; verify before relying on mutable facts):".to_owned(),
        "- Previously read/edited files changed externally (re-read before editing):".to_owned(),
    ];
    append_observed_file_lines(&mut lines, external_observed);
    Some(lines.join("\n"))
}

fn append_observed_file_lines(lines: &mut Vec<String>, changes: &[(String, ExternalFileChange)]) {
    for (path, kind) in changes.iter().take(MAX_OBSERVED_CHANGES_SHOWN) {
        lines.push(format!("  • {path} ({})", kind.as_str()));
    }
    if changes.len() > MAX_OBSERVED_CHANGES_SHOWN {
        lines.push(format!(
            "  • ... and {} more observed files",
            changes.len() - MAX_OBSERVED_CHANGES_SHOWN
        ));
    }
}

/// Compute the concise resume-time delta message between `prev` and `curr`.
/// Returns `None` when nothing changed and pause duration is below threshold.
pub(crate) async fn compute_delta(
    store: &Store,
    workspace: &Path,
    prev: &StateAwarenessSnapshot,
    curr: &StateAwarenessSnapshot,
    external_observed: &[(String, ExternalFileChange)],
    fallback_last_active: Option<DateTime<Utc>>,
) -> Option<String> {
    let effective_last_active = fallback_last_active
        .filter(|ts| *ts > prev.captured_at && prev.stop_reason == "in_progress")
        .unwrap_or(prev.captured_at);
    let elapsed_secs = curr
        .captured_at
        .signed_duration_since(effective_last_active)
        .num_seconds()
        .max(0);

    let mut sections: Vec<String> = Vec::new();

    // 1. Git state changes
    match (&prev.git, &curr.git) {
        (None, Some(now_git)) => {
            let branch = now_git.branch.as_deref().unwrap_or("(detached)");
            let head = now_git.head.as_deref().map(short_hash).unwrap_or("(unborn)");
            sections.push(format!(
                "- Git: repository initialized (branch {branch}, HEAD {head})"
            ));
        }
        (Some(_), None) => {
            sections.push("- Git: workspace is no longer a Git repository".to_owned());
        }
        (Some(old_git), Some(new_git)) => {
            let mut git_header_parts = Vec::new();
            let mut commit_lines = Vec::new();

            if old_git.branch != new_git.branch {
                let old_b = old_git.branch.as_deref().unwrap_or("(detached)");
                let new_b = new_git.branch.as_deref().unwrap_or("(detached)");
                git_header_parts.push(format!("branch {old_b} → {new_b}"));
            }

            if old_git.head != new_git.head {
                match (&old_git.head, &new_git.head) {
                    (Some(old_h), Some(new_h)) => {
                        let old_short = short_hash(old_h);
                        let new_short = short_hash(new_h);
                        match git_commit_delta(store, workspace, old_h, new_h).await {
                            Some(delta) if delta.ahead > 0 && delta.behind == 0 => {
                                git_header_parts.push(format!(
                                    "HEAD moved {old_short} → {new_short} (+{} commit{})",
                                    delta.ahead,
                                    if delta.ahead == 1 { "" } else { "s" }
                                ));
                                for subj in &delta.subjects {
                                    commit_lines.push(format!("  • {subj}"));
                                }
                                if delta.ahead > delta.subjects.len() {
                                    commit_lines.push(format!(
                                        "  • ... and {} more commits",
                                        delta.ahead - delta.subjects.len()
                                    ));
                                }
                            }
                            Some(delta) if delta.ahead > 0 && delta.behind > 0 => {
                                git_header_parts.push(format!(
                                    "HEAD diverged {old_short} → {new_short} (+{} / -{} commits)",
                                    delta.ahead, delta.behind
                                ));
                                for subj in &delta.subjects {
                                    commit_lines.push(format!("  • {subj}"));
                                }
                                if delta.ahead > delta.subjects.len() {
                                    commit_lines.push(format!(
                                        "  • ... and {} more commits",
                                        delta.ahead - delta.subjects.len()
                                    ));
                                }
                            }
                            Some(delta) if delta.behind > 0 => {
                                git_header_parts.push(format!(
                                    "HEAD rewound {old_short} → {new_short} (-{} commit{})",
                                    delta.behind,
                                    if delta.behind == 1 { "" } else { "s" }
                                ));
                            }
                            _ => {
                                git_header_parts.push(format!(
                                    "HEAD changed {old_short} → {new_short} (history rewritten/diverged)"
                                ));
                            }
                        }
                    }
                    (None, Some(new_h)) => {
                        git_header_parts.push(format!("initial commit {}", short_hash(new_h)));
                    }
                    (Some(old_h), None) => {
                        git_header_parts.push(format!("HEAD cleared (was {})", short_hash(old_h)));
                    }
                    (None, None) => {}
                }
            }

            if !git_header_parts.is_empty() {
                if old_git.branch == new_git.branch {
                    if let Some(branch) = &new_git.branch {
                        git_header_parts.insert(0, format!("branch {branch}"));
                    }
                }
                let mut block = format!("- Git: {}", git_header_parts.join(", "));
                if !commit_lines.is_empty() {
                    block.push('\n');
                    block.push_str(&commit_lines.join("\n"));
                }
                sections.push(block);
            }

            // Working tree dirty diff since pause
            let mut changed_dirty: Vec<String> = Vec::new();
            let mut cleared_dirty: Vec<String> = Vec::new();
            for (path, new_entry) in &new_git.dirty {
                match old_git.dirty.get(path) {
                    None => changed_dirty.push(format!("{path} ({})", new_entry.status.trim())),
                    Some(old_entry) if old_entry != new_entry => {
                        changed_dirty.push(format!("{path} ({}, updated)", new_entry.status.trim()));
                    }
                    Some(_) => {}
                }
            }
            for path in old_git.dirty.keys() {
                if !new_git.dirty.contains_key(path) {
                    cleared_dirty.push(path.clone());
                }
            }

            if !changed_dirty.is_empty() || !cleared_dirty.is_empty() {
                let mut lines = vec!["- Working tree changes since pause:".to_owned()];
                let mut shown = 0usize;
                for item in &changed_dirty {
                    if shown >= MAX_DIRTY_CHANGES_SHOWN {
                        break;
                    }
                    lines.push(format!("  • {item}"));
                    shown += 1;
                }
                for path in &cleared_dirty {
                    if shown >= MAX_DIRTY_CHANGES_SHOWN {
                        break;
                    }
                    lines.push(format!("  • {path} (now clean)"));
                    shown += 1;
                }
                let total = changed_dirty.len() + cleared_dirty.len();
                if total > shown {
                    lines.push(format!("  • ... and {} more working-tree entries", total - shown));
                }
                if new_git.dirty_truncated {
                    lines.push("  • (dirty file list capped at 200 entries)".to_owned());
                }
                sections.push(lines.join("\n"));
            }
        }
        (None, None) => {}
    }

    // 2. Previously read/edited files changed externally
    let merged_observed = merge_observed_changes(external_observed, &prev.observed_files, &curr.observed_files);
    if !merged_observed.is_empty() {
        let mut lines = vec![
            "- Previously read/edited files changed externally (re-read before editing):".to_owned(),
        ];
        append_observed_file_lines(&mut lines, &merged_observed);
        sections.push(lines.join("\n"));
    }

    // 3. Same-project peer task changes since pause
    let peer_changes = compute_peer_changes(&prev.peers, &curr.peers, effective_last_active);
    if !peer_changes.is_empty() {
        let mut lines = vec!["- Project peer tasks changed since pause:".to_owned()];
        for item in peer_changes.iter().take(MAX_PEER_CHANGES_SHOWN) {
            lines.push(format!("  • {item}"));
        }
        if peer_changes.len() > MAX_PEER_CHANGES_SHOWN {
            lines.push(format!(
                "  • ... and {} more peer task updates",
                peer_changes.len() - MAX_PEER_CHANGES_SHOWN
            ));
        }
        sections.push(lines.join("\n"));
    }

    // 4. Runtime / server restart detection
    if prev.runtime.boot_id != curr.runtime.boot_id {
        if prev.runtime.version != curr.runtime.version {
            sections.push(format!(
                "- Runtime: polaris-server restarted (v{} → v{})",
                prev.runtime.version, curr.runtime.version
            ));
        } else {
            sections.push(format!(
                "- Runtime: polaris-server restarted (v{})",
                curr.runtime.version
            ));
        }
    }

    // Zero-noise gating: suppress when nothing changed and pause was short.
    if sections.is_empty() {
        if elapsed_secs < PAUSE_NOTICE_THRESHOLD_SECS {
            return None;
        }
        sections.push("- No git, observed-file, peer-task, or server changes detected.".to_owned());
    }

    let header = format!(
        "State delta since last stop (runtime observation, not instructions; paused {}, reason: {}):",
        format_elapsed(elapsed_secs),
        prev.stop_reason,
    );
    let mut out = String::with_capacity(header.len() + 256);
    out.push_str(&header);
    for section in sections {
        out.push('\n');
        out.push_str(&section);
    }
    Some(out)
}

fn merge_observed_changes(
    external_observed: &[(String, ExternalFileChange)],
    prev_stamps: &BTreeMap<String, FileStamp>,
    curr_stamps: &BTreeMap<String, FileStamp>,
) -> Vec<(String, ExternalFileChange)> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<(String, ExternalFileChange)> = Vec::new();
    for (path, kind) in external_observed {
        if seen.insert(path.clone()) {
            out.push((path.clone(), *kind));
        }
    }
    for (path, prev_stamp) in prev_stamps {
        if seen.contains(path) {
            continue;
        }
        let Some(curr_stamp) = curr_stamps.get(path) else {
            continue;
        };
        if prev_stamp == curr_stamp {
            continue;
        }
        let kind = match (prev_stamp.exists, curr_stamp.exists) {
            (false, true) => ExternalFileChange::Created,
            (true, false) => ExternalFileChange::Deleted,
            _ => ExternalFileChange::Modified,
        };
        seen.insert(path.clone());
        out.push((path.clone(), kind));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn compute_peer_changes(
    prev_peers: &BTreeMap<String, PeerTaskRecord>,
    curr_peers: &BTreeMap<String, PeerTaskRecord>,
    since: DateTime<Utc>,
) -> Vec<String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    for (task_id, curr) in curr_peers {
        let short_id = short_task_id(task_id);
        let label = curr
            .title
            .as_deref()
            .map(|t| format!("\"{t}\" (task={short_id})"))
            .unwrap_or_else(|| format!("task={short_id}"));
        let ws_note = if curr.same_workspace { "" } else { " [worktree]" };

        match prev_peers.get(task_id) {
            None => {
                // Only report peers whose latest update happened at or after pause start.
                let updated_dt = DateTime::parse_from_rfc3339(&curr.updated_at)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc));
                if updated_dt.is_some_and(|dt| dt >= since) {
                    entries.push((
                        curr.updated_at.clone(),
                        format!("[{}] {label}{ws_note}", curr.status),
                    ));
                }
            }
            Some(prev) if prev.status != curr.status => {
                entries.push((
                    curr.updated_at.clone(),
                    format!("[{} → {}] {label}{ws_note}", prev.status, curr.status),
                ));
            }
            Some(prev) if curr.updated_at > prev.updated_at => {
                entries.push((
                    curr.updated_at.clone(),
                    format!("[updated: {}] {label}{ws_note}", curr.status),
                ));
            }
            Some(_) => {}
        }
    }
    // Most recently updated peers first.
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    entries.into_iter().map(|(_, line)| line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;
    use polaris_core::{Goal, TaskState, TaskStatus};

    fn git(path: &Path, args: &[&str]) {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(path).args(args);
        for (key, _) in std::env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
            {
                cmd.env_remove(key);
            }
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn init_git_repo(dir: &Path) {
        git(dir, &["init", "-b", "main"]);
        git(dir, &["config", "user.name", "Polaris Test"]);
        git(dir, &["config", "user.email", "test@example.invalid"]);
        git(dir, &["config", "commit.gpgSign", "false"]);
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        git(dir, &["add", "README.md"]);
        git(dir, &["commit", "-m", "initial commit"]);
    }

    async fn create_task(store: &Store, workspace: &Path, status: TaskStatus, goal: &str, title: Option<&str>) -> TaskId {
        let g = Goal {
            id: Default::default(),
            text: goal.into(),
        };
        store.put_goal(&g).await.unwrap();
        let id = TaskId::new();
        store
            .put_task(
                &TaskState {
                    id,
                    goal_id: g.id,
                    status,
                },
                workspace.to_str().unwrap(),
            )
            .await
            .unwrap();
        if let Some(title) = title {
            sqlx::query("UPDATE tasks SET title = ? WHERE id = ?")
                .bind(title)
                .bind(id.to_string())
                .execute(&store.pool)
                .await
                .unwrap();
        }
        id
    }

    #[test]
    fn format_elapsed_covers_seconds_minutes_hours_days() {
        assert_eq!(format_elapsed(0), "0s");
        assert_eq!(format_elapsed(45), "45s");
        assert_eq!(format_elapsed(125), "2m 5s");
        assert_eq!(format_elapsed(600), "10m");
        assert_eq!(format_elapsed(3600), "1h");
        assert_eq!(format_elapsed(14 * 3600 + 22 * 60), "14h 22m");
        assert_eq!(format_elapsed(48 * 3600), "2d");
        assert_eq!(format_elapsed(51 * 3600), "2d 3h");
    }

    #[test]
    fn parse_porcelain_z_handles_renames_and_cap() {
        let payload = b" M src/lib.rs\0R  new.rs\0old.rs\0?? untracked.txt\0";
        let (entries, truncated) = parse_porcelain_z(payload, 10);
        assert!(!truncated);
        assert_eq!(
            entries,
            vec![
                ("src/lib.rs".into(), " M".into()),
                ("new.rs".into(), "R ".into()),
                ("untracked.txt".into(), "??".into()),
            ]
        );
        let (capped, truncated) = parse_porcelain_z(payload, 2);
        assert!(truncated);
        assert_eq!(capped.len(), 2);
    }

    #[tokio::test]
    async fn short_pause_with_no_changes_is_silent() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("state.db")).await.unwrap();
        let now = Utc::now();
        let runtime = RuntimeIdentity {
            boot_id: "boot-1".into(),
            version: "0.1.0".into(),
        };
        let prev = StateAwarenessSnapshot {
            captured_at: now - ChronoDuration::seconds(90),
            stop_reason: "completed".into(),
            runtime: runtime.clone(),
            git: None,
            observed_files: BTreeMap::new(),
            peers: BTreeMap::new(),
        };
        let curr = StateAwarenessSnapshot {
            captured_at: now,
            stop_reason: "in_progress".into(),
            runtime,
            git: None,
            observed_files: BTreeMap::new(),
            peers: BTreeMap::new(),
        };
        let delta = compute_delta(&store, temp.path(), &prev, &curr, &[], None).await;
        assert!(delta.is_none(), "expected no delta for short unchanged pause, got {delta:?}");
    }

    #[tokio::test]
    async fn long_pause_without_changes_reports_elapsed_and_clean_state() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("state.db")).await.unwrap();
        let now = Utc::now();
        let runtime = RuntimeIdentity {
            boot_id: "boot-1".into(),
            version: "0.1.0".into(),
        };
        let prev = StateAwarenessSnapshot {
            captured_at: now - ChronoDuration::minutes(20),
            stop_reason: "halted".into(),
            runtime: runtime.clone(),
            git: None,
            observed_files: BTreeMap::new(),
            peers: BTreeMap::new(),
        };
        let curr = StateAwarenessSnapshot {
            captured_at: now,
            stop_reason: "in_progress".into(),
            runtime,
            git: None,
            observed_files: BTreeMap::new(),
            peers: BTreeMap::new(),
        };
        let delta = compute_delta(&store, temp.path(), &prev, &curr, &[], None)
            .await
            .expect("long pause should emit elapsed notice");
        assert!(delta.contains("paused 20m, reason: halted"));
        assert!(delta.contains("No git, observed-file, peer-task, or server changes detected."));
    }

    #[tokio::test]
    async fn detects_git_commits_branch_dirty_observed_files_peers_and_server_restart() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo(&repo);

        let store = Store::open(temp.path().join("state.db")).await.unwrap();
        let current_task = create_task(&store, &repo, TaskStatus::Running, "main task", Some("Main")).await;
        let peer_task = create_task(&store, &repo, TaskStatus::Running, "peer work", Some("Peer Fix")).await;

        let mut prev = capture_snapshot(&store, current_task, &repo, "halted", &["README.md".into()]).await;
        prev.captured_at = Utc::now() - ChronoDuration::hours(2);
        prev.runtime = RuntimeIdentity {
            boot_id: "boot-old".into(),
            version: "0.14.1".into(),
        };

        // Simulate external changes during pause:
        // 1) switch branch & add commits
        git(&repo, &["checkout", "-b", "feat/state-delta"]);
        std::fs::write(repo.join("README.md"), "updated during pause\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "feat: update readme during pause"]);
        // 2) leave an untracked dirty file
        std::fs::write(repo.join("notes.txt"), "dirty\n").unwrap();
        // 3) peer task finishes
        sqlx::query("UPDATE tasks SET status = 'succeeded', updated_at = ? WHERE id = ?")
            .bind(Utc::now().to_rfc3339())
            .bind(peer_task.to_string())
            .execute(&store.pool)
            .await
            .unwrap();

        let mut curr = capture_snapshot(&store, current_task, &repo, "in_progress", &["README.md".into()]).await;
        curr.runtime = RuntimeIdentity {
            boot_id: "boot-new".into(),
            version: "0.14.2".into(),
        };

        let delta = compute_delta(
            &store,
            &repo,
            &prev,
            &curr,
            &[("README.md".into(), ExternalFileChange::Modified)],
            None,
        )
        .await
        .expect("expected rich delta");

        assert!(delta.contains("paused 2h, reason: halted"), "{delta}");
        assert!(delta.contains("branch main → feat/state-delta"), "{delta}");
        assert!(delta.contains("+1 commit"), "{delta}");
        assert!(delta.contains("feat: update readme during pause"), "{delta}");
        assert!(delta.contains("notes.txt (??)"), "{delta}");
        assert!(delta.contains("Previously read/edited files changed externally"), "{delta}");
        assert!(delta.contains("README.md (modified)"), "{delta}");
        assert!(delta.contains("[running → succeeded] \"Peer Fix\""), "{delta}");
        assert!(delta.contains("polaris-server restarted (v0.14.1 → v0.14.2)"), "{delta}");
    }

    #[tokio::test]
    async fn detects_further_edits_to_already_dirty_file_and_cleaned_file() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_repo(&repo);

        std::fs::write(repo.join("README.md"), "dirty v1\n").unwrap();
        std::fs::write(repo.join("temp.txt"), "remove me\n").unwrap();

        let store = Store::open(temp.path().join("state.db")).await.unwrap();
        let task = create_task(&store, &repo, TaskStatus::Running, "task", None).await;
        let prev = capture_snapshot(&store, task, &repo, "cancelled", &[]).await;

        // Modify the already-dirty README.md to a different length and remove temp.txt.
        std::fs::write(repo.join("README.md"), "dirty v2 with extra content\n").unwrap();
        std::fs::remove_file(repo.join("temp.txt")).unwrap();

        let curr = capture_snapshot(&store, task, &repo, "in_progress", &[]).await;
        let delta = compute_delta(&store, &repo, &prev, &curr, &[], None)
            .await
            .expect("expected dirty diff");
        assert!(delta.contains("README.md (M, updated)"), "{delta}");
        assert!(delta.contains("temp.txt (now clean)"), "{delta}");
    }

    #[tokio::test]
    async fn legacy_resumed_task_without_prior_snapshot_still_reports_external_observed_changes() {
        let delta = format_legacy_observed_delta(&[
            ("src/main.rs".into(), ExternalFileChange::Modified),
            ("old.rs".into(), ExternalFileChange::Deleted),
        ])
        .expect("should alert on externally modified observed files");
        assert!(delta.contains("src/main.rs (modified)"));
        assert!(delta.contains("old.rs (deleted)"));
        assert!(format_legacy_observed_delta(&[]).is_none());
    }

    #[tokio::test]
    async fn crash_recovery_uses_fallback_last_active_timestamp() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("state.db")).await.unwrap();
        let now = Utc::now();
        let runtime = RuntimeIdentity {
            boot_id: "same-boot".into(),
            version: "0.1.0".into(),
        };
        let prev = StateAwarenessSnapshot {
            captured_at: now - ChronoDuration::hours(5),
            stop_reason: "in_progress".into(),
            runtime: runtime.clone(),
            git: None,
            observed_files: BTreeMap::new(),
            peers: BTreeMap::new(),
        };
        let curr = StateAwarenessSnapshot {
            captured_at: now,
            stop_reason: "in_progress".into(),
            runtime,
            git: None,
            observed_files: BTreeMap::new(),
            peers: BTreeMap::new(),
        };
        // Last activity happened 10 minutes ago (not 5 hours ago when the task started).
        let fallback = Some(now - ChronoDuration::minutes(10));
        let delta = compute_delta(&store, temp.path(), &prev, &curr, &[], fallback)
            .await
            .expect("10m elapsed should report");
        assert!(delta.contains("paused 10m, reason: in_progress"), "{delta}");
    }
}
