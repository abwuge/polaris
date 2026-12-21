//! Archiving changes a conversation's sidebar placement, never its outcome.
//! A conversation is the root and all its owned tasks. A temporary conversation
//! becomes eligible only after its latest results have been seen.

use super::{Result, Store, StoreError};
use chrono::Utc;
use polaris_core::TaskId;
use sqlx::SqliteConnection;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

// Closed tasks can still be answering a member message. Both manual and
// scheduled archive checks use the sparse queue, including every descendant.
const PENDING_CHAT: &str = "t.id IN (
    SELECT m.task_id FROM chat_deliveries d CROSS JOIN chat_messages m ON m.id=d.message_id
    WHERE d.status IN ('pending','processing')
)";

// Keep the indexed starter set small. Check the same conditions again inside
// the write statement so a new message or a resumed task wins a timer race.
fn idle_query(statement: &str) -> String {
    format!("WITH RECURSIVE tree(root, id) AS (
        SELECT a.task_id, a.task_id
        FROM task_archives a JOIN task_outcomes o ON o.task_id=a.task_id
        WHERE a.temporary=1 AND a.archived_at IS NULL AND o.read_at IS NOT NULL
        UNION ALL
        SELECT tree.root, t.id FROM tree JOIN tasks t ON t.owner_task_id=tree.id
    ), idle AS (
        SELECT root, MAX(unixepoch(o.read_at, 'subsec')) AS last_read
        FROM tree JOIN tasks t ON t.id=tree.id
        LEFT JOIN task_outcomes o ON o.task_id=t.id
        GROUP BY root
        HAVING MIN(t.status IN ('succeeded','failed','aborted'))=1
           AND MIN(o.read_at IS NOT NULL OR o.task_id IS NULL)=1
           AND MAX({PENDING_CHAT})=0
           AND MAX(COALESCE(t.long_term, 0))=0
    ) {statement}")
}

impl Store {
    /// Publish the revision in the same transaction as its exact delivery.
    /// Owned work is reviewed through the parent's result, unless the user
    /// has started a separate conversation directly with that child.
    pub(crate) async fn record_outcome(
        conn: &mut SqliteConnection,
        task: TaskId,
        message: Option<Uuid>,
    ) -> Result<bool> {
        let result = sqlx::query(
            "INSERT INTO task_outcomes(task_id,revision,message_id)
             SELECT id,?,? FROM tasks t
             WHERE id=? AND status NOT IN ('pending','running')
               AND NOT (COALESCE(t.autonomous, 0) = 1 AND COALESCE(t.autonomous_promoted, 0) = 0)
               AND (owner_task_id IS NULL OR EXISTS(
                   SELECT 1 FROM chat_messages m WHERE m.task_id=t.id AND m.sender_type='user'
               ))
             ON CONFLICT(task_id) DO UPDATE SET
                 revision=excluded.revision,message_id=excluded.message_id,read_at=NULL",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(message.map(|id| id.to_string()))
        .bind(task.to_string())
        .execute(conn)
        .await?;
        Ok(result.rows_affected() != 0)
    }

    /// A duplicate receipt cannot extend the deadline. A delayed receipt for
    /// a previous result cannot acknowledge a newer turn on the same task.
    pub async fn mark_task_read(&self, task: TaskId, revision: Uuid) -> Result<()> {
        let result = sqlx::query(
            "UPDATE task_outcomes SET read_at=?
             WHERE task_id=? AND revision=? AND read_at IS NULL
               AND EXISTS(SELECT 1 FROM tasks t WHERE t.id=task_id AND status NOT IN ('pending','running'))",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(task.to_string())
        .bind(revision.to_string())
        .execute(&self.pool)
        .await?;
        if result.rows_affected() > 0 {
            self.notify_task_metadata();
            self.notify_archive_work();
        }
        Ok(())
    }

    /// Explicitly restoring or keeping a temporary conversation makes it
    /// permanent. Its old clock must not immediately hide it again.
    pub async fn set_task_archived(&self, task: TaskId, archived: bool) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let id = task.to_string();
        let busy: Option<bool> = sqlx::query_scalar(&format!(
            "WITH RECURSIVE tree(id,status) AS (
                SELECT id,status FROM tasks WHERE id=? AND owner_task_id IS NULL
                UNION ALL
                SELECT t.id,t.status FROM tasks t JOIN tree ON t.owner_task_id=tree.id
            ) SELECT MAX(t.status IN ('pending','running') OR {PENDING_CHAT}) FROM tree t"
        ))
        .bind(&id)
        .fetch_one(&mut *tx)
        .await?;
        let Some(busy) = busy else {
            return Err(StoreError::Invalid("请选择已有的主对话".into()));
        };
        let change = if archived {
            if busy {
                return Err(StoreError::Invalid(
                    "对话或子任务仍在进行，结束后可归档".into(),
                ));
            }
            let res = sqlx::query(
                "INSERT INTO task_archives(task_id,archived_at) VALUES(?,?)
                 ON CONFLICT(task_id) DO UPDATE SET archived_at=excluded.archived_at
                 WHERE task_archives.archived_at IS NULL",
            )
            .bind(&id)
            .bind(Utc::now().to_rfc3339())
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE tasks SET pinned_at=NULL WHERE id=? AND pinned_at IS NOT NULL")
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            res
        } else {
            sqlx::query("DELETE FROM task_archives WHERE task_id=?")
                .bind(&id)
                .execute(&mut *tx)
                .await?
        };
        tx.commit().await?;
        if change.rows_affected() > 0 {
            self.notify_task_metadata();
        }
        Ok(())
    }

    /// Rename any existing task with a normalized single-line title.
    pub async fn rename_task(&self, task: TaskId, title: &str) -> Result<String> {
        let normalized: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() {
            return Err(StoreError::Invalid("标题不能为空".into()));
        }
        if normalized.chars().count() > 120 {
            return Err(StoreError::Invalid("标题不能超过 120 个字符".into()));
        }
        let id = task.to_string();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing: Option<Option<String>> =
            sqlx::query_scalar("SELECT title FROM tasks WHERE id=?")
                .bind(&id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(current) = existing else {
            return Err(StoreError::NotFound(format!("task {task:?}")));
        };
        let changed = current.as_deref() != Some(normalized.as_str());
        if changed {
            sqlx::query("UPDATE tasks SET title=? WHERE id=?")
                .bind(&normalized)
                .bind(&id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        if changed {
            self.notify_task_metadata();
        }
        Ok(normalized)
    }

    /// Pin or unpin a root conversation at the top of the sidebar.
    pub async fn set_task_pinned(&self, task: TaskId, pinned: bool) -> Result<()> {
        let id = task.to_string();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT t.pinned_at, a.archived_at
             FROM tasks t
             LEFT JOIN task_archives a ON a.task_id=t.id
             WHERE t.id=? AND t.owner_task_id IS NULL",
        )
        .bind(&id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((current_pinned, archived_at)) = row else {
            return Err(StoreError::Invalid("请选择已有的主对话".into()));
        };
        if pinned && archived_at.is_some() {
            return Err(StoreError::Invalid(
                "已归档对话无法置顶，请先恢复对话".into(),
            ));
        }
        let changed = if pinned {
            if current_pinned.is_some() {
                false
            } else {
                sqlx::query("UPDATE tasks SET pinned_at=? WHERE id=?")
                    .bind(Utc::now().to_rfc3339())
                    .bind(&id)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected()
                    > 0
            }
        } else if current_pinned.is_none() {
            false
        } else {
            sqlx::query("UPDATE tasks SET pinned_at=NULL WHERE id=?")
                .bind(&id)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                > 0
        };
        tx.commit().await?;
        if changed {
            self.notify_task_metadata();
        }
        Ok(())
    }

    /// A fresh message, retry or continuation reopens the containing tree.
    /// Keep the temporary choice for later turns. Call only after replay checks.
    pub(crate) async fn reopen_archive(conn: &mut SqliteConnection, task: TaskId) -> Result<bool> {
        let invalidated = sqlx::query("DELETE FROM task_outcomes WHERE task_id=?")
            .bind(task.to_string())
            .execute(&mut *conn)
            .await?;
        let changed = sqlx::query(
            "WITH RECURSIVE parents(id,owner) AS (
                SELECT id,owner_task_id FROM tasks WHERE id=?
                UNION ALL
                SELECT t.id,t.owner_task_id FROM tasks t JOIN parents p ON p.owner=t.id
            )
            UPDATE task_archives SET archived_at=NULL
            WHERE task_id=(SELECT id FROM parents WHERE owner IS NULL) AND archived_at IS NOT NULL",
        )
        .bind(task.to_string())
        .execute(conn)
        .await?;
        Ok(changed.rows_affected() != 0 || invalidated.rows_affected() != 0)
    }

    pub(crate) fn notify_task_metadata(&self) {
        let _ = self.task_metadata.send(());
    }

    pub(crate) fn notify_archive_work(&self) {
        self.archive_work.notify_one();
    }

    /// A single server worker handles restart catch-up, task settlement and
    /// delay changes. There are no per-task timers and no idle polling.
    pub async fn maintain_archives(self: Arc<Self>) {
        let (_tx, rx) = tokio::sync::watch::channel(false);
        self.maintain_archives_until(rx).await;
    }

    /// Runs temporary-conversation archiving until `stop` becomes `true` (or its
    /// sender drops), allowing graceful shutdown and updates to drain cleanly.
    pub async fn maintain_archives_until(
        self: Arc<Self>,
        mut stop: tokio::sync::watch::Receiver<bool>,
    ) {
        let mut settings = self.subscribe_tuning();
        while !*stop.borrow() {
            let delay = settings.borrow_and_update().temporary_archive_secs;
            let next = match self.archive_pass(delay).await {
                Ok(wait) => wait,
                Err(error) => {
                    tracing::warn!(%error, "temporary conversation archive failed");
                    Some(Duration::from_secs(delay.into()))
                }
            };
            if *stop.borrow() {
                break;
            }
            tokio::select! {
                res = stop.changed() => {
                    if res.is_err() || *stop.borrow() {
                        break;
                    }
                }
                _ = self.archive_work.notified() => {}
                _ = settings.changed() => {}
                _ = tokio::time::sleep(next.unwrap_or_default()), if next.is_some() => {}
            }
        }
    }

    async fn archive_pass(&self, delay: u32) -> Result<Option<Duration>> {
        let wait: Option<f64> = sqlx::query_scalar(&idle_query(
            "SELECT MIN(last_read) + ? - unixepoch('subsec') FROM idle",
        ))
        .bind(delay)
        .fetch_one(&self.pool)
        .await?;
        let Some(wait) = wait else {
            return Ok(None);
        };
        if wait > 0.0 {
            return Ok(Some(Duration::from_secs_f64(wait)));
        }
        let updated = sqlx::query(&idle_query(
            "UPDATE task_archives SET archived_at=? WHERE task_id IN (
                SELECT root FROM idle WHERE last_read + ? <= unixepoch('subsec')
            )",
        ))
        .bind(Utc::now().to_rfc3339())
        .bind(delay)
        .execute(&self.pool)
        .await?;
        if updated.rows_affected() > 0 {
            self.notify_task_metadata();
        }
        Ok(Some(Duration::ZERO))
    }
}

#[cfg(test)]
mod tests;
