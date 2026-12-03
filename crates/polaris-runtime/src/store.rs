//! SQLite-backed persistence for goals, events and decisions.
//!
//! Single source of truth for crash recovery: every state change is committed
//! before the runtime acts on it. On restart we replay from the event log.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use polaris_core::{
    AgentId, AgentNode, AgentRole, AgentStatus, Decision, DecisionId, DefinitionOfDone,
    DeviationLevel, Event, EventKind, EventSeq, Goal, GoalId, InterventionLevel, TaskId, TaskState,
    TaskStatus, ImageAttachment, validate_images,
};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Pool, Row, Sqlite, SqliteConnection};
use tokio::sync::broadcast;
use uuid::Uuid;

/// Images supplied by a new request are part of its identity. A restart instead
/// inherits immutable images from the source task identified by the retry command.
#[derive(Clone, Copy)]
pub enum InitialImages<'a> {
    Pasted(&'a [ImageAttachment]),
    Inherited(&'a [ImageAttachment]),
}

impl<'a> InitialImages<'a> {
    fn digest(self, signature: &str) -> String {
        match self {
            Self::Pasted(images) if !images.is_empty() => {
                let mut hash = Sha256::new();
                hash.update((signature.len() as u64).to_be_bytes());
                hash.update(signature.as_bytes());
                for image in images {
                    let mime = image.mime.as_str();
                    hash.update((mime.len() as u64).to_be_bytes());
                    hash.update(mime.as_bytes());
                    hash.update((image.data.len() as u64).to_be_bytes());
                    hash.update(image.data.as_bytes());
                }
                format!("{:x}", hash.finalize())
            }
            _ => format!("{:x}", Sha256::digest(signature.as_bytes())),
        }
    }

    fn attachments(self) -> &'a [ImageAttachment] {
        match self {
            Self::Pasted(images) | Self::Inherited(images) => images,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid state: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Default)]
pub(crate) struct SecretCache {
    pub(crate) loaded_at: Option<Instant>,
    pub(crate) values: Vec<String>,
}

#[derive(Clone)]
pub struct Store {
    pub(crate) pool: Pool<Sqlite>,
    pub(crate) credentials_dir: PathBuf,
    pub(crate) secret_cache: Arc<Mutex<SecretCache>>,
    pub(crate) chat_ready: broadcast::Sender<TaskId>,
}

impl Store {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let credentials_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join("credentials"))
            .unwrap_or_else(|| PathBuf::from("credentials"));
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(opts)
            .await?;

        let store = Self {
            pool,
            credentials_dir,
            secret_cache: Arc::new(Mutex::new(SecretCache::default())),
            chat_ready: broadcast::channel(64).0,
        };
        store.initialize_schema().await?;
        store.initialize_chat_schema().await?;
        store.initialize_settings_schema().await?;
        store.initialize_memory_schema().await?;
        store.initialize_todo_schema().await?;
        Ok(store)
    }

    pub fn invalidate_secret_cache(&self) {
        if let Ok(mut cache) = self.secret_cache.lock() {
            cache.loaded_at = None;
            cache.values.clear();
        }
    }

    /// Stop interrupted rounds and keep uncertain checkpoints out of the startup queue.
    pub async fn reconcile_orphaned_tasks(&self) -> Result<usize> {
        let orphaned: Vec<(String, bool)> = sqlx::query_as(
            "SELECT t.id, c.task_id IS NOT NULL
             FROM tasks t LEFT JOIN task_execution_checkpoints c ON c.task_id = t.id
             WHERE t.status = 'running' OR (t.status = 'pending' AND c.uncertain = 1)",
        )
        .fetch_all(&self.pool)
        .await?;
        let count = orphaned.len();
        for (id, checkpointed) in orphaned {
            let Ok(uuid) = Uuid::parse_str(&id) else {
                continue;
            };
            let task_id = TaskId(uuid);
            let status = if checkpointed {
                TaskStatus::Aborted
            } else {
                TaskStatus::Failed
            };
            self.finish_task_and_pending_chat(task_id, status).await?;
            for mut node in self.agents(task_id).await? {
                if matches!(
                    node.status,
                    polaris_core::AgentStatus::Running
                        | polaris_core::AgentStatus::Waiting
                        | polaris_core::AgentStatus::Pending
                ) {
                    node.status = if checkpointed {
                        AgentStatus::Cancelled
                    } else {
                        AgentStatus::Failed
                    };
                    if node.result.is_empty() {
                        node.result = if checkpointed {
                            "服务重启，任务已停止；已保留执行检查点。".into()
                        } else {
                            "服务重启，任务已中断；可以重试任务。".into()
                        };
                    }
                    self.put_agent(&node).await?;
                }
            }
        }
        Ok(count)
    }

    async fn initialize_schema(&self) -> Result<()> {
        let stmts = [
            "CREATE TABLE IF NOT EXISTS decision_agents (id TEXT PRIMARY KEY, agent_id TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS agent_nodes (id TEXT PRIMARY KEY, task_id TEXT NOT NULL, body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS event_agents (task_id TEXT NOT NULL, seq INTEGER NOT NULL, agent_id TEXT NOT NULL, PRIMARY KEY(task_id,seq))",
            "CREATE TABLE IF NOT EXISTS goals (
                id TEXT PRIMARY KEY,
                text TEXT NOT NULL,
                dod_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                goal_id TEXT NOT NULL,
                status TEXT NOT NULL,
                workspace TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY (goal_id) REFERENCES goals(id)
            )",
            "CREATE TABLE IF NOT EXISTS task_execution_checkpoints (
                task_id TEXT NOT NULL PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
                payload TEXT NOT NULL,
                uncertain INTEGER NOT NULL CHECK (uncertain IN (0, 1))
            )",
            "CREATE TRIGGER IF NOT EXISTS clear_execution_checkpoint_on_success
                AFTER UPDATE OF status ON tasks WHEN NEW.status = 'succeeded'
                BEGIN
                    DELETE FROM task_execution_checkpoints WHERE task_id = NEW.id;
                END",
            "CREATE TABLE IF NOT EXISTS task_titles (
                task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
                title TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS task_initial_images (
                task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
                body TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS task_submissions (
                request_id TEXT NOT NULL PRIMARY KEY,
                signature TEXT NOT NULL,
                task_id TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS events (
                task_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                timestamp TEXT NOT NULL,
                kind_json TEXT NOT NULL,
                executor_intent TEXT,
                PRIMARY KEY (task_id, seq)
            )",
            "CREATE TABLE IF NOT EXISTS decisions (
                id TEXT PRIMARY KEY,
                task_id TEXT NOT NULL,
                applies_at INTEGER NOT NULL,
                deviation TEXT NOT NULL,
                level TEXT NOT NULL,
                rationale TEXT NOT NULL,
                instruction TEXT,
                confidence REAL NOT NULL,
                created_at TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS task_progress (
                task_id TEXT PRIMARY KEY,
                steps INTEGER NOT NULL,
                tokens_used INTEGER NOT NULL,
                wall_clock_secs INTEGER NOT NULL,
                pct_used INTEGER NOT NULL,
                updated_at TEXT NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_events_task_seq ON events(task_id, seq)",
            "CREATE INDEX IF NOT EXISTS idx_decisions_task ON decisions(task_id)",
        ];
        for s in stmts {
            sqlx::query(s).execute(&self.pool).await?;
        }
        Ok(())
    }

    // ----- Goal -------------------------------------------------------------

    pub async fn put_goal(&self, goal: &Goal) -> Result<()> {
        sqlx::query(
            "INSERT OR REPLACE INTO goals(id, text, dod_json, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(goal.id.0.to_string())
        .bind(&goal.text)
        .bind(serde_json::to_string(&goal.dod)?)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_goal(&self, id: GoalId) -> Result<Goal> {
        let row = sqlx::query("SELECT id, text, dod_json FROM goals WHERE id = ?")
            .bind(id.0.to_string())
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("goal {id:?}")))?;
        Ok(Goal {
            id,
            text: row.get("text"),
            dod: serde_json::from_str(row.get::<&str, _>("dod_json"))?,
        })
    }

    // ----- Task -------------------------------------------------------------

    /// Persist a task for later execution without starting it.
    pub async fn queue_task(
        &self,
        text: String,
        dod: DefinitionOfDone,
        workspace: &str,
        use_memory: bool,
    ) -> Result<TaskId> {
        let id = TaskId::new();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::insert_task(
            &mut tx,
            id,
            text,
            dod,
            workspace,
            use_memory,
            TaskStatus::Pending,
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Look up the accepted task for a submission without creating a task.
    pub async fn submitted_task(&self, id: TaskId, signature: &str) -> Result<Option<TaskId>> {
        self.submitted_task_with_images(id, signature, InitialImages::Pasted(&[])).await
    }

    pub async fn submitted_task_with_images(
        &self,
        id: TaskId,
        signature: &str,
        images: InitialImages<'_>,
    ) -> Result<Option<TaskId>> {
        let digest = images.digest(signature);
        Self::lookup_submission(&self.pool, id, &digest).await
    }

    async fn lookup_submission<'e>(
        executor: impl sqlx::Executor<'e, Database = Sqlite>,
        id: TaskId,
        signature: &str,
    ) -> Result<Option<TaskId>> {
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT s.signature, t.id FROM task_submissions s
             LEFT JOIN tasks t ON t.id = s.task_id WHERE s.request_id = ?",
        )
        .bind(id.to_string())
        .fetch_optional(executor)
        .await?;
        let Some((stored_signature, task_id)) = row else {
            return Ok(None);
        };
        if stored_signature != signature {
            return Err(StoreError::Invalid("此请求 ID 已用于不同的提交".into()));
        }
        let task_id =
            task_id.ok_or_else(|| StoreError::Invalid("此请求对应的任务已移除".into()))?;
        Ok(Some(TaskId(parse_uuid(&task_id)?)))
    }

    /// Persist a new submission and its task together, or return the original task on replay.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_submitted_task(
        &self,
        id: TaskId,
        signature: &str,
        text: String,
        dod: DefinitionOfDone,
        workspace: &str,
        use_memory: bool,
        status: TaskStatus,
        images: InitialImages<'_>,
        model_plan: Option<&crate::llm::models::ModelPlan>,
    ) -> Result<TaskId> {
        validate_images(images.attachments()).map_err(|error| StoreError::Invalid(error.into()))?;
        let digest = images.digest(signature);
        let images = images.attachments();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(task_id) = Self::lookup_submission(&mut *tx, id, &digest).await? {
            tx.commit().await?;
            return Ok(task_id);
        }
        if !matches!(status, TaskStatus::Pending | TaskStatus::Running) {
            return Err(StoreError::Invalid(
                "提交任务的初始状态必须为等待或运行".into(),
            ));
        }
        let task_id = TaskId::new();
        // The ledger outlives task deletion, so a replay cannot recreate the task.
        sqlx::query("INSERT INTO task_submissions(request_id,signature,task_id) VALUES (?,?,?)")
            .bind(id.to_string())
            .bind(digest)
            .bind(task_id.to_string())
            .execute(&mut *tx)
            .await?;
        Self::insert_task(&mut tx, task_id, text, dod, workspace, use_memory, status).await?;
        if !images.is_empty() {
            sqlx::query("INSERT INTO task_initial_images(task_id,body) VALUES (?,?)")
                .bind(task_id.to_string())
                .bind(serde_json::to_string(images)?)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(plan) = model_plan {
            sqlx::query("INSERT INTO task_model_plans(task_id,body) VALUES(?,?)")
                .bind(task_id.to_string())
                .bind(serde_json::to_string(plan)?)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(task_id)
    }

    pub async fn initial_images(&self, task: TaskId) -> Result<Vec<ImageAttachment>> {
        let body: Option<String> = sqlx::query_scalar("SELECT body FROM task_initial_images WHERE task_id=?")
            .bind(task.to_string())
            .fetch_optional(&self.pool)
            .await?;
        Ok(body.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default())
    }

    /// Record a resume request and reopen its existing task in one transaction.
    pub async fn resume_submitted_task(&self, request: TaskId, signature: &str, task: TaskId) -> Result<bool> {
        let digest = format!("{:x}", Sha256::digest(signature.as_bytes()));
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if Self::lookup_submission(&mut *tx, request, &digest).await?.is_some() {
            tx.commit().await?;
            return Ok(false);
        }
        let updated = sqlx::query("UPDATE tasks SET status = 'running', updated_at = ? WHERE id = ? AND status IN ('failed', 'aborted')")
            .bind(Utc::now().to_rfc3339())
            .bind(task.to_string())
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Invalid("只能继续已停止或失败的任务".into()));
        }
        sqlx::query("INSERT INTO task_submissions(request_id,signature,task_id) VALUES (?,?,?)")
            .bind(request.to_string())
            .bind(digest)
            .bind(task.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn insert_task(
        conn: &mut SqliteConnection,
        id: TaskId,
        text: String,
        dod: DefinitionOfDone,
        workspace: &str,
        use_memory: bool,
        status: TaskStatus,
    ) -> Result<()> {
        let goal = GoalId::new();
        let root = AgentNode {
            id: AgentId::new(),
            task_id: id,
            parent_id: None,
            role: AgentRole::Assistant,
            model_binding: None,
            title: "助理".into(),
            instruction: text,
            dod,
            status: AgentStatus::Pending,
            result: String::new(),
        };
        let now = Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO goals(id,text,dod_json,created_at) VALUES (?,?,?,?)")
            .bind(goal.0.to_string())
            .bind(&root.instruction)
            .bind(serde_json::to_string(&root.dod)?)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        sqlx::query("INSERT INTO tasks(id,goal_id,status,workspace,created_at,updated_at) VALUES (?,?,?,?,?,?)")
            .bind(id.to_string())
            .bind(goal.0.to_string())
            .bind(task_status_str(status))
            .bind(workspace)
            .bind(&now)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        sqlx::query("INSERT INTO agent_nodes(id,task_id,body) VALUES (?,?,?)")
            .bind(root.id.to_string())
            .bind(id.to_string())
            .bind(serde_json::to_string(&root)?)
            .execute(&mut *conn)
            .await?;
        sqlx::query("INSERT INTO memory_tasks(task_id,enabled) VALUES (?,?)")
            .bind(id.to_string())
            .bind(use_memory)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// List queued task IDs in insertion order. This does not claim them.
    pub async fn queued_tasks(&self) -> Result<Vec<TaskId>> {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE status = 'pending' AND NOT EXISTS (
                 SELECT 1 FROM task_execution_checkpoints WHERE task_id = tasks.id AND uncertain = 1
             ) ORDER BY rowid",
        )
        .fetch_all(&self.pool)
        .await?;
        ids.into_iter()
            .map(|id| parse_uuid(&id).map(TaskId))
            .collect()
    }

    pub async fn put_task(&self, task: &TaskState, workspace: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO tasks(id, goal_id, status, workspace, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               status = excluded.status,
               workspace = excluded.workspace,
               updated_at = excluded.updated_at",
        )
        .bind(task.id.0.to_string())
        .bind(task.goal_id.0.to_string())
        .bind(task_status_str(task.status))
        .bind(workspace)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_task_status(&self, id: TaskId, status: TaskStatus) -> Result<()> {
        sqlx::query("UPDATE tasks SET status = ?, updated_at = ? WHERE id = ?")
            .bind(task_status_str(status))
            .bind(Utc::now().to_rfc3339())
            .bind(id.0.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Replace the checkpoint unless the task has already delivered successfully.
    pub async fn save_execution_checkpoint(
        &self,
        id: TaskId,
        payload: &str,
        uncertain: bool,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO task_execution_checkpoints(task_id, payload, uncertain)
             SELECT ?, ?, ? WHERE NOT EXISTS (
                 SELECT 1 FROM tasks WHERE id = ? AND status = 'succeeded'
             )
             ON CONFLICT(task_id) DO UPDATE SET
                 payload = excluded.payload, uncertain = excluded.uncertain",
        )
        .bind(id.to_string())
        .bind(payload)
        .bind(uncertain)
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn execution_checkpoint(&self, id: TaskId) -> Result<Option<(String, bool)>> {
        Ok(sqlx::query_as(
            "SELECT payload, uncertain FROM task_execution_checkpoints WHERE task_id = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn clear_execution_checkpoint(&self, id: TaskId) -> Result<()> {
        sqlx::query("DELETE FROM task_execution_checkpoints WHERE task_id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn get_task(&self, id: TaskId) -> Result<(TaskState, String)> {
        let row = sqlx::query("SELECT goal_id, status, workspace FROM tasks WHERE id = ?")
            .bind(id.0.to_string())
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("task {id}")))?;

        let task = TaskState {
            id,
            goal_id: GoalId(parse_uuid(row.get("goal_id"))?),
            status: parse_task_status(row.get("status"))?,
        };
        Ok((task, row.get("workspace")))
    }

    pub async fn task_title(&self, id: TaskId) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT title FROM task_titles WHERE task_id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn list_tasks(&self) -> Result<Vec<(TaskState, String)>> {
        let rows = sqlx::query(
            "SELECT id, goal_id, status, workspace FROM tasks ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let task = TaskState {
                id: TaskId(parse_uuid(r.get("id"))?),
                goal_id: GoalId(parse_uuid(r.get("goal_id"))?),
                status: parse_task_status(r.get("status"))?,
            };
            out.push((task, r.get("workspace")));
        }
        Ok(out)
    }

    /// Remove a closed conversation and its task-owned execution data.
    pub async fn delete_task(&self, id: TaskId) -> Result<()> {
        let id = id.to_string();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row: Option<(String, String)> =
            sqlx::query_as("SELECT goal_id, status FROM tasks WHERE id = ?")
                .bind(&id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((goal, status)) = row else {
            return Ok(());
        };
        if matches!(
            parse_task_status(&status)?,
            TaskStatus::Pending | TaskStatus::Running
        ) {
            return Err(StoreError::Invalid("请先停止任务，再移除对话".into()));
        }
        let reflecting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_jobs WHERE task_id = ? AND status = 'running')",
        )
        .bind(&id)
        .fetch_one(&mut *tx)
        .await?;
        if reflecting {
            return Err(StoreError::Invalid(
                "此对话正在整理记忆，完成后即可移除".into(),
            ));
        }
        sqlx::query("DELETE FROM chat_deliveries WHERE message_id IN (SELECT id FROM chat_messages WHERE task_id = ?)")
            .bind(&id).execute(&mut *tx).await?;
        sqlx::query(
            "DELETE FROM decision_agents WHERE id IN (SELECT id FROM decisions WHERE task_id = ?)",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        for statement in [
            "DELETE FROM chat_messages WHERE task_id = ?",
            "DELETE FROM decisions WHERE task_id = ?",
            "DELETE FROM event_agents WHERE task_id = ?",
            "DELETE FROM events WHERE task_id = ?",
            "DELETE FROM agent_nodes WHERE task_id = ?",
            "DELETE FROM task_progress WHERE task_id = ?",
            "DELETE FROM task_model_plans WHERE task_id = ?",
            "DELETE FROM memory_reflection_requests WHERE job_id IN (SELECT id FROM memory_jobs WHERE task_id = ?)",
            "DELETE FROM memory_reflection_progress WHERE task_id = ?",
            "DELETE FROM memory_reflection_consumed WHERE task_id = ?",
            "DELETE FROM memory_jobs WHERE task_id = ?",
            "DELETE FROM memory_working_sets WHERE task_id = ?",
            "DELETE FROM memory_tasks WHERE task_id = ?",
            "DELETE FROM tasks WHERE id = ?",
        ] {
            sqlx::query(statement).bind(&id).execute(&mut *tx).await?;
        }
        sqlx::query(
            "DELETE FROM goals WHERE id = ? AND NOT EXISTS(SELECT 1 FROM tasks WHERE goal_id = ?)",
        )
        .bind(&goal)
        .bind(&goal)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    // ----- Events -----------------------------------------------------------

    pub async fn append_event(&self, event: &Event) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT INTO events(task_id,seq,timestamp,kind_json,executor_intent) VALUES(?,?,?,?,?)",
        )
        .bind(event.task_id.to_string())
        .bind(event.seq.0 as i64)
        .bind(event.timestamp.to_rfc3339())
        .bind(serde_json::to_string(&event.kind)?)
        .bind(event.executor_intent.as_deref())
        .execute(&mut *tx)
        .await?;
        if let Some(id) = event.agent_id {
            sqlx::query("INSERT INTO event_agents(task_id,seq,agent_id) VALUES(?,?,?)")
                .bind(event.task_id.to_string())
                .bind(event.seq.0 as i64)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
        }
        if let EventKind::TaskTitleChanged { title } = &event.kind {
            sqlx::query("INSERT INTO task_titles(task_id,title) VALUES(?,?) ON CONFLICT(task_id) DO UPDATE SET title=excluded.title")
                .bind(event.task_id.to_string())
                .bind(title)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn put_agent(&self, node: &polaris_core::AgentNode) -> Result<()> {
        sqlx::query("INSERT INTO agent_nodes(id,task_id,body) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body")
            .bind(node.id.to_string()).bind(node.task_id.to_string()).bind(serde_json::to_string(node)?)
            .execute(&self.pool).await?;
        Ok(())
    }
    pub async fn agents(&self, task: TaskId) -> Result<Vec<polaris_core::AgentNode>> {
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT body FROM agent_nodes WHERE task_id=? ORDER BY rowid")
                .bind(task.to_string())
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter()
            .map(|body| serde_json::from_str(&body).map_err(StoreError::from))
            .collect()
    }
    pub async fn agent(
        &self,
        task: TaskId,
        id: polaris_core::AgentId,
    ) -> Result<polaris_core::AgentNode> {
        self.agents(task)
            .await?
            .into_iter()
            .find(|n| n.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("agent {id}")))
    }

    pub async fn last_event_seq(&self, task_id: TaskId) -> Result<EventSeq> {
        let row = sqlx::query("SELECT MAX(seq) AS s FROM events WHERE task_id = ?")
            .bind(task_id.0.to_string())
            .fetch_one(&self.pool)
            .await?;
        let s: Option<i64> = row.try_get("s").unwrap_or(None);
        Ok(EventSeq(s.unwrap_or(0) as u64))
    }

    pub async fn recent_events(&self, task_id: TaskId, limit: u32) -> Result<Vec<Event>> {
        let rows = sqlx::query(
            "SELECT seq, timestamp, kind_json, executor_intent, (SELECT agent_id FROM event_agents a WHERE a.task_id=events.task_id AND a.seq=events.seq) AS agent_id
             FROM events WHERE task_id = ?
             ORDER BY seq DESC LIMIT ?",
        )
        .bind(task_id.0.to_string())
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let kind: EventKind = serde_json::from_str(r.get::<&str, _>("kind_json"))?;
            let timestamp: DateTime<Utc> =
                DateTime::parse_from_rfc3339(r.get::<&str, _>("timestamp"))
                    .map_err(|e| StoreError::Invalid(e.to_string()))?
                    .with_timezone(&Utc);
            out.push(Event {
                seq: EventSeq(r.get::<i64, _>("seq") as u64),
                task_id,
                agent_id: r
                    .get::<Option<String>, _>("agent_id")
                    .map(|s| Uuid::parse_str(&s).map(polaris_core::AgentId))
                    .transpose()
                    .map_err(|e| StoreError::Invalid(e.to_string()))?,
                timestamp,
                kind,
                executor_intent: r.get("executor_intent"),
            });
        }
        out.reverse();
        Ok(out)
    }

    /// All events with seq strictly greater than `after`. Used by the UI to
    /// poll for incremental updates without rescanning the whole stream.
    pub async fn events_after(&self, task_id: TaskId, after: EventSeq) -> Result<Vec<Event>> {
        let rows = sqlx::query(
            "SELECT seq, timestamp, kind_json, executor_intent, (SELECT agent_id FROM event_agents a WHERE a.task_id=events.task_id AND a.seq=events.seq) AS agent_id
             FROM events WHERE task_id = ? AND seq > ?
             ORDER BY seq ASC",
        )
        .bind(task_id.0.to_string())
        .bind(after.0 as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let kind: EventKind = serde_json::from_str(r.get::<&str, _>("kind_json"))?;
            let timestamp: DateTime<Utc> =
                DateTime::parse_from_rfc3339(r.get::<&str, _>("timestamp"))
                    .map_err(|e| StoreError::Invalid(e.to_string()))?
                    .with_timezone(&Utc);
            out.push(Event {
                seq: EventSeq(r.get::<i64, _>("seq") as u64),
                task_id,
                agent_id: r
                    .get::<Option<String>, _>("agent_id")
                    .map(|s| Uuid::parse_str(&s).map(polaris_core::AgentId))
                    .transpose()
                    .map_err(|e| StoreError::Invalid(e.to_string()))?,
                timestamp,
                kind,
                executor_intent: r.get("executor_intent"),
            });
        }
        Ok(out)
    }

    // ----- Decisions --------------------------------------------------------

    pub async fn put_decision(&self, d: &Decision) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT INTO decisions(id, task_id, applies_at, deviation, level, rationale, instruction, confidence, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET instruction = excluded.instruction",
        )
        .bind(d.id.0.to_string())
        .bind(d.task_id.0.to_string())
        .bind(d.applies_at.0 as i64)
        .bind(deviation_str(d.deviation))
        .bind(intervention_str(d.level))
        .bind(&d.rationale)
        .bind(d.instruction.as_deref())
        .bind(d.confidence)
        .bind(Utc::now().to_rfc3339())
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO decision_agents(id,agent_id) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET agent_id=excluded.agent_id")
            .bind(d.id.0.to_string()).bind(d.agent_id.to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn list_decisions(&self, task_id: TaskId) -> Result<Vec<Decision>> {
        let rows = sqlx::query(
            "SELECT decisions.id, applies_at, deviation, level, rationale, instruction, confidence, decision_agents.agent_id
             FROM decisions JOIN decision_agents ON decisions.id=decision_agents.id WHERE task_id = ? ORDER BY applies_at ASC",
        )
        .bind(task_id.0.to_string())
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(Decision {
                id: DecisionId(parse_uuid(r.get("id"))?),
                task_id,
                agent_id: polaris_core::AgentId(parse_uuid(r.get("agent_id"))?),
                applies_at: EventSeq(r.get::<i64, _>("applies_at") as u64),
                deviation: parse_deviation(r.get("deviation"))?,
                level: parse_intervention(r.get("level"))?,
                rationale: r.get("rationale"),
                instruction: r.get("instruction"),
                confidence: r.get("confidence"),
            });
        }
        Ok(out)
    }

    pub async fn put_progress(
        &self,
        task_id: TaskId,
        steps: u64,
        tokens_used: u64,
        wall_clock_secs: u64,
        pct_used: u8,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO task_progress(task_id, steps, tokens_used, wall_clock_secs, pct_used, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(task_id) DO UPDATE SET
               steps = excluded.steps,
               tokens_used = excluded.tokens_used,
               wall_clock_secs = excluded.wall_clock_secs,
               pct_used = excluded.pct_used,
               updated_at = excluded.updated_at",
        )
        .bind(task_id.0.to_string())
        .bind(steps as i64)
        .bind(tokens_used as i64)
        .bind(wall_clock_secs as i64)
        .bind(pct_used as i64)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_progress(&self, task_id: TaskId) -> Result<Option<(u64, u64, u64, u8)>> {
        let row = sqlx::query(
            "SELECT steps, tokens_used, wall_clock_secs, pct_used
             FROM task_progress WHERE task_id = ?",
        )
        .bind(task_id.0.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = row else { return Ok(None) };
        Ok(Some((
            r.get::<i64, _>("steps") as u64,
            r.get::<i64, _>("tokens_used") as u64,
            r.get::<i64, _>("wall_clock_secs") as u64,
            r.get::<i64, _>("pct_used") as u8,
        )))
    }
}

// ---------- helpers ---------------------------------------------------------

fn parse_uuid(s: &str) -> Result<Uuid> {
    Uuid::parse_str(s).map_err(|e| StoreError::Invalid(e.to_string()))
}

fn task_status_str(s: TaskStatus) -> &'static str {
    match s {
        TaskStatus::Pending => "pending",
        TaskStatus::Running => "running",
        TaskStatus::Halted => "halted",
        TaskStatus::Succeeded => "succeeded",
        TaskStatus::Failed => "failed",
        TaskStatus::Aborted => "aborted",
    }
}

fn parse_task_status(s: &str) -> Result<TaskStatus> {
    Ok(match s {
        "pending" => TaskStatus::Pending,
        "running" => TaskStatus::Running,
        "halted" => TaskStatus::Halted,
        "succeeded" => TaskStatus::Succeeded,
        "failed" => TaskStatus::Failed,
        "aborted" => TaskStatus::Aborted,
        other => return Err(StoreError::Invalid(format!("unknown task status: {other}"))),
    })
}

fn deviation_str(d: DeviationLevel) -> &'static str {
    match d {
        DeviationLevel::None => "none",
        DeviationLevel::Slight => "slight",
        DeviationLevel::Moderate => "moderate",
        DeviationLevel::Severe => "severe",
    }
}

fn parse_deviation(s: &str) -> Result<DeviationLevel> {
    Ok(match s {
        "none" => DeviationLevel::None,
        "slight" => DeviationLevel::Slight,
        "moderate" => DeviationLevel::Moderate,
        "severe" => DeviationLevel::Severe,
        other => return Err(StoreError::Invalid(format!("unknown deviation: {other}"))),
    })
}

fn intervention_str(i: InterventionLevel) -> &'static str {
    match i {
        InterventionLevel::Allow => "allow",
        InterventionLevel::Remind => "remind",
        InterventionLevel::Correct => "correct",
        InterventionLevel::Terminate => "terminate",
    }
}

fn parse_intervention(s: &str) -> Result<InterventionLevel> {
    Ok(match s {
        "allow" => InterventionLevel::Allow,
        "remind" => InterventionLevel::Remind,
        "correct" => InterventionLevel::Correct,
        "terminate" => InterventionLevel::Terminate,
        other => {
            return Err(StoreError::Invalid(format!(
                "unknown intervention: {other}"
            )));
        }
    })
}

#[cfg(test)]
mod maintenance_queue_tests {
    use super::*;

    #[tokio::test]
    async fn submitted_task_replays_after_reopen_and_rejects_conflicts_and_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        let store = Store::open(&path).await.unwrap();
        let request = TaskId::new();
        assert_eq!(
            store.submitted_task(request, "original").await.unwrap(),
            None
        );
        let submit = |store: Store, signature| async move {
            store
                .create_submitted_task(
                    request,
                    signature,
                    "goal".into(),
                    Default::default(),
                    "/work",
                    false,
                    TaskStatus::Pending,
                    InitialImages::Pasted(&[]),
                    None,
                )
                .await
        };
        let task = submit(store.clone(), "original").await.unwrap();
        store.pool.close().await;

        let store = Store::open(&path).await.unwrap();
        assert_eq!(
            store.submitted_task(request, "original").await.unwrap(),
            Some(task)
        );
        assert_eq!(submit(store.clone(), "original").await.unwrap(), task);
        assert!(matches!(
            store.submitted_task(request, "different").await,
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            submit(store.clone(), "different").await,
            Err(StoreError::Invalid(_))
        ));
        assert_eq!(store.queued_tasks().await.unwrap(), vec![task]);
        assert_eq!(store.agents(task).await.unwrap().len(), 1);
        assert!(!store.memory_task_enabled(task).await.unwrap());

        store
            .set_task_status(task, TaskStatus::Succeeded)
            .await
            .unwrap();
        store.delete_task(task).await.unwrap();
        assert!(matches!(
            store.submitted_task(request, "original").await,
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            submit(store.clone(), "original").await,
            Err(StoreError::Invalid(_))
        ));
        assert!(store.list_tasks().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn submitted_task_concurrent_duplicates_create_one_running_task() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite")).await.unwrap();
        let request = TaskId::new();
        let submit = || {
            store.create_submitted_task(
                request,
                "signature",
                "goal".into(),
                Default::default(),
                "/work",
                true,
                TaskStatus::Running,
                InitialImages::Pasted(&[]),
                None,
            )
        };
        let (first, second) = tokio::join!(submit(), submit());
        let task = first.unwrap();
        assert_eq!(second.unwrap(), task);
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
        assert_eq!(
            store.get_task(task).await.unwrap().0.status,
            TaskStatus::Running
        );
    }

    #[tokio::test]
    async fn submitted_task_rolls_back_ledger_on_memory_write_failure() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite")).await.unwrap();
        sqlx::query("CREATE TRIGGER reject_memory BEFORE INSERT ON memory_tasks BEGIN SELECT RAISE(ABORT, 'test failure'); END")
            .execute(&store.pool).await.unwrap();
        let request = TaskId::new();
        assert!(
            store
                .create_submitted_task(
                    request,
                    "signature",
                    "goal".into(),
                    Default::default(),
                    "/work",
                    false,
                    TaskStatus::Pending,
                    InitialImages::Pasted(&[]),
                    None,
                )
                .await
                .is_err()
        );
        assert_eq!(
            store.submitted_task(request, "signature").await.unwrap(),
            None
        );
        for table in [
            "task_submissions",
            "goals",
            "tasks",
            "agent_nodes",
            "memory_tasks",
        ] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&store.pool)
                .await
                .unwrap();
            assert_eq!(count, 0, "unexpected row in {table}");
        }
    }

    #[tokio::test]
    async fn maintenance_queue_tasks_survive_reopen_and_reconcile_in_fifo_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        let store = Store::open(&path).await.unwrap();
        let dod = DefinitionOfDone {
            criteria: vec!["criterion".into()],
            checks: vec!["true".into()],
        };
        let first = store
            .queue_task("first".into(), dod, "/work", false)
            .await
            .unwrap();
        let second = store
            .queue_task("second".into(), Default::default(), "/work", true)
            .await
            .unwrap();
        let running = store
            .queue_task("running".into(), Default::default(), "/work", true)
            .await
            .unwrap();
        store
            .set_task_status(running, TaskStatus::Running)
            .await
            .unwrap();
        store.pool.close().await;

        let store = Store::open(&path).await.unwrap();
        assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 1);
        assert_eq!(
            store.get_task(running).await.unwrap().0.status,
            TaskStatus::Failed
        );
        assert_eq!(store.queued_tasks().await.unwrap(), vec![first, second]);
        let (task, workspace) = store.get_task(first).await.unwrap();
        assert_eq!(task.status, TaskStatus::Pending);
        assert_eq!(workspace, "/work");
        let goal = store.get_goal(task.goal_id).await.unwrap();
        assert_eq!(goal.text, "first");
        assert_eq!(goal.dod.criteria, vec!["criterion"]);
        assert_eq!(goal.dod.checks, vec!["true"]);
        let nodes = store.agents(first).await.unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].role, AgentRole::Assistant);
        assert_eq!(nodes[0].parent_id, None);
        assert_eq!(nodes[0].status, AgentStatus::Pending);
        assert_eq!(nodes[0].instruction, goal.text);
        assert!(!store.memory_task_enabled(first).await.unwrap());
        assert!(store.memory_task_enabled(second).await.unwrap());
    }

    #[tokio::test]
    async fn durable_execution_checkpoint_upserts_reopens_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        let store = Store::open(&path).await.unwrap();
        let task = store
            .queue_task("goal".into(), Default::default(), "/work", false)
            .await
            .unwrap();
        assert_eq!(store.execution_checkpoint(task).await.unwrap(), None);
        for (payload, uncertain) in [("first", false), ("second", true), ("third", false)] {
            store
                .save_execution_checkpoint(task, payload, uncertain)
                .await
                .unwrap();
            assert_eq!(
                store.execution_checkpoint(task).await.unwrap(),
                Some((payload.into(), uncertain))
            );
        }
        store.pool.close().await;

        let store = Store::open(&path).await.unwrap();
        assert_eq!(
            store.execution_checkpoint(task).await.unwrap(),
            Some(("third".into(), false))
        );
        store.clear_execution_checkpoint(task).await.unwrap();
        store.clear_execution_checkpoint(task).await.unwrap();
        assert_eq!(store.execution_checkpoint(task).await.unwrap(), None);
        store
            .save_execution_checkpoint(task, "fourth", true)
            .await
            .unwrap();
        store
            .set_task_status(task, TaskStatus::Aborted)
            .await
            .unwrap();
        store.delete_task(task).await.unwrap();
        assert_eq!(store.execution_checkpoint(task).await.unwrap(), None);
        assert!(
            store
                .save_execution_checkpoint(task, "missing", false)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn durable_execution_checkpoint_reconciliation_stops_interrupted_rounds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        let store = Store::open(&path).await.unwrap();
        let mut interrupted = Vec::new();
        for (status, uncertain) in [
            (TaskStatus::Running, false),
            (TaskStatus::Running, true),
            (TaskStatus::Pending, true),
        ] {
            let task = store
                .queue_task("goal".into(), Default::default(), "/work", false)
                .await
                .unwrap();
            store.set_task_status(task, status).await.unwrap();
            store
                .save_execution_checkpoint(task, "interrupted", uncertain)
                .await
                .unwrap();
            interrupted.push((task, uncertain));
        }
        store.pool.close().await;

        let store = Store::open(&path).await.unwrap();
        assert!(store.queued_tasks().await.unwrap().is_empty());
        assert_eq!(
            store.reconcile_orphaned_tasks().await.unwrap(),
            interrupted.len()
        );
        for (task, uncertain) in interrupted {
            assert_eq!(
                store.get_task(task).await.unwrap().0.status,
                TaskStatus::Aborted
            );
            assert_eq!(
                store.agents(task).await.unwrap()[0].status,
                AgentStatus::Cancelled
            );
            assert_eq!(
                store.execution_checkpoint(task).await.unwrap(),
                Some(("interrupted".into(), uncertain))
            );
        }
        assert!(store.queued_tasks().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn durable_execution_checkpoint_clears_only_on_committed_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        let store = Store::open(&path).await.unwrap();
        let task = store
            .queue_task("goal".into(), Default::default(), "/work", false)
            .await
            .unwrap();
        let root = store.agents(task).await.unwrap()[0].id;
        store
            .save_execution_checkpoint(task, "checkpoint", false)
            .await
            .unwrap();
        for status in [TaskStatus::Aborted, TaskStatus::Failed] {
            store
                .finish_task_and_pending_chat(task, status)
                .await
                .unwrap();
            assert!(store.execution_checkpoint(task).await.unwrap().is_some());
        }
        store
            .set_task_status(task, TaskStatus::Running)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_delivery BEFORE INSERT ON chat_messages
             BEGIN SELECT RAISE(ABORT, 'injected delivery failure'); END",
        )
        .execute(&store.pool)
        .await
        .unwrap();
        assert!(
            store
                .complete_task_after_chat(task, 0, root, "summary")
                .await
                .is_err()
        );
        assert_eq!(
            store.get_task(task).await.unwrap().0.status,
            TaskStatus::Running
        );
        assert!(store.execution_checkpoint(task).await.unwrap().is_some());
        sqlx::query("DROP TRIGGER reject_delivery")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(
            store
                .complete_task_after_chat(task, 0, root, "summary")
                .await
                .unwrap()
        );
        assert_eq!(store.execution_checkpoint(task).await.unwrap(), None);
        store
            .save_execution_checkpoint(task, "late write", true)
            .await
            .unwrap();
        store.pool.close().await;

        let store = Store::open(&path).await.unwrap();
        assert_eq!(
            store.get_task(task).await.unwrap().0.status,
            TaskStatus::Succeeded
        );
        assert_eq!(store.execution_checkpoint(task).await.unwrap(), None);
    }

    #[tokio::test]
    async fn maintenance_queue_task_creation_rolls_back_on_memory_write_failure() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite")).await.unwrap();
        sqlx::query("CREATE TRIGGER reject_memory BEFORE INSERT ON memory_tasks BEGIN SELECT RAISE(ABORT, 'test failure'); END")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(
            store
                .queue_task("goal".into(), Default::default(), "/work", false)
                .await
                .is_err()
        );
        for table in ["goals", "tasks", "agent_nodes", "memory_tasks"] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&store.pool)
                .await
                .unwrap();
            assert_eq!(count, 0, "unexpected row in {table}");
        }
    }
}
