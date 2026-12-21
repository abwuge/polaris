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

mod approval;
pub use approval::WorktreeApproval;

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

/// Acquire the per-repository serialization lock shared with worktree integration
/// so direct Git operations on the main checkout never race with worktree landings.
pub async fn lock_repository(root: &Path) -> io::Result<tokio::sync::OwnedMutexGuard<()>> {
    let common_dir = git_common_dir(root)
        .await
        .ok_or_else(|| io::Error::other("无法定位 Git 仓库目录"))?;
    Ok(repo_lock(&common_dir).lock_owned().await)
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
    /// Keep the approved delivery until Git can apply it. Only a real
    /// content conflict warrants a new model turn.
    CheckoutBlocked {
        retry: IntegrationRetry,
        target_branch: Option<String>,
        files: Vec<String>,
        detail: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegrationRetry {
    CheckoutChanged,
    WorktreeAvailable,
    SigningRequired,
    UserRequested,
}

impl IntegrationRetry {
    pub fn requires_user(self) -> bool {
        matches!(self, Self::SigningRequired | Self::UserRequested)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeEvent {
    /// A task finished in its worktree and is queued for automatic event-driven
    /// linear integration as soon as the original checkout is ready.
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
    pub approval: WorktreeApproval,
    pub subject: String,
    pub requires_user: bool,
    #[serde(default)]
    pub signing_required: bool,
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

impl PendingWorktreeIntegration {
    pub(crate) fn wait_reason(&self) -> String {
        if self.signing_required {
            format!("已验收，待签名合入：{}", self.detail)
        } else if self.requires_user {
            format!("任务暂停：{}", self.detail)
        } else {
            format!("等待自动合入：{}", self.detail)
        }
    }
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
        if !pending.requires_user {
            if let Some(repo_root) = repo_root {
                self.notify_worktree_event(WorktreeEvent::IntegrationPending {
                    task_id: task,
                    repo_root: PathBuf::from(repo_root),
                });
            }
        }
        Ok(())
    }

    /// The caller holds the task lock. Keep a changed Git blocker visible
    /// on the root role even after reconnect, without a new inference.
    pub async fn update_integration_wait(
        &self,
        task: TaskId,
        pending: &PendingWorktreeIntegration,
    ) -> StoreResult<()> {
        let reason = pending.wait_reason();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "UPDATE task_worktrees SET pending_integration_json=?, updated_at=?
             WHERE task_id=? AND status='active' AND pending_integration_json IS NOT NULL",
        )
        .bind(serde_json::to_string(pending)?)
        .bind(Utc::now().to_rfc3339())
        .bind(task.to_string())
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE agent_nodes SET body=json_set(body, '$.result', ?) WHERE task_id=? AND id=?")
            .bind(reason)
            .bind(task.to_string())
            .bind(pending.role_id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.publish_integration_agent(task, pending.role_id).await
    }

    /// Emit the result of a headless Git attempt to an already-open chat.
    pub async fn publish_integration_agent(&self, task: TaskId, id: AgentId) -> StoreResult<()> {
        let node = self.agent(task, id).await?;
        self.append_event(&polaris_core::Event {
            seq: self.last_event_seq(task).await?.next(),
            task_id: task,
            agent_id: Some(id),
            timestamp: Utc::now(),
            kind: polaris_core::EventKind::AgentChanged { node },
            executor_intent: None,
        }).await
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

    async fn automatic_integration_root(&self, task: TaskId) -> StoreResult<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT repo_root FROM task_worktrees
             WHERE task_id = ? AND status = 'active' AND pending_integration_json IS NOT NULL
               AND json_extract(pending_integration_json, '$.requires_user') = 0",
        )
        .bind(task.to_string())
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn awaiting_automatic_integration(&self, task: TaskId) -> StoreResult<bool> {
        Ok(self.automatic_integration_root(task).await?.is_some())
    }

    /// Notify after releasing the chat lock. A rejected signing request
    /// must never be retried on background events or server restart.
    pub async fn notify_worktree_pending_if_present(&self, task: TaskId) {
        if let Ok(Some(repo_root)) = self.automatic_integration_root(task).await {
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

    pub async fn has_pending_signing_integration(&self, task: TaskId) -> StoreResult<bool> {
        let present: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM task_worktrees tw
             JOIN tasks t ON t.id = tw.task_id
             WHERE tw.task_id = ? AND tw.status = 'active'
               AND tw.pending_integration_json IS NOT NULL
               AND t.status = 'halted'
               AND json_extract(tw.pending_integration_json, '$.signing_required') = 1",
        )
        .bind(task.to_string())
        .fetch_optional(&self.pool)
        .await?;
        Ok(present.is_some())
    }

    /// List all verified worktrees currently parked waiting for commit signing
    /// authorization, ordered FIFO by completion time.
    pub async fn list_pending_signing_integrations(
        &self,
    ) -> StoreResult<Vec<polaris_core::PendingSigningIntegration>> {
        let rows = sqlx::query(
            "SELECT tw.task_id, tw.project_workspace, tw.repo_root, tw.base_branch,
                    tw.pending_integration_json, t.title, COALESCE(t.autonomous, 0) AS autonomous,
                    COALESCE(g.text, '') AS goal_text
             FROM task_worktrees tw
             JOIN tasks t ON t.id = tw.task_id
             LEFT JOIN goals g ON g.id = t.goal_id
             WHERE tw.status = 'active'
               AND tw.pending_integration_json IS NOT NULL
               AND t.status = 'halted'
               AND json_extract(tw.pending_integration_json, '$.signing_required') = 1
             ORDER BY tw.updated_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let id_raw: String = row.try_get("task_id")?;
            let Ok(uuid) = Uuid::parse_str(&id_raw) else {
                continue;
            };
            let raw_pending: String = row.try_get("pending_integration_json")?;
            let Ok(pending) = serde_json::from_str::<PendingWorktreeIntegration>(&raw_pending)
            else {
                continue;
            };
            let task_title: Option<String> = row.try_get("title")?;
            let goal_text: String = row.try_get("goal_text")?;
            let title = task_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| {
                    let s = pending.subject.trim();
                    (!s.is_empty()).then(|| s.to_owned())
                })
                .unwrap_or_else(|| {
                    let trimmed = goal_text.trim();
                    if trimmed.starts_with("[AUTONOMOUS_") {
                        "自主协作改动".into()
                    } else {
                        trimmed.chars().take(120).collect()
                    }
                });
            items.push(polaris_core::PendingSigningIntegration {
                task_id: TaskId(uuid),
                title,
                workspace: row.try_get("project_workspace")?,
                repo_root: row.try_get("repo_root")?,
                target_branch: row.try_get("base_branch")?,
                subject: pending.subject,
                detail: pending.detail,
                autonomous: row.try_get::<i64, _>("autonomous")? != 0,
                queued_at: pending.queued_at,
            });
        }
        items.sort_by_key(|item| item.queued_at);
        Ok(items)
    }

    /// Re-queue verified pending-signing worktrees for sequential headless
    /// signing and integration without invoking any model or promoting
    /// background autonomous tasks. When `task_ids` is empty, all pending-signing
    /// worktrees are queued in FIFO order.
    pub async fn queue_pending_signing_retries(
        &self,
        task_ids: &[TaskId],
    ) -> StoreResult<Vec<(TaskId, PathBuf)>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let rows = sqlx::query(
            "SELECT tw.task_id, tw.repo_root, tw.pending_integration_json
             FROM task_worktrees tw
             JOIN tasks t ON t.id = tw.task_id
             WHERE tw.status = 'active'
               AND tw.pending_integration_json IS NOT NULL
               AND t.status = 'halted'
               AND json_extract(tw.pending_integration_json, '$.signing_required') = 1
               AND json_extract(tw.pending_integration_json, '$.requires_user') = 1",
        )
        .fetch_all(&mut *tx)
        .await?;

        let filter: Option<std::collections::HashSet<TaskId>> =
            (!task_ids.is_empty()).then(|| task_ids.iter().copied().collect());
        let mut entries: Vec<(TaskId, PathBuf, PendingWorktreeIntegration)> = Vec::new();
        for row in rows {
            let id_raw: String = row.try_get("task_id")?;
            let Ok(uuid) = Uuid::parse_str(&id_raw) else {
                continue;
            };
            let task_id = TaskId(uuid);
            if filter.as_ref().is_some_and(|set| !set.contains(&task_id)) {
                continue;
            }
            let raw_pending: String = row.try_get("pending_integration_json")?;
            let Ok(pending) = serde_json::from_str::<PendingWorktreeIntegration>(&raw_pending)
            else {
                continue;
            };
            let repo_root = PathBuf::from(row.try_get::<String, _>("repo_root")?);
            entries.push((task_id, repo_root, pending));
        }
        entries.sort_by_key(|(_, _, pending)| pending.queued_at);

        let now = Utc::now().to_rfc3339();
        let mut queued = Vec::with_capacity(entries.len());
        for (task_id, repo_root, mut pending) in entries {
            pending.requires_user = false;
            pending.detail.clear();
            pending.files.clear();
            sqlx::query(
                "UPDATE task_worktrees
                 SET pending_integration_json = ?, updated_at = ?
                 WHERE task_id = ? AND status = 'active'",
            )
            .bind(serde_json::to_string(&pending)?)
            .bind(&now)
            .bind(task_id.to_string())
            .execute(&mut *tx)
            .await?;
            queued.push((task_id, repo_root));
        }
        tx.commit().await?;
        Ok(queued)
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
               AND json_extract(pending_integration_json, '$.requires_user') = 0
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

const DEFAULT_GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
const GIT_COMMIT_REBASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

struct GitProcessGroupGuard {
    pid: Option<u32>,
}

impl GitProcessGroupGuard {
    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for GitProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            #[cfg(unix)]
            {
                use rustix::process::{kill_process_group, Pid, Signal};
                if let Some(group) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
                    let _ = kill_process_group(group, Signal::KILL);
                }
            }
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("taskkill")
                    .args(["/T", "/F", "/PID", &pid.to_string()])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }
}

fn git_command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    #[cfg(unix)]
    cmd.process_group(0);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(key);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

async fn run_git_command_with_timeout(
    mut cmd: Command,
    timeout: std::time::Duration,
) -> io::Result<Output> {
    use tokio::io::AsyncReadExt;

    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    let mut pg_guard = GitProcessGroupGuard { pid: child.id() };
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let collect = async {
        let read_out = async {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stdout_pipe.take() {
                pipe.read_to_end(&mut buf).await?;
            }
            Ok::<Vec<u8>, io::Error>(buf)
        };
        let read_err = async {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stderr_pipe.take() {
                pipe.read_to_end(&mut buf).await?;
            }
            Ok::<Vec<u8>, io::Error>(buf)
        };
        let (status, stdout, stderr) = tokio::try_join!(child.wait(), read_out, read_err)?;
        Ok::<Output, io::Error>(Output {
            status,
            stdout,
            stderr,
        })
    };
    match tokio::time::timeout(timeout, collect).await {
        Ok(Ok(output)) => {
            pg_guard.disarm();
            Ok(output)
        }
        Ok(Err(err)) => {
            drop(pg_guard);
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(err)
        }
        Err(_) => {
            drop(pg_guard);
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "Git 命令执行超时（超过 {} 秒），已终止进程组",
                    timeout.as_secs().max(1)
                ),
            ))
        }
    }
}

async fn run_git_with_timeout(
    dir: &Path,
    args: &[&str],
    timeout: std::time::Duration,
) -> io::Result<Output> {
    let mut cmd = git_command(dir);
    cmd.args(args);
    run_git_command_with_timeout(cmd, timeout).await
}

async fn run_git(dir: &Path, args: &[&str]) -> io::Result<Output> {
    run_git_with_timeout(dir, args, DEFAULT_GIT_TIMEOUT).await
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

pub fn is_commit_hash(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn checkout_git_dir(root: &Path) -> io::Result<PathBuf> {
    let dir = root.join(".git");
    if dir.is_dir() {
        return Ok(dir);
    }
    run_git_stdout(root, &["rev-parse", "--absolute-git-dir"])
        .await
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("无法定位 Git 工作树目录"))
}

/// Read only this checkout's Git state, including when the project itself
/// is a linked worktree. Never remove locks or abort a pre-existing operation.
pub async fn git_in_progress(root: &Path) -> io::Result<bool> {
    let dir = checkout_git_dir(root).await?;
    for marker in [
        "index.lock", "rebase-apply", "rebase-merge", "MERGE_HEAD",
        "CHERRY_PICK_HEAD", "REVERT_HEAD", "sequencer",
    ] {
        if dir.join(marker).try_exists()? {
            return Ok(true);
        }
    }
    Ok(false)
}

// A marker can appear between preflight and the command. Only undo the
// rebase Git actually started for this pair of tips.
fn owns_rebase(dir: &Path, original: &str, onto: &str) -> bool {
    ["rebase-merge", "rebase-apply"].iter().any(|name| {
        let state = dir.join(name);
        let matches = |file: &str, expected: &str| {
            std::fs::read_to_string(state.join(file)).is_ok_and(|v| v.trim() == expected)
        };
        matches("orig-head", original) && matches("onto", onto)
    })
}

/// Record the sequencer's tip before post-rewrite runs. Counting commits
/// cannot distinguish a hook's extra commit from a skipped upstream patch.
async fn record_rebase_tip(
    root: &Path,
    onto: &str,
    command: &mut Command,
) -> io::Result<Option<tempfile::TempPath>> {
    let hook = run_git_stdout(root, &[
        "rev-parse", "--path-format=absolute", "--git-path", "hooks/post-rewrite",
    ]).await.ok_or_else(|| io::Error::other("无法定位 Git 变基钩子"))?;
    let hook = root.join(hook);
    let installed = hook.try_exists()? || (cfg!(windows) && hook.with_extension("exe").try_exists()?);
    if !installed {
        return Ok(None);
    }
    // All patches may already be upstream. Each successful pick replaces
    // the initial tip. Keep paths out of the shell command itself.
    let path = tempfile::NamedTempFile::new()?.into_temp_path();
    tokio::fs::write(&path, onto).await?;
    // --exec otherwise keeps commits that become empty during the rebase.
    command.env("POLARIS_REBASE_TIP", path.as_os_str()).args([
        "--empty=drop",
        "--exec",
        r#"git rev-parse --verify HEAD > "$POLARIS_REBASE_TIP""#,
    ]);
    Ok(Some(path))
}

fn needs_attention(wt: &TaskWorktree, operation: &str, detail: &str) -> IntegrationOutcome {
    let detail = crate::util::scrub(detail);
    IntegrationOutcome::CheckoutBlocked {
        target_branch: wt.base_branch.clone(),
        files: Vec::new(),
        retry: IntegrationRetry::UserRequested,
        detail: format!(
            "{operation}失败。已保留改动和验收结果，请检查 Git 配置或签名授权后点「继续」。\n{}",
            detail.chars().take(1200).collect::<String>()
        ),
    }
}

fn signing_needed(wt: &TaskWorktree, operation: &str, detail: &str) -> IntegrationOutcome {
    let detail = crate::util::scrub(detail);
    IntegrationOutcome::CheckoutBlocked {
        target_branch: wt.base_branch.clone(),
        files: Vec::new(),
        retry: IntegrationRetry::SigningRequired,
        detail: format!(
            "{operation}等待 Git 提交签名授权。已保留通过验收的改动在隔离工作区，不会阻塞其他任务或巡查；确认签名密钥/代理可用后可一键「签名合入」或点「继续」。\n{}",
            detail.chars().take(1200).collect::<String>()
        ),
    }
}

/// Detect whether a failed `git commit` or `git rebase` was caused by the user's
/// configured commit signing setup (OpenPGP, SSH/1Password/YubiKey, X.509) being
/// temporarily locked or unavailable. Never classifies failures when
/// `commit.gpgsign` is disabled.
async fn is_commit_signing_failure(dir: &Path, detail: &str) -> bool {
    let signing_enabled = run_git_stdout(dir, &["config", "--bool", "--get", "commit.gpgsign"])
        .await
        .as_deref()
        == Some("true");
    if !signing_enabled {
        return false;
    }
    let lower = detail.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "gpg failed to sign",
        "failed to sign the data",
        "failed to write commit object",
        "could not run gpg",
        "signing failed",
        "no secret key",
        "agent returned an error",
        "agent refused operation",
        "failed to fill whole buffer",
        "pinentry",
        "user canceled",
        "user cancelled",
        "1password",
        "op-ssh-sign",
        "ssh-keygen",
    ];
    if MARKERS.iter().any(|marker| lower.contains(marker)) {
        return true;
    }
    if lower.contains("cannot run") || lower.contains("unable to run") {
        for key in [
            "gpg.program",
            "gpg.ssh.program",
            "gpg.openpgp.program",
            "gpg.x509.program",
        ] {
            if let Some(program) = run_git_stdout(dir, &["config", "--get", key]).await {
                let program_lower = program.trim().to_ascii_lowercase();
                if !program_lower.is_empty() && lower.contains(&program_lower) {
                    return true;
                }
                if let Some(name) = Path::new(program.trim())
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(str::to_ascii_lowercase)
                {
                    if !name.is_empty() && lower.contains(&name) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

async fn checkout_head(dir: &Path) -> io::Result<(String, Option<String>)> {
    let head = run_git_stdout(dir, &["rev-parse", "--verify", "HEAD"])
        .await
        .ok_or_else(|| io::Error::other("无法读取主工作区 HEAD"))?;
    let output = run_git(dir, &["symbolic-ref", "--quiet", "HEAD"]).await?;
    let branch = match output.status.code() {
        Some(0) => Some(
            String::from_utf8(output.stdout)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
                .trim_end_matches(['\r', '\n'])
                .strip_prefix("refs/heads/")
                .ok_or_else(|| io::Error::other("主工作区 HEAD 未指向本地分支"))?
                .to_owned(),
        ),
        Some(1) => None, // Detached HEAD.
        _ => return Err(io::Error::other(stderr_text(&output))),
    };
    Ok((head, branch))
}

async fn git_repo_info(workspace: &Path) -> Option<GitRepoInfo> {
    let common_dir = git_common_dir(workspace).await?;
    let repo_root = git_toplevel(workspace).await?;
    let (head_commit, branch) = checkout_head(&repo_root).await.ok()?;
    let subdir = workspace.strip_prefix(&repo_root).ok()?.to_path_buf();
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
    run_git(repo_root, &["--no-optional-locks", "status", "--porcelain=v1", "-unormal"])
        .await
        .is_ok_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim().is_empty()
        })
}

/// Include the branch name as well as the commit and dirty paths. Switching
/// between two branches at the same commit must wake the integration queue.
pub async fn repo_conflict_fingerprint(repo_root: &Path) -> Option<String> {
    let status = run_git(
        repo_root,
        &["--no-optional-locks", "status", "--porcelain=v2", "--branch", "--no-ahead-behind", "-unormal"],
    )
    .await
    .ok()?;
    if !status.status.success() {
        return None;
    }
    let busy = git_in_progress(repo_root).await.ok()?;
    Some(format!("{busy}\n{}", String::from_utf8_lossy(&status.stdout)))
}

/// A saved worktree can be temporarily unavailable during a restart. Validate
/// its identity before resuming or integrating; never infer an empty result.
async fn worktree_common_dir(wt: &TaskWorktree) -> io::Result<PathBuf> {
    if !wt.worktree_root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("找不到任务工作区，请恢复目录后重试：{}", wt.worktree_root.display()),
        ));
    }
    let common_dir = git_common_dir(&wt.repo_root)
        .await
        .ok_or_else(|| io::Error::other(format!("无法访问原仓库：{}", wt.repo_root.display())))?;
    if !wt.worktree_root.join(".git").is_file()
        || git_toplevel(&wt.repo_root).await.as_ref() != Some(&wt.repo_root)
        || git_common_dir(&wt.worktree_root).await.as_ref() != Some(&common_dir)
        || git_toplevel(&wt.worktree_root).await.as_ref() != Some(&wt.worktree_root)
    {
        return Err(io::Error::other(format!(
            "无法确认任务工作区属于原仓库，请检查 Git 工作树后重试：{}",
            wt.worktree_root.display()
        )));
    }
    Ok(common_dir)
}

/// The task may legitimately delete its selected subdirectory. Check this
/// mapping only before executing commands, not when landing a deletion.
async fn check_execution_workspace(wt: &TaskWorktree, workspace: &Path) -> io::Result<()> {
    if !wt.execution_workspace.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("找不到任务执行目录，请恢复后重试：{}", wt.execution_workspace.display()),
        ));
    }
    let relative = workspace.strip_prefix(&wt.repo_root)
        .map_err(|_| io::Error::other("所选目录已不在原仓库内"))?;
    if workspace != wt.project_workspace
        || wt.worktree_root.join(relative) != wt.execution_workspace
        || tokio::fs::canonicalize(&wt.execution_workspace).await? != wt.execution_workspace
    {
        return Err(io::Error::other(format!(
            "任务执行目录与原项目路径不符，请检查目录后重试：{}",
            wt.execution_workspace.display()
        )));
    }
    Ok(())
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
) -> io::Result<Option<TaskWorktree>> {
    let canonical_ws = tokio::fs::canonicalize(logical_workspace).await?;
    // 1. Reuse an existing active worktree for this task (recovery / retry / followup).
    if let Some(existing) = store.active_task_worktree(task).await.map_err(io::Error::other)? {
        worktree_common_dir(&existing).await?;
        check_execution_workspace(&existing, &canonical_ws).await?;
        return Ok(Some(existing));
    }

    // 2. Discover Git repo metadata. Non-Git or unborn repos stay in-place.
    let Some(info) = git_repo_info(&canonical_ws).await else {
        return Ok(None);
    };
    let lock = repo_lock(&info.common_dir);
    let _guard = lock.lock().await;

    // 3. Proactively isolate whenever the main checkout is clean (so a slow
    //    first task never dirties `main` and blocks a faster task), when
    //    another task already contends for this repository checkout, or when
    //    the task is an unpromoted background autonomous task (which must
    //    always stay isolated from the user's dirty working tree).
    let force_background_isolation = store
        .is_task_autonomous_background(task)
        .await
        .map_err(io::Error::other)?;
    if !force_background_isolation
        && !is_repo_working_tree_clean(&info.repo_root).await
        && !has_workspace_contention(store, task, &info).await.map_err(io::Error::other)?
    {
        return Ok(None);
    }

    // 4. Create an isolated detached worktree under Polaris data dir.
    let worktrees_dir = store.worktrees_dir();
    tokio::fs::create_dir_all(&worktrees_dir).await?;
    let worktree_root = worktrees_dir.join(task.to_string());
    if worktree_root.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("任务工作区已存在，请确认原有改动后重试：{}", worktree_root.display()),
        ));
    }
    let wt_str = worktree_root
        .to_str()
        .ok_or_else(|| io::Error::other("任务工作区路径不是有效的 UTF-8"))?;
    let output = run_git(
        &info.repo_root,
        &["worktree", "add", "--detach", wt_str, &info.head_commit],
    )
    .await?;
    if !output.status.success() {
        return Err(io::Error::other(format!("无法创建任务工作区：{}", stderr_text(&output))));
    }

    let worktree_root = tokio::fs::canonicalize(&worktree_root)
        .await
        .unwrap_or(worktree_root);
    let execution_workspace = if info.subdir.as_os_str().is_empty() {
        worktree_root.clone()
    } else {
        worktree_root.join(&info.subdir)
    };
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
    if let Err(error) = check_execution_workspace(&record, &record.project_workspace).await {
        let _ = remove_worktree_dir(&record, false).await;
        return Err(error);
    }
    if let Err(error) = store.upsert_task_worktree(&record).await {
        let _ = remove_worktree_dir(&record, false).await;
        return Err(io::Error::other(error));
    }
    tracing::info!(
        task_id = %task,
        project = %record.project_workspace.display(),
        worktree = %record.execution_workspace.display(),
        base_commit = %record.base_commit,
        "allocated isolated Git worktree for concurrent task"
    );
    Ok(Some(record))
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
        .take(100)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "chore: apply task changes".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn extract_overwritten_files(stderr: &str) -> Vec<String> {
    // Both file and directory collisions list paths with a tab. The headings
    // vary by locale, and whitespace after the tab belongs to the filename.
    stderr
        .lines()
        .filter_map(|line| line.strip_prefix('\t'))
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

async fn has_ignored_collision(root: &Path, files: &[String]) -> io::Result<bool> {
    if files.is_empty() {
        return Ok(false);
    }
    // Only check paths Git actually refused. Unrelated ignored files must
    // not disable automatic retries for normal tracked or untracked edits.
    let mut args = vec![
        "--literal-pathspecs", "ls-files", "--others", "--ignored", "--exclude-standard",
        "--directory", "--no-empty-directory", "--",
    ];
    args.extend(files.iter().map(String::as_str));
    let output = run_git(root, &args).await?;
    if !output.status.success() {
        return Err(io::Error::other(stderr_text(&output)));
    }
    Ok(!output.stdout.is_empty())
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
    let outcome = integrate_task_worktree_deferred(store, wt, commit_subject).await;
    finalize_integrated_worktree(store, wt, &outcome).await;
    Ok(outcome)
}

#[cfg(test)]
async fn integrate_task_worktree_deferred(
    store: &Store,
    wt: &TaskWorktree,
    commit_subject: &str,
) -> IntegrationOutcome {
    match WorktreeApproval::capture(wt).await {
        Ok(mut approval) => integrate_reviewed_worktree(store, wt, commit_subject, &mut approval).await,
        Err(error) => needs_attention(wt, "核对工作区", &error.to_string()),
    }
}

/// Only advance the reviewed revision across our own successful Git operations.
/// The caller persists it with any blocker and finalizes after saving delivery.
pub async fn integrate_reviewed_worktree(
    store: &Store,
    wt: &TaskWorktree,
    commit_subject: &str,
    approval: &mut WorktreeApproval,
) -> IntegrationOutcome {
    // A missing worktree cannot be repaired by another model turn in that
    // directory. Save the verified delivery for the coordinator to retry.
    match integrate_pending_worktree(store, wt, commit_subject, approval).await {
        Err(error) if error.kind() == io::ErrorKind::NotFound && !wt.worktree_root.is_dir() => {
            IntegrationOutcome::CheckoutBlocked {
                retry: IntegrationRetry::WorktreeAvailable,
                target_branch: wt.base_branch.clone(),
                files: Vec::new(),
                detail: error.to_string(),
            }
        }
        Err(error) => needs_attention(wt, "合入", &error.to_string()),
        Ok(outcome) => outcome,
    }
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
        IntegrationOutcome::RebaseConflict { .. } | IntegrationOutcome::CheckoutBlocked { .. } => {
            return;
        }
    }
    // A process may have written new files after the verified commit landed.
    // Preserve that work for a follow-up instead of force-removing the checkout.
    let removal = {
        let common_dir = match worktree_common_dir(&record).await {
            Ok(dir) => Some(dir),
            Err(_) => git_common_dir(&record.repo_root).await,
        };
        let _guard = match common_dir {
            Some(dir) => Some(repo_lock(&dir).lock_owned().await),
            None => None,
        };
        remove_worktree_dir(&record, false).await
    };
    if let Err(error) = removal {
        tracing::warn!(task_id = %wt.task_id, %error, "retaining task worktree after integration");
        record.status = WorktreeStatus::Active;
    }
    let _ = store.upsert_task_worktree(&record).await;
    let _ = store.clear_worktree_pending_integration(wt.task_id).await;
    let _ = store.set_worktree_conflict_notice(wt.task_id, None).await;
    store.notify_worktree_event(WorktreeEvent::Integrated {
        task_id: record.task_id,
        repo_root: record.repo_root,
    });
}

/// Integrate approved changes. The caller finalizes the worktree only after
/// it has persisted the delivery.
async fn integrate_pending_worktree(
    store: &Store,
    wt: &TaskWorktree,
    commit_subject: &str,
    approval: &mut WorktreeApproval,
) -> io::Result<IntegrationOutcome> {
    let common_dir = worktree_common_dir(wt).await?;
    let lock = repo_lock(&common_dir);
    let _guard = lock.lock().await;

    let (main_head, main_branch) = checkout_head(&wt.repo_root).await?;

    if git_in_progress(&wt.worktree_root).await? {
        return Ok(IntegrationOutcome::CheckoutBlocked {
            retry: IntegrationRetry::WorktreeAvailable,
            target_branch: wt.base_branch.clone(),
            files: Vec::new(),
            detail: "任务工作区正在执行 Git 操作，结束后将自动合入。".into(),
        });
    }

    // The coordinator can resume hours later. Never stage a different checkout
    // or include files added after the last review.
    let (current, staging) = WorktreeApproval::inspect(wt).await?;
    if current != *approval {
        return Ok(approval::changed(wt));
    }
    if staging == approval::Staging::Partial {
        return Ok(IntegrationOutcome::CheckoutBlocked {
            retry: IntegrationRetry::UserRequested,
            target_branch: wt.base_branch.clone(),
            files: Vec::new(),
            detail: "任务工作区中同一路径的暂存内容与工作文件不同，已保留两个版本。请先整理暂存区，再发送消息要求重新验收。".into(),
        });
    }
    let dirty = approval.dirty();
    let mut wt_head = approval.head.clone();

    // A read-only task has nothing to land, even if the user switched branches.
    if !dirty && wt_head == wt.base_commit && wt.integrated_commits.is_empty() {
        return Ok(IntegrationOutcome::NoChanges);
    }

    let blocked = |detail: String| IntegrationOutcome::CheckoutBlocked {
        retry: IntegrationRetry::CheckoutChanged,
        target_branch: wt.base_branch.clone(),
        files: Vec::new(),
        detail,
    };
    if main_branch != wt.base_branch {
        return Ok(blocked(format!(
            "主工作区已切换到 {}，恢复到 {} 后将自动合入。",
            main_branch.as_deref().unwrap_or("分离的 HEAD"),
            wt.base_branch.as_deref().unwrap_or("分离的 HEAD"),
        )));
    }

    if git_in_progress(&wt.repo_root).await? {
        return Ok(blocked("主工作区正在执行 Git 操作，结束后将自动合入。".into()));
    }

    // 2. Commit any uncommitted non-ignored changes in the worktree first.
    if staging == approval::Staging::NeedsAdd {
        let add = run_git(&wt.worktree_root, &["add", "-A"]).await?;
        if !add.status.success() {
            return Ok(needs_attention(wt, "暂存改动", &combined_output_text(&add)));
        }
        let (staged_state, staging) = WorktreeApproval::inspect(wt).await?;
        if staging != approval::Staging::Ready || !approval.same_contents(&staged_state) {
            return Ok(approval::changed(wt));
        }
        *approval = staged_state;
    }
    if dirty {
        let staged = run_git(&wt.worktree_root, &["diff", "--cached", "--quiet"]).await?;
        let has_staged = match staged.status.code() {
            Some(0) => false,
            Some(1) => true,
            _ => return Ok(needs_attention(wt, "检查暂存区", &combined_output_text(&staged))),
        };
        if has_staged {
            let tree = run_git_stdout(&wt.worktree_root, &["write-tree"]).await
                .ok_or_else(|| io::Error::other("无法核对暂存区文件"))?;
            let subject = sanitize_commit_subject(commit_subject);
            let commit = run_git_with_timeout(
                &wt.worktree_root,
                &["commit", "-m", &subject],
                GIT_COMMIT_REBASE_TIMEOUT,
            )
            .await?;
            let after = WorktreeApproval::observe(wt).await?;
            if !commit.status.success() {
                if after != *approval {
                    return Ok(approval::changed(wt));
                }
                let output = combined_output_text(&commit);
                if is_commit_signing_failure(&wt.worktree_root, &output).await {
                    return Ok(signing_needed(wt, "提交改动", &output));
                }
                return Ok(needs_attention(wt, "提交改动", &output));
            }
            // A hook may change the index, write another commit or leave
            // unstaged edits while an external signer is open.
            let identity = run_git_stdout(&wt.worktree_root, &["show", "-s", "--format=%P %T", &after.head]).await;
            if after.dirty() || identity != Some(format!("{wt_head} {tree}")) {
                return Ok(approval::changed(wt));
            }
            wt_head.clone_from(&after.head);
            *approval = after;
        } else {
            return Ok(approval::changed(wt));
        }
    }

    if wt_head == main_head || is_ancestor(&wt.worktree_root, &wt_head, &main_head).await {
        return Ok(IntegrationOutcome::NoChanges);
    }

    // Replaying a rewritten branch from its new merge base would also replay
    // commits that were already present before this task started.
    if wt.base_commit != main_head
        && !is_ancestor(&wt.worktree_root, &wt.base_commit, &main_head).await
    {
        return Ok(blocked("主工作区的提交历史已改变，恢复原任务基线后将自动合入。".into()));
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
        let mut command = git_command(&wt.worktree_root);
        command.args(["rebase", "--no-autostash", "--no-update-refs"]);
        let expected = record_rebase_tip(&wt.worktree_root, &main_head, &mut command).await?;
        command.args(["--onto", &main_head, &effective_base]);
        let rebase = match run_git_command_with_timeout(command, GIT_COMMIT_REBASE_TIMEOUT).await {
            Ok(output) => output,
            Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                if let Ok(dir) = checkout_git_dir(&wt.worktree_root).await {
                    if owns_rebase(&dir, &wt_head, &main_head) {
                        let _ = run_git(&wt.worktree_root, &["rebase", "--abort"]).await;
                    }
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        if !rebase.status.success() {
            let conflicting_files: Vec<String> = run_git_stdout(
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
            // Git can stop before applying a patch, for example when a
            // signing program or hook refuses a commit. No file to resolve.
            let dir = checkout_git_dir(&wt.worktree_root).await?;
            if !owns_rebase(&dir, &wt_head, &main_head) {
                return Ok(needs_attention(wt, "变基", &detail));
            }
            let abort = run_git(&wt.worktree_root, &["rebase", "--abort"]).await?;
            if !abort.status.success() {
                return Ok(needs_attention(wt, "中止变基", &combined_output_text(&abort)));
            }
            if conflicting_files.is_empty() {
                if is_commit_signing_failure(&wt.worktree_root, &detail).await {
                    return Ok(signing_needed(wt, "变基", &detail));
                }
                return Ok(needs_attention(wt, "变基", &detail));
            }
            return Ok(IntegrationOutcome::RebaseConflict {
                target_branch: main_branch,
                main_head,
                conflicting_files,
                detail,
            });
        }
        let after = WorktreeApproval::observe(wt).await?;
        if after.dirty() || !is_ancestor(&wt.worktree_root, &main_head, &after.head).await {
            return Ok(approval::changed(wt));
        }
        if let Some(path) = expected {
            if tokio::fs::read_to_string(&path).await?.trim_end() != after.head {
                return Ok(approval::changed(wt));
            }
        }
        *approval = after;
        approval.head.clone()
    };

    let landed_range = format!("{main_head}..{rebased_head}");
    let landed_commits = rev_list(&wt.worktree_root, &landed_range, None).await?;
    if landed_commits.is_empty() {
        return Ok(IntegrationOutcome::AlreadyApplied);
    }

    // Persist the new base so a blocked integration need not rebase again.
    if wt.base_commit != main_head {
        let mut updated = wt.clone();
        updated.base_commit = main_head.clone();
        let _ = store.upsert_task_worktree(&updated).await;
    }

    // The repository mutex serializes Polaris tasks, not external Git commands.
    // Recheck after commit/rebase hooks and immediately before advancing HEAD.
    let (current_head, current_branch) = checkout_head(&wt.repo_root).await?;
    if current_branch != main_branch || current_head != main_head {
        return Ok(blocked("合入期间主工作区的分支或提交已变化，将自动重试。".into()));
    }

    if git_in_progress(&wt.repo_root).await? {
        return Ok(blocked("主工作区正在执行 Git 操作，结束后将自动合入。".into()));
    }

    // A fast-forward alone can overwrite ignored files or auto-stash a
    // user's edits when merge.autoStash is configured.
    let ff = run_git(
        &wt.repo_root,
        &["merge", "--ff-only", "--no-overwrite-ignore", "--no-autostash", &rebased_head],
    ).await?;
    if !ff.status.success() {
        let detail = combined_output_text(&ff);
        let files = extract_overwritten_files(&stderr_text(&ff));
        // Ignored files are invisible to the coordinator's status watcher.
        if has_ignored_collision(&wt.repo_root, &files).await? {
            return Ok(IntegrationOutcome::CheckoutBlocked {
                retry: IntegrationRetry::UserRequested,
                target_branch: main_branch,
                files,
                detail: format!(
                    "合入会覆盖主工作区中被 Git 忽略的文件。请先移开冲突的本地文件，再点「继续」。\n{}",
                    crate::util::scrub(&detail)
                ),
            });
        }
        return Ok(IntegrationOutcome::CheckoutBlocked {
            retry: IntegrationRetry::CheckoutChanged,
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
    let _ = store.upsert_task_worktree(&integrated).await;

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
    let Ok(common_dir) = worktree_common_dir(wt).await else {
        return;
    };
    let lock = repo_lock(&common_dir);
    let _guard = lock.lock().await;

    if remove_worktree_dir(wt, false).await.is_ok() {
        let mut cleaned = wt.clone();
        cleaned.status = WorktreeStatus::Cleaned;
        let _ = store.upsert_task_worktree(&cleaned).await;
    }
}

pub(crate) async fn remove_worktree_best_effort(wt: &TaskWorktree) {
    // Only explicit task deletion may discard uncommitted task changes.
    let common_dir = match worktree_common_dir(wt).await {
        Ok(dir) => Some(dir),
        Err(_) => git_common_dir(&wt.repo_root).await,
    };
    let _guard = match common_dir {
        Some(dir) => Some(repo_lock(&dir).lock_owned().await),
        None => None,
    };
    let _ = remove_worktree_dir(wt, true).await;
}

async fn remove_worktree_dir(wt: &TaskWorktree, discard_edits: bool) -> io::Result<()> {
    // Never prune other tasks' temporarily unavailable worktrees or recursively
    // delete an unrecognized directory when Git refuses to remove this one.
    let path_str = wt.worktree_root
        .to_str()
        .ok_or_else(|| io::Error::other("任务工作区路径不是有效的 UTF-8"))?;
    let mut args = vec!["worktree", "remove"];
    if discard_edits {
        args.push("--force");
    } else {
        // Git refuses dirty files without --force, but it will still remove a
        // clean detached checkout with commits that have not landed anywhere.
        let head = run_git_stdout(&wt.worktree_root, &["rev-parse", "--verify", "HEAD"])
            .await
            .ok_or_else(|| io::Error::other("无法读取任务工作区 HEAD"))?;
        if head != wt.base_commit && !is_ancestor(&wt.repo_root, &head, "HEAD").await {
            return Err(io::Error::other("已保留任务工作区中尚未合入的提交"));
        }
    }
    args.push(path_str);
    let output = run_git(&wt.repo_root, &args).await?;
    if !output.status.success() {
        return Err(io::Error::other(stderr_text(&output)));
    }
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
        "Isolated task worktree active: work in `{}` for project `{}`{branch_note}. This checkout starts at the committed tree. Uncommitted project files and ignored dependencies are absent. If a required input is missing, check its source or coordinate with the owning task before rebuilding it. Use relative tool paths (`.` for the root). Leave the user's checkout untouched. Polaris commits and integrates verified work onto the original branch on `done`/`deliver`, waits for overlapping edits, and parks verified changes in the pending-signing queue without blocking other tasks if interactive commit signing is temporarily unavailable. When leaving verified changes for Polaris to commit, pass `commit_message` on `done`/`deliver` following any recalled user commit guidelines or repository commit conventions (separate from the user-language `task_title`). Resolve rebase conflicts here and verify the result.",
        wt.execution_workspace.display(),
        wt.project_workspace.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::{Goal, TaskState, TaskStatus};

    mod checked_delivery;
    mod recovery;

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
            .await.unwrap()
            .expect("first task on clean repo should receive isolated worktree");
        assert_ne!(wt_a.execution_workspace, std::fs::canonicalize(&repo).unwrap());
        assert!(wt_a.execution_workspace.join("base.txt").is_file());
        assert_eq!(wt_a.base_branch.as_deref(), Some("main"));

        let task_b = create_task(&store, &repo, TaskStatus::Running, "Fast Task B").await;
        let wt_b = prepare_task_workspace(&store, task_b, &repo)
            .await.unwrap()
            .expect("concurrent task should receive its own isolated worktree");
        assert_ne!(wt_b.worktree_root, wt_a.worktree_root);

        // Re-preparing the same task reuses its existing active worktree.
        let reopened = prepare_task_workspace(&store, task_b, &repo)
            .await.unwrap()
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
            prepare_task_workspace(&store, solo_dirty, &repo).await.unwrap().is_none(),
            "solo task on pre-existing dirty repo should stay in-place"
        );

        // A second concurrent task on that dirty repo still gets an isolated worktree.
        let peer_dirty = create_task(&store, &repo, TaskStatus::Running, "Peer Dirty").await;
        let wt_peer = prepare_task_workspace(&store, peer_dirty, &repo)
            .await.unwrap()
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
        let wt_1 = prepare_task_workspace(&store, task_1, &repo).await.unwrap().unwrap();
        let wt_2 = prepare_task_workspace(&store, task_2, &repo).await.unwrap().unwrap();

        let now = Utc::now();
        let p2 = PendingWorktreeIntegration {
            approval: WorktreeApproval::capture(&wt_2).await.unwrap(),
            requires_user: false,
            signing_required: false,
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
            approval: WorktreeApproval::capture(&wt_1).await.unwrap(),
            requires_user: false,
            signing_required: false,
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
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap().unwrap();
        let wt_c = prepare_task_workspace(&store, task_c, &repo).await.unwrap().unwrap();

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
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap().unwrap();
        let wt_c = prepare_task_workspace(&store, task_c, &repo).await.unwrap().unwrap();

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
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap().unwrap();

        // Main checkout has uncommitted dirty edit on base.txt.
        std::fs::write(repo.join("base.txt"), "user local edit\n").unwrap();
        std::fs::write(wt_b.execution_workspace.join("base.txt"), "worktree edit\n").unwrap();

        let outcome = integrate_task_worktree(&store, &wt_b, "feat: edit base")
            .await
            .unwrap();
        match outcome {
            IntegrationOutcome::CheckoutBlocked { files, .. } => {
                assert!(files.iter().any(|f| f == "base.txt"));
            }
            other => panic!("expected CheckoutBlocked, got {other:?}"),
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
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap().unwrap();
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
        let wt_b = prepare_task_workspace(&store, task_b, &sub).await.unwrap().unwrap();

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
        assert!(prepare_task_workspace(&store, task_b, &plain).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delete_task_removes_retained_worktree_from_disk() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        let _task_a = create_task(&store, &repo, TaskStatus::Running, "Task A").await;
        let task_b = create_task(&store, &repo, TaskStatus::Running, "Task B").await;
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap().unwrap();
        assert!(wt_b.worktree_root.is_dir());

        store
            .set_task_status(task_b, TaskStatus::Aborted)
            .await
            .unwrap();
        store.delete_task(task_b).await.unwrap();
        assert!(!wt_b.worktree_root.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_command_sets_non_interactive_prompt_and_isolated_process_group() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);

        let mut cmd = git_command(&repo);
        cmd.args([
            "-c",
            "alias.probe=!sh -c 'printf \"%s|%s|%s\" \"$GIT_TERMINAL_PROMPT\" \"$$\" \"$(ps -o pgid= -p $$ | tr -d \" \")\"'",
            "probe",
        ]);
        let output = run_git_command_with_timeout(cmd, std::time::Duration::from_secs(5))
            .await
            .unwrap();
        assert!(output.status.success(), "stderr: {}", stderr_text(&output));
        let text = String::from_utf8_lossy(&output.stdout);
        let parts: Vec<&str> = text.trim().split('|').collect();
        assert_eq!(parts.len(), 3, "unexpected probe output: {text}");
        assert_eq!(parts[0], "0", "GIT_TERMINAL_PROMPT must be 0");
        let sh_pid: i32 = parts[1].parse().unwrap();
        let sh_pgid: i32 = parts[2].parse().unwrap();
        let parent_pgid = rustix::process::getpgrp().as_raw_nonzero().get();
        assert_ne!(sh_pgid, parent_pgid, "git command must run in its own process group (sh_pid={sh_pid}, sh_pgid={sh_pgid}, parent_pgid={parent_pgid})");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_git_timeout_and_cancellation_reclaim_entire_process_group() {
        use rustix::process::{test_kill_process, Pid};

        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);

        // 1. Timeout reclaims hanging git + spawned grandchild process.
        let pid_file = repo.join("grandchild.pid");
        let alias = format!(
            "alias.hang=!sh -c 'sleep 60 & echo $! > \"{}\"; wait'",
            pid_file.display()
        );
        let mut cmd = git_command(&repo);
        cmd.args(["-c", &alias, "hang"]);
        let err = run_git_command_with_timeout(cmd, std::time::Duration::from_millis(400))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);

        let raw_pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("grandchild pid recorded before timeout")
            .trim()
            .parse()
            .unwrap();
        let pid = Pid::from_raw(raw_pid).unwrap();
        // Give the kernel a short grace window to reap the killed process.
        let mut dead = false;
        for _ in 0..20 {
            if test_kill_process(pid).is_err() {
                dead = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(dead, "grandchild process {raw_pid} must be killed on timeout");

        // 2. Dropping/cancelling the future also kills the entire process group.
        let cancel_pid_file = repo.join("cancel_grandchild.pid");
        let cancel_alias = format!(
            "alias.hangcancel=!sh -c 'sleep 60 & echo $! > \"{}\"; wait'",
            cancel_pid_file.display()
        );
        let mut cancel_cmd = git_command(&repo);
        cancel_cmd.args(["-c", &cancel_alias, "hangcancel"]);
        let handle = tokio::spawn(async move {
            let _ = run_git_command_with_timeout(cancel_cmd, std::time::Duration::from_secs(30)).await;
        });
        let mut cancel_raw_pid = None;
        for _ in 0..40 {
            if let Ok(content) = std::fs::read_to_string(&cancel_pid_file) {
                if let Ok(parsed) = content.trim().parse::<i32>() {
                    cancel_raw_pid = Some(parsed);
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let cancel_raw_pid = cancel_raw_pid.expect("cancel grandchild started");
        handle.abort();
        let _ = handle.await;

        let cancel_pid = Pid::from_raw(cancel_raw_pid).unwrap();
        let mut cancel_dead = false;
        for _ in 0..20 {
            if test_kill_process(cancel_pid).is_err() {
                cancel_dead = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            cancel_dead,
            "grandchild process {cancel_raw_pid} must be killed on cancellation"
        );
    }

    #[tokio::test]
    async fn remove_worktree_best_effort_waits_for_repo_lock() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        let _task_a = create_task(&store, &repo, TaskStatus::Running, "Task A").await;
        let task_b = create_task(&store, &repo, TaskStatus::Running, "Task B").await;
        let wt_b = prepare_task_workspace(&store, task_b, &repo).await.unwrap().unwrap();
        let common_dir = worktree_common_dir(&wt_b).await.unwrap();

        let guard = repo_lock(&common_dir).lock_owned().await;
        let wt_for_task = wt_b.clone();
        let remover = tokio::spawn(async move {
            remove_worktree_best_effort(&wt_for_task).await;
        });

        // While repo_lock is held, remove_worktree_best_effort must not mutate .git/worktrees.
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert!(
            wt_b.worktree_root.is_dir(),
            "worktree must not be removed while repo_lock is held"
        );
        assert!(!remover.is_finished());

        drop(guard);
        remover.await.unwrap();
        assert!(!wt_b.worktree_root.exists());
    }

    #[tokio::test]
    async fn background_autonomous_patrol_forces_worktree_on_dirty_repo_and_cleans_up_when_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let store = Store::open(temp.path().join("polaris.db")).await.unwrap();

        // Dirty the user's main checkout with uncommitted edits.
        std::fs::write(repo.join("base.txt"), "user dirty uncommitted draft\n").unwrap();
        std::fs::write(repo.join("untracked.txt"), "local scratch\n").unwrap();

        // A solo unpromoted background autonomous patrol must STILL get an isolated worktree
        // even with zero peer contention and a dirty main checkout.
        let patrol_done = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "patrol-dirty-done",
                "[AUTONOMOUS_CYCLE]\nRead-only patrol ending via done".into(),
                &repo.to_string_lossy(),
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions::global_patrol(None),
            )
            .await
            .unwrap();
        let wt_done = prepare_task_workspace(&store, patrol_done, &repo)
            .await
            .unwrap()
            .expect("background patrol on dirty repo must allocate an isolated worktree");
        assert_ne!(wt_done.execution_workspace, std::fs::canonicalize(&repo).unwrap());
        assert!(wt_done.worktree_root.is_dir());
        assert_eq!(
            std::fs::read_to_string(wt_done.worktree_root.join("base.txt")).unwrap(),
            "line1\nline2\n",
            "isolated worktree starts from committed HEAD, not user's dirty draft"
        );
        assert!(!wt_done.worktree_root.join("untracked.txt").exists());

        // Zero-change integration (`done` path) cleans up the worktree without touching dirty main.
        let outcome = integrate_task_worktree(&store, &wt_done, "docs: read-only check")
            .await
            .unwrap();
        assert!(matches!(outcome, IntegrationOutcome::NoChanges));
        assert!(!wt_done.worktree_root.exists());
        assert_eq!(
            store.task_worktree(patrol_done).await.unwrap().unwrap().status,
            WorktreeStatus::Cleaned
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("base.txt")).unwrap(),
            "user dirty uncommitted draft\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("untracked.txt")).unwrap(),
            "local scratch\n"
        );
        store.set_task_status(patrol_done, TaskStatus::Succeeded).await.unwrap();

        // A second solo read-only patrol ending via plain reply (`cleanup_if_unchanged` path)
        // also isolates on the dirty repo and cleans up automatically.
        let patrol_reply = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "patrol-dirty-reply",
                "[AUTONOMOUS_CYCLE]\nRead-only patrol ending quietly".into(),
                &repo.to_string_lossy(),
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions::global_patrol(None),
            )
            .await
            .unwrap();
        let wt_reply = prepare_task_workspace(&store, patrol_reply, &repo)
            .await
            .unwrap()
            .expect("background patrol on dirty repo must isolate");
        assert!(wt_reply.worktree_root.is_dir());

        cleanup_if_unchanged(&store, &wt_reply).await;
        assert!(!wt_reply.worktree_root.exists());
        assert_eq!(
            store.task_worktree(patrol_reply).await.unwrap().unwrap().status,
            WorktreeStatus::Cleaned
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("base.txt")).unwrap(),
            "user dirty uncommitted draft\n"
        );
    }
}
