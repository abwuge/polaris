//! Temporary Git worktree isolation and linear commit integration for
//! concurrent tasks sharing the same project repository.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use chrono::{DateTime, Utc};
use polaris_core::{AgentId, ArtifactRef, TaskId};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::project_peers::git_common_dir;
use crate::store::{Result as StoreResult, StoreError};
use crate::Store;

/// Per-repository serialization locks keyed by canonical `git-common-dir`.
static REPO_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Weak<AsyncMutex<()>>>>> =
    LazyLock::new(Mutex::default);

fn repo_lock(common_dir: &Path) -> Arc<AsyncMutex<()>> {
    let key = std::fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf());
    let mut locks = REPO_LOCKS.lock().unwrap();
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(existing) = locks.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let lock = Arc::new(AsyncMutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeStatus {
    Active,
    Integrated,
    Cleaned,
}

impl WorktreeStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Integrated => "integrated",
            Self::Cleaned => "cleaned",
        }
    }

    fn parse(raw: &str) -> StoreResult<Self> {
        match raw {
            "active" => Ok(Self::Active),
            "integrated" => Ok(Self::Integrated),
            "cleaned" => Ok(Self::Cleaned),
            other => Err(StoreError::Invalid(format!("unknown worktree status: {other}"))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskWorktree {
    pub task_id: TaskId,
    /// Canonical logical project workspace (matches `tasks.workspace`, may be a subdirectory).
    pub project_workspace: PathBuf,
    /// Canonical Git repository toplevel for the main checkout.
    pub repo_root: PathBuf,
    /// Root directory of the Polaris-managed linked worktree.
    pub worktree_root: PathBuf,
    /// Physical execution directory for the task (`worktree_root` + relative subdir).
    pub execution_workspace: PathBuf,
    /// Symbolic branch name of `repo_root` when the worktree was created, if not detached.
    pub base_branch: Option<String>,
    /// Commit SHA (`HEAD`) of `repo_root` when the worktree was created or last rebased.
    pub base_commit: String,
    pub status: WorktreeStatus,
    pub integrated_commits: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntegrationOutcome {
    /// No modified files and no commits ahead of main; worktree cleaned up.
    NoChanges,
    /// Changes were already equivalent to commits on main after rebase; worktree cleaned up.
    AlreadyApplied,
    /// Changes landed linearly onto main as regular commit(s) (never merge commits); worktree cleaned up.
    Integrated {
        branch: Option<String>,
        commits: Vec<String>,
    },
    /// Rebasing worktree commits onto current main HEAD encountered merge conflicts.
    /// Rebase was aborted cleanly, main checkout was untouched, and the worktree is retained.
    RebaseConflict {
        target_branch: Option<String>,
        main_head: String,
        conflicting_files: Vec<String>,
        detail: String,
    },
    /// Fast-forwarding main checkout was blocked by overlapping local dirty/untracked files.
    /// Main checkout was untouched and the worktree is retained.
    MainDirtyConflict {
        target_branch: Option<String>,
        files: Vec<String>,
        detail: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeEvent {
    /// A task finished in its worktree and is queued for automatic event-driven
    /// linear integration as soon as overlapping dirty files on `repo_root` clear.
    IntegrationPending {
        task_id: TaskId,
        repo_root: PathBuf,
    },
    /// A worktree landed onto `repo_root` (or was finalized cleanly), allowing
    /// any other waiting worktrees targeting the same repo to retry immediately.
    Integrated {
        task_id: TaskId,
        repo_root: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWorktreeIntegration {
    pub subject: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub detail: String,
    pub user_seq: u64,
    pub role_id: AgentId,
    pub summary: String,
    #[serde(default)]
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default)]
    pub published_message: Option<Uuid>,
    #[serde(default)]
    pub supersede_ids: Vec<Uuid>,
    pub queued_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
struct GitRepoInfo {
    common_dir: PathBuf,
    repo_root: PathBuf,
    subdir: PathBuf,
    head_commit: String,
    branch: Option<String>,
}

impl Store {
    pub(crate) async fn initialize_worktree_schema(&self) -> StoreResult<()> {
        for stmt in [
            "CREATE TABLE IF NOT EXISTS task_worktrees (
                task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
                project_workspace TEXT NOT NULL,
                repo_root TEXT NOT NULL,
                worktree_root TEXT NOT NULL,
                execution_workspace TEXT NOT NULL,
                base_branch TEXT,
                base_commit TEXT NOT NULL,
                status TEXT NOT NULL,
                integrated_commits_json TEXT,
                pending_integration_json TEXT,
                pending_conflict_notice TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_task_worktrees_active_repo
             ON task_worktrees(repo_root, status) WHERE status = 'active'",
        ] {
            sqlx::query(stmt).execute(&self.pool).await?;
        }
        // Safe migration for existing databases created before event-driven wakeup.
        let columns = sqlx::query("PRAGMA table_info(task_worktrees)")
            .fetch_all(&self.pool)
            .await?;
        let has_col = |name: &str| {
            columns.iter().any(|row| {
                row.try_get::<String, _>("name")
                    .is_ok_and(|col| col == name)
            })
        };
        if !has_col("pending_integration_json") {
            sqlx::query("ALTER TABLE task_worktrees ADD COLUMN pending_integration_json TEXT")
                .execute(&self.pool)
                .await?;
        }
        if !has_col("pending_conflict_notice") {
            sqlx::query("ALTER TABLE task_worktrees ADD COLUMN pending_conflict_notice TEXT")
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    pub(crate) fn worktrees_dir(&self) -> PathBuf {
        self.credentials_dir
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("worktrees")
    }

    pub async fn task_worktree(&self, task: TaskId) -> StoreResult<Option<TaskWorktree>> {
        let row = sqlx::query(
            "SELECT task_id, project_workspace, repo_root, worktree_root, execution_workspace,
                    base_branch, base_commit, status, integrated_commits_json
             FROM task_worktrees WHERE task_id = ?",
        )
        .bind(task.to_string())
        .fetch_optional(&self.pool)
        .await?;
        row.map(parse_worktree_row).transpose()
    }

    pub async fn active_task_worktree(&self, task: TaskId) -> StoreResult<Option<TaskWorktree>> {
        Ok(self
            .task_worktree(task)
            .await?
            .filter(|wt| wt.status == WorktreeStatus::Active))
    }

    pub(crate) async fn active_worktree_map(&self) -> Result<HashMap<TaskId, PathBuf>, sqlx::Error> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT task_id, execution_workspace FROM task_worktrees WHERE status = 'active'",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut map = HashMap::with_capacity(rows.len());
        for (id, path) in rows {
            if let Ok(uuid) = Uuid::parse_str(&id) {
                map.insert(TaskId(uuid), PathBuf::from(path));
            }
        }
        Ok(map)
    }

    pub(crate) async fn upsert_task_worktree(&self, wt: &TaskWorktree) -> StoreResult<()> {
        let now = Utc::now().to_rfc3339();
        let commits_json = if wt.integrated_commits.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&wt.integrated_commits)?)
        };
        sqlx::query(
            "INSERT INTO task_worktrees(
                task_id, project_workspace, repo_root, worktree_root, execution_workspace,
                base_branch, base_commit, status, integrated_commits_json, created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(task_id) DO UPDATE SET
                project_workspace = excluded.project_workspace,
                repo_root = excluded.repo_root,
                worktree_root = excluded.worktree_root,
                execution_workspace = excluded.execution_workspace,
                base_branch = excluded.base_branch,
                base_commit = excluded.base_commit,
                status = excluded.status,
                integrated_commits_json = excluded.integrated_commits_json,
                updated_at = excluded.updated_at",
        )
        .bind(wt.task_id.to_string())
        .bind(wt.project_workspace.to_string_lossy().as_ref())
        .bind(wt.repo_root.to_string_lossy().as_ref())
        .bind(wt.worktree_root.to_string_lossy().as_ref())
        .bind(wt.execution_workspace.to_string_lossy().as_ref())
        .bind(wt.base_branch.as_deref())
        .bind(&wt.base_commit)
        .bind(wt.status.as_str())
        .bind(commits_json.as_deref())
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_worktree_pending_integration(
        &self,
        task: TaskId,
        pending: &PendingWorktreeIntegration,
    ) -> StoreResult<()> {
        let now = Utc::now().to_rfc3339();
        let json = serde_json::to_string(pending)?;
        let repo_root: Option<String> = sqlx::query_scalar(
            "UPDATE task_worktrees
             SET pending_integration_json = ?, pending_conflict_notice = NULL, updated_at = ?
             WHERE task_id = ? AND status = 'active'
             RETURNING repo_root",
        )
        .bind(&json)
        .bind(&now)
        .bind(task.to_string())
        .fetch_optional(&self.pool)
        .await?;
        if let Some(repo_root) = repo_root {
            self.notify_worktree_event(WorktreeEvent::IntegrationPending {
                task_id: task,
                repo_root: PathBuf::from(repo_root),
            });
        }
        Ok(())
    }

    /// Re-persist a pending worktree integration and clear any stale conflict
    /// notice without emitting an immediate `WorktreeEvent::IntegrationPending`
    /// broadcast, avoiding a 0ms busy loop if auto-resume fails transiently.
    pub async fn requeue_worktree_pending_integration_quiet(
        &self,
        task: TaskId,
        pending: &PendingWorktreeIntegration,
    ) -> StoreResult<()> {
        let now = Utc::now().to_rfc3339();
        let json = serde_json::to_string(pending)?;
        sqlx::query(
            "UPDATE task_worktrees
             SET pending_integration_json = ?, pending_conflict_notice = NULL, updated_at = ?
             WHERE task_id = ? AND status = 'active'",
        )
        .bind(&json)
        .bind(&now)
        .bind(task.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Emit `WorktreeEvent::IntegrationPending` if `task` currently has an active
    /// pending worktree integration. Callers invoke this immediately after
    /// releasing `chat_lock` so an unblock during the lock-release window can
    /// never be missed.
    pub async fn notify_worktree_pending_if_present(&self, task: TaskId) {
        let repo_root: Option<String> = sqlx::query_scalar(
            "SELECT repo_root FROM task_worktrees
             WHERE task_id = ? AND status = 'active' AND pending_integration_json IS NOT NULL",
        )
        .bind(task.to_string())
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        if let Some(repo_root) = repo_root {
            self.notify_worktree_event(WorktreeEvent::IntegrationPending {
                task_id: task,
                repo_root: PathBuf::from(repo_root),
            });
        }
    }

    pub async fn clear_worktree_pending_integration(&self, task: TaskId) -> StoreResult<()> {
        sqlx::query(
            "UPDATE task_worktrees
             SET pending_integration_json = NULL, updated_at = ?
             WHERE task_id = ? AND pending_integration_json IS NOT NULL",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(task.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn has_pending_worktree_integration(&self, task: TaskId) -> StoreResult<bool> {
        let present: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM task_worktrees
             WHERE task_id = ? AND status = 'active' AND pending_integration_json IS NOT NULL",
        )
        .bind(task.to_string())
        .fetch_optional(&self.pool)
        .await?;
        Ok(present.is_some())
    }

    pub async fn pending_worktree_integration(
        &self,
        task: TaskId,
    ) -> StoreResult<Option<(TaskWorktree, PendingWorktreeIntegration)>> {
        let row = sqlx::query(
            "SELECT task_id, project_workspace, repo_root, worktree_root, execution_workspace,
                    base_branch, base_commit, status, integrated_commits_json,
                    pending_integration_json
             FROM task_worktrees
             WHERE task_id = ? AND status = 'active' AND pending_integration_json IS NOT NULL",
        )
        .bind(task.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let raw_pending: String = row.try_get("pending_integration_json")?;
        let wt = parse_worktree_row(row)?;
        let pending: PendingWorktreeIntegration = serde_json::from_str(&raw_pending)?;
        Ok(Some((wt, pending)))
    }

    /// List all active worktrees awaiting event-driven integration, ordered
    /// FIFO by completion time so whoever finished first integrates first.
    pub async fn list_pending_worktree_integrations(
        &self,
    ) -> StoreResult<Vec<(TaskWorktree, PendingWorktreeIntegration)>> {
        let rows = sqlx::query(
            "SELECT task_id, project_workspace, repo_root, worktree_root, execution_workspace,
                    base_branch, base_commit, status, integrated_commits_json,
                    pending_integration_json
             FROM task_worktrees
             WHERE status = 'active' AND pending_integration_json IS NOT NULL
             ORDER BY updated_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let raw_pending: String = row.try_get("pending_integration_json")?;
            let wt = parse_worktree_row(row)?;
            let pending: PendingWorktreeIntegration = serde_json::from_str(&raw_pending)?;
            items.push((wt, pending));
        }
        items.sort_by_key(|(_, pending)| pending.queued_at);
        Ok(items)
    }

    pub async fn set_worktree_conflict_notice(
        &self,
        task: TaskId,
        notice: Option<&str>,
    ) -> StoreResult<()> {
        sqlx::query(
            "UPDATE task_worktrees SET pending_conflict_notice = ?, updated_at = ? WHERE task_id = ?",
        )
        .bind(notice)
        .bind(Utc::now().to_rfc3339())
        .bind(task.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn take_worktree_conflict_notice(&self, task: TaskId) -> StoreResult<Option<String>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let notice: Option<Option<String>> = sqlx::query_scalar(
            "SELECT pending_conflict_notice FROM task_worktrees WHERE task_id = ?",
        )
        .bind(task.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        let notice = notice.flatten();
        if notice.is_some() {
            sqlx::query(
                "UPDATE task_worktrees SET pending_conflict_notice = NULL, updated_at = ? WHERE task_id = ?",
            )
            .bind(Utc::now().to_rfc3339())
            .bind(task.to_string())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(notice)
    }
}

fn parse_worktree_row(row: sqlx::sqlite::SqliteRow) -> StoreResult<TaskWorktree> {
    let id_str: String = row.try_get("task_id")?;
    let id = Uuid::parse_str(&id_str)
        .map_err(|e| StoreError::Invalid(format!("invalid worktree task_id: {e}")))?;
    let status_str: String = row.try_get("status")?;
    let commits_json: Option<String> = row.try_get("integrated_commits_json")?;
    let integrated_commits = match commits_json {
        Some(raw) => serde_json::from_str(&raw)?,
        None => Vec::new(),
    };
    Ok(TaskWorktree {
        task_id: TaskId(id),
        project_workspace: PathBuf::from(row.try_get::<String, _>("project_workspace")?),
        repo_root: PathBuf::from(row.try_get::<String, _>("repo_root")?),
        worktree_root: PathBuf::from(row.try_get::<String, _>("worktree_root")?),
        execution_workspace: PathBuf::from(row.try_get::<String, _>("execution_workspace")?),
        base_branch: row.try_get("base_branch")?,
        base_commit: row.try_get("base_commit")?,
        status: WorktreeStatus::parse(&status_str)?,
        integrated_commits,
    })
}

async fn run_git(dir: &Path, args: &[&str]) -> io::Result<Output> {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args).kill_on_drop(true);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(key);
        }
    }
    cmd.output().await
}

async fn run_git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let output = run_git(dir, args).await.ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim_end_matches(['\r', '\n']).to_owned())
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_owned()
}

fn combined_output_text(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut out = String::new();
    if !stderr.trim().is_empty() {
        out.push_str(stderr.trim());
    }
    if !stdout.trim().is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(stdout.trim());
    }
    out
}

fn is_missing_identity_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("author identity unknown")
        || lower.contains("committer identity unknown")
        || lower.contains("please tell me who you are")
        || lower.contains("unable to auto-detect email address")
}

fn is_signing_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("failed to write commit object")
        || lower.contains("gpg failed to sign")
        || lower.contains("signing failed")
        || lower.contains("gpg.ssh.program")
        || lower.contains("ssh-keygen")
        || lower.contains("op-ssh-sign")
}

/// Run a commit/rebase git command, respecting user git config by default and
/// only falling back to local Polaris identity or unsigned commits when the
/// non-interactive environment lacks author identity or fails GPG/SSH signing.
async fn run_git_write_op(dir: &Path, args: &[&str]) -> io::Result<Output> {
    let first = run_git(dir, args).await?;
    if first.status.success() {
        return Ok(first);
    }
    let text = combined_output_text(&first);
    let need_identity = is_missing_identity_error(&text);
    let need_nosign = is_signing_error(&text);
    if !need_identity && !need_nosign {
        return Ok(first);
    }
    let mut retry_args: Vec<&str> = Vec::with_capacity(args.len() + 6);
    if need_identity {
        retry_args.extend(["-c", "user.name=Polaris", "-c", "user.email=polaris@local"]);
    }
    if need_nosign {
        retry_args.extend(["-c", "commit.gpgsign=false"]);
    }
    retry_args.extend_from_slice(args);
    let second = run_git(dir, &retry_args).await?;
    if second.status.success() {
        return Ok(second);
    }
    // If identity fallback succeeded past identity check and then hit signing,
    // retry once more with both fallbacks enabled.
    let second_text = combined_output_text(&second);
    if !need_nosign && is_signing_error(&second_text) {
        let mut third_args: Vec<&str> = Vec::with_capacity(args.len() + 6);
        if need_identity {
            third_args.extend(["-c", "user.name=Polaris", "-c", "user.email=polaris@local"]);
        }
        third_args.extend(["-c", "commit.gpgsign=false"]);
        third_args.extend_from_slice(args);
        return run_git(dir, &third_args).await;
    }
    Ok(second)
}

async fn git_repo_info(workspace: &Path) -> Option<GitRepoInfo> {
    let common_dir = git_common_dir(workspace).await?;
    let toplevel = run_git_stdout(workspace, &["rev-parse", "--show-toplevel"]).await?;
    let repo_root = tokio::fs::canonicalize(PathBuf::from(toplevel)).await.ok()?;
    let head_commit = run_git_stdout(&repo_root, &["rev-parse", "--verify", "HEAD"]).await?;
    if head_commit.is_empty() {
        return None;
    }
    let branch = run_git_stdout(&repo_root, &["symbolic-ref", "--short", "-q", "HEAD"]).await;
    let canonical_ws = tokio::fs::canonicalize(workspace).await.ok()?;
    let subdir = canonical_ws
        .strip_prefix(&repo_root)
        .ok()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    Some(GitRepoInfo {
        common_dir,
        repo_root,
        subdir,
        head_commit,
        branch,
    })
}

async fn git_toplevel(dir: &Path) -> Option<PathBuf> {
    let raw = run_git_stdout(dir, &["rev-parse", "--show-toplevel"]).await?;
    tokio::fs::canonicalize(PathBuf::from(raw)).await.ok()
}

/// Check if another task currently occupies this same Git checkout or holds an
/// unintegrated temporary worktree targeting this repository checkout.
async fn has_workspace_contention(
    store: &Store,
    current: TaskId,
    info: &GitRepoInfo,
) -> Result<bool, sqlx::Error> {
    let active_wt_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT task_id, repo_root FROM task_worktrees WHERE task_id != ? AND status = 'active'",
    )
    .bind(current.to_string())
    .fetch_all(&store.pool)
    .await?;
    for (_, wt_repo_root) in &active_wt_rows {
        let canonical = tokio::fs::canonicalize(wt_repo_root)
            .await
            .unwrap_or_else(|_| PathBuf::from(wt_repo_root));
        if canonical == info.repo_root {
            return Ok(true);
        }
    }

    let peer_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.id, t.workspace
         FROM tasks t
         LEFT JOIN task_worktrees tw ON tw.task_id = t.id AND tw.status = 'active'
         WHERE t.id != ? AND t.status IN ('running', 'pending') AND tw.task_id IS NULL",
    )
    .bind(current.to_string())
    .fetch_all(&store.pool)
    .await?;

    for (_, peer_ws) in peer_rows {
        let Ok(peer_path) = tokio::fs::canonicalize(&peer_ws).await else {
            continue;
        };
        if (peer_path == info.repo_root || peer_path.starts_with(&info.repo_root))
            && git_toplevel(&peer_path).await.as_ref() == Some(&info.repo_root)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn is_repo_working_tree_clean(repo_root: &Path) -> bool {
    run_git(repo_root, &["status", "--porcelain=v1", "-unormal"])
        .await
        .is_ok_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim().is_empty()
        })
}

/// Compute a lightweight fingerprint of `repo_root`'s `HEAD` and dirty working
/// tree state so the event-driven integration coordinator can detect external
/// git commits/stashes/checkouts without running full integrations on idle repos.
pub async fn repo_conflict_fingerprint(repo_root: &Path) -> Option<String> {
    let head = run_git_stdout(repo_root, &["rev-parse", "--verify", "HEAD"]).await?;
    let status = run_git(repo_root, &["status", "--porcelain=v1", "-unormal"])
        .await
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let porcelain = String::from_utf8_lossy(&status.stdout);
    Some(format!("{head}\n{porcelain}"))
}

/// Resolve or allocate a temporary Git worktree for `task`.
///
/// To guarantee "whoever finishes first lands first" without a slower task
/// holding the main checkout hostage, any clean Git repository with commits
/// proactively allocates an isolated worktree even for the first task. Only a
/// pre-existing dirty repository with no peer contention stays in-place so the
/// user's uncommitted Git state remains untouched.
pub(crate) async fn prepare_task_workspace(
    store: &Store,
    task: TaskId,
    logical_workspace: &Path,
) -> Option<TaskWorktree> {
    let canonical_ws = tokio::fs::canonicalize(logical_workspace).await.ok()?;

    // 1. Reuse an existing active worktree for this task (recovery / retry / followup).
    match store.active_task_worktree(task).await {
        Ok(Some(mut existing)) => {
            if existing.worktree_root.is_dir()
                && existing.execution_workspace.is_dir()
                && git_common_dir(&existing.worktree_root).await.is_some()
            {
                return Some(existing);
            }
            existing.status = WorktreeStatus::Cleaned;
            let _ = store.upsert_task_worktree(&existing).await;
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(task_id = %task, %error, "failed to load task worktree state");
        }
    }

    // 2. Discover Git repo metadata. Non-Git or unborn repos stay in-place.
    let info = git_repo_info(&canonical_ws).await?;
    let lock = repo_lock(&info.common_dir);
    let _guard = lock.lock().await;

    // 3. Proactively isolate whenever the main checkout is clean (so a slow
    //    first task never dirties `main` and blocks a faster task), or when
    //    another task already contends for this repository checkout.
    let clean_main = is_repo_working_tree_clean(&info.repo_root).await;
    if !clean_main {
        let contended = match has_workspace_contention(store, task, &info).await {
            Ok(contended) => contended,
            Err(error) => {
                tracing::warn!(task_id = %task, %error, "failed to check workspace contention");
                return None;
            }
        };
        if !contended {
            return None;
        }
    }

    // 4. Create an isolated detached worktree under Polaris data dir.
    let worktrees_dir = store.worktrees_dir();
    if let Err(error) = tokio::fs::create_dir_all(&worktrees_dir).await {
        tracing::warn!(task_id = %task, %error, "failed to create worktrees directory");
        return None;
    }
    let worktree_root = worktrees_dir.join(task.to_string());
    if worktree_root.exists() {
        let _ = remove_worktree_dir(&info.repo_root, &worktree_root).await;
    }
    let wt_str = worktree_root.to_str()?;
    let output = match run_git(
        &info.repo_root,
        &["worktree", "add", "--detach", wt_str, &info.head_commit],
    )
    .await
    {
        Ok(output) => output,
        Err(error) => {
            tracing::warn!(task_id = %task, %error, "failed to invoke git worktree add");
            return None;
        }
    };
    if !output.status.success() {
        tracing::warn!(
            task_id = %task,
            stderr = %stderr_text(&output),
            "git worktree add failed; falling back to shared workspace"
        );
        return None;
    }

    let worktree_root = tokio::fs::canonicalize(&worktree_root)
        .await
        .unwrap_or(worktree_root);
    let execution_workspace = if info.subdir.as_os_str().is_empty() {
        worktree_root.clone()
    } else {
        worktree_root.join(&info.subdir)
    };
    if !execution_workspace.is_dir() {
        tracing::warn!(
            task_id = %task,
            subdir = %info.subdir.display(),
            "workspace subdirectory does not exist in HEAD; removing temporary worktree"
        );
        let _ = remove_worktree_dir(&info.repo_root, &worktree_root).await;
        return None;
    }

    let record = TaskWorktree {
        task_id: task,
        project_workspace: canonical_ws,
        repo_root: info.repo_root,
        worktree_root,
        execution_workspace,
        base_branch: info.branch,
        base_commit: info.head_commit,
        status: WorktreeStatus::Active,
        integrated_commits: Vec::new(),
    };
    if let Err(error) = store.upsert_task_worktree(&record).await {
        tracing::warn!(task_id = %task, %error, "failed to persist task worktree metadata");
        let _ = remove_worktree_dir(&record.repo_root, &record.worktree_root).await;
        return None;
    }
    tracing::info!(
        task_id = %task,
        project = %record.project_workspace.display(),
        worktree = %record.execution_workspace.display(),
        base_commit = %record.base_commit,
        "allocated isolated Git worktree for concurrent task"
    );
    Some(record)
}

fn sanitize_commit_subject(raw: &str) -> String {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let cleaned: String = first_line
        .chars()
        .filter(|c| !c.is_control())
        .take(72)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "chore: apply task changes".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn extract_overwritten_files(stderr: &str) -> Vec<String> {
    let mut files = Vec::new();
    let mut capturing = false;
    for line in stderr.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("would be overwritten") || lower.contains("not uptodate") {
            capturing = true;
            continue;
        }
        if capturing {
            if line.starts_with('\t') || line.starts_with("  ") {
                let entry = line.trim();
                if !entry.is_empty() {
                    files.push(entry.to_owned());
                }
            } else if !line.trim().is_empty() {
                capturing = false;
            }
        }
    }
    files
}

async fn is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> bool {
    run_git(dir, &["merge-base", "--is-ancestor", ancestor, descendant])
        .await
        .is_ok_and(|out| out.status.success())
}

async fn rev_list(dir: &Path, range: &str, extra_flag: Option<&str>) -> io::Result<Vec<String>> {
    let mut args = vec!["rev-list", "--reverse"];
    if let Some(flag) = extra_flag {
        args.push(flag);
    }
    args.push(range);
    let output = run_git(dir, &args).await?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git rev-list {range} failed: {}",
            stderr_text(&output)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// Linearly integrate all changes from `wt` onto `wt.repo_root` so that the
/// main branch receives regular linear commit(s) and never a merge commit.
#[cfg(test)]
pub(crate) async fn integrate_task_worktree(
    store: &Store,
    wt: &TaskWorktree,
    commit_subject: &str,
) -> io::Result<IntegrationOutcome> {
    integrate_task_worktree_inner(store, wt, commit_subject, true).await
}

/// Linearly integrate `wt` onto `wt.repo_root` while deferring directory removal
/// until `finalize_integrated_worktree` confirms the turn's completion commit.
pub(crate) async fn integrate_task_worktree_deferred(
    store: &Store,
    wt: &TaskWorktree,
    commit_subject: &str,
) -> io::Result<IntegrationOutcome> {
    integrate_task_worktree_inner(store, wt, commit_subject, false).await
}

/// Public entry point for server-side event-driven pending worktree integration.
pub async fn integrate_pending_worktree(
    store: &Store,
    wt: &TaskWorktree,
    commit_subject: &str,
) -> io::Result<IntegrationOutcome> {
    integrate_task_worktree_inner(store, wt, commit_subject, false).await
}

/// Remove the worktree directory and finalize its DB status after the turn's
/// completion commit has succeeded.
pub async fn finalize_integrated_worktree(
    store: &Store,
    wt: &TaskWorktree,
    outcome: &IntegrationOutcome,
) {
    let mut record = store
        .task_worktree(wt.task_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| wt.clone());
    match outcome {
        IntegrationOutcome::NoChanges => {
            record.status = WorktreeStatus::Cleaned;
        }
        IntegrationOutcome::AlreadyApplied => {
            record.status = WorktreeStatus::Integrated;
        }
        IntegrationOutcome::Integrated { commits, .. } => {
            record.status = WorktreeStatus::Integrated;
            for sha in commits {
                if !record.integrated_commits.contains(sha) {
                    record.integrated_commits.push(sha.clone());
                }
            }
        }
        IntegrationOutcome::RebaseConflict { .. } | IntegrationOutcome::MainDirtyConflict { .. } => {
            return;
        }
    }
    let _ = store.upsert_task_worktree(&record).await;
    let _ = store.clear_worktree_pending_integration(wt.task_id).await;
    let _ = store.set_worktree_conflict_notice(wt.task_id, None).await;
    remove_worktree_best_effort(&record).await;
    store.notify_worktree_event(WorktreeEvent::Integrated {
        task_id: record.task_id,
        repo_root: record.repo_root,
    });
}

async fn integrate_task_worktree_inner(
    store: &Store,
    wt: &TaskWorktree,
    commit_subject: &str,
    cleanup_immediately: bool,
) -> io::Result<IntegrationOutcome> {
    if !wt.worktree_root.is_dir() {
        let mut cleaned = wt.clone();
        cleaned.status = WorktreeStatus::Cleaned;
        let _ = store.upsert_task_worktree(&cleaned).await;
        return Ok(IntegrationOutcome::NoChanges);
    }

    let common_dir = git_common_dir(&wt.repo_root)
        .await
        .unwrap_or_else(|| wt.repo_root.clone());
    let lock = repo_lock(&common_dir);
    let _guard = lock.lock().await;

    let main_head = run_git_stdout(&wt.repo_root, &["rev-parse", "--verify", "HEAD"])
        .await
        .ok_or_else(|| io::Error::other("无法读取主工作区 HEAD"))?;
    let main_branch = run_git_stdout(&wt.repo_root, &["symbolic-ref", "--short", "-q", "HEAD"]).await;

    // 1. Inspect worktree dirty status & HEAD.
    let status_out = run_git(&wt.worktree_root, &["status", "--porcelain=v1", "-unormal"]).await?;
    if !status_out.status.success() {
        return Err(io::Error::other(format!(
            "git status in worktree failed: {}",
            stderr_text(&status_out)
        )));
    }
    let dirty = !String::from_utf8_lossy(&status_out.stdout).trim().is_empty();

    let mut wt_head = run_git_stdout(&wt.worktree_root, &["rev-parse", "--verify", "HEAD"])
        .await
        .ok_or_else(|| io::Error::other("无法读取临时工作区 HEAD"))?;

    if !dirty && (wt_head == main_head || is_ancestor(&wt.worktree_root, &wt_head, &main_head).await)
    {
        if cleanup_immediately {
            remove_worktree_best_effort(wt).await;
            let mut cleaned = wt.clone();
            cleaned.status = WorktreeStatus::Cleaned;
            let _ = store.upsert_task_worktree(&cleaned).await;
        }
        return Ok(IntegrationOutcome::NoChanges);
    }

    // 2. Commit any uncommitted non-ignored changes in the worktree first.
    if dirty {
        let add = run_git(&wt.worktree_root, &["add", "-A"]).await?;
        if !add.status.success() {
            return Err(io::Error::other(format!(
                "git add in worktree failed: {}",
                stderr_text(&add)
            )));
        }
        let has_staged = !run_git(&wt.worktree_root, &["diff", "--cached", "--quiet"])
            .await?
            .status
            .success();
        if has_staged {
            let subject = sanitize_commit_subject(commit_subject);
            let commit = run_git_write_op(&wt.worktree_root, &["commit", "-m", &subject]).await?;
            if !commit.status.success() {
                return Err(io::Error::other(format!(
                    "在临时工作区提交改动失败：{}",
                    combined_output_text(&commit)
                )));
            }
            wt_head = run_git_stdout(&wt.worktree_root, &["rev-parse", "--verify", "HEAD"])
                .await
                .ok_or_else(|| io::Error::other("提交后无法读取临时工作区 HEAD"))?;
        }
    }

    if wt_head == main_head || is_ancestor(&wt.worktree_root, &wt_head, &main_head).await {
        if cleanup_immediately {
            remove_worktree_best_effort(wt).await;
            let mut cleaned = wt.clone();
            cleaned.status = WorktreeStatus::Cleaned;
            let _ = store.upsert_task_worktree(&cleaned).await;
        }
        return Ok(IntegrationOutcome::NoChanges);
    }

    // 3. Rebase linearly onto main_head INSIDE the worktree so main_ws is never
    //    touched if there is a conflict and main never receives merge commits.
    let effective_base =
        run_git_stdout(&wt.worktree_root, &["merge-base", &main_head, &wt_head])
            .await
            .unwrap_or_else(|| wt.base_commit.clone());
    let range = format!("{main_head}..{wt_head}");
    let has_internal_merges = !rev_list(&wt.worktree_root, &range, Some("--merges"))
        .await?
        .is_empty();

    let rebased_head = if effective_base == main_head && !has_internal_merges {
        wt_head
    } else {
        let rebase = run_git_write_op(
            &wt.worktree_root,
            &["rebase", "--onto", &main_head, &effective_base],
        )
        .await?;
        if !rebase.status.success() {
            let conflicting_files = run_git_stdout(
                &wt.worktree_root,
                &["diff", "--name-only", "--diff-filter=U"],
            )
            .await
            .map(|text| {
                text.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
            let detail = combined_output_text(&rebase);
            let _ = run_git(&wt.worktree_root, &["rebase", "--abort"]).await;
            return Ok(IntegrationOutcome::RebaseConflict {
                target_branch: main_branch,
                main_head,
                conflicting_files,
                detail,
            });
        }
        run_git_stdout(&wt.worktree_root, &["rev-parse", "--verify", "HEAD"])
            .await
            .ok_or_else(|| io::Error::other("rebase 后无法读取临时工作区 HEAD"))?
    };

    let landed_range = format!("{main_head}..{rebased_head}");
    let landed_commits = rev_list(&wt.worktree_root, &landed_range, None).await?;
    if landed_commits.is_empty() {
        if cleanup_immediately {
            remove_worktree_best_effort(wt).await;
            let mut integrated = wt.clone();
            integrated.base_commit = main_head;
            integrated.status = WorktreeStatus::Integrated;
            integrated.integrated_commits = Vec::new();
            let _ = store.upsert_task_worktree(&integrated).await;
        }
        return Ok(IntegrationOutcome::AlreadyApplied);
    }

    // Persist updated base_commit so a later retry after MainDirtyConflict won't re-rebase.
    if wt.base_commit != main_head {
        let mut updated = wt.clone();
        updated.base_commit = main_head.clone();
        let _ = store.upsert_task_worktree(&updated).await;
    }

    // 4. Advance main checkout strictly via --ff-only (guarantees linear commit history,
    //    preserves unrelated uncommitted changes in main_ws, and aborts atomically on overlap).
    let ff = run_git(&wt.repo_root, &["merge", "--ff-only", &rebased_head]).await?;
    if !ff.status.success() {
        let detail = combined_output_text(&ff);
        let files = extract_overwritten_files(&detail);
        return Ok(IntegrationOutcome::MainDirtyConflict {
            target_branch: main_branch,
            files,
            detail,
        });
    }

    let mut integrated = store
        .task_worktree(wt.task_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| wt.clone());
    integrated.base_commit = rebased_head;
    for sha in &landed_commits {
        if !integrated.integrated_commits.contains(sha) {
            integrated.integrated_commits.push(sha.clone());
        }
    }
    if cleanup_immediately {
        integrated.status = WorktreeStatus::Integrated;
        let _ = store.upsert_task_worktree(&integrated).await;
        remove_worktree_best_effort(&integrated).await;
    } else {
        let _ = store.upsert_task_worktree(&integrated).await;
    }

    tracing::info!(
        task_id = %wt.task_id,
        branch = ?main_branch,
        commits = ?landed_commits,
        "linearly integrated task worktree commits onto main checkout"
    );
    Ok(IntegrationOutcome::Integrated {
        branch: main_branch,
        commits: landed_commits,
    })
}

/// Remove an active worktree only if it has neither uncommitted edits nor
/// commits ahead of `base_commit` / main HEAD (used for reply-only turns).
pub(crate) async fn cleanup_if_unchanged(store: &Store, wt: &TaskWorktree) {
    if !wt.worktree_root.is_dir() {
        let mut cleaned = wt.clone();
        cleaned.status = WorktreeStatus::Cleaned;
        let _ = store.upsert_task_worktree(&cleaned).await;
        return;
    }
    let common_dir = git_common_dir(&wt.repo_root)
        .await
        .unwrap_or_else(|| wt.repo_root.clone());
    let lock = repo_lock(&common_dir);
    let _guard = lock.lock().await;

    let clean_tree = run_git(&wt.worktree_root, &["status", "--porcelain=v1", "-unormal"])
        .await
        .is_ok_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim().is_empty()
        });
    if !clean_tree {
        return;
    }
    let Some(wt_head) = run_git_stdout(&wt.worktree_root, &["rev-parse", "--verify", "HEAD"]).await
    else {
        return;
    };
    let main_head = run_git_stdout(&wt.repo_root, &["rev-parse", "--verify", "HEAD"]).await;
    let no_ahead = wt_head == wt.base_commit
        || main_head
            .as_deref()
            .is_some_and(|head| wt_head == head)
        || is_ancestor(&wt.worktree_root, &wt_head, &wt.base_commit).await;
    if no_ahead {
        remove_worktree_best_effort(wt).await;
        let mut cleaned = wt.clone();
        cleaned.status = WorktreeStatus::Cleaned;
        let _ = store.upsert_task_worktree(&cleaned).await;
    }
}

pub(crate) async fn remove_worktree_best_effort(wt: &TaskWorktree) {
    let _ = remove_worktree_dir(&wt.repo_root, &wt.worktree_root).await;
}

async fn remove_worktree_dir(repo_root: &Path, worktree_root: &Path) -> io::Result<()> {
    if let Some(path_str) = worktree_root.to_str() {
        let _ = run_git(repo_root, &["worktree", "remove", "--force", path_str]).await;
    }
    if worktree_root.exists() {
        let _ = tokio::fs::remove_dir_all(worktree_root).await;
    }
    let _ = run_git(repo_root, &["worktree", "prune"]).await;
    Ok(())
}

/// Format an actionable context note explaining the isolated worktree and linear
/// commit integration flow to the root assistant.
pub(crate) fn worktree_context_notice(wt: &TaskWorktree) -> String {
    let branch_note = wt
        .base_branch
        .as_deref()
        .map(|b| format!(" (branch `{b}` @ {})", &wt.base_commit[..wt.base_commit.len().min(7)]))
        .unwrap_or_else(|| format!(" (@ {})", &wt.base_commit[..wt.base_commit.len().min(7)]));
    format!(
        "Isolated task worktree active: your edits and commands run in temporary Git worktree `{}` for project `{}`{branch_note}. Because concurrent tasks are isolated in separate worktrees, do not waste turns negotiating file ownership with peers; focus peer coordination only on shared global decisions (such as whether to rebuild/package/restart separately or batch a single rebuild based on each task's progress, shared runtime services/ports, or cross-task contracts). Whoever finishes first integrates linearly onto the main branch as commit(s) (never a merge commit) and cleans up the worktree automatically—never wait for slower peers, never ask another conversation to notify you to merge, and never rely on the user to resume integration. If a rebase conflict occurs, resolve it here; if main has temporary overlapping dirty files, Polaris handles event-driven wakeup and automatic retry on its own.",
        wt.execution_workspace.display(),
        wt.project_workspace.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::{Goal, TaskState, TaskStatus};

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(dir).args(args);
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
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn init_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-b", "main"]);
        git(dir, &["config", "user.name", "Polaris Test"]);
        git(dir, &["config", "user.email", "test@example.invalid"]);
        git(dir, &["config", "commit.gpgSign", "false"]);
        std::fs::write(dir.join("base.txt"), "line1\nline2\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "initial commit"]);
    }

    async fn create_task(store: &Store, ws: &Path, status: TaskStatus, goal: &str) -> TaskId {
        let goal = Goal {
            id: Default::default(),
            text: goal.into(),
        };
        store.put_goal(&goal).await.unwrap();
        let id = TaskId::new();
        store
            .put_task(
                &TaskState {
                    id,
                    goal_id: goal.id,
                    status,
                },
                ws.to_str().unwrap(),
            )
            .await
            .unwrap();
        id
    }

    #[tokio::test]
    async fn clean_repo_isolates_first_task_while_dirty_solo_repo_preserves_user_edits() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        // Clean Git repo: even the very first task gets an isolated worktree so
        // `main` stays clean and a faster second task can land first.
        let task_a = create_task(&store, &repo, TaskStatus::Running, "Slow Task A").await;
        let wt_a = prepare_task_workspace(&store, task_a, &repo)
            .await
            .expect("first task on clean repo should receive isolated worktree");
        assert_ne!(wt_a.execution_workspace, std::fs::canonicalize(&repo).unwrap());
        assert!(wt_a.execution_workspace.join("base.txt").is_file());
        assert_eq!(wt_a.base_branch.as_deref(), Some("main"));

        let task_b = create_task(&store, &repo, TaskStatus::Running, "Fast Task B").await;
        let wt_b = prepare_task_workspace(&store, task_b, &repo)
            .await
            .expect("concurrent task should receive its own isolated worktree");
        assert_ne!(wt_b.worktree_root, wt_a.worktree_root);

        // Re-preparing the same task reuses its existing active worktree.
        let reopened = prepare_task_workspace(&store, task_b, &repo)
            .await
            .expect("should reopen active worktree");
        assert_eq!(reopened.worktree_root, wt_b.worktree_root);

        // Slow Task A edits base.txt in its worktree without finishing; Fast Task B
        // finishes first and lands linearly onto main without being blocked by Task A.
        std::fs::write(wt_a.execution_workspace.join("slow.txt"), "slow\n").unwrap();
        std::fs::write(wt_b.execution_workspace.join("fast.txt"), "fast\n").unwrap();
        let out_b = integrate_task_worktree(&store, &wt_b, "feat: fast B lands first")
            .await
            .unwrap();
        assert!(matches!(out_b, IntegrationOutcome::Integrated { .. }));
        assert_eq!(std::fs::read_to_string(repo.join("fast.txt")).unwrap(), "fast\n");

        // Slow Task A finishes later and rebases linearly onto Fast Task B.
        let out_a = integrate_task_worktree(&store, &wt_a, "feat: slow A lands second")
            .await
            .unwrap();
        assert!(matches!(out_a, IntegrationOutcome::Integrated { .. }));
        assert_eq!(std::fs::read_to_string(repo.join("slow.txt")).unwrap(), "slow\n");
        assert!(git(&repo, &["rev-list", "--merges", "HEAD"]).is_empty());

        // Pre-existing dirty repo with NO peer contention stays in-place so the
        // user's uncommitted local edits remain untouched.
        store.set_task_status(task_a, TaskStatus::Succeeded).await.unwrap();
        store.set_task_status(task_b, TaskStatus::Succeeded).await.unwrap();
        std::fs::write(repo.join("base.txt"), "user dirty draft\n").unwrap();
        let solo_dirty = create_task(&store, &repo, TaskStatus::Running, "Solo Dirty").await;
        assert!(
            prepare_task_workspace(&store, solo_dirty, &repo).await.is_none(),
            "solo task on pre-existing dirty repo should stay in-place"
        );

        // A second concurrent task on that dirty repo still gets an isolated worktree.
        let peer_dirty = create_task(&store, &repo, TaskStatus::Running, "Peer Dirty").await;
        let wt_peer = prepare_task_workspace(&store, peer_dirty, &repo)
            .await
            .expect("concurrent task on dirty repo should still isolate");
        assert_ne!(wt_peer.execution_workspace, std::fs::canonicalize(&repo).unwrap());
        remove_worktree_best_effort(&wt_peer).await;
    }

    #[tokio::test]
    async fn pending_integration_fifo_queue_events_and_conflict_notice_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
        let mut rx = store.subscribe_worktree_events();

        let task_1 = create_task(&store, &repo, TaskStatus::Halted, "Task 1").await;
        let task_2 = create_task(&store, &repo, TaskStatus::Halted, "Task 2").await;
        let wt_1 = prepare_task_workspace(&store, task_1, &repo).await.unwrap();
        let wt_2 = prepare_task_workspace(&store, task_2, &repo).await.unwrap();

        let now = Utc::now();
        let p2 = PendingWorktreeIntegration {
            subject: "second".into(),
            files: vec!["base.txt".into()],
            detail: "dirty".into(),
            user_seq: 1,
            role_id: AgentId::new(),
            summary: "summary 2".into(),
            artifacts: Vec::new(),
            published_message: None,
            supersede_ids: Vec::new(),
            queued_at: now + chrono::Duration::seconds(5),
        };
        let p1 = PendingWorktreeIntegration {
            subject: "first".into(),
            files: vec!["base.txt".into()],
            detail: "dirty".into(),
            user_seq: 1,
            role_id: AgentId::new(),
            summary: "summary 1".into(),
            artifacts: Vec::new(),
            published_message: None,
            supersede_ids: Vec::new(),
            queued_at: now,
        };
        store.mark_worktree_pending_integration(task_2, &p2).await.unwrap();
        store.mark_worktree_pending_integration(task_1, &p1).await.unwrap();

        assert!(matches!(
            rx.recv().await.unwrap(),
            WorktreeEvent::IntegrationPending { task_id, .. } if task_id == task_2
        ));
        assert!(matches!(
            rx.recv().await.unwrap(),
            WorktreeEvent::IntegrationPending { task_id, .. } if task_id == task_1
        ));

        let queued = store.list_pending_worktree_integrations().await.unwrap();
        assert_eq!(queued.len(), 2);
        assert_eq!(queued[0].0.task_id, task_1);
        assert_eq!(queued[1].0.task_id, task_2);

        store
            .set_worktree_conflict_notice(task_1, Some("rebase conflict detail"))
            .await
            .unwrap();
        assert_eq!(
            store.take_worktree_conflict_notice(task_1).await.unwrap().as_deref(),
            Some("rebase conflict detail")
        );
        assert!(store.take_worktree_conflict_notice(task_1).await.unwrap().is_none());

        remove_worktree_best_effort(&wt_1).await;
        remove_worktree_best_effort(&wt_2).await;
    }

    #[tokio::test]
    async fn concurrent_worktrees_integrate_as_linear_commits_without_merge_commits() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        let task_a = create_task(&store, &repo, TaskStatus::Running, "Task A").await;
        let task_b = create_task(&store, &repo, TaskStatus::Running, "Add feature B").await;
        let task_c = create_task(&store, &repo, TaskStatus::Running, "Add feature C").await;
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap();
        let wt_c = prepare_task_workspace(&store, task_c, &repo).await.unwrap();

        // Simulate unrelated uncommitted work in main checkout (e.g. Task A or user edits).
        std::fs::write(repo.join("unrelated-user-draft.txt"), "keep me\n").unwrap();

        // Task B leaves uncommitted changes -> Polaris commits & fast-forwards linearly.
        std::fs::write(wt_b.execution_workspace.join("feature_b.txt"), "b\n").unwrap();
        let out_b = integrate_task_worktree(&store, &wt_b, "feat: add feature B")
            .await
            .unwrap();
        let IntegrationOutcome::Integrated { branch, commits: commits_b } = out_b else {
            panic!("expected Integrated for B, got {out_b:?}");
        };
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(commits_b.len(), 1);
        assert!(!wt_b.worktree_root.exists());

        // Task C commits explicitly in its worktree (based on old HEAD) -> rebase + ff-only.
        std::fs::write(wt_c.execution_workspace.join("feature_c.txt"), "c\n").unwrap();
        git(&wt_c.execution_workspace, &["add", "feature_c.txt"]);
        git(&wt_c.execution_workspace, &["commit", "-m", "feat: add feature C"]);
        let out_c = integrate_task_worktree(&store, &wt_c, "fallback title")
            .await
            .unwrap();
        let IntegrationOutcome::Integrated { commits: commits_c, .. } = out_c else {
            panic!("expected Integrated for C, got {out_c:?}");
        };
        assert_eq!(commits_c.len(), 1);
        assert!(!wt_c.worktree_root.exists());

        // Verify main has both files, preserved unrelated draft, and ZERO merge commits.
        assert_eq!(std::fs::read_to_string(repo.join("feature_b.txt")).unwrap(), "b\n");
        assert_eq!(std::fs::read_to_string(repo.join("feature_c.txt")).unwrap(), "c\n");
        assert_eq!(
            std::fs::read_to_string(repo.join("unrelated-user-draft.txt")).unwrap(),
            "keep me\n"
        );
        let merges = git(&repo, &["rev-list", "--merges", "HEAD"]);
        assert!(merges.is_empty(), "main must not contain merge commits: {merges}");
        let log = git(&repo, &["log", "--format=%s"]);
        let subjects: Vec<&str> = log.lines().collect();
        assert_eq!(
            subjects,
            vec!["feat: add feature C", "feat: add feature B", "initial commit"]
        );

        let _ = task_a;
    }

    #[tokio::test]
    async fn rebase_conflict_leaves_main_untouched_and_retains_worktree_for_resolution() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        let _task_a = create_task(&store, &repo, TaskStatus::Running, "Task A").await;
        let task_b = create_task(&store, &repo, TaskStatus::Running, "Edit base B").await;
        let task_c = create_task(&store, &repo, TaskStatus::Running, "Edit base C").await;
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap();
        let wt_c = prepare_task_workspace(&store, task_c, &repo).await.unwrap();

        std::fs::write(wt_b.execution_workspace.join("base.txt"), "from B\nline2\n").unwrap();
        assert!(matches!(
            integrate_task_worktree(&store, &wt_b, "feat: B change")
                .await
                .unwrap(),
            IntegrationOutcome::Integrated { .. }
        ));
        let main_head_before = git(&repo, &["rev-parse", "HEAD"]);

        std::fs::write(wt_c.execution_workspace.join("base.txt"), "from C\nline2\n").unwrap();
        let conflict = integrate_task_worktree(&store, &wt_c, "feat: C change")
            .await
            .unwrap();
        match conflict {
            IntegrationOutcome::RebaseConflict { conflicting_files, .. } => {
                assert!(conflicting_files.iter().any(|f| f == "base.txt"));
            }
            other => panic!("expected RebaseConflict, got {other:?}"),
        }
        // Main is completely untouched and worktree is still usable (rebase aborted cleanly).
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), main_head_before);
        assert!(wt_c.worktree_root.is_dir());
        assert!(!wt_c.worktree_root.join(".git").is_dir()); // linked worktree uses .git file
        // Simulate agent resolving by rebasing manually onto main and retrying integration.
        git(&wt_c.execution_workspace, &["reset", "--hard", &main_head_before]);
        std::fs::write(
            wt_c.execution_workspace.join("base.txt"),
            "from B and C\nline2\n",
        )
        .unwrap();
        git(&wt_c.execution_workspace, &["add", "base.txt"]);
        git(&wt_c.execution_workspace, &["commit", "-m", "feat: combine B and C"]);
        assert!(matches!(
            integrate_task_worktree(&store, &wt_c, "feat: combine B and C")
                .await
                .unwrap(),
            IntegrationOutcome::Integrated { .. }
        ));
        assert_eq!(
            std::fs::read_to_string(repo.join("base.txt")).unwrap(),
            "from B and C\nline2\n"
        );
        assert!(git(&repo, &["rev-list", "--merges", "HEAD"]).is_empty());
    }

    #[tokio::test]
    async fn main_dirty_overlap_refuses_cleanly_without_clobbering_user_edits() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        let _task_a = create_task(&store, &repo, TaskStatus::Running, "Task A").await;
        let task_b = create_task(&store, &repo, TaskStatus::Running, "Task B").await;
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap();

        // Main checkout has uncommitted dirty edit on base.txt.
        std::fs::write(repo.join("base.txt"), "user local edit\n").unwrap();
        std::fs::write(wt_b.execution_workspace.join("base.txt"), "worktree edit\n").unwrap();

        let outcome = integrate_task_worktree(&store, &wt_b, "feat: edit base")
            .await
            .unwrap();
        match outcome {
            IntegrationOutcome::MainDirtyConflict { files, .. } => {
                assert!(files.iter().any(|f| f == "base.txt"));
            }
            other => panic!("expected MainDirtyConflict, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(repo.join("base.txt")).unwrap(),
            "user local edit\n"
        );
        assert!(wt_b.worktree_root.is_dir());
        remove_worktree_best_effort(&wt_b).await;
    }

    #[tokio::test]
    async fn unchanged_worktree_cleans_up_without_creating_commits() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        let _task_a = create_task(&store, &repo, TaskStatus::Running, "Task A").await;
        let task_b = create_task(&store, &repo, TaskStatus::Running, "Read-only B").await;
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap();
        let head_before = git(&repo, &["rev-parse", "HEAD"]);

        let outcome = integrate_task_worktree(&store, &wt_b, "read-only")
            .await
            .unwrap();
        assert_eq!(outcome, IntegrationOutcome::NoChanges);
        assert!(!wt_b.worktree_root.exists());
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(
            store.task_worktree(task_b).await.unwrap().unwrap().status,
            WorktreeStatus::Cleaned
        );
    }

    #[tokio::test]
    async fn subdirectory_workspace_maps_to_matching_worktree_subdirectory() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let sub = repo.join("crates").join("app");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("lib.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "add crate"]);

        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();
        let _task_a = create_task(&store, &sub, TaskStatus::Running, "Task A").await;
        let task_b = create_task(&store, &sub, TaskStatus::Running, "Task B").await;
        let wt_b = prepare_task_workspace(&store, task_b, &sub).await.unwrap();

        assert!(wt_b.execution_workspace.ends_with(Path::new("crates").join("app")));
        std::fs::write(
            wt_b.execution_workspace.join("lib.rs"),
            "pub fn v() -> u32 { 2 }\n",
        )
        .unwrap();
        assert!(matches!(
            integrate_task_worktree(&store, &wt_b, "feat: bump v")
                .await
                .unwrap(),
            IntegrationOutcome::Integrated { .. }
        ));
        assert_eq!(
            std::fs::read_to_string(sub.join("lib.rs")).unwrap(),
            "pub fn v() -> u32 { 2 }\n"
        );
    }

    #[tokio::test]
    async fn non_git_workspace_falls_back_cleanly_without_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let plain = temp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        let _task_a = create_task(&store, &plain, TaskStatus::Running, "Task A").await;
        let task_b = create_task(&store, &plain, TaskStatus::Running, "Task B").await;
        assert!(prepare_task_workspace(&store, task_b, &plain).await.is_none());
    }

    #[tokio::test]
    async fn delete_task_removes_retained_worktree_from_disk() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        let _task_a = create_task(&store, &repo, TaskStatus::Running, "Task A").await;
        let task_b = create_task(&store, &repo, TaskStatus::Running, "Task B").await;
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap();
        assert!(wt_b.worktree_root.is_dir());

        store
            .set_task_status(task_b, TaskStatus::Aborted)
            .await
            .unwrap();
        store.delete_task(task_b).await.unwrap();
        assert!(!wt_b.worktree_root.exists());
    }
}
