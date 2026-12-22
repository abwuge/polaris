//! SQLite-backed persistence for goals, events and decisions.
//!
//! Single source of truth for crash recovery: every state change is committed
//! before the runtime acts on it. On restart we replay from the event log.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use polaris_core::{
    AgentId, AgentNode, AgentRole, AgentStatus, ArtifactRef, Decision, DecisionId,
    DeviationLevel, Event, EventKind, EventSeq, Goal, GoalId, ImageAttachment, InterventionLevel,
    TaskId, TaskOwner, TaskState, TaskStatus, UserFileAttachment,
};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Pool, Row, Sqlite, SqliteConnection};
use tokio::sync::{broadcast, Notify};
use uuid::Uuid;

mod archives;

/// Shared projection for memory, public conversations and verifiable quotes.
/// Join tasks as t and goals as g. A delegated assignment has its own author.
/// A host-created patrol can contain a separate user note in display_goal.
pub(crate) const PUBLIC_GOAL_SQL: &str = "CASE
    WHEN t.owner_task_id IS NULL AND t.autonomous=1 THEN COALESCE(t.display_goal,'')
    ELSE g.text END";

/// Images supplied by a new request are part of its identity. A restart instead
/// inherits immutable images from the source task identified by the retry command.
#[derive(Clone, Copy)]
pub enum InitialImages<'a> {
    Pasted(&'a [ImageAttachment]),
    Inherited(&'a [ImageAttachment]),
}

impl<'a> InitialImages<'a> {
    pub fn digest(self, signature: &str) -> String {
        self.digest_with_files(signature, &[])
    }

    pub fn digest_with_files(self, signature: &str, files: &[UserFileAttachment]) -> String {
        let has_pasted_images = matches!(self, Self::Pasted(images) if !images.is_empty());
        if has_pasted_images || !files.is_empty() {
            let mut hash = Sha256::new();
            hash.update((signature.len() as u64).to_be_bytes());
            hash.update(signature.as_bytes());
            if let Self::Pasted(images) = self {
                for image in images {
                    let mime = image.mime.as_str();
                    hash.update((mime.len() as u64).to_be_bytes());
                    hash.update(mime.as_bytes());
                    hash.update((image.data.len() as u64).to_be_bytes());
                    hash.update(image.data.as_bytes());
                }
            }
            if !files.is_empty() {
                hash.update(b":files:");
                for file in files {
                    hash.update((file.name.len() as u64).to_be_bytes());
                    hash.update(file.name.as_bytes());
                    hash.update((file.data.len() as u64).to_be_bytes());
                    hash.update(file.data.as_bytes());
                }
            }
            format!("{:x}", hash.finalize())
        } else {
            format!("{:x}", Sha256::digest(signature.as_bytes()))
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

/// The active turn, not a historical task status heuristic. A stopped or
/// failed turn stays here until the same work is continued or a new turn starts.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct TaskRoundState {
    pub id: Uuid,
    pub previous_status: Option<TaskStatus>,
    pub prior_root: Option<AgentNode>,
    pub event_start: EventSeq,
    pub chat_start: u64,
    #[serde(default)]
    pub budget: Option<polaris_core::Budget>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
}

/// Task notifications include committed changes and transient generation previews.
#[derive(Clone, Debug)]
pub enum TaskUpdate {
    Event(Box<Event>),
    Decision(Decision),
    Progress(TaskId, (u64, u64, u64, u8)),
    Generation {
        task_id: TaskId,
        agent_id: AgentId,
        status: String,
        text: String,
        detail: Option<String>,
    },
    Chat(TaskId, Vec<Uuid>),
    Status(TaskId, TaskStatus),
}

impl TaskUpdate {
    pub fn task_id(&self) -> TaskId {
        match self {
            Self::Event(event) => event.task_id,
            Self::Decision(decision) => decision.task_id,
            Self::Generation { task_id, .. } => *task_id,
            Self::Progress(task, _) | Self::Chat(task, _) | Self::Status(task, _) => *task,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TaskSummary {
    pub id: TaskId,
    pub temporary: bool,
    pub autonomous: bool,
    pub autonomous_background: bool,
    pub archived_at: Option<DateTime<Utc>>,
    pub pinned_at: Option<DateTime<Utc>>,
    pub long_term: Option<polaris_core::LongTermTaskMeta>,
    pub unread: Option<polaris_core::UnreadOutcome>,
    pub owner: Option<TaskOwner>,
    pub title: Option<String>,
    pub goal_text: String,
    pub status: TaskStatus,
    pub workspace: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskNotificationMeta {
    pub title: Option<String>,
    pub goal_text: String,
    pub workspace: String,
    pub autonomous: bool,
}

type MailboxNotifiers =
    Arc<std::sync::Mutex<std::collections::HashMap<(TaskId, AgentId), Arc<Notify>>>>;

#[derive(Clone)]
pub struct Store {
    pub(crate) pool: Pool<Sqlite>,
    pub(crate) credentials_dir: PathBuf,
    pub(crate) tuning: tokio::sync::watch::Sender<polaris_core::RuntimeTuning>,
    pub(crate) execution_policy: tokio::sync::watch::Sender<polaris_core::ExecutionPolicySnapshot>,
    pub(crate) settings_writer: Arc<tokio::sync::Mutex<()>>,
    pub(crate) chat_ready: broadcast::Sender<TaskId>,
    mailbox_notify: MailboxNotifiers,
    updates: broadcast::Sender<TaskUpdate>,
    task_metadata: broadcast::Sender<()>,
    archive_work: Arc<Notify>,
    memory_changed: tokio::sync::watch::Sender<()>,
    memory_work: Arc<Notify>,
    autonomous_changed: tokio::sync::watch::Sender<()>,
    task_settled: tokio::sync::watch::Sender<()>,
    worktree_events: broadcast::Sender<crate::worktree::WorktreeEvent>,
}

pub(crate) const CHECK_STREAM: &str = "acceptance-checks";

const UPSERT_CONTEXT: &str =
    "INSERT INTO context_state(task_id,agent_id,stream,body) VALUES(?,?,?,?)
     ON CONFLICT(task_id,agent_id,stream) DO UPDATE SET body=excluded.body WHERE context_state.body<>excluded.body";

const INSERT_CONTEXT_EVENT: &str =
    "INSERT INTO context_events(task_id,agent_id,stream,kind,body) VALUES(?,?,?,?,?)";

#[cfg(unix)]
fn tighten_sqlite_file_permissions(path: &Path) {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;

    let mut candidates = vec![path.to_path_buf()];
    for suffix in ["-wal", "-shm"] {
        let mut os: OsString = path.as_os_str().to_os_string();
        os.push(suffix);
        candidates.push(PathBuf::from(os));
    }
    for file in candidates {
        if file.is_file() {
            if let Err(error) =
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
            {
                tracing::warn!(
                    path = %file.display(),
                    %error,
                    "failed to tighten SQLite file permissions to 0600"
                );
            }
        }
    }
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
            .foreign_keys(true);
        let connect = |tuning: &polaris_core::RuntimeTuning| {
            let timeout = Duration::from_millis(tuning.db_lock_timeout_ms.into());
            SqlitePoolOptions::new()
                .max_connections(tuning.db_connections)
                .connect_with(opts.clone().busy_timeout(timeout))
        };
        // The pool settings live in this database. Reuse the bootstrap pool
        // unless the saved limits require different connection options.
        let defaults = polaris_core::RuntimeTuning::default();
        let mut pool = connect(&defaults).await?;
        let policy = Self::initialize_settings_schema(&pool).await?;
        let tuning = policy.tuning;
        if tuning.db_connections != defaults.db_connections
            || tuning.db_lock_timeout_ms != defaults.db_lock_timeout_ms
        {
            pool.close().await;
            pool = connect(&tuning).await?;
        }

        let store = Self {
            pool,
            credentials_dir,
            tuning: tokio::sync::watch::channel(tuning).0,
            execution_policy: tokio::sync::watch::channel(policy).0,
            settings_writer: Default::default(),
            chat_ready: broadcast::channel(tuning.chat_ready_queue as usize).0,
            mailbox_notify: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            updates: broadcast::channel(tuning.task_update_queue as usize).0,
            task_metadata: broadcast::channel(tuning.task_metadata_queue as usize).0,
            archive_work: Arc::new(Notify::new()),
            memory_changed: tokio::sync::watch::channel(()).0,
            memory_work: Arc::new(Notify::new()),
            autonomous_changed: tokio::sync::watch::channel(()).0,
            task_settled: tokio::sync::watch::channel(()).0,
            worktree_events: broadcast::channel(64).0,
        };
        store.initialize_schema().await?;
        store.initialize_calibration_schema().await?;
        store.initialize_chat_schema().await?;
        store.initialize_memory_schema().await?;
        crate::acquisition::initialize(&store).await?;
        store.initialize_todo_schema().await?;
        store.initialize_autonomous_schema().await?;
        store.initialize_worktree_schema().await?;
        store.initialize_search_fts_schema().await?;
        #[cfg(unix)]
        tighten_sqlite_file_permissions(path);
        Ok(store)
    }

    pub fn subscribe_worktree_events(
        &self,
    ) -> broadcast::Receiver<crate::worktree::WorktreeEvent> {
        self.worktree_events.subscribe()
    }

    pub(crate) fn notify_worktree_event(&self, event: crate::worktree::WorktreeEvent) {
        let _ = self.worktree_events.send(event);
    }

    pub(crate) fn mailbox_notifier(&self, task_id: TaskId, agent_id: AgentId) -> Arc<Notify> {
        self.mailbox_notify
            .lock()
            .unwrap()
            .entry((task_id, agent_id))
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    pub fn notify_actor_mailbox(&self, task_id: TaskId, agent_id: AgentId) {
        let notifier = self
            .mailbox_notify
            .lock()
            .unwrap()
            .get(&(task_id, agent_id))
            .cloned();
        if let Some(notify) = notifier {
            notify.notify_one();
        }
    }

    pub fn notify_task_mailboxes(&self, task_id: TaskId) {
        let notifiers: Vec<Arc<Notify>> = self
            .mailbox_notify
            .lock()
            .unwrap()
            .iter()
            .filter(|((tid, _), _)| *tid == task_id)
            .map(|(_, notify)| notify.clone())
            .collect();
        for notify in notifiers {
            notify.notify_one();
        }
    }

    pub(crate) fn remove_mailbox_notifier(
        &self,
        task_id: TaskId,
        agent_id: AgentId,
        notify: &Arc<Notify>,
    ) {
        let mut guard = self.mailbox_notify.lock().unwrap();
        if guard
            .get(&(task_id, agent_id))
            .is_some_and(|existing| Arc::ptr_eq(existing, notify))
        {
            guard.remove(&(task_id, agent_id));
        }
    }

    pub(crate) fn child_worktrees_dir(&self) -> PathBuf {
        if self.credentials_dir.is_absolute() {
            self.credentials_dir
                .parent()
                .unwrap_or(self.credentials_dir.as_path())
                .join("child-worktrees")
        } else {
            std::env::temp_dir().join("polaris-child-worktrees")
        }
    }

    pub fn subscribe_updates(&self) -> broadcast::Receiver<TaskUpdate> {
        self.updates.subscribe()
    }

    pub fn subscribe_task_metadata(&self) -> broadcast::Receiver<()> {
        self.task_metadata.subscribe()
    }

    pub fn subscribe_memory_changed(&self) -> tokio::sync::watch::Receiver<()> {
        self.memory_changed.subscribe()
    }

    pub fn notify_memory_changed(&self) {
        let _ = self.memory_changed.send(());
    }

    pub fn subscribe_autonomous_changed(&self) -> tokio::sync::watch::Receiver<()> {
        self.autonomous_changed.subscribe()
    }

    pub fn notify_autonomous_changed(&self) {
        let _ = self.autonomous_changed.send(());
    }

    pub(crate) fn notify_memory_work(&self) {
        self.memory_work.notify_one();
    }

    pub(crate) fn memory_work(&self) -> &Arc<Notify> {
        &self.memory_work
    }

    pub(crate) fn publish_chat(&self, task: TaskId, ids: Vec<Uuid>) {
        if !ids.is_empty() {
            let _ = self.updates.send(TaskUpdate::Chat(task, ids));
        }
    }

    pub(crate) fn generation_progress(
        &self,
        task: TaskId,
        agent: AgentId,
        status: String,
        text: String,
        detail: Option<String>,
    ) {
        let _ = self.updates.send(TaskUpdate::Generation {
            task_id: task,
            agent_id: agent,
            status,
            text,
            detail,
        });
    }

    /// Coalesce peer completions without subscribing to every streamed token.
    pub fn subscribe_task_settled(&self) -> tokio::sync::watch::Receiver<()> {
        self.task_settled.subscribe()
    }

    pub fn publish_status(&self, task: TaskId, status: TaskStatus) {
        if matches!(status, TaskStatus::Succeeded | TaskStatus::Failed | TaskStatus::Aborted | TaskStatus::Halted) {
            self.task_settled.send_replace(());
        }
        let _ = self.updates.send(TaskUpdate::Status(task, status));
    }

    /// A crash can occur after saving an approved delivery but before the
    /// orchestrator marks its task halted. Only resume the Git wait for the
    /// same root request. A conflict notice belongs to the next model turn.
    async fn restore_integration_wait(&self, task: TaskId, nodes: &mut [AgentNode]) -> Result<bool> {
        let Some((_, pending)) = self.pending_worktree_integration(task).await? else {
            return Ok(false);
        };
        let conflict: bool = sqlx::query_scalar(
            "SELECT pending_conflict_notice IS NOT NULL FROM task_worktrees WHERE task_id=?",
        )
        .bind(task.to_string())
        .fetch_one(&self.pool)
        .await?;
        let root = nodes.iter_mut().find(|node| {
            node.parent_id.is_none() && node.role == AgentRole::Assistant && node.id == pending.role_id
        });
        if let Some(root) = root {
            let round = self.task_round(task).await?;
            if !conflict
                && round.is_some_and(|round| round.started_at.is_none_or(|start| start <= pending.queued_at))
                && self.latest_root_request(task, root.id).await? == pending.user_seq
            {
                root.status = AgentStatus::Failed;
                root.result = pending.wait_reason();
                self.put_agent(root).await?;
                return Ok(true);
            }
        }
        // Never queue an obsolete delivery or discard the worktree/notice.
        self.clear_worktree_pending_integration(task).await?;
        Ok(false)
    }

    /// Leave interrupted work available for explicit continuation in its original task.
    pub async fn reconcile_orphaned_tasks(&self) -> Result<usize> {
        let orphaned: Vec<String> = sqlx::query_scalar("SELECT id FROM tasks WHERE status = 'running'")
            .fetch_all(&self.pool).await?;
        let count = orphaned.len();
        for id in orphaned {
            let task_id = TaskId(parse_uuid(&id)?);
            let mut nodes = self.agents(task_id).await?;
            let status = if self.restore_integration_wait(task_id, &mut nodes).await? {
                TaskStatus::Halted
            } else {
                TaskStatus::Aborted
            };
            for mut node in nodes {
                if matches!(node.status, AgentStatus::Running | AgentStatus::Idle | AgentStatus::Pending) {
                    node.status = AgentStatus::Cancelled;
                    if node.result.is_empty() {
                        node.result = "服务重启，任务已中断；可以继续任务。".into();
                    }
                    self.put_agent(&node).await?;
                }
            }
            // Write the terminal status last so another restart can finish
            // repairing the role snapshots if recovery itself is interrupted.
            self.finish_task_and_pending_chat(task_id, status).await?;
        }
        Ok(count)
    }

    async fn initialize_schema(&self) -> Result<()> {
        let stmts = [
            "CREATE TABLE IF NOT EXISTS goals (
                id TEXT PRIMARY KEY,
                text TEXT NOT NULL,
                created_at TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                goal_id TEXT NOT NULL REFERENCES goals(id),
                status TEXT NOT NULL,
                workspace TEXT NOT NULL,
                owner_task_id TEXT REFERENCES tasks(id) ON DELETE RESTRICT,
                owner_agent_id TEXT REFERENCES agent_nodes(id) ON DELETE RESTRICT,
                title TEXT,
                round_json TEXT,
                initial_images_json TEXT,
                model_plan_json TEXT,
                memory_enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                CHECK(owner_task_id IS NULL OR id != owner_task_id),
                CHECK((owner_task_id IS NULL) = (owner_agent_id IS NULL))
            )",
            "CREATE INDEX IF NOT EXISTS idx_tasks_owner ON tasks(owner_task_id, owner_agent_id) WHERE owner_task_id IS NOT NULL",
            "CREATE INDEX IF NOT EXISTS idx_tasks_workspace ON tasks(workspace)",
            "CREATE INDEX IF NOT EXISTS idx_tasks_updated ON tasks(updated_at DESC, id DESC)",
            "CREATE TABLE IF NOT EXISTS task_archives (
                task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
                temporary INTEGER NOT NULL DEFAULT 0 CHECK(temporary IN (0,1)),
                archived_at TEXT
            )",
            "CREATE INDEX IF NOT EXISTS idx_temporary_open ON task_archives(task_id)
             WHERE temporary=1 AND archived_at IS NULL",
            "CREATE TABLE IF NOT EXISTS task_outcomes (
                task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
                revision TEXT NOT NULL,
                message_id TEXT,
                read_at TEXT
            )",
            "CREATE TABLE IF NOT EXISTS agent_nodes (
                id TEXT PRIMARY KEY,
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                parent_id TEXT,
                role TEXT NOT NULL,
                status TEXT NOT NULL,
                body TEXT NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_agent_nodes_task_parent ON agent_nodes(task_id, parent_id)",
            "CREATE TABLE IF NOT EXISTS context_state (
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                agent_id TEXT NOT NULL,
                stream TEXT NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY(task_id,agent_id,stream)
            )",
            "CREATE TABLE IF NOT EXISTS context_batches (
                task_id TEXT NOT NULL,
                agent_id TEXT NOT NULL,
                stream TEXT NOT NULL,
                seq INTEGER NOT NULL,
                body TEXT NOT NULL,
                PRIMARY KEY(task_id,agent_id,stream,seq),
                FOREIGN KEY(task_id,agent_id,stream) REFERENCES context_state(task_id,agent_id,stream) ON DELETE CASCADE
            ) WITHOUT ROWID",
            "CREATE TABLE IF NOT EXISTS context_events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                agent_id TEXT NOT NULL,
                stream TEXT NOT NULL,
                kind TEXT NOT NULL,
                body TEXT NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS context_events_stream ON context_events(task_id,agent_id,stream,seq)",
            "CREATE TABLE IF NOT EXISTS task_submissions (
                request_id TEXT NOT NULL PRIMARY KEY,
                signature TEXT NOT NULL,
                task_id TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS events (
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                seq INTEGER NOT NULL,
                timestamp TEXT NOT NULL,
                agent_id TEXT,
                kind_type TEXT NOT NULL,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cached_tokens INTEGER,
                kind_json TEXT NOT NULL,
                executor_intent TEXT,
                PRIMARY KEY (task_id, seq)
            )",
            "CREATE INDEX IF NOT EXISTS idx_events_task_kind ON events(task_id, kind_type, seq)",
            "CREATE TABLE IF NOT EXISTS decisions (
                id TEXT PRIMARY KEY,
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                agent_id TEXT NOT NULL,
                applies_at INTEGER NOT NULL,
                deviation TEXT NOT NULL,
                level TEXT NOT NULL,
                rationale TEXT NOT NULL,
                instruction TEXT,
                confidence REAL NOT NULL,
                created_at TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS task_request_costs (
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                attempt TEXT NOT NULL, state TEXT NOT NULL, tokens INTEGER NOT NULL CHECK(tokens >= 0),
                recorded_at TEXT,
                PRIMARY KEY(task_id,attempt)
            )",
            "CREATE TABLE IF NOT EXISTS task_progress (
                task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
                steps INTEGER NOT NULL,
                tokens_used INTEGER NOT NULL,
                wall_clock_secs INTEGER NOT NULL,
                pct_used INTEGER NOT NULL,
                updated_at TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS actor_mailbox (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                agent_id TEXT NOT NULL,
                priority INTEGER NOT NULL,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL,
                created_at TEXT NOT NULL,
                consumed_at TEXT
            )",
            "CREATE INDEX IF NOT EXISTS idx_actor_mailbox_pending
             ON actor_mailbox(task_id, agent_id, consumed_at, priority, id)",
            "CREATE TABLE IF NOT EXISTS actor_runtime_state (
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                agent_id TEXT NOT NULL,
                parent_id TEXT,
                workspace_path TEXT NOT NULL,
                worktree_meta TEXT,
                status TEXT NOT NULL,
                auto_merge INTEGER NOT NULL DEFAULT 1,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (task_id, agent_id)
            )",
            "CREATE INDEX IF NOT EXISTS idx_decisions_task ON decisions(task_id)",
        ];
        for s in stmts {
            sqlx::query(s).execute(&self.pool).await?;
        }
        let task_columns = sqlx::query("PRAGMA table_info(tasks)")
            .fetch_all(&self.pool)
            .await?;
        let has_pinned_at = task_columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "pinned_at")
        });
        if !has_pinned_at {
            sqlx::query("ALTER TABLE tasks ADD COLUMN pinned_at TEXT")
                .execute(&self.pool)
                .await?;
        }
        for (col, ddl) in [
            (
                "long_term",
                "ALTER TABLE tasks ADD COLUMN long_term INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "long_term_focus",
                "ALTER TABLE tasks ADD COLUMN long_term_focus TEXT",
            ),
            (
                "long_term_updated_at",
                "ALTER TABLE tasks ADD COLUMN long_term_updated_at TEXT",
            ),
        ] {
            let exists = task_columns.iter().any(|row| {
                row.try_get::<String, _>("name")
                    .is_ok_and(|name| name == col)
            });
            if !exists {
                sqlx::query(ddl).execute(&self.pool).await?;
            }
        }
        let cost_columns = sqlx::query("PRAGMA table_info(task_request_costs)")
            .fetch_all(&self.pool)
            .await?;
        let has_recorded_at = cost_columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "recorded_at")
        });
        if !has_recorded_at {
            sqlx::query("ALTER TABLE task_request_costs ADD COLUMN recorded_at TEXT")
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    // ----- Goal -------------------------------------------------------------
    pub async fn put_goal(&self, goal: &Goal) -> Result<()> {
        sqlx::query(
            "INSERT OR REPLACE INTO goals(id, text, created_at) VALUES (?, ?, ?)",
        )
        .bind(goal.id.0.to_string())
        .bind(&goal.text)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_goal(&self, id: GoalId) -> Result<Goal> {
        let row = sqlx::query("SELECT id, text FROM goals WHERE id = ?")
            .bind(id.0.to_string())
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("goal {id:?}")))?;
        Ok(Goal {
            id,
            text: row.get("text"),
        })
    }

    // ----- Task -------------------------------------------------------------

    /// Persist a task for later execution without starting it.
    pub async fn queue_task(
        &self,
        text: String,
        workspace: &str,
        use_memory: bool,
    ) -> Result<TaskId> {
        let id = TaskId::new();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::insert_task(
            &mut tx,
            id,
            text,
            workspace,
            use_memory,
            TaskStatus::Pending,
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A child submission and the authenticated creator relation are one
    /// durable transaction. It is not a user submission with a cosmetic tag.
    pub async fn queue_owned_task(
        &self, request: TaskId, owner: TaskOwner, goal: String, workspace: &str, use_memory: bool,
    ) -> Result<TaskId> {
        let signature = serde_json::to_string(&("owned-task", owner, &goal, workspace, use_memory))?;
        let digest = InitialImages::Pasted(&[]).digest(&signature);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(id) = Self::lookup_submission(&mut *tx, request, &digest).await? {
            tx.commit().await?;
            return Ok(id);
        }
        let creator: Option<(String, String, i64, i64, Option<String>, i64)> = sqlx::query_as(
            "SELECT t.status, a.status, t.memory_enabled, COALESCE(t.autonomous, 0), t.autonomous_kind, COALESCE(t.autonomous_promoted, 0)
             FROM tasks t JOIN agent_nodes a ON a.task_id=t.id WHERE t.id=? AND a.id=?",
        ).bind(owner.task_id.to_string()).bind(owner.agent_id.to_string())
            .fetch_optional(&mut *tx).await?;
        let Some((status, agent_status, parent_memory, parent_auto, parent_auto_kind, parent_promoted)) = creator else {
            return Err(StoreError::Invalid("子任务创建者不属于指定任务".into()));
        };
        if status != "running" || !matches!(agent_status.as_str(), "running" | "idle" | "waiting") {
            return Err(StoreError::Invalid("只有正在执行的角色可以创建独立子任务".into()));
        }
        if goal.trim().is_empty() { return Err(StoreError::Invalid("子任务目标不能为空".into())); }
        let id = TaskId::new();
        Self::insert_task(
            &mut tx,
            id,
            goal,
            workspace,
            use_memory && parent_memory != 0,
            TaskStatus::Pending,
            Some(owner),
        )
        .await?;
        if parent_auto != 0
            && parent_promoted == 0
            && parent_auto_kind.as_deref() == Some(crate::autonomous::AUTONOMOUS_KIND_CYCLE)
        {
            sqlx::query(
                "UPDATE tasks
                 SET autonomous = 1,
                     autonomous_kind = ?,
                     autonomous_category = 'dispatched',
                     autonomous_promoted = 0
                 WHERE id = ?",
            )
            .bind(crate::autonomous::AUTONOMOUS_KIND_CYCLE)
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("INSERT INTO task_submissions(request_id,signature,task_id) VALUES(?,?,?)")
            .bind(request.to_string()).bind(digest).bind(id.to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn task_owner(&self, task: TaskId) -> Result<Option<TaskOwner>> {
        let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT owner_task_id, owner_agent_id FROM tasks WHERE id=?",
        )
        .bind(task.to_string())
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some((Some(task), Some(agent))) => Ok(Some(TaskOwner {
                task_id: TaskId(parse_uuid(&task)?),
                agent_id: AgentId(parse_uuid(&agent)?),
            })),
            _ => Ok(None),
        }
    }

    /// Includes the requested node. Ownership edges are created with the new
    /// task, so neither cycles nor a second parent can enter this projection.
    pub async fn task_subtree(&self, task: TaskId) -> Result<Vec<TaskId>> {
        let ids: Vec<String> = sqlx::query_scalar(
            "WITH RECURSIVE tree(id) AS (SELECT id FROM tasks WHERE id=? UNION ALL
             SELECT t.id FROM tasks t JOIN tree ON t.owner_task_id=tree.id) SELECT id FROM tree",
        ).bind(task.to_string()).fetch_all(&self.pool).await?;
        ids.into_iter().map(|id| parse_uuid(&id).map(TaskId)).collect()
    }

    pub async fn task_root(&self, task: TaskId) -> Result<TaskId> {
        let id: String = sqlx::query_scalar(
            "WITH RECURSIVE ancestors(id, owner) AS (
                 SELECT id, owner_task_id FROM tasks WHERE id=?
                 UNION ALL
                 SELECT p.id, p.owner_task_id FROM tasks p JOIN ancestors a ON p.id=a.owner
             )
             SELECT id FROM ancestors WHERE owner IS NULL",
        ).bind(task.to_string()).fetch_one(&self.pool).await?;
        Ok(TaskId(parse_uuid(&id)?))
    }

    /// Resolve the root's active grant once when an execution is admitted.
    /// Descendants do not receive a fresh allowance merely by opening a task.
    pub async fn active_tree_round(&self, task: TaskId) -> Result<Option<TaskRoundState>> {
        self.task_round(self.task_root(task).await?).await
    }

    pub async fn save_round_budget(&self, task: TaskId, round: &TaskRoundState) -> Result<()> {
        sqlx::query("UPDATE tasks SET round_json=? WHERE id=? AND json_extract(round_json,'$.id')=?")
            .bind(serde_json::to_string(round)?).bind(task.to_string()).bind(round.id.to_string())
            .execute(&self.pool).await?;
        Ok(())
    }

    /// Cooperative non-token limits apply to the tree's active round, not
    /// to each independent task as a new grant.
    pub async fn tree_round_steps(&self, task: TaskId, started: DateTime<Utc>) -> Result<u64> {
        let root = self.task_root(task).await?;
        let steps: i64 = sqlx::query_scalar(
            "WITH RECURSIVE tree(id) AS (SELECT id FROM tasks WHERE id=? UNION ALL
             SELECT t.id FROM tasks t JOIN tree ON t.owner_task_id=tree.id)
             SELECT COALESCE(SUM(p.steps),0) FROM tree JOIN task_progress p ON p.task_id=tree.id
             WHERE p.updated_at>=?",
        ).bind(root.to_string()).bind(started.to_rfc3339()).fetch_one(&self.pool).await?;
        Ok(steps.max(0) as u64)
    }

    pub async fn owned_tasks(&self, owner: TaskOwner) -> Result<Vec<TaskState>> {
        let rows = sqlx::query("SELECT id, goal_id, status FROM tasks WHERE owner_task_id=? AND owner_agent_id=? ORDER BY created_at, id")
            .bind(owner.task_id.to_string()).bind(owner.agent_id.to_string()).fetch_all(&self.pool).await?;
        rows.into_iter().map(|r| Ok(TaskState { id:TaskId(parse_uuid(r.get("id"))?),goal_id:GoalId(parse_uuid(r.get("goal_id"))?),status:parse_task_status(r.get("status"))? })).collect()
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

    pub async fn submitted_task_digest(&self, id: TaskId, digest: &str) -> Result<Option<TaskId>> {
        Self::lookup_submission(&self.pool, id, digest).await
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
        workspace: &str,
        use_memory: bool,
        status: TaskStatus,
        images: InitialImages<'_>,
        model_plan: Option<&crate::llm::models::ModelPlan>,
    ) -> Result<TaskId> {
        let digest = images.digest(signature);
        self.create_submitted_task_with_digest(
            id,
            &digest,
            text,
            workspace,
            use_memory,
            false,
            status,
            images,
            model_plan,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_submitted_task_with_digest(
        &self,
        id: TaskId,
        digest: &str,
        text: String,
        workspace: &str,
        use_memory: bool,
        temporary: bool,
        status: TaskStatus,
        images: InitialImages<'_>,
        model_plan: Option<&crate::llm::models::ModelPlan>,
    ) -> Result<TaskId> {
        self.create_submitted_task_inner(
            id, digest, text, workspace, use_memory, temporary, status, images, &[], model_plan, None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_submitted_task_with_attachments(
        &self,
        id: TaskId,
        digest: &str,
        text: String,
        workspace: &str,
        use_memory: bool,
        temporary: bool,
        status: TaskStatus,
        images: InitialImages<'_>,
        files: &[UserFileAttachment],
        model_plan: Option<&crate::llm::models::ModelPlan>,
    ) -> Result<TaskId> {
        self.create_submitted_task_inner(
            id, digest, text, workspace, use_memory, temporary, status, images, files, model_plan, None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_submitted_autonomous_task_with_digest(
        &self,
        id: TaskId,
        digest: &str,
        text: String,
        workspace: &str,
        use_memory: bool,
        temporary: bool,
        status: TaskStatus,
        images: InitialImages<'_>,
        model_plan: Option<&crate::llm::models::ModelPlan>,
    ) -> Result<TaskId> {
        self.create_submitted_autonomous_task_with_options(
            id,
            digest,
            text,
            workspace,
            use_memory,
            temporary,
            status,
            images,
            model_plan,
            crate::autonomous::AutonomousTaskOptions::default(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_submitted_autonomous_task_with_options(
        &self,
        id: TaskId,
        digest: &str,
        text: String,
        workspace: &str,
        use_memory: bool,
        temporary: bool,
        status: TaskStatus,
        images: InitialImages<'_>,
        model_plan: Option<&crate::llm::models::ModelPlan>,
        options: crate::autonomous::AutonomousTaskOptions<'_>,
    ) -> Result<TaskId> {
        self.create_submitted_task_inner(
            id,
            digest,
            text,
            workspace,
            use_memory,
            temporary,
            status,
            images,
            &[],
            model_plan,
            Some(options),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_submitted_task_inner(
        &self,
        id: TaskId,
        digest: &str,
        text: String,
        workspace: &str,
        use_memory: bool,
        temporary: bool,
        status: TaskStatus,
        images: InitialImages<'_>,
        files: &[UserFileAttachment],
        model_plan: Option<&crate::llm::models::ModelPlan>,
        autonomous: Option<crate::autonomous::AutonomousTaskOptions<'_>>,
    ) -> Result<TaskId> {
        let images = images.attachments();
        let prepared_files = crate::artifacts::prepare_user_files(id.0, images, files)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(task_id) = Self::lookup_submission(&mut *tx, id, digest).await? {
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
        Self::insert_task(&mut tx, task_id, text, workspace, use_memory, status, None).await?;
        if temporary {
            sqlx::query("INSERT INTO task_archives(task_id,temporary) VALUES(?,1)")
                .bind(task_id.to_string())
                .execute(&mut *tx)
                .await?;
        }
        if !images.is_empty() || model_plan.is_some() {
            let images_json = (!images.is_empty())
                .then(|| serde_json::to_string(images))
                .transpose()?;
            let plan_json = model_plan.map(serde_json::to_string).transpose()?;
            sqlx::query("UPDATE tasks SET initial_images_json=?, model_plan_json=? WHERE id=?")
                .bind(images_json)
                .bind(plan_json)
                .bind(task_id.to_string())
                .execute(&mut *tx)
                .await?;
        }
        for (ord, artifact) in prepared_files.iter().enumerate() {
            sqlx::query("INSERT OR IGNORE INTO artifact_blobs(sha256,content) VALUES(?,?)")
                .bind(&artifact.reference.sha256)
                .bind(&artifact.bytes)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO task_initial_artifacts(id,task_id,sha256,metadata,ord) VALUES(?,?,?,?,?)",
            )
            .bind(artifact.reference.id.to_string())
            .bind(task_id.to_string())
            .bind(&artifact.reference.sha256)
            .bind(serde_json::to_string(&artifact.reference)?)
            .bind(ord as i64)
            .execute(&mut *tx)
            .await?;
        }
        let mut notify_autonomous = false;
        let mut notify_title = false;
        if let Some(opts) = autonomous {
            let initial_title = opts
                .initial_title
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let promoted = i32::from(opts.kind != Some(crate::autonomous::AUTONOMOUS_KIND_CYCLE));
            sqlx::query(
                "UPDATE tasks
                 SET autonomous = 1,
                     autonomous_kind = ?,
                     autonomous_promoted = ?,
                     autonomous_category = ?,
                     autonomous_opportunity_key = ?,
                     display_goal = ?,
                     title = COALESCE(?, title)
                 WHERE id = ?",
            )
            .bind(opts.kind)
            .bind(promoted)
            .bind(opts.category)
            .bind(opts.opportunity_key)
            .bind(opts.display_goal)
            .bind(initial_title)
            .bind(task_id.to_string())
            .execute(&mut *tx)
            .await?;
            if !opts.patrol_todos.is_empty() {
                sqlx::query(
                    "INSERT INTO autonomous_patrol_todos(task_id,todo_id)
                     SELECT ?,id FROM project_todos
                     WHERE id IN (SELECT value FROM json_each(?)) AND json_extract(body,'$.closed')=0",
                )
                .bind(task_id.to_string())
                .bind(serde_json::to_string(opts.patrol_todos)?)
                .execute(&mut *tx)
                .await?;
            }
            if let Some(response) = opts.response {
                response.record(&mut tx, None).await?;
            }
            notify_autonomous = true;
            notify_title = initial_title.is_some();
        }
        tx.commit().await?;
        if notify_autonomous {
            self.notify_autonomous_changed();
        }
        if notify_title {
            self.notify_task_metadata();
        }
        Ok(task_id)
    }

    pub async fn initial_images(&self, task: TaskId) -> Result<Vec<ImageAttachment>> {
        let body: Option<Option<String>> =
            sqlx::query_scalar("SELECT initial_images_json FROM tasks WHERE id=?")
                .bind(task.to_string())
                .fetch_optional(&self.pool)
                .await?;
        Ok(body
            .flatten()
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default())
    }

    pub async fn initial_artifacts(&self, task: TaskId) -> Result<Vec<ArtifactRef>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT metadata FROM task_initial_artifacts WHERE task_id=? ORDER BY ord, id",
        )
        .bind(task.to_string())
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
            .collect()
    }

    /// Record a resume request and reopen its existing task in one transaction.
    pub async fn resume_submitted_task(&self, request: TaskId, signature: &str, task: TaskId) -> Result<bool> {
        self.submit_recovery(request, signature, task, false).await
    }

    /// Retain the validated delivery. The coordinator owns the Git retry,
    /// so no model or provider credentials are needed to continue here.
    pub async fn retry_submitted_integration(&self, request: TaskId, signature: &str, task: TaskId) -> Result<bool> {
        self.submit_recovery(request, signature, task, true).await
    }

    async fn submit_recovery(&self, request: TaskId, signature: &str, task: TaskId, integration: bool) -> Result<bool> {
        let digest = format!("{:x}", Sha256::digest(signature.as_bytes()));
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if Self::lookup_submission(&mut *tx, request, &digest).await?.is_some() {
            tx.commit().await?;
            return Ok(false);
        }
        let now = Utc::now().to_rfc3339();
        let updated = if integration {
            // Never acknowledge a Git-only retry without a complete review
            // record. Re-deriving approval from today's files is unsafe.
            let raw: Option<String> = sqlx::query_scalar(
                "SELECT pending_integration_json FROM task_worktrees
                 WHERE task_id=? AND status='active' AND pending_integration_json IS NOT NULL
                   AND EXISTS(SELECT 1 FROM tasks WHERE id=task_worktrees.task_id AND status='halted')",
            ).bind(task.to_string()).fetch_optional(&mut *tx).await?;
            let mut pending: crate::worktree::PendingWorktreeIntegration = raw.as_deref()
                .and_then(|json| serde_json::from_str(json).ok())
                .ok_or_else(|| StoreError::Invalid(
                    "无法核对合入所需的验收记录。改动已保留，请发送消息要求重新验收。".into()
                ))?;
            pending.requires_user = false;
            pending.detail.clear();
            pending.files.clear();
            sqlx::query("UPDATE task_worktrees SET updated_at=?, pending_integration_json=? WHERE task_id=?")
                .bind(now)
                .bind(serde_json::to_string(&pending)?)
                .bind(task.to_string())
                .execute(&mut *tx)
                .await?
        } else {
            sqlx::query("UPDATE tasks SET status='running', updated_at=? WHERE id=? AND status IN ('failed','aborted','halted')")
                .bind(now)
                .bind(task.to_string())
                .execute(&mut *tx)
                .await?
        };
        if updated.rows_affected() != 1 {
            return Err(StoreError::Invalid("只能继续已暂停、停止或失败的任务".into()));
        }
        sqlx::query("INSERT INTO task_submissions(request_id,signature,task_id) VALUES (?,?,?)")
            .bind(request.to_string())
            .bind(digest)
            .bind(task.to_string())
            .execute(&mut *tx)
            .await?;
        let reopened = Self::reopen_archive(&mut tx, task).await?;
        let promoted = Self::promote_autonomous_task_tx(&mut tx, task).await?;
        tx.commit().await?;
        if reopened || promoted {
            self.notify_task_metadata();
        }
        if promoted {
            self.notify_autonomous_changed();
        }
        Ok(true)
    }

    /// Reopen a halted task exclusively for event-driven worktree conflict
    /// resolution without recording a user submission or promoting background
    /// autonomous state.
    pub async fn resume_halted_task_for_worktree(&self, task: TaskId) -> Result<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let updated = sqlx::query(
            "UPDATE tasks SET status = 'running', updated_at = ? WHERE id = ? AND status = 'halted'",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(task.to_string())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.commit().await?;
            return Ok(false);
        }
        let reopened = Self::reopen_archive(&mut tx, task).await?;
        tx.commit().await?;
        if reopened {
            self.notify_task_metadata();
        }
        Ok(true)
    }

    async fn insert_task(
        conn: &mut SqliteConnection,
        id: TaskId,
        text: String,
        workspace: &str,
        use_memory: bool,
        status: TaskStatus,
        owner: Option<TaskOwner>,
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
            verification: None,
            status: AgentStatus::Pending,
            result: String::new(),
        };
        let now = Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO goals(id,text,created_at) VALUES (?,?,?)")
            .bind(goal.0.to_string())
            .bind(&root.instruction)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "INSERT INTO tasks(id,goal_id,status,workspace,owner_task_id,owner_agent_id,memory_enabled,created_at,updated_at)
             VALUES (?,?,?,?,?,?,?,?,?)",
        )
        .bind(id.to_string())
        .bind(goal.0.to_string())
        .bind(task_status_str(status))
        .bind(workspace)
        .bind(owner.map(|o| o.task_id.to_string()))
        .bind(owner.map(|o| o.agent_id.to_string()))
        .bind(use_memory)
        .bind(&now)
        .bind(&now)
        .execute(&mut *conn)
        .await?;
        sqlx::query("INSERT INTO agent_nodes(id,task_id,parent_id,role,status,body) VALUES (?,?,?,?,?,?)")
            .bind(root.id.to_string())
            .bind(id.to_string())
            .bind(Option::<String>::None)
            .bind(agent_role_str(root.role))
            .bind(agent_status_str(root.status))
            .bind(serde_json::to_string(&root)?)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// List queued task IDs in insertion order. This does not claim them.
    pub async fn queued_tasks(&self) -> Result<Vec<TaskId>> {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE status = 'pending' ORDER BY rowid",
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
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("UPDATE tasks SET status = ?, updated_at = ? WHERE id = ?")
            .bind(task_status_str(status))
            .bind(Utc::now().to_rfc3339())
            .bind(id.0.to_string())
            .execute(&mut *tx)
            .await?;
        let reopened = if matches!(status, TaskStatus::Running | TaskStatus::Pending) {
            Self::reopen_archive(&mut tx, id).await?
        } else {
            Self::record_outcome(&mut tx, id, None).await?;
            false
        };
        tx.commit().await?;
        if reopened {
            self.notify_task_metadata();
        }
        self.notify_archive_work();
        Ok(())
    }

    pub async fn task_round(&self, task: TaskId) -> Result<Option<TaskRoundState>> {
        let body: Option<Option<String>> =
            sqlx::query_scalar("SELECT round_json FROM tasks WHERE id=?")
                .bind(task.to_string())
                .fetch_optional(&self.pool)
                .await?;
        body.flatten()
            .map(|body| serde_json::from_str(&body).map_err(Into::into))
            .transpose()
    }

    /// Admit the next turn and its identity in the same transaction. In
    /// particular, never change a closed task to Running before storing its
    /// previous status and original assistant outcome.
    pub async fn begin_task_round(&self, task: TaskId, previous: Option<TaskStatus>) -> Result<TaskRoundState> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let prior_root = if previous.is_some() {
            let body: String = sqlx::query_scalar(
                "SELECT body FROM agent_nodes WHERE task_id=? AND parent_id IS NULL AND role='assistant'",
            ).bind(task.to_string()).fetch_one(&mut *tx).await?;
            Some(serde_json::from_str(&body)?)
        } else { None };
        let event: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM events WHERE task_id=?")
            .bind(task.to_string()).fetch_one(&mut *tx).await?;
        let chat: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM chat_messages WHERE task_id=?")
            .bind(task.to_string()).fetch_one(&mut *tx).await?;
        let round = TaskRoundState { id: Uuid::new_v4(), previous_status: previous,
            prior_root, event_start: EventSeq(event as u64), chat_start: chat as u64,
            budget: None, started_at: Some(Utc::now()) };
        sqlx::query("UPDATE tasks SET round_json=?, status='running', updated_at=? WHERE id=?")
            .bind(serde_json::to_string(&round)?)
            .bind(Utc::now().to_rfc3339())
            .bind(task.to_string())
            .execute(&mut *tx)
            .await?;
        let reopened = previous.is_some() && Self::reopen_archive(&mut tx, task).await?;
        tx.commit().await?;
        if reopened {
            self.notify_task_metadata();
        }
        Ok(round)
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
        let title: Option<Option<String>> =
            sqlx::query_scalar("SELECT title FROM tasks WHERE id = ?")
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
        Ok(title.flatten())
    }

    pub async fn task_notification_meta(&self, id: TaskId) -> Result<Option<TaskNotificationMeta>> {
        let row = sqlx::query(
            "SELECT t.title, g.text AS goal_text, t.workspace, COALESCE(t.autonomous, 0) AS autonomous
             FROM tasks t
             JOIN goals g ON g.id = t.goal_id
             WHERE t.id = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| TaskNotificationMeta {
            title: row.get("title"),
            goal_text: row.get("goal_text"),
            workspace: row.get("workspace"),
            autonomous: row.get::<i64, _>("autonomous") != 0,
        }))
    }

    pub async fn task_long_term(&self, id: TaskId) -> Result<Option<polaris_core::LongTermTaskMeta>> {
        let row = sqlx::query(
            "SELECT COALESCE(long_term, 0) AS long_term, long_term_focus, long_term_updated_at, updated_at
             FROM tasks
             WHERE id = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        if row.try_get::<i64, _>("long_term")? == 0 {
            return Ok(None);
        }
        let focus = row
            .try_get::<Option<String>, _>("long_term_focus")?
            .unwrap_or_default();
        let ts_raw = row
            .try_get::<Option<String>, _>("long_term_updated_at")?
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| row.get::<String, _>("updated_at"));
        let updated_at = DateTime::parse_from_rfc3339(&ts_raw)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        Ok(Some(polaris_core::LongTermTaskMeta { focus, updated_at }))
    }

    /// Enable, update, or clear long-term patrol tracking on a task.
    pub async fn set_task_long_term(
        &self,
        id: TaskId,
        enabled: bool,
        focus: Option<&str>,
    ) -> Result<Option<polaris_core::LongTermTaskMeta>> {
        let normalized_focus = focus
            .map(|raw| raw.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty());
        if let Some(ref f) = normalized_focus {
            if f.len() > 2048 {
                return Err(StoreError::Invalid(
                    "长期任务关注说明不能超过 2048 字节".into(),
                ));
            }
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query(
            "SELECT t.workspace, t.title, g.text AS goal_text,
                    COALESCE(t.long_term, 0) AS long_term,
                    t.long_term_focus,
                    a.archived_at
             FROM tasks t
             LEFT JOIN goals g ON g.id = t.goal_id
             LEFT JOIN task_archives a ON a.task_id = t.id
             WHERE t.id = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!("task {id}")));
        };
        let workspace: String = row.try_get("workspace")?;
        let existing_long_term = row.try_get::<i64, _>("long_term")? != 0;
        let existing_focus: Option<String> = row.try_get("long_term_focus")?;
        let archived_at: Option<String> = row.try_get("archived_at")?;

        let result = if enabled {
            if self.is_autonomous_hub_workspace(&workspace) {
                return Err(StoreError::Invalid(
                    "中立巡查任务本身不能设为长期任务，请指定具体项目任务的 task_id".into(),
                ));
            }
            if archived_at.is_some() {
                return Err(StoreError::Invalid(
                    "已归档任务无法设为长期任务，请先恢复对话".into(),
                ));
            }
            let title: Option<String> = row.try_get("title")?;
            let goal_text: Option<String> = row.try_get("goal_text")?;
            let final_focus = normalized_focus
                .or_else(|| {
                    existing_focus
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| {
                    title
                        .filter(|s| !s.trim().is_empty())
                        .or(goal_text)
                        .map(|s| {
                            let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
                            one_line.chars().take(160).collect::<String>()
                        })
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| "需要后续巡查持续关注进展与滞后效果".into());
            let now = Utc::now();
            sqlx::query(
                "UPDATE tasks
                 SET long_term = 1, long_term_focus = ?, long_term_updated_at = ?
                 WHERE id = ?",
            )
            .bind(&final_focus)
            .bind(now.to_rfc3339())
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
            Some(polaris_core::LongTermTaskMeta {
                focus: final_focus,
                updated_at: now,
            })
        } else {
            if existing_long_term {
                sqlx::query(
                    "UPDATE tasks
                     SET long_term = 0, long_term_focus = NULL, long_term_updated_at = NULL
                     WHERE id = ?",
                )
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            }
            None
        };
        tx.commit().await?;
        self.notify_task_metadata();
        self.notify_autonomous_changed();
        if !enabled && existing_long_term {
            self.notify_archive_work();
        }
        Ok(result)
    }

    pub async fn list_task_summaries(&self) -> Result<Vec<TaskSummary>> {
        let rows = sqlx::query(
            "SELECT t.id, t.status, t.workspace, g.text AS goal_text,
                    t.owner_task_id, t.owner_agent_id, t.title, t.updated_at,
                    COALESCE(t.autonomous, 0) AS autonomous,
                    COALESCE(t.autonomous_promoted, 0) AS autonomous_promoted,
                    t.autonomous_kind, t.display_goal,
                    COALESCE(t.long_term, 0) AS long_term,
                    t.long_term_focus, t.long_term_updated_at,
                    COALESCE(a.temporary,0) AS temporary, a.archived_at, t.pinned_at,
                    o.revision AS unread_revision, o.message_id AS unread_message_id
             FROM tasks t
             LEFT JOIN task_archives a ON a.task_id = t.id
             LEFT JOIN task_outcomes o ON o.task_id = t.id AND o.read_at IS NULL
             LEFT JOIN goals g ON g.id = t.goal_id
             ORDER BY t.updated_at DESC, t.created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let owner = match (
                r.try_get::<Option<String>, _>("owner_task_id")?,
                r.try_get::<Option<String>, _>("owner_agent_id")?,
            ) {
                (Some(task_id), Some(agent_id)) => Some(TaskOwner {
                    task_id: TaskId(parse_uuid(&task_id)?),
                    agent_id: AgentId(parse_uuid(&agent_id)?),
                }),
                _ => None,
            };
            let autonomous = r.try_get::<i64, _>("autonomous")? != 0;
            let autonomous_promoted = r.try_get::<i64, _>("autonomous_promoted")? != 0;
            let autonomous_kind: Option<String> = r.try_get("autonomous_kind")?;
            let display_goal: Option<String> = r.try_get("display_goal")?;
            let raw_goal = r
                .try_get::<Option<String>, _>("goal_text")?
                .unwrap_or_else(|| "(unknown goal)".to_string());
            let autonomous_background = crate::autonomous::is_background_autonomous(
                autonomous,
                autonomous_promoted,
                autonomous_kind.as_deref(),
                &raw_goal,
            );
            let visible_goal = crate::autonomous::user_visible_goal_text(
                autonomous,
                autonomous_kind.as_deref(),
                display_goal.as_deref(),
                &raw_goal,
            );
            let title = r
                .try_get::<Option<String>, _>("title")?
                .filter(|t| !t.trim().is_empty())
                .or_else(|| {
                    crate::autonomous::fallback_autonomous_title(
                        autonomous,
                        autonomous_kind.as_deref(),
                        &raw_goal,
                    )
                });
            let updated_at_raw: String = r.try_get("updated_at")?;
            let updated_at = DateTime::parse_from_rfc3339(&updated_at_raw)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(|e| StoreError::Invalid(format!("invalid updated_at: {e}")))?;
            let long_term = if r.try_get::<i64, _>("long_term")? != 0 {
                let focus = r
                    .try_get::<Option<String>, _>("long_term_focus")?
                    .unwrap_or_default();
                let lt_updated_at = r
                    .try_get::<Option<String>, _>("long_term_updated_at")?
                    .and_then(|raw| DateTime::parse_from_rfc3339(&raw).ok())
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or(updated_at);
                Some(polaris_core::LongTermTaskMeta {
                    focus,
                    updated_at: lt_updated_at,
                })
            } else {
                None
            };
            out.push(TaskSummary {
                id: TaskId(parse_uuid(r.get("id"))?),
                temporary: r.try_get("temporary")?,
                autonomous,
                autonomous_background,
                archived_at: r.try_get("archived_at")?,
                pinned_at: r.try_get("pinned_at")?,
                long_term,
                unread: if autonomous_background {
                    None
                } else {
                    match r.try_get::<Option<&str>, _>("unread_revision")? {
                        Some(revision) => Some(polaris_core::UnreadOutcome {
                            revision: parse_uuid(revision)?,
                            message_id: r
                                .try_get::<Option<&str>, _>("unread_message_id")?
                                .map(parse_uuid)
                                .transpose()?,
                        }),
                        None => None,
                    }
                },
                owner,
                title,
                goal_text: visible_goal,
                status: parse_task_status(r.get("status"))?,
                workspace: r.get("workspace"),
                updated_at,
            });
        }
        Ok(out)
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

    /// Return plugin-managed agent session keys persisted for any role in `id`.
    pub async fn task_agent_sessions(&self, id: TaskId) -> Result<Vec<String>> {
        let bodies: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM context_state WHERE task_id = ? AND stream = 'executor'",
        )
        .bind(id.to_string())
        .fetch_all(&self.pool)
        .await?;
        let mut keys = Vec::new();
        for body in bodies {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) {
                if let Some(key) = value.get("agent_session").and_then(|v| v.as_str()) {
                    if !key.is_empty() {
                        keys.push(key.to_owned());
                    }
                }
            }
        }
        Ok(keys)
    }

    /// Remove a closed conversation and its task-owned execution data.
    pub async fn delete_task(&self, id: TaskId) -> Result<()> {
        let active_worktree = self.active_task_worktree(id).await.ok().flatten();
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
        let has_children: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks WHERE owner_task_id=?)")
            .bind(&id).fetch_one(&mut *tx).await?;
        if has_children {
            return Err(StoreError::Invalid("请先处理所属子任务，再移除父对话".into()));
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
        for statement in [
            "DELETE FROM memory_reflection_requests WHERE job_id IN (SELECT id FROM memory_jobs WHERE task_id = ?)",
            "DELETE FROM memory_reflection_progress WHERE task_id = ?",
            "DELETE FROM memory_reflection_consumed WHERE task_id = ?",
            "DELETE FROM memory_jobs WHERE task_id = ?",
            "DELETE FROM memory_feedback WHERE usage_id IN (SELECT id FROM memory_usages WHERE json_extract(body,'$.task_id')=?)",
            "DELETE FROM memory_usages WHERE json_extract(body,'$.task_id')=?",
            "DELETE FROM tasks WHERE id = ?",
        ] {
            sqlx::query(statement).bind(&id).execute(&mut *tx).await?;
        }
        sqlx::query(
            "DELETE FROM artifact_blobs
             WHERE NOT EXISTS(SELECT 1 FROM chat_artifacts WHERE chat_artifacts.sha256 = artifact_blobs.sha256)
               AND NOT EXISTS(SELECT 1 FROM task_initial_artifacts WHERE task_initial_artifacts.sha256 = artifact_blobs.sha256)",
        )
        .execute(&mut *tx)
        .await?;
        let dismissed_autonomous = Self::dismiss_task_cards(&mut tx, &id).await?;
        sqlx::query(
            "DELETE FROM goals WHERE id = ? AND NOT EXISTS(SELECT 1 FROM tasks WHERE goal_id = ?)",
        )
        .bind(&goal)
        .bind(&goal)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.notify_memory_changed();
        if dismissed_autonomous {
            self.notify_autonomous_changed();
        }
        let base_dir = self.credentials_dir.parent().unwrap_or_else(|| Path::new("."));
        let staging = base_dir.join("artifact-staging").join(&id);
        if let Err(error) = tokio::fs::remove_dir_all(staging).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error, task_id=%id, "could not remove artifact staging");
            }
        }
        let user_attachments = base_dir.join("user-attachments").join(&id);
        if let Err(error) = tokio::fs::remove_dir_all(user_attachments).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error, task_id=%id, "could not remove user attachments");
            }
        }
        if let Some(wt) = active_worktree {
            crate::worktree::remove_worktree_best_effort(&wt).await;
        }
        Ok(())
    }

    /// Durable role-local context projections. All consumers reopen the same
    /// stream rather than reconstructing it from a process-local cache.
    pub(crate) async fn has_context_state(&self, task: TaskId, agent: AgentId, stream: &str) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM context_state WHERE task_id=? AND agent_id=? AND stream=?)")
            .bind(task.to_string()).bind(agent.to_string()).bind(stream).fetch_one(&self.pool).await?)
    }

    pub(crate) async fn context_state<T: serde::de::DeserializeOwned>(
        &self, task: TaskId, agent: AgentId, stream: &str,
    ) -> Result<Option<T>> {
        let body: Option<String> = sqlx::query_scalar(
            "SELECT body FROM context_state WHERE task_id=? AND agent_id=? AND stream=?",
        ).bind(task.to_string()).bind(agent.to_string()).bind(stream)
            .fetch_optional(&self.pool).await?;
        body.map(|body| serde_json::from_str(&body).map_err(Into::into)).transpose()
    }

    pub(crate) async fn context_state_json_path<T: serde::de::DeserializeOwned>(
        &self, task: TaskId, agent: AgentId, stream: &str, json_path: &str,
    ) -> Result<Option<T>> {
        let body: Option<Option<String>> = sqlx::query_scalar(
            "SELECT json_extract(body, ?) FROM context_state WHERE task_id=? AND agent_id=? AND stream=?",
        )
        .bind(json_path)
        .bind(task.to_string())
        .bind(agent.to_string())
        .bind(stream)
        .fetch_optional(&self.pool)
        .await?;
        body.flatten()
            .map(|body| serde_json::from_str(&body).map_err(Into::into))
            .transpose()
    }

    pub(crate) async fn context_state_text_field(
        &self, task: TaskId, agent: AgentId, stream: &str, json_path: &str,
    ) -> Result<Option<String>> {
        let value: Option<Option<String>> = sqlx::query_scalar(
            "SELECT json_extract(body, ?) FROM context_state WHERE task_id=? AND agent_id=? AND stream=?",
        )
        .bind(json_path)
        .bind(task.to_string())
        .bind(agent.to_string())
        .bind(stream)
        .fetch_optional(&self.pool)
        .await?;
        Ok(value.flatten())
    }

    pub(crate) async fn delete_context_state(
        &self, task: TaskId, agent: AgentId, stream: &str,
    ) -> Result<()> {
        sqlx::query("DELETE FROM context_state WHERE task_id=? AND agent_id=? AND stream=?")
            .bind(task.to_string())
            .bind(agent.to_string())
            .bind(stream)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub(crate) async fn put_context_state<T: serde::Serialize>(
        &self, task: TaskId, agent: AgentId, stream: &str, state: &T,
    ) -> Result<()> {
        sqlx::query(UPSERT_CONTEXT).bind(task.to_string()).bind(agent.to_string()).bind(stream)
            .bind(serde_json::to_string(state)?).execute(&self.pool).await?;
        Ok(())
    }

    pub(crate) async fn context_event<E: serde::Serialize>(&self,task:TaskId,agent:AgentId,
        stream:&str,kind:&str,event:&E)->Result<()> {
        sqlx::query(INSERT_CONTEXT_EVENT)
            .bind(task.to_string()).bind(agent.to_string()).bind(stream).bind(kind)
            .bind(serde_json::to_string(event)?).execute(&self.pool).await?;
        Ok(())
    }

    pub(crate) async fn context_batches<T: serde::de::DeserializeOwned>(
        &self, task: TaskId, agent: AgentId, stream: &str,
    ) -> Result<Vec<T>> {
        use futures_util::TryStreamExt;
        let mut rows = sqlx::query_scalar::<_, String>(
            "SELECT body FROM context_batches WHERE task_id=? AND agent_id=? AND stream=? ORDER BY seq",
        ).bind(task.to_string()).bind(agent.to_string()).bind(stream).fetch(&self.pool);
        let mut batches = Vec::new();
        while let Some(body) = rows.try_next().await? {
            batches.push(serde_json::from_str(&body)?);
        }
        Ok(batches)
    }

    /// A compaction replaces only the active window. Journal entries remain immutable.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn commit_model_turn(
        &self, task: TaskId, agent: AgentId, stream: &str,
        (kind, event): (&str, &impl serde::Serialize), state: &impl serde::Serialize,
        updates: &std::collections::BTreeMap<String, serde_json::Value>,
        (reset, previous, batch): (bool, Option<Uuid>, &impl serde::Serialize),
    ) -> Result<()> {
        let (task, agent) = (task.to_string(), agent.to_string());
        let event = serde_json::to_string(event)?;
        let batch = serde_json::to_string(batch)?;
        let states: Vec<_> = std::iter::once((stream, serde_json::to_string(state)?))
            .chain(updates.iter().map(|(name, value)| (name.as_str(), value.to_string()))).collect();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let version: Option<String> = sqlx::query_scalar(
            "SELECT json_extract(body,'$.version') FROM context_state WHERE task_id=? AND agent_id=? AND stream=?",
        ).bind(&task).bind(&agent).bind(stream).fetch_optional(&mut *tx).await?;
        if version != previous.map(|id| id.to_string()) {
            return Err(StoreError::Invalid("model window changed during generation".into()));
        }
        sqlx::query(INSERT_CONTEXT_EVENT)
            .bind(&task).bind(&agent).bind(stream).bind(kind).bind(event).execute(&mut *tx).await?;
        for (name, body) in states {
            sqlx::query(UPSERT_CONTEXT)
                .bind(&task).bind(&agent).bind(name).bind(body).execute(&mut *tx).await?;
        }
        if reset {
            sqlx::query("DELETE FROM context_batches WHERE task_id=? AND agent_id=? AND stream=?")
                .bind(&task).bind(&agent).bind(stream).execute(&mut *tx).await?;
        }
        sqlx::query(
            "INSERT INTO context_batches(task_id,agent_id,stream,seq,body)
             SELECT ?1,?2,?3,COALESCE(MAX(seq)+1,0),?4 FROM context_batches
             WHERE task_id=?1 AND agent_id=?2 AND stream=?3",
        ).bind(&task).bind(&agent).bind(stream).bind(batch).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    // ----- Events -----------------------------------------------------------

    /// Commit the executor projection and control state atomically. A result
    /// must never clear the in-flight action marker without its observation.
    pub(crate) async fn commit_execution(
        &self, task: TaskId, agent: AgentId, executor: &impl serde::Serialize,
        control: Option<(&impl serde::Serialize, Option<&str>)>,
        batch: Option<(usize, String)>, activity: Option<crate::chat::ExecutionMessage>,
    ) -> Result<Option<(uuid::Uuid, u64)>> {
        let executor = serde_json::to_string(executor)?;
        let checks = control.and_then(|(_, checks)| checks);
        let control = control.map(|(body, _)| serde_json::to_string(body)).transpose()?;
        let (owner, role) = (task.to_string(), agent.to_string());
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for (stream, body) in std::iter::once(("executor", executor.as_str()))
            .chain(control.as_deref().map(|c| ("execution", c)))
            .chain(checks.map(|c| (CHECK_STREAM, c)))
        {
            sqlx::query(UPSERT_CONTEXT).bind(&owner).bind(&role).bind(stream).bind(body)
                .execute(&mut *tx).await?;
        }
        if let Some((seq, body)) = batch {
            sqlx::query("INSERT INTO context_batches(task_id,agent_id,stream,seq,body) VALUES(?,?,'executor',?,?)")
                .bind(&owner).bind(&role).bind(seq as i64).bind(body).execute(&mut *tx).await?;
        }
        let receipt = match activity {
            Some(activity) => Some(activity.insert(&mut tx).await?),
            None => None,
        };
        tx.commit().await?;
        if let Some((id, _)) = receipt {
            self.publish_chat(task, vec![id]);
        }
        Ok(receipt)
    }

    pub async fn append_event(&self, event: &Event) -> Result<()> {
        let (kind_type, input_tokens, output_tokens, cached_tokens) = event_kind_columns(&event.kind);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT INTO events(task_id,seq,timestamp,agent_id,kind_type,input_tokens,output_tokens,cached_tokens,kind_json,executor_intent)
             VALUES(?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(event.task_id.to_string())
        .bind(event.seq.0 as i64)
        .bind(event.timestamp.to_rfc3339())
        .bind(event.agent_id.map(|id| id.to_string()))
        .bind(kind_type)
        .bind(input_tokens)
        .bind(output_tokens)
        .bind(cached_tokens)
        .bind(serde_json::to_string(&event.kind)?)
        .bind(event.executor_intent.as_deref())
        .execute(&mut *tx)
        .await?;
        let title_updated = matches!(&event.kind, EventKind::TaskTitleChanged { .. });
        if let EventKind::TaskTitleChanged { title } = &event.kind {
            sqlx::query("UPDATE tasks SET title=? WHERE id=?")
                .bind(title)
                .bind(event.task_id.to_string())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        let _ = self.updates.send(TaskUpdate::Event(Box::new(event.clone())));
        if title_updated {
            self.notify_task_metadata();
        }
        Ok(())
    }

    pub async fn put_agent(&self, node: &polaris_core::AgentNode) -> Result<()> {
        sqlx::query(
            "INSERT INTO agent_nodes(id,task_id,parent_id,role,status,body) VALUES(?,?,?,?,?,?)
             ON CONFLICT(id) DO UPDATE SET parent_id=excluded.parent_id, role=excluded.role, status=excluded.status, body=excluded.body",
        )
        .bind(node.id.to_string())
        .bind(node.task_id.to_string())
        .bind(node.parent_id.map(|id| id.to_string()))
        .bind(agent_role_str(node.role))
        .bind(agent_status_str(node.status))
        .bind(serde_json::to_string(node)?)
        .execute(&self.pool)
        .await?;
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
        let body: Option<String> =
            sqlx::query_scalar("SELECT body FROM agent_nodes WHERE task_id=? AND id=?")
                .bind(task.to_string())
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
        let body = body.ok_or_else(|| StoreError::NotFound(format!("agent {id}")))?;
        serde_json::from_str(&body).map_err(StoreError::from)
    }

    pub async fn last_event_seq(&self, task_id: TaskId) -> Result<EventSeq> {
        let row = sqlx::query("SELECT MAX(seq) AS s FROM events WHERE task_id = ?")
            .bind(task_id.0.to_string())
            .fetch_one(&self.pool)
            .await?;
        let s: Option<i64> = row.try_get("s").unwrap_or(None);
        Ok(EventSeq(s.unwrap_or(0) as u64))
    }

    /// Keep review rounds and their activity (including summary-only tasks)
    /// outside the rolling window, in the same snapshot as the live cursor.
    pub async fn recent_events(&self, task_id: TaskId, limit: u32) -> Result<Vec<Event>> {
        let rows = sqlx::query(
            "SELECT seq, timestamp, kind_json, executor_intent, agent_id
             FROM events WHERE task_id = ?1 AND (
                 seq IN (SELECT seq FROM events WHERE task_id = ?1 ORDER BY seq DESC LIMIT ?2)
                 OR kind_type = 'quality_review'
                 OR (kind_type = 'role_activity'
                     AND json_extract(kind_json, '$.role') = 'quality_gate')
             ) ORDER BY seq",
        )
        .bind(task_id.0.to_string())
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        Self::decode_events(task_id, rows)
    }

    /// All events with seq strictly greater than `after`. Used by the UI to
    /// poll for incremental updates without rescanning the whole stream.
    pub async fn events_after(&self, task_id: TaskId, after: EventSeq) -> Result<Vec<Event>> {
        let rows = sqlx::query(
            "SELECT seq, timestamp, kind_json, executor_intent, agent_id
             FROM events WHERE task_id = ? AND seq > ?
             ORDER BY seq ASC",
        )
        .bind(task_id.0.to_string())
        .bind(after.0 as i64)
        .fetch_all(&self.pool)
        .await?;
        Self::decode_events(task_id, rows)
    }

    /// Preserve original branch ordering and child status transitions, without
    /// loading other roles' activity or repeating their instructions and reports.
    #[cfg(test)]
    pub(crate) async fn review_events(
        &self, task_id: TaskId, after: EventSeq, subject: AgentId,
        branch: &std::collections::HashSet<AgentId>,
    ) -> Result<Vec<Event>> {
        let rows = sqlx::query(
            "SELECT seq, timestamp, executor_intent, agent_id,
                    CASE WHEN kind_type='agent_changed'
                         THEN json_set(kind_json,'$.node.instruction','','$.node.result','')
                         ELSE kind_json END AS kind_json
             FROM events WHERE task_id=? AND seq>?
               AND agent_id IN (SELECT value FROM json_each(?))
               AND kind_type NOT IN ('role_activity','quality_review','executor_exited')
               AND NOT (agent_id=? AND kind_type='agent_changed')
             ORDER BY seq",
        )
        .bind(task_id.to_string())
        .bind(after.0 as i64)
        .bind(serde_json::to_string(branch)?)
        .bind(subject.to_string())
        .fetch_all(&self.pool)
        .await?;
        Self::decode_events(task_id, rows)
    }

    fn decode_events(task_id: TaskId, rows: Vec<sqlx::sqlite::SqliteRow>) -> Result<Vec<Event>> {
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
        sqlx::query(
            "INSERT INTO decisions(id, task_id, agent_id, applies_at, deviation, level, rationale, instruction, confidence, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET agent_id = excluded.agent_id, instruction = excluded.instruction",
        )
        .bind(d.id.0.to_string())
        .bind(d.task_id.0.to_string())
        .bind(d.agent_id.to_string())
        .bind(d.applies_at.0 as i64)
        .bind(deviation_str(d.deviation))
        .bind(intervention_str(d.level))
        .bind(&d.rationale)
        .bind(d.instruction.as_deref())
        .bind(d.confidence)
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        let _ = self.updates.send(TaskUpdate::Decision(d.clone()));
        Ok(())
    }

    pub async fn list_decisions(&self, task_id: TaskId) -> Result<Vec<Decision>> {
        let rows = sqlx::query(
            "SELECT id, applies_at, deviation, level, rationale, instruction, confidence, agent_id
             FROM decisions WHERE task_id = ? ORDER BY applies_at ASC",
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

    /// Pull only metering fields on demand, newest first. New activity during
    /// pagination cannot shift the boundary or duplicate an older receipt.
    pub async fn model_usage_page(
        &self, task: TaskId, before: Option<EventSeq>,
    ) -> Result<(Vec<polaris_core::ModelUsageReceipt>, Option<EventSeq>)> {
        const LIMIT: usize = 128;
        let ceiling = before.map_or(i64::MAX, |seq| seq.0.min(i64::MAX as u64) as i64);
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT json_object(
                 'seq', seq, 'timestamp', timestamp,
                 'role', json_extract(kind_json, '$.role'),
                 'model', json_extract(kind_json, '$.model'),
                 'model_binding', json_extract(kind_json, '$.model_binding'),
                 'input_tokens', input_tokens, 'output_tokens', output_tokens,
                 'cached_input_tokens', cached_tokens
             ) FROM events
             WHERE task_id=? AND kind_type='role_activity' AND seq<?
               AND (input_tokens > 0 OR output_tokens > 0)
             ORDER BY seq DESC LIMIT ?",
        )
        .bind(task.to_string())
        .bind(ceiling)
        .bind((LIMIT + 1) as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut receipts = Vec::<polaris_core::ModelUsageReceipt>::with_capacity(rows.len().min(LIMIT));
        for row in rows.iter().take(LIMIT) {
            receipts.push(serde_json::from_str(row)?);
        }
        let next = (rows.len() > LIMIT).then(|| receipts[LIMIT - 1].seq);
        Ok((receipts, next))
    }

    /// Aggregate the recorded usage up to a sequence boundary (not the
    /// limited snapshot history or the current round's mutable budget).
    pub async fn recorded_usage(&self, task: TaskId, through: EventSeq) -> Result<polaris_core::RecordedUsage> {
        let row = sqlx::query(
            "SELECT
                 COUNT(*) AS metered_events,
                 COALESCE(SUM(input_tokens), 0) AS input_tokens,
                 COALESCE(SUM(output_tokens), 0) AS output_tokens,
                 COALESCE(SUM(CASE WHEN cached_tokens IS NOT NULL THEN MIN(cached_tokens, input_tokens) ELSE 0 END), 0) AS cached_input_tokens,
                 COALESCE(SUM(CASE WHEN cached_tokens IS NULL THEN input_tokens ELSE 0 END), 0) AS input_tokens_without_cache_breakdown
             FROM events
             WHERE task_id=? AND seq<=? AND kind_type='role_activity'
               AND (input_tokens > 0 OR output_tokens > 0)",
        )
        .bind(task.to_string())
        .bind(through.0.min(i64::MAX as u64) as i64)
        .fetch_one(&self.pool)
        .await?;
        Ok(polaris_core::RecordedUsage {
            metered_events: row.get::<i64, _>("metered_events").max(0) as u64,
            input_tokens: row.get::<i64, _>("input_tokens").max(0) as u64,
            output_tokens: row.get::<i64, _>("output_tokens").max(0) as u64,
            cached_input_tokens: row.get::<i64, _>("cached_input_tokens").max(0) as u64,
            input_tokens_without_cache_breakdown: row.get::<i64, _>("input_tokens_without_cache_breakdown").max(0) as u64,
        })
    }

    pub async fn subtree_recorded_usage(&self, task: TaskId, through: EventSeq) -> Result<polaris_core::RecordedUsage> {
        Ok(self.subtree_usage_and_seqs(task, through).await?.0)
    }

    pub async fn subtree_usage_and_seqs(
        &self,
        task: TaskId,
        through: EventSeq,
    ) -> Result<(polaris_core::RecordedUsage, std::collections::HashMap<TaskId, EventSeq>)> {
        let rows = sqlx::query(
            "WITH RECURSIVE tree(id) AS (SELECT id FROM tasks WHERE id=? UNION ALL
             SELECT t.id FROM tasks t JOIN tree ON t.owner_task_id=tree.id)
             SELECT
                 e.task_id,
                 MAX(e.seq) AS max_seq,
                 COUNT(*) AS metered_events,
                 COALESCE(SUM(e.input_tokens), 0) AS input_tokens,
                 COALESCE(SUM(e.output_tokens), 0) AS output_tokens,
                 COALESCE(SUM(CASE WHEN e.cached_tokens IS NOT NULL THEN MIN(e.cached_tokens, e.input_tokens) ELSE 0 END), 0) AS cached_input_tokens,
                 COALESCE(SUM(CASE WHEN e.cached_tokens IS NULL THEN e.input_tokens ELSE 0 END), 0) AS input_tokens_without_cache_breakdown
             FROM tree JOIN events e ON e.task_id=tree.id
             WHERE e.kind_type='role_activity'
               AND (e.input_tokens > 0 OR e.output_tokens > 0)
               AND (e.task_id!=? OR e.seq<=?)
             GROUP BY e.task_id",
        )
        .bind(task.to_string())
        .bind(task.to_string())
        .bind(through.0.min(i64::MAX as u64) as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut usage = polaris_core::RecordedUsage::default();
        let mut seqs = std::collections::HashMap::new();
        for row in rows {
            usage.metered_events += row.get::<i64, _>("metered_events").max(0) as u64;
            usage.input_tokens += row.get::<i64, _>("input_tokens").max(0) as u64;
            usage.output_tokens += row.get::<i64, _>("output_tokens").max(0) as u64;
            usage.cached_input_tokens += row.get::<i64, _>("cached_input_tokens").max(0) as u64;
            usage.input_tokens_without_cache_breakdown +=
                row.get::<i64, _>("input_tokens_without_cache_breakdown").max(0) as u64;
            let tid = TaskId(parse_uuid(row.get("task_id"))?);
            let seq = EventSeq(row.get::<i64, _>("max_seq").max(0) as u64);
            seqs.insert(tid, seq);
        }
        Ok((usage, seqs))
    }

    /// Used by the server for member chat after the execution round has
    /// closed. The caller owns the task's chat/round lock.
    pub async fn append_closed_chat_usage(
        &self, task: TaskId, role: &AgentNode, binding: polaris_core::RoleSettings, tokens: crate::llm::TokenUsage,
    ) -> Result<Event> {
        let event = Event {
            seq: self.last_event_seq(task).await?.next(),
            task_id: task, agent_id: Some(role.id), timestamp: Utc::now(),
            kind: EventKind::RoleActivity {
                role: role.role, status: polaris_core::RoleStatus::Completed,
                model: binding.model_override.clone(), model_binding: Some(binding), summary: "会话回复计量".into(),
                input_tokens: tokens.input_tokens, output_tokens: tokens.output_tokens,
                cached_input_tokens: tokens.cached_input_tokens,
            },
            executor_intent: None,
        };
        self.append_event(&event).await?;
        Ok(event)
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
        let _ = self.updates.send(TaskUpdate::Progress(task_id, (steps,tokens_used,wall_clock_secs,pct_used)));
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

pub(crate) fn agent_role_str(r: AgentRole) -> &'static str {
    match r {
        AgentRole::Executor => "executor",
        AgentRole::QualityGate => "quality_gate",
        AgentRole::Assistant => "assistant",
        AgentRole::TechDirector => "tech_director",
    }
}

pub(crate) fn agent_status_str(s: AgentStatus) -> &'static str {
    match s {
        AgentStatus::Pending => "pending",
        AgentStatus::Running => "running",
        AgentStatus::Idle => "idle",
        AgentStatus::Succeeded => "succeeded",
        AgentStatus::Failed => "failed",
        AgentStatus::Cancelled => "cancelled",
    }
}

fn event_kind_columns(kind: &EventKind) -> (&'static str, i64, i64, Option<i64>) {
    match kind {
        EventKind::TaskTitleChanged { .. } => ("task_title_changed", 0, 0, None),
        EventKind::AgentChanged { .. } => ("agent_changed", 0, 0, None),
        EventKind::RoleActivity {
            input_tokens,
            output_tokens,
            cached_input_tokens,
            ..
        } => (
            "role_activity",
            i64::from(*input_tokens),
            i64::from(*output_tokens),
            cached_input_tokens.map(i64::from),
        ),
        EventKind::QualityReview { .. } => ("quality_review", 0, 0, None),
        EventKind::ToolCall(_) => ("tool_call", 0, 0, None),
        EventKind::SelfReport { .. } => ("self_report", 0, 0, None),
        EventKind::ExecutorExited { .. } => ("executor_exited", 0, 0, None),
        EventKind::ChildMerged { .. } => ("child_merged", 0, 0, None),
    }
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

pub(crate) fn parse_task_status(s: &str) -> Result<TaskStatus> {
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
mod generation_tests {
    use super::*;

    #[tokio::test]
    async fn review_events_keep_only_ordered_branch_evidence_without_mutating_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("events.db")).await.unwrap();
        let task = store.queue_task("goal".into(), "/work", false).await.unwrap();
        let root = store.agents(task).await.unwrap().remove(0);
        let child = AgentNode {
            id: AgentId::new(), parent_id: Some(root.id), role: AgentRole::Executor,
            instruction: "full instruction".into(), result: "full report".into(), ..root.clone()
        };
        let report = EventKind::SelfReport {
            step: 1, current_action: "checked".into(), completed: vec![],
            blocked: None, self_assessment: None,
        };
        let start = store.last_event_seq(task).await.unwrap().0 + 1;
        for (i, (actor, kind)) in [
            (root.id, report.clone()),
            (root.id, EventKind::AgentChanged { node: root.clone() }),
            (child.id, EventKind::AgentChanged { node: child.clone() }),
            (AgentId::new(), report.clone()),
            (child.id, EventKind::ExecutorExited { exit_code: 0, reason: "done".into() }),
            (root.id, report),
        ].into_iter().enumerate() {
            store.append_event(&Event {
                task_id: task, agent_id: Some(actor), seq: EventSeq(start + i as u64),
                kind, timestamp: Utc::now(), executor_intent: None,
            }).await.unwrap();
        }
        let branch = [root.id, child.id].into_iter().collect();
        let events = store.review_events(task, EventSeq(start), root.id, &branch).await.unwrap();
        assert_eq!(events.iter().map(|e| e.seq.0).collect::<Vec<_>>(), [start + 2, start + 5]);
        assert!(matches!(&events[0].kind, EventKind::AgentChanged { node }
            if node.id == child.id && node.instruction.is_empty() && node.result.is_empty()));
        let original = store.events_after(task, EventSeq(start)).await.unwrap();
        assert!(matches!(&original[1].kind, EventKind::AgentChanged { node }
            if node.instruction == child.instruction && node.result == child.result));
        let recent = store.recent_events(task, 2).await.unwrap();
        assert_eq!(recent.iter().map(|e| e.seq.0).collect::<Vec<_>>(), [start + 4, start + 5]);
    }

    #[tokio::test]
    async fn generation_is_live_only_and_keeps_the_task_and_agent_identity() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("live.db")).await.unwrap();
        let task = store.queue_task("goal".into(), "/work", false).await.unwrap();
        let agent = store.agents(task).await.unwrap()[0].id;
        let events = store.events_after(task, EventSeq::ZERO).await.unwrap().len();
        let mut updates = store.subscribe_updates();

        for (status, text, detail) in [
            ("正在思考", "", None),
            ("正在生成回复", "草稿", Some("$ cargo test")),
            ("", "", None),
        ] {
            store.generation_progress(task, agent, status.into(), text.into(), detail.map(str::to_owned));
            let update = updates.try_recv().unwrap();
            assert_eq!(update.task_id(), task);
            assert!(matches!(update, TaskUpdate::Generation {
                agent_id, status: actual_status, text: actual_text, detail: actual_detail, ..
            } if agent_id == agent && actual_status == status && actual_text == text && actual_detail.as_deref() == detail));
        }
        assert!(store.chat_messages(task).await.unwrap().is_empty());
        assert_eq!(store.events_after(task, EventSeq::ZERO).await.unwrap().len(), events);
        assert!(matches!(
            store.subscribe_updates().try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }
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
        sqlx::query("CREATE TRIGGER reject_agent BEFORE INSERT ON agent_nodes BEGIN SELECT RAISE(ABORT, 'test failure'); END")
            .execute(&store.pool).await.unwrap();
        let request = TaskId::new();
        assert!(
            store
                .create_submitted_task(
                    request,
                    "signature",
                    "goal".into(),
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
        let first = store
            .queue_task("first".into(), "/work", false)
            .await
            .unwrap();
        let second = store
            .queue_task("second".into(), "/work", true)
            .await
            .unwrap();
        let running = store
            .queue_task("running".into(), "/work", true)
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
            TaskStatus::Aborted
        );
        assert_eq!(store.queued_tasks().await.unwrap(), vec![first, second]);
        let (task, workspace) = store.get_task(first).await.unwrap();
        assert_eq!(task.status, TaskStatus::Pending);
        assert_eq!(workspace, "/work");
        let goal = store.get_goal(task.goal_id).await.unwrap();
        assert_eq!(goal.text, "first");
        assert!(serde_json::to_value(&goal).unwrap().get("dod").is_none());
        let nodes = store.agents(first).await.unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].role, AgentRole::Assistant);
        assert_eq!(nodes[0].parent_id, None);
        assert_eq!(nodes[0].status, AgentStatus::Pending);
        assert_eq!(nodes[0].instruction, goal.text);
        assert!(nodes[0].verification.is_none());
        assert!(!store.memory_task_enabled(first).await.unwrap());
        assert!(store.memory_task_enabled(second).await.unwrap());
    }

    #[tokio::test]
    async fn maintenance_queue_task_creation_rolls_back_on_memory_write_failure() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite")).await.unwrap();
        sqlx::query("CREATE TRIGGER reject_agent BEFORE INSERT ON agent_nodes BEGIN SELECT RAISE(ABORT, 'test failure'); END")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(
            store
                .queue_task("goal".into(), "/work", false)
                .await
                .is_err()
        );
        for table in ["goals", "tasks", "agent_nodes"] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&store.pool)
                .await
                .unwrap();
            assert_eq!(count, 0, "unexpected row in {table}");
        }
    }
}

#[cfg(test)]
mod task_ownership_tests {
    use super::*;

    async fn running(store: &Store, task: TaskId) -> TaskOwner {
        store.set_task_status(task, TaskStatus::Running).await.unwrap();
        let mut root = store.agents(task).await.unwrap().remove(0);
        root.status = AgentStatus::Running;
        store.put_agent(&root).await.unwrap();
        TaskOwner { task_id: task, agent_id: root.id }
    }

    #[tokio::test]
    async fn owned_tasks_are_atomic_idempotent_and_form_a_durable_tree() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tree.db");
        let store = Store::open(&path).await.unwrap();
        let root = store.queue_task("user goal".into(), "/work", false).await.unwrap();
        let peer = store.queue_task("unrelated".into(), "/work", true).await.unwrap();
        let owner = running(&store, root).await;
        let peer_owner = running(&store, peer).await;
        let request = TaskId::new();
        let child = store.queue_owned_task(request, owner, "child goal".into(), "/isolated", true).await.unwrap();
        assert_eq!(store.queue_owned_task(request, owner, "child goal".into(), "/isolated", true).await.unwrap(), child);
        assert!(store.queue_owned_task(request, peer_owner, "child goal".into(), "/isolated", true).await.is_err());
        assert!(store.queue_owned_task(TaskId::new(), TaskOwner { task_id: root, agent_id: peer_owner.agent_id }, "invalid owner".into(), "/work", false).await.is_err());
        assert!(!store.memory_task_enabled(child).await.unwrap());
        let grand_owner = running(&store, child).await;
        let grandchild = store.queue_owned_task(TaskId::new(), grand_owner, "grandchild".into(), "/isolated", false).await.unwrap();
        let tree = store.task_subtree(root).await.unwrap();
        assert_eq!(tree.len(), 3);
        assert!(tree.contains(&root) && tree.contains(&child) && tree.contains(&grandchild));
        assert!(!tree.contains(&peer));
        assert_eq!(store.owned_tasks(owner).await.unwrap().iter().map(|t|t.id).collect::<Vec<_>>(), vec![child]);
        store.set_task_status(root, TaskStatus::Succeeded).await.unwrap();
        assert!(store.delete_task(root).await.is_err());
        assert!(store.queue_owned_task(TaskId::new(), owner, "closed owner".into(), "/work", false).await.is_err());
        drop(store);
        let reopened = Store::open(&path).await.unwrap();
        assert_eq!(reopened.task_owner(root).await.unwrap(), None);
        assert_eq!(reopened.task_owner(child).await.unwrap(), Some(owner));
        assert_eq!(reopened.task_owner(grandchild).await.unwrap(), Some(grand_owner));
        assert_eq!(reopened.list_tasks().await.unwrap().len(), 4);
        for t in [grandchild, child, root] {
            reopened.set_task_status(t, TaskStatus::Succeeded).await.unwrap();
            reopened.delete_task(t).await.unwrap();
        }
        assert_eq!(reopened.list_tasks().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn list_task_summaries_orders_by_updated_at_desc() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite")).await.unwrap();
        let older = store
            .create_submitted_task(
                TaskId::new(),
                "older",
                "older".into(),
                "/work/a",
                true,
                TaskStatus::Running,
                InitialImages::Pasted(&[]),
                None,
            )
            .await
            .unwrap();
        let newer = store
            .create_submitted_task(
                TaskId::new(),
                "newer",
                "newer".into(),
                "/work/b",
                true,
                TaskStatus::Running,
                InitialImages::Pasted(&[]),
                None,
            )
            .await
            .unwrap();
        store.set_task_status(older, TaskStatus::Succeeded).await.unwrap();
        store.set_task_status(newer, TaskStatus::Succeeded).await.unwrap();

        sqlx::query("UPDATE tasks SET created_at = '2026-12-10T00:00:00Z', updated_at = '2026-12-10T00:00:00Z' WHERE id = ?")
            .bind(older.to_string())
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE tasks SET created_at = '2026-12-11T00:00:00Z', updated_at = '2026-12-11T00:00:00Z' WHERE id = ?")
            .bind(newer.to_string())
            .execute(&store.pool)
            .await
            .unwrap();

        let initial = store.list_task_summaries().await.unwrap();
        assert_eq!(
            initial.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![newer, older]
        );

        store
            .set_task_status(older, TaskStatus::Running)
            .await
            .unwrap();
        let reordered = store.list_task_summaries().await.unwrap();
        assert_eq!(
            reordered.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![older, newer]
        );
        assert!(reordered[0].updated_at > reordered[1].updated_at);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn store_open_tightens_sqlite_and_wal_shm_permissions_to_0600() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("polaris.db");
        let store = Store::open(&db).await.unwrap();
        let mode = std::fs::metadata(&db).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        for suffix in ["-wal", "-shm"] {
            let sidecar = dir.path().join(format!("polaris.db{suffix}"));
            if sidecar.exists() {
                let side_mode = std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777;
                assert_eq!(side_mode, 0o600, "expected 0600 for {}", sidecar.display());
            }
        }
        drop(store);

        // Relax permissions externally and verify reopening tightens them back to 0600.
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _reopened = Store::open(&db).await.unwrap();
        let mode_after = std::fs::metadata(&db).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode_after, 0o600);
    }
}
