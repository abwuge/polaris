use polaris_core::{AgentId, TaskId, TaskOwner, TaskStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;

use crate::store::{Result, StoreError, PUBLIC_GOAL_SQL};
use crate::Store;

#[path = "activity.rs"]
mod activity;
#[path = "ancestor_sources.rs"]
mod ancestor_sources;
pub use ancestor_sources::BranchCursor;
#[path = "publications.rs"]
mod publications;

use futures_util::TryStreamExt;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ConversationCursor {
    pub(crate) seq: i64,
    pub(crate) offset: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) max_bytes: Option<usize>,
    /// End of the authorized requested range, inclusive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) through_seq: Option<i64>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationView {
    #[default]
    Transcript,
    Publications,
    Observation,
}

impl ConversationView {
    fn is_transcript(&self) -> bool { *self == Self::Transcript }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ConversationAction {
    Search {
        #[serde(default)]
        query: String,
        #[serde(default)]
        offset: u32,
    },
    Read {
        task_id: TaskId,
        #[serde(default)]
        cursor: ConversationCursor,
        #[serde(default)]
        include_activity: bool,
        #[serde(default, skip_serializing_if = "ConversationView::is_transcript")]
        view: ConversationView,
    },
    LocateMessages {
        task_id: TaskId,
        query: String,
        #[serde(default)]
        offset: u32,
    },
    AncestorSources { #[serde(default)] after: Option<BranchCursor> },
    TracePublication {
        task_id: TaskId,
        report_id: uuid::Uuid,
        #[serde(default)]
        cursor: ConversationCursor,
    },
    FindActivity {
        query: String,
        #[serde(default)]
        offset: u32,
    },
    RecordTodo {
        id: uuid::Uuid,
        title: String,
        description: String,
        #[serde(default)]
        message_id: Option<uuid::Uuid>,
    },
    GetTodo { id: uuid::Uuid },
    UpdateTodo { id: uuid::Uuid, title: String, description: String, closed: bool },
    AutonomousPublishItem {
        kind: polaris_core::AutonomousItemKind,
        title: String,
        summary: String,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        opportunity_key: Option<String>,
        #[serde(default)]
        cost_summary: Option<String>,
        #[serde(default)]
        preview_artifact_id: Option<uuid::Uuid>,
        #[serde(default)]
        preview_html: Option<String>,
        #[serde(default)]
        quick_replies: Vec<String>,
        #[serde(default)]
        commit_sha: Option<String>,
    },
    AutonomousUpdateSettings {
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        host_telemetry_enabled: Option<bool>,
        #[serde(default)]
        onboarding_dismissed: Option<bool>,
        #[serde(default)]
        collaboration_mode: Option<polaris_core::AutonomousCollaborationMode>,
        #[serde(default)]
        launchpad_style: Option<polaris_core::AutonomousLaunchpadStyle>,
        #[serde(default, deserialize_with = "deserialize_optional_nullable_u64")]
        daily_token_budget: Option<Option<u64>>,
    },
    AutonomousProbeWorkspace {
        workspace: String,
        #[serde(default)]
        mode: crate::autonomous::WorkspaceProbeMode,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        pattern: Option<String>,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    AutonomousSetWorkspacePolicy {
        workspace: String,
        status: crate::autonomous::AutonomousWorkspaceStatus,
        #[serde(default)]
        note: String,
    },
    AutonomousSetLongTermTask {
        enabled: bool,
        #[serde(default)]
        focus: Option<String>,
        #[serde(default)]
        task_id: Option<TaskId>,
    },
    AutonomousResolveItem {
        item_id: uuid::Uuid,
        reason: String,
        #[serde(default)]
        evidence: Option<String>,
        #[serde(default)]
        commit_sha: Option<String>,
        #[serde(default)]
        superseded_by_task_id: Option<TaskId>,
    },
    StartTask {
        request_id: TaskId,
        goal: String,
        workspace: String,
        #[serde(default = "use_memory_default")]
        use_memory: bool,
    },
    OwnedTasks,
    AwaitTask { task_id: TaskId },
    StopTask { task_id: TaskId },
    Send {
        task_id: TaskId,
        recipient: Option<AgentId>,
        content: String,
    },
}

fn use_memory_default() -> bool { true }

fn deserialize_optional_nullable_u64<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<u64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<u64>::deserialize(deserializer).map(Some)
}

/// Internal dispatcher, not the public user-submission endpoint.
#[derive(Clone, Copy, Debug)]
pub enum TaskDispatch { Wake, Stop }

pub(crate) type ChatDispatch = dyn Fn(TaskId, TaskDispatch) + Send + Sync;

pub(crate) struct ConversationAccess<'a> {
    pub store: &'a Store,
    pub current: TaskId,
    pub agent: AgentId,
    pub dispatch: Option<&'a ChatDispatch>,
}

const MAX_CONVERSATION_SEND_BYTES: usize = 64_000;

async fn same_project_workspace(left: &str, right: &str) -> bool {
    let left_trimmed = left.trim();
    let right_trimmed = right.trim();
    if left_trimmed.is_empty() || right_trimmed.is_empty() {
        return false;
    }
    if left_trimmed == right_trimmed {
        return true;
    }
    let left_canon = tokio::fs::canonicalize(left_trimmed)
        .await
        .unwrap_or_else(|_| std::path::PathBuf::from(left_trimmed));
    let right_canon = tokio::fs::canonicalize(right_trimmed)
        .await
        .unwrap_or_else(|_| std::path::PathBuf::from(right_trimmed));
    if left_canon == right_canon {
        return true;
    }
    if let Some(left_common) = crate::project_peers::git_common_dir(&left_canon).await {
        if crate::project_peers::git_common_dir(&right_canon).await.as_ref() == Some(&left_common) {
            return true;
        }
    }
    false
}

impl ConversationAccess<'_> {
    pub(crate) async fn require_owned(&self, task_id: TaskId) -> Result<()> {
        if self.store.task_owner(task_id).await? != Some(TaskOwner { task_id: self.current, agent_id: self.agent }) {
            return Err(StoreError::Invalid("只能控制自己创建的独立子任务".into()));
        }
        Ok(())
    }

    async fn require_root_assistant(&self, action_label: &str) -> Result<()> {
        let is_root: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM agent_nodes
             WHERE task_id = ?1 AND id = ?2 AND parent_id IS NULL AND role = 'assistant'
             LIMIT 1",
        )
        .bind(self.current.to_string())
        .bind(self.agent.to_string())
        .fetch_optional(&self.store.pool)
        .await?;
        if is_root.is_none() {
            return Err(StoreError::Invalid(format!(
                "{action_label}仅允许根助理执行"
            )));
        }
        Ok(())
    }

    async fn is_autonomous_patrol(&self) -> Result<bool> {
        let row = sqlx::query(
            "SELECT COALESCE(t.autonomous, 0) AS autonomous,
                    COALESCE(t.autonomous_promoted, 0) AS promoted,
                    t.autonomous_kind,
                    g.text AS raw_goal
             FROM tasks t
             JOIN goals g ON g.id = t.goal_id
             WHERE t.id = ?1",
        )
        .bind(self.current.to_string())
        .fetch_optional(&self.store.pool)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound("当前任务不存在".into()));
        };
        let autonomous = row.try_get::<i64, _>("autonomous")? != 0;
        let promoted = row.try_get::<i64, _>("promoted")? != 0;
        let kind: Option<String> = row.try_get("autonomous_kind")?;
        let raw_goal: String = row.try_get("raw_goal")?;
        Ok(crate::autonomous::is_background_autonomous(
            autonomous,
            promoted,
            kind.as_deref(),
            &raw_goal,
        ))
    }

    async fn require_autonomous_patrol(&self, action_label: &str) -> Result<()> {
        self.require_root_assistant(action_label).await?;
        if !self.is_autonomous_patrol().await? {
            return Err(StoreError::Invalid(format!(
                "{action_label}仅在自主巡检上下文中可用"
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    pub async fn execute(&self, action: &ConversationAction) -> Result<Value> {
        self.execute_with_room(action, usize::MAX).await
    }

    pub async fn execute_with_room(
        &self,
        action: &ConversationAction,
        room: usize,
    ) -> Result<Value> {
        match action {
            ConversationAction::Search { query, offset } => {
                self.store
                    .search_conversations(self.current, query, *offset, room)
                    .await
            }
            ConversationAction::LocateMessages { task_id, query, offset } =>
                self.store.locate_messages(*task_id, (*task_id == self.current).then_some(self.agent),
                    query, *offset, room).await,
            ConversationAction::AncestorSources { after } => self.store.ancestor_sources(self.current,self.agent,after.as_ref(),room).await,
            ConversationAction::TracePublication { task_id, report_id, cursor } => {
                self.store.read_project_history(self.current, *task_id, *cursor, room, publications::HistorySource::Investigation(*report_id)).await
            }
            ConversationAction::FindActivity { query, offset } => {
                self.store
                    .find_project_activity(self.current, query, *offset, room)
                    .await
            }
            ConversationAction::Read {
                task_id,
                cursor,
                include_activity,
                view,
            } => {
                if *view == ConversationView::Publications {
                    return self.store.read_project_history(self.current, *task_id, *cursor, room, publications::HistorySource::Publications).await;
                }
                if *view == ConversationView::Observation {
                    return self.store.read_project_history(self.current, *task_id, *cursor, room, publications::HistorySource::Observation(self.agent)).await;
                }
                let mut cursor = *cursor;
                // A historical first page is bounded independently of the
                // model's potentially enormous context. The caller can choose
                // a larger page explicitly or open only a located record.
                if *task_id != self.current && cursor.max_bytes.is_none() {
                    cursor.max_bytes = Some(self.store.tuning().conversation_page_kib as usize * 1024);
                }
                self.store
                    .read_conversation(
                        *task_id,
                        cursor,
                        *include_activity,
                        room,
                        (*task_id == self.current).then_some(self.agent),
                    )
                    .await
            }
            ConversationAction::RecordTodo {
                id,
                title,
                description,
                message_id,
            } => {
                let (_, workspace) = self.store.get_task(self.current).await?;
                let todo = self
                    .store
                    .create_project_todo(polaris_core::ProjectTodo {
                        id: *id,
                        workspace,
                        title: self.store.redact(title).await,
                        description: self.store.redact(description).await,
                        source: Some(polaris_core::TodoSource {
                            task_id: self.current,
                            message_id: *message_id,
                        }),
                        closed: false,
                    })
                    .await?;
                let readback = self.store.project_todo(todo.id).await?;
                if readback != todo { return Err(StoreError::Invalid("待办写入回读不一致".into())); }
                Ok(json!({"status": "recorded", "todo": readback, "verified":true}))
            }
            ConversationAction::GetTodo { id } => {
                let (_, workspace) = self.store.get_task(self.current).await?;
                if let Some(todo) = self.store.scoped_project_todo(&workspace, *id).await? {
                    return Ok(json!({"todo":todo}));
                }
                if let Some(todo) = self.store.patrol_todo(self.current, self.agent, *id).await? {
                    // This grant belongs to the calling role, not the public activity log.
                    return Ok(json!({"todo":todo,"patrol_read_only":true}));
                }
                Err(StoreError::Invalid("待办不属于当前项目或已不在本轮巡检范围".into()))
            }
            ConversationAction::UpdateTodo { id, title, description, closed } => {
                let (_, workspace) = self.store.get_task(self.current).await?;
                if self.store.scoped_project_todo(&workspace, *id).await?.is_none() {
                    return Err(StoreError::Invalid("待办不属于当前项目".into()));
                }
                let saved = self.store.update_project_todo(*id, self.store.redact(title).await,
                    self.store.redact(description).await, *closed).await?;
                let readback = self.store.project_todo(*id).await?;
                if readback != saved { return Err(StoreError::Invalid("待办更新回读不一致".into())); }
                Ok(json!({"status":"updated","todo":readback,"verified":true}))
            }
            ConversationAction::AutonomousPublishItem {
                kind,
                title,
                summary,
                workspace,
                opportunity_key: explicit_opportunity_key,
                cost_summary,
                preview_artifact_id,
                preview_html,
                quick_replies,
                commit_sha,
            } => {
                let title = self.store.redact(title).await.trim().to_owned();
                let summary = self.store.redact(summary).await.trim().to_owned();
                if title.is_empty() || title.chars().count() > 200 || title.chars().any(char::is_control) {
                    return Err(StoreError::Invalid("卡片标题须为 1–200 字的单行文字".into()));
                }
                if summary.is_empty() || summary.len() > 32 * 1024 {
                    return Err(StoreError::Invalid("卡片摘要不能为空且不超过 32 KB".into()));
                }
                let resolved_workspace = match workspace.as_deref().map(str::trim) {
                    Some(ws) if !ws.is_empty() => Some(ws.to_owned()),
                    _ => self
                        .store
                        .get_task(self.current)
                        .await
                        .ok()
                        .map(|(_, ws)| ws)
                        .filter(|ws| !self.store.is_autonomous_hub_workspace(ws)),
                };
                let cost_summary = match cost_summary {
                    Some(text) if !text.trim().is_empty() => {
                        Some(self.store.redact(text).await.trim().to_owned())
                    }
                    _ => None,
                };
                let preview_html = match preview_html {
                    Some(html) if !html.trim().is_empty() => {
                        if html.len() > 256 * 1024 {
                            return Err(StoreError::Invalid("预览 HTML 不能超过 256 KB".into()));
                        }
                        Some(self.store.redact(html).await)
                    }
                    _ => None,
                };
                let mut clean_replies = Vec::with_capacity(quick_replies.len().min(6));
                for reply in quick_replies.iter().take(6) {
                    let trimmed = self.store.redact(reply).await.trim().to_owned();
                    if !trimmed.is_empty() {
                        clean_replies.push(trimmed);
                    }
                }
                let commit_sha = commit_sha
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if *kind == polaris_core::AutonomousItemKind::Done
                    && !self.store.is_task_autonomous_background(self.current).await?
                {
                    return Ok(json!({
                        "status": "skipped_sidebar_task",
                        "message": "当前任务已在侧边栏常规对话中可见，完成后将通过常规未读结果通知用户，无需再发布 Launchpad done 卡片",
                        "verified": true
                    }));
                }

                if commit_sha.as_deref().is_some_and(|sha| !crate::worktree::is_commit_hash(sha)) {
                    return Err(StoreError::Invalid("卡片只能关联明确的提交哈希，请勿填写分支名或 HEAD".into()));
                }
                let now = chrono::Utc::now();
                let item = polaris_core::AutonomousItem {
                    id: uuid::Uuid::new_v4(),
                    kind: *kind,
                    status: polaris_core::AutonomousItemStatus::Active,
                    workspace: resolved_workspace,
                    task_id: Some(self.current),
                    title,
                    summary,
                    cost_summary,
                    preview_artifact_id: *preview_artifact_id,
                    preview_html,
                    quick_replies: clean_replies,
                    commit_sha,
                    resolution: None,
                    unread: true,
                    created_at: now,
                    updated_at: now,
                };
                if let Some(existing) = self.store
                    .publish_autonomous_item(&item, explicit_opportunity_key.as_deref())
                    .await?
                {
                    return Ok(json!({
                        "status": "duplicate_skipped",
                        "existing_item": existing.item,
                        "opportunity_key": existing.key,
                        "message": "已有针对同一工作项的活跃 Launchpad 卡片，已跳过重复发布",
                        "verified": true
                    }));
                }
                Ok(json!({"status": "published", "item": item, "verified": true}))
            }
            ConversationAction::AutonomousUpdateSettings {
                enabled,
                host_telemetry_enabled,
                onboarding_dismissed,
                collaboration_mode,
                launchpad_style,
                daily_token_budget,
            } => {
                let verified = self
                    .store
                    .update_autonomous_settings(crate::autonomous::AutonomousSettingsPatch {
                        enabled: *enabled,
                        host_telemetry_enabled: *host_telemetry_enabled,
                        onboarding_dismissed: *onboarding_dismissed,
                        collaboration_mode: *collaboration_mode,
                        launchpad_style: *launchpad_style,
                        daily_token_budget: *daily_token_budget,
                    })
                    .await?;
                Ok(json!({"status": "updated", "settings": verified, "verified": true}))
            }
            ConversationAction::AutonomousProbeWorkspace {
                workspace,
                mode,
                path,
                pattern,
                offset,
                max_bytes,
            } => {
                self.require_autonomous_patrol("工作区探测").await?;
                let cap = max_bytes.map(|m| m.min(room)).or_else(|| Some(room.min(8 * 1024)));
                let mut result = crate::autonomous::probe::probe_workspace_for_store(
                    self.store,
                    crate::autonomous::WorkspaceProbeRequest {
                        workspace: workspace.clone(),
                        mode: *mode,
                        path: path.clone(),
                        pattern: pattern.clone(),
                        offset: *offset,
                        max_bytes: cap,
                    },
                )
                .await
                .map_err(StoreError::Invalid)?;
                let probed_ws = result["workspace"]
                    .as_str()
                    .unwrap_or(workspace.as_str())
                    .to_owned();
                let policy = self
                    .store
                    .get_autonomous_workspace_policy(&probed_ws)
                    .await?;
                let active_ws = self.store.active_task_workspaces().await?;
                let has_active_foreground_task = active_ws.contains(&probed_ws)
                    || active_ws.contains(workspace.as_str());
                let long_term_tasks: Vec<Value> = self
                    .store
                    .list_active_long_term_tasks(Some(&probed_ws), 16)
                    .await?
                    .into_iter()
                    .map(|lt| {
                        json!({
                            "task_id": lt.task_id,
                            "title": lt.title,
                            "status": lt.status,
                            "focus": lt.focus,
                            "updated_at": lt.updated_at,
                        })
                    })
                    .collect();
                if let Some(obj) = result.as_object_mut() {
                    obj.insert("workspace_policy".into(), serde_json::to_value(policy)?);
                    obj.insert(
                        "has_active_foreground_task".into(),
                        json!(has_active_foreground_task),
                    );
                    obj.insert("long_term_tasks".into(), json!(long_term_tasks));
                }
                Ok(result)
            }
            ConversationAction::AutonomousSetWorkspacePolicy {
                workspace,
                status,
                note,
            } => {
                self.require_autonomous_patrol("更新工作区巡检策略").await?;
                let clean_note = self.store.redact(note).await;
                let saved = self
                    .store
                    .set_autonomous_workspace_policy(workspace, *status, &clean_note, "ai")
                    .await?;
                Ok(json!({"status": "updated", "policy": saved, "verified": true}))
            }
            ConversationAction::AutonomousSetLongTermTask {
                enabled,
                focus,
                task_id,
            } => {
                self.require_root_assistant("更新长期任务状态").await?;
                let target = task_id.unwrap_or(self.current);
                if target != self.current {
                    self.require_autonomous_patrol("跨任务更新长期任务状态").await?;
                }
                let clean_focus = match focus {
                    Some(raw) => Some(self.store.redact(raw).await),
                    None => None,
                };
                let saved = self
                    .store
                    .set_task_long_term(target, *enabled, clean_focus.as_deref())
                    .await?;
                let readback = self.store.task_long_term(target).await?;
                if readback != saved {
                    return Err(StoreError::Invalid("长期任务状态回读不一致".into()));
                }
                Ok(json!({
                    "status": "updated",
                    "task_id": target,
                    "enabled": *enabled,
                    "long_term": readback,
                    "verified": true,
                }))
            }
            ConversationAction::AutonomousResolveItem {
                item_id,
                reason,
                evidence,
                commit_sha,
                superseded_by_task_id,
            } => {
                self.require_root_assistant("收口过时自主协作卡片").await?;
                if !self.is_autonomous_patrol().await? {
                    let (_, current_ws) = self.store.get_task(self.current).await?;
                    let target_item = self
                        .store
                        .get_autonomous_item(*item_id)
                        .await?
                        .ok_or_else(|| StoreError::NotFound("找不到该自主协作卡片".into()))?;
                    let same_task = target_item.task_id == Some(self.current);
                    let same_workspace = match target_item
                        .workspace
                        .as_deref()
                        .map(str::trim)
                        .filter(|w| !w.is_empty())
                    {
                        Some(item_ws) => same_project_workspace(&current_ws, item_ws).await,
                        None => same_task || self.store.is_autonomous_hub_workspace(&current_ws),
                    };
                    if !same_task && !same_workspace {
                        return Err(StoreError::Invalid(
                            "非自主巡检的根助理只能收口当前项目或当前会话的 Launchpad 卡片"
                                .into(),
                        ));
                    }
                }
                let updated = self
                    .store
                    .resolve_autonomous_item(
                        *item_id,
                        crate::autonomous::ResolveAutonomousItemInput {
                            reason: reason.clone(),
                            evidence: evidence.clone(),
                            commit_sha: commit_sha.clone(),
                            superseded_by_task_id: *superseded_by_task_id,
                            resolved_by_task_id: Some(self.current),
                        },
                    )
                    .await?;
                Ok(json!({
                    "status": "superseded",
                    "item": updated,
                    "verified": true,
                }))
            }
            ConversationAction::StartTask { request_id, goal, workspace, use_memory } => {
                let dispatch = self.dispatch.ok_or_else(|| StoreError::Invalid("当前环境无法启动独立子任务".into()))?;
                if goal.trim().is_empty() {
                    return Err(StoreError::Invalid("子任务目标不能为空".into()));
                }
                // An explicit absolute directory avoids silently running in the
                // parent checkout instead of the role's isolated workspace.
                let path = std::path::Path::new(workspace);
                if !path.is_absolute() { return Err(StoreError::Invalid("子任务需要明确的绝对工作目录".into())); }
                let path = path.canonicalize().map_err(|e| StoreError::Invalid(e.to_string()))?;
                if !path.is_dir() { return Err(StoreError::Invalid("子任务工作目录不存在".into())); }
                let extra_blocked = [
                    self.store.credentials_dir.clone(),
                    self.store.autonomous_hub_dir(),
                ];
                if crate::autonomous::probe::is_inside_polaris_home(&path, &extra_blocked) {
                    return Err(StoreError::Invalid(
                        "不允许在 Polaris 数据或凭据目录内启动独立子任务".into(),
                    ));
                }
                for policy in self.store.list_autonomous_workspace_policies().await? {
                    if policy.status != crate::autonomous::AutonomousWorkspaceStatus::Ignored {
                        continue;
                    }
                    let raw = std::path::PathBuf::from(&policy.workspace);
                    let ignored_canon = std::fs::canonicalize(&raw).unwrap_or(raw);
                    if path == ignored_canon || path.starts_with(&ignored_canon) {
                        return Err(StoreError::Invalid(
                            "目标工作区已标记为 ignored，不允许启动独立子任务".into(),
                        ));
                    }
                }
                if self.is_autonomous_patrol().await? {
                    let (_, current_ws) = self.store.get_task(self.current).await?;
                    if !self.store.is_autonomous_hub_workspace(&current_ws) {
                        let current_canon = std::fs::canonicalize(&current_ws)
                            .unwrap_or_else(|_| std::path::PathBuf::from(&current_ws));
                        if path == current_canon {
                            return Err(StoreError::Invalid(
                                "当前后台巡查已直接运行在目标项目工作区（Git 仓库已自动隔离到独立 worktree），无需再对同一工作区调用 conversation_start_task；请直接在当前工作区读取、修改、验证并完成任务".into(),
                            ));
                        }
                    }
                }
                let owner = TaskOwner { task_id: self.current, agent_id: self.agent };
                let id = self.store.queue_owned_task(*request_id, owner, self.store.redact(goal).await,
                    &path.to_string_lossy(), *use_memory).await?;
                let (task, _) = self.store.get_task(id).await?;
                if task.status == TaskStatus::Pending { dispatch(id, TaskDispatch::Wake); }
                Ok(json!({"task_id":id,"owner":owner,"status":task.status}))
            }
            ConversationAction::OwnedTasks => {
                let owner = TaskOwner { task_id: self.current, agent_id: self.agent };
                let rows = sqlx::query(
                    "SELECT id, status
                     FROM tasks
                     WHERE owner_task_id = ?1 AND owner_agent_id = ?2
                     ORDER BY
                       CASE WHEN status IN ('running', 'pending', 'halted') THEN 0 ELSE 1 END ASC,
                       updated_at DESC,
                       created_at DESC,
                       id DESC",
                )
                .bind(owner.task_id.to_string())
                .bind(owner.agent_id.to_string())
                .fetch_all(&self.store.pool)
                .await?;
                let total = rows.len();
                let mut page = OffsetPage::new("tasks", 0, room)?;
                for (idx, row) in rows.iter().enumerate() {
                    let id_str: String = row.try_get("id")?;
                    let task_id = TaskId(
                        uuid::Uuid::parse_str(&id_str)
                            .map_err(|e| StoreError::Invalid(format!("invalid task_id: {e}")))?,
                    );
                    let status_raw: String = row.try_get("status")?;
                    let status = crate::store::parse_task_status(&status_raw)?;
                    let title = self
                        .store
                        .task_title(task_id)
                        .await?
                        .map(|t| truncate_metadata_text(&t, TRANSCRIPT_METADATA_TEXT_LIMIT));
                    let item = json!({"task_id": task_id, "title": title, "status": status});
                    let has_more = idx + 1 < total;
                    if !page.push(item, None, has_more)? {
                        break;
                    }
                }
                Ok(page.finish())
            }
            ConversationAction::AwaitTask { task_id } => {
                self.require_owned(*task_id).await?;
                let (task, _) = self.store.get_task(*task_id).await?;
                let result = self.store.agents(*task_id).await?.into_iter()
                    .find(|n| n.parent_id.is_none() && n.role == polaris_core::AgentRole::Assistant)
                    .map(|n| n.result).unwrap_or_default();
                let mut value = json!({"task_id":task_id,"status":task.status,"result":"","truncated":false});
                let overhead = page_envelope_size(&value, room)?;
                let excerpt = fitting_prefix(&result, room.saturating_sub(overhead), |text| escaped_bytes(text) <= room.saturating_sub(overhead));
                value["result"] = json!(excerpt);
                value["truncated"] = json!(excerpt.len() != result.len());
                Ok(value)
            }
            ConversationAction::StopTask { task_id } => {
                self.require_owned(*task_id).await?;
                let dispatch = self.dispatch.ok_or_else(|| StoreError::Invalid("当前环境无法停止独立子任务".into()))?;
                dispatch(*task_id, TaskDispatch::Stop);
                Ok(json!({"task_id":task_id,"status":"stop_requested"}))
            }
            ConversationAction::Send {
                task_id,
                recipient,
                content,
            } => {
                if *task_id == self.current {
                    return Err(StoreError::Invalid("请直接在当前对话中回复".into()));
                }
                let dispatch = self
                    .dispatch
                    .ok_or_else(|| StoreError::Invalid("当前运行环境无法投递跨对话消息".into()))?;
                let trimmed = content.trim();
                if trimmed.is_empty() {
                    return Err(StoreError::Invalid("消息不能为空".into()));
                }
                if content.len() > MAX_CONVERSATION_SEND_BYTES {
                    return Err(StoreError::Invalid(format!(
                        "消息内容不能超过 {MAX_CONVERSATION_SEND_BYTES} 字节"
                    )));
                }
                let (_, source_workspace) = self.store.get_task(self.current).await?;
                let target_row = sqlx::query(
                    "SELECT t.workspace,
                            t.status,
                            COALESCE(t.autonomous, 0) AS autonomous,
                            COALESCE(t.autonomous_promoted, 0) AS promoted,
                            t.autonomous_kind,
                            a.archived_at,
                            g.text AS raw_goal
                     FROM tasks t
                     JOIN goals g ON g.id = t.goal_id
                     LEFT JOIN task_archives a ON a.task_id = t.id
                     WHERE t.id = ?1",
                )
                .bind(task_id.to_string())
                .fetch_optional(&self.store.pool)
                .await?;
                let Some(target_row) = target_row else {
                    return Err(StoreError::NotFound("目标任务不存在".into()));
                };
                let target_workspace: String = target_row.try_get("workspace")?;
                let target_status_raw: String = target_row.try_get("status")?;
                let target_status = crate::store::parse_task_status(&target_status_raw)?;
                let target_autonomous = target_row.try_get::<i64, _>("autonomous")? != 0;
                let target_promoted = target_row.try_get::<i64, _>("promoted")? != 0;
                let target_kind: Option<String> = target_row.try_get("autonomous_kind")?;
                let target_archived: Option<String> = target_row.try_get("archived_at")?;
                let target_raw_goal: String = target_row.try_get("raw_goal")?;
                if target_archived.is_some() {
                    return Err(StoreError::Invalid("目标任务已归档，无法投递消息".into()));
                }
                if crate::autonomous::is_background_autonomous(
                    target_autonomous,
                    target_promoted,
                    target_kind.as_deref(),
                    &target_raw_goal,
                ) || (!target_promoted
                    && target_kind.as_deref() == Some(crate::autonomous::AUTONOMOUS_KIND_CYCLE))
                {
                    return Err(StoreError::Invalid(
                        "不能向内部非公开后台巡检周期任务投递消息".into(),
                    ));
                }
                if matches!(
                    target_status,
                    TaskStatus::Succeeded | TaskStatus::Failed | TaskStatus::Aborted
                ) {
                    return Err(StoreError::Invalid(
                        "目标任务已终结，不能通过跨对话消息重新唤醒".into(),
                    ));
                }
                if !same_project_workspace(&source_workspace, &target_workspace).await {
                    return Err(StoreError::Invalid(
                        "目标任务不属于同一项目，不允许跨项目投递消息".into(),
                    ));
                }
                let content = self.store.redact(trimmed).await;
                if content.len() > MAX_CONVERSATION_SEND_BYTES {
                    return Err(StoreError::Invalid(format!(
                        "消息内容不能超过 {MAX_CONVERSATION_SEND_BYTES} 字节"
                    )));
                }
                let message = self
                    .store
                    .submit_conversation_message(self.current, *task_id, *recipient, content)
                    .await?;
                dispatch(*task_id, TaskDispatch::Wake);
                Ok(json!({
                    "task_id": task_id,
                    "message_id": message.id,
                    "seq": message.seq,
                    "recipients": message.recipients,
                    "status": "queued",
                }))
            }
        }
    }
}

const GOAL_SENDER_SQL: &str = "CASE WHEN t.owner_task_id IS NOT NULL
    THEN json_object('type','role','role',t.owner_agent_id)
    ELSE json_object('type','user') END";

// Conversation tools may read public history across workspaces. Directed tool
// output and replies to a private source belong to the original exchange.
const PUBLIC_TRANSCRIPT: &str = "m.private=0
    AND (m.kind!='tool' OR m.recipient_count=0)
    AND NOT EXISTS (SELECT 1 FROM chat_messages parent
        WHERE parent.task_id=m.task_id AND parent.id=m.reply_to
          AND (parent.private=1 OR (parent.kind='tool' AND parent.recipient_count>0)))";

fn page_envelope_size(page: &Value, room: usize) -> Result<usize> {
    let size = page.to_string().len();
    if size > room {
        return Err(StoreError::Invalid(format!("对话分页元数据需要 {size} 字节，当前可用 {room} 字节")));
    }
    Ok(size)
}

/// Search and activity results resume at row offsets. A clipped activity
/// excerpt still points to its complete source; a conversation title is atomic.
struct OffsetPage {
    field: &'static str,
    value: Value,
    used: usize,
    room: usize,
    offset: u32,
    items: Vec<Value>,
}

impl OffsetPage {
    fn new(field: &'static str, offset: u32, room: usize) -> Result<Self> {
        let value = json!({(field): [], "next_offset": null});
        Ok(Self { field, used: page_envelope_size(&value, room)?, value, room, offset, items: Vec::new() })
    }

    fn push(&mut self, mut item: Value, excerpt: Option<String>, has_more: bool) -> Result<bool> {
        let next = if has_more { json!(u64::from(self.offset) + self.items.len() as u64 + 1) } else { Value::Null };
        let overhead = self.used + usize::from(!self.items.is_empty()) + item.to_string().len()
            + next.to_string().len() - "null".len();
        if overhead > self.room {
            if self.items.is_empty() {
                return Err(StoreError::Invalid(format!("当前空间 {} 字节不足以容纳一个搜索结果，需要 {overhead} 字节", self.room)));
            }
            return Ok(false);
        }
        if let Some(excerpt) = excerpt {
            let available = self.room - overhead;
            let part = if excerpt.len() <= available && escaped_bytes(&excerpt) <= available {
                &excerpt
            } else {
                fitting_prefix(&excerpt, available, |s| escaped_bytes(s) <= available)
            };
            item["excerpt"] = json!(part);
        }
        self.used += usize::from(!self.items.is_empty()) + item.to_string().len();
        self.items.push(item);
        self.value["next_offset"] = next;
        Ok(true)
    }

    fn finish(mut self) -> Value {
        self.value[self.field] = Value::Array(self.items);
        self.value
    }
}

fn escaped_bytes(text: &str) -> usize {
    serde_json::to_string(text).expect("serialize string").len() - 2
}

/// Largest UTF-8 prefix fitting a monotone wire-size predicate.
fn fitting_prefix(text: &str, limit: usize, fits: impl Fn(&str) -> bool) -> &str {
    let (mut lo, mut hi) = (0, text.len().min(limit));
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(crate::executor::truncate(text, mid)) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    crate::executor::truncate(text, lo)
}

const TRANSCRIPT_METADATA_TEXT_LIMIT: usize = 512;

fn truncate_metadata_text(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let prefix = crate::executor::truncate(text, limit);
    format!("{prefix}…")
}

/// Keep non-paginated transcript metadata bounded so `conversation_page` can
/// always slice large payloads through `content` instead of failing on inline
/// image base64, bulky `tool` payloads, quotes or delivery errors.
fn compact_transcript_item(mut item: Value) -> Value {
    let Some(obj) = item.as_object_mut() else {
        return item;
    };

    if let Some(images) = obj.get_mut("images").and_then(Value::as_array_mut) {
        for image in images {
            if let Some(img) = image.as_object_mut() {
                if let Some(data) = img
                    .remove("data")
                    .and_then(|v| v.as_str().map(str::to_owned))
                {
                    let bytes = (data.trim_end_matches('=').len() * 3) / 4;
                    img.entry("bytes").or_insert_with(|| json!(bytes));
                }
            }
        }
    }

    let mut content = obj
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut content_changed = false;
    let mut append_to_content = |label: Option<&str>, text: &str| {
        if text.is_empty() || content.contains(text) {
            return;
        }
        if !content.is_empty() {
            content.push_str("\n\n");
        }
        if let Some(label) = label {
            content.push_str(label);
            content.push_str(":\n");
        }
        content.push_str(text);
        content_changed = true;
    };

    if let Some(tool) = obj.get_mut("tool").and_then(Value::as_object_mut) {
        for (field, label) in [
            ("output", None),
            ("stdout", Some("stdout")),
            ("stderr", Some("stderr")),
            ("diff", Some("diff")),
            ("error", Some("error")),
        ] {
            if let Some(text) = tool
                .remove(field)
                .and_then(|v| v.as_str().map(str::to_owned))
            {
                append_to_content(label, &text);
            }
        }
        if let Some(cmd) = tool
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            if cmd.len() > TRANSCRIPT_METADATA_TEXT_LIMIT {
                append_to_content(Some("command"), &cmd);
                tool.insert(
                    "command".into(),
                    json!(truncate_metadata_text(&cmd, TRANSCRIPT_METADATA_TEXT_LIMIT)),
                );
            }
        }
    }

    if content_changed {
        obj.insert("content".into(), json!(content));
    }

    if let Some(quote) = obj.get_mut("quote").and_then(Value::as_object_mut) {
        if let Some(text) = quote.get("text").and_then(Value::as_str) {
            if text.len() > TRANSCRIPT_METADATA_TEXT_LIMIT {
                let truncated = truncate_metadata_text(text, TRANSCRIPT_METADATA_TEXT_LIMIT);
                quote.insert("text".into(), json!(truncated));
            }
        }
    }

    if let Some(deliveries) = obj.get_mut("deliveries").and_then(Value::as_array_mut) {
        for delivery in deliveries {
            if let Some(d) = delivery.as_object_mut() {
                if let Some(err) = d.get("error").and_then(Value::as_str) {
                    if err.len() > TRANSCRIPT_METADATA_TEXT_LIMIT {
                        let truncated =
                            truncate_metadata_text(err, TRANSCRIPT_METADATA_TEXT_LIMIT);
                        d.insert("error".into(), json!(truncated));
                    }
                }
            }
        }
    }

    item
}

impl Store {
    pub(crate) async fn search_conversations(
        &self,
        current: TaskId,
        query: &str,
        offset: u32,
        room: usize,
    ) -> Result<Value> {
        let trimmed = query.trim();
        let fts_phrase = crate::search_fts::fts5_single_phrase(trimmed);
        let sql = if fts_phrase.is_some() {
            format!(
                "SELECT t.id, t.workspace, t.status, t.updated_at, t.autonomous_kind,
                        CASE WHEN t.owner_task_id IS NOT NULL THEN 'delegated'
                             WHEN t.autonomous=1 THEN 'autonomous' END AS origin,
                        coalesce(nullif(t.title,''),{PUBLIC_GOAL_SQL}) AS title
                 FROM tasks t JOIN goals g ON g.id=t.goal_id
                 WHERE t.id!=?1 AND (
                     t.id IN (SELECT task_id FROM tasks_fts WHERE tasks_fts MATCH ?4)
                     OR EXISTS (SELECT 1 FROM chat_messages_fts f
                                JOIN chat_messages m ON m.seq=f.rowid
                                WHERE f.chat_messages_fts MATCH ?4 AND m.task_id=t.id
                                  AND instr(lower(json_extract(m.body, '$.content')), lower(?2))>0
                                  AND {PUBLIC_TRANSCRIPT})
                 )
                 AND (
                     instr(lower(coalesce(t.title,'')), lower(?2))>0
                     OR instr(lower({PUBLIC_GOAL_SQL}), lower(?2))>0
                     OR instr(lower(t.workspace), lower(?2))>0
                     OR EXISTS (SELECT 1 FROM chat_messages_fts f
                                JOIN chat_messages m ON m.seq=f.rowid
                                WHERE f.chat_messages_fts MATCH ?4 AND m.task_id=t.id
                                  AND instr(lower(json_extract(m.body, '$.content')), lower(?2))>0
                                  AND {PUBLIC_TRANSCRIPT})
                 )
                 ORDER BY t.updated_at DESC, t.id DESC LIMIT -1 OFFSET ?3"
            )
        } else {
            format!(
                "SELECT t.id, t.workspace, t.status, t.updated_at, t.autonomous_kind,
                        CASE WHEN t.owner_task_id IS NOT NULL THEN 'delegated'
                             WHEN t.autonomous=1 THEN 'autonomous' END AS origin,
                        coalesce(nullif(t.title,''),{PUBLIC_GOAL_SQL}) AS title
                 FROM tasks t JOIN goals g ON g.id=t.goal_id
                 WHERE t.id!=?1 AND (
                     ?2='' OR instr(lower(coalesce(t.title,'')), lower(?2))>0
                     OR instr(lower({PUBLIC_GOAL_SQL}), lower(?2))>0 OR instr(lower(t.workspace), lower(?2))>0
                     OR EXISTS (SELECT 1 FROM chat_messages m WHERE m.task_id=t.id
                                AND instr(lower(json_extract(m.body, '$.content')), lower(?2))>0
                                AND {PUBLIC_TRANSCRIPT})
                 )
                 ORDER BY t.updated_at DESC, t.id DESC LIMIT -1 OFFSET ?3"
            )
        };
        let mut q = sqlx::query(&sql)
            .bind(current.to_string())
            .bind(trimmed)
            .bind(i64::from(offset));
        if let Some(phrase) = fts_phrase {
            q = q.bind(phrase);
        }
        let mut rows = q.fetch(&self.pool);
        let mut page = OffsetPage::new("conversations", offset, room)?;
        let list_limit = self.tuning().conversation_list_kib as usize * 1024;
        let mut pending = rows.try_next().await?;
        while let Some(row) = pending {
            let title = self.redact(row.get("title")).await;
            let origin: Option<&str> = row.get("origin");
            let mut label = title.lines().next().unwrap_or_default();
            if label.is_empty() && origin == Some("autonomous") {
                label = match row.get::<Option<&str>, _>("autonomous_kind") {
                    Some(crate::autonomous::AUTONOMOUS_KIND_ONBOARDING) => crate::autonomous::DEFAULT_ONBOARDING_TITLE,
                    _ => crate::autonomous::DEFAULT_CYCLE_TITLE,
                };
            }
            let mut item = json!({
                "task_id":row.get::<&str,_>("id"),"title":label,
                "workspace":row.get::<&str,_>("workspace"),"status":row.get::<&str,_>("status"),"updated_at":row.get::<&str,_>("updated_at")
            });
            if let Some(origin) = origin { item["origin"] = origin.into(); }
            pending = rows.try_next().await?;
            if !page.push(item, None, pending.is_some())? { break; }
            // Broad literal hits can span every project. Permit one complete
            // long title within the caller's room, then use the list budget.
            page.room = room.min(list_limit);
        }
        Ok(page.finish())
    }

    /// Locate evidence inside a named conversation without reading the rest
    /// of its transcript. The returned cursor opens exactly one source record.
    async fn locate_messages(&self, task: TaskId, owner: Option<AgentId>, query: &str, offset: u32, room: usize) -> Result<Value> {
        let mut page = OffsetPage::new("matches", offset, room)?;
        let trimmed = query.trim();
        if trimmed.is_empty() { return Ok(page.finish()); }
        let fts_phrase = crate::search_fts::fts5_single_phrase(trimmed);
        let msg_from = if fts_phrase.is_some() {
            "FROM chat_messages_fts f JOIN chat_messages m ON m.seq=f.rowid WHERE f.chat_messages_fts MATCH ?7 AND m.task_id=?1"
        } else {
            "FROM chat_messages m WHERE m.task_id=?1"
        };
        let sql = format!(
            "SELECT '' AS id,0 AS seq,'original_request' AS kind,{GOAL_SENDER_SQL} AS sender,
                substr({PUBLIC_GOAL_SQL},max(1,instr(lower({PUBLIC_GOAL_SQL}),lower(?2))-?5),?6) AS excerpt
             FROM tasks t JOIN goals g ON g.id=t.goal_id WHERE t.id=?1 AND instr(lower({PUBLIC_GOAL_SQL}),lower(?2))>0
             UNION ALL
             SELECT m.id,m.seq,m.kind AS kind,
             json_extract(m.body,'$.sender') AS sender,
             substr(json_extract(m.body,'$.content'),
               max(1,instr(lower(json_extract(m.body,'$.content')),lower(?2))-?5),?6) AS excerpt
             {msg_from}
               AND instr(lower(json_extract(m.body,'$.content')),lower(?2))>0
               AND (({PUBLIC_TRANSCRIPT}) OR (?3 IS NOT NULL AND (
                    m.sender_role=?3 OR
                    EXISTS(SELECT 1 FROM chat_recipients r WHERE r.message_id=m.id AND r.role=?3))))
             ORDER BY seq LIMIT -1 OFFSET ?4"
        );
        let width = self.tuning().match_excerpt_chars;
        let mut q = sqlx::query(&sql).bind(task.to_string()).bind(trimmed)
            .bind(owner.map(|r|r.to_string())).bind(i64::from(offset))
            .bind(width * 3 / 10).bind(width);
        if let Some(phrase) = fts_phrase {
            q = q.bind(phrase);
        }
        let mut rows = q.fetch(&self.pool);
        let mut pending = rows.try_next().await?;
        while let Some(row) = pending {
            let seq:i64 = row.get("seq");
            let item = json!({"id":row.get::<String,_>("id"),"task_id":task,"kind":row.get::<String,_>("kind"),
                "sender":serde_json::from_str::<Value>(row.get("sender"))?,
                "cursor":{"seq":seq,"offset":0,"through_seq":seq},"excerpt":""});
            let excerpt = self.redact(row.get("excerpt")).await;
            pending = rows.try_next().await?;
            if !page.push(item, Some(excerpt), pending.is_some())? { break; }
        }
        Ok(page.finish())
    }

    pub(crate) async fn read_conversation(
        &self,
        task: TaskId,
        cursor: ConversationCursor,
        include_activity: bool,
        room: usize,
        owner: Option<AgentId>,
    ) -> Result<Value> {
        let (state, _) = self.get_task(task).await?;
        let members: Vec<_> = self.agents(task).await?.into_iter().map(|node| {
            json!({"id": node.id, "title": node.title, "role": node.role, "status": node.status})
        }).collect();
        let sql = format!(
            "SELECT 0 AS seq, json_object('seq', 0, 'kind', 'original_request',
                'sender',json({GOAL_SENDER_SQL}),'content',{PUBLIC_GOAL_SQL}) AS message
             FROM tasks t JOIN goals g ON g.id=t.goal_id
             WHERE t.id=?3 AND g.id=?1 AND ?2<=0 AND {PUBLIC_GOAL_SQL}<>''
             UNION ALL
             SELECT m.seq, CASE
                 WHEN json_type(m.body, '$.images') = 'array' THEN json_set(
                     m.body,
                     '$.deliveries', (
                         SELECT json_group_array(json_object('role', json(d.role), 'status', d.status, 'error', d.error))
                         FROM chat_deliveries d WHERE d.message_id=m.id
                     ),
                     '$.images', (
                         SELECT json_group_array(json_object(
                             'mime', json_extract(j.value, '$.mime'),
                             'bytes', (length(rtrim(coalesce(json_extract(j.value, '$.data'), ''), '=')) * 3) / 4
                         ))
                         FROM json_each(m.body, '$.images') j
                     )
                 )
                 ELSE json_set(m.body, '$.deliveries', (
                     SELECT json_group_array(json_object('role', json(d.role), 'status', d.status, 'error', d.error))
                     FROM chat_deliveries d WHERE d.message_id=m.id
                 ))
             END
             FROM chat_messages m WHERE m.task_id=?3 AND m.seq>=?2 AND (?6 IS NULL OR m.seq<=?6)
                 AND (?4 OR m.kind!='tool')
                 AND (({PUBLIC_TRANSCRIPT}) OR (?5 IS NOT NULL AND (
                     m.sender_role=?5 OR
                     EXISTS (SELECT 1 FROM chat_recipients r WHERE r.message_id=m.id AND r.role=?5))))
             ORDER BY 1"
        );
        let rows = sqlx::query(&sql)
            .bind(state.goal_id.0.to_string())
            .bind(cursor.seq)
            .bind(task.to_string())
            .bind(include_activity)
            .bind(owner.map(|role| role.to_string()))
            .bind(cursor.through_seq)
            .fetch(&self.pool);
        let page = json!({"task_id":task,"status":state.status,"members":members,"messages":[],"next":null});
        self.conversation_page(page, cursor, room, rows, |row| {
            Ok(compact_transcript_item(serde_json::from_str(row.get("message"))?))
        }).await
    }

    /// Page a stream in its query order. Charge the envelope, message metadata,
    /// escaped content and actual continuation cursor to the same byte budget.
    async fn conversation_page(
        &self, mut page: Value, cursor: ConversationCursor, room: usize,
        mut rows: futures_util::stream::BoxStream<'_, std::result::Result<sqlx::sqlite::SqliteRow, sqlx::Error>>,
        decode: impl Fn(sqlx::sqlite::SqliteRow) -> Result<Value>,
    ) -> Result<Value> {
        let room = room.min(cursor.max_bytes.unwrap_or(usize::MAX));
        let mut used = page_envelope_size(&page, room)?;
        let mut pending = rows.try_next().await?;
        let mut messages = Vec::new();
        while let Some(row) = pending {
            let seq: i64 = row.get("seq");
            let start = if seq == cursor.seq { cursor.offset } else { 0 };
            let mut item = decode(row)?;
            let text = self.redact(item["content"].as_str().unwrap_or_default()).await;
            let rest = text.get(start..)
                .ok_or_else(|| StoreError::Invalid("无效的对话分页位置".into()))?;
            item["content"] = json!("");
            let item_base = item.to_string().len() + usize::from(!messages.is_empty());
            let next = |seq, offset| {
                json!(ConversationCursor {
                    seq,
                    offset,
                    ..cursor
                })
            };
            pending = rows.try_next().await?;
            let following = pending
                .as_ref()
                .map_or(Value::Null, |r| next(r.get("seq"), 0));
            let size = |fragment: &str, resume: &Value| -> usize {
                // Both empty content quotes and the null next value are already counted.
                used + item_base + escaped_bytes(fragment)
                    + resume.to_string().len()
                    - "null".len()
            };
            if rest.len() <= room.saturating_sub(used) && size(rest, &following) <= room {
                item["content"] = json!(rest);
                used += item.to_string().len() + usize::from(!messages.is_empty());
                messages.push(item);
                page["next"] = following;
                continue;
            }
            // Find the largest serialized UTF-8 fragment that fits together
            // with a real continuation in this message. An EOF cursor would
            // duplicate a finished message solely to encode the following row.
            let limit = rest.len().saturating_sub(1).min(room.saturating_sub(used));
            let fragment = fitting_prefix(rest, limit, |s| size(s, &next(seq, start + s.len())) <= room);
            if fragment.is_empty() {
                if messages.is_empty() {
                    return Err(StoreError::Invalid(
                        "可用空间不足以容纳该消息的元数据、续读位置及正文".into(),
                    ));
                }
            } else {
                item["content"] = json!(fragment);
                messages.push(item);
                page["next"] = next(seq, start + fragment.len());
            }
            break;
        }
        page["messages"] = Value::Array(messages);
        Ok(page)
    }

}

#[cfg(test)]
mod tests {
    use polaris_core::{ChatKind, Goal, GoalId, TaskState, TaskStatus};

    use super::*;

    #[tokio::test]
    async fn locate_exact_receipt_without_loading_unrelated_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.db")).await.unwrap();
        let task = TaskId::new();
        let goal = Goal { id: GoalId::new(), text: "Original needle".into() };
        store.put_goal(&goal).await.unwrap();
        store.put_task(&TaskState { id: task, goal_id: goal.id, status: TaskStatus::Succeeded }, "/test").await.unwrap();
        let agent = AgentId::new();
        store.role_message(task, agent, vec![], ChatKind::Tool, "z".repeat(200_000), None).await.unwrap();
        let needle = store.role_message(task, agent, vec![], ChatKind::Tool, "Receipt needle: 42".into(), None).await.unwrap();
        let recipient = AgentId::new();
        store.role_message(task, agent, vec![recipient], ChatKind::Tool, "Private needle".into(), None).await.unwrap();
        let located = store.locate_messages(task, None, "needle", 0, 4096).await.unwrap();
        let matches = located["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0]["kind"], "original_request");
        assert_eq!(matches[1]["id"], needle.id.to_string());
        assert!(located.to_string().len() < 4096);
        for (item, expected) in matches.iter().zip(["Original needle", "Receipt needle: 42"]) {
            let cursor: ConversationCursor = serde_json::from_value(item["cursor"].clone()).unwrap();
            let result = store.read_conversation(task, cursor, true, 4096, None).await.unwrap();
            let messages = result["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0]["content"], expected);
        }
        assert_eq!(store.locate_messages(task, Some(recipient), "Private needle", 0, 4096).await.unwrap()["matches"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn recent_conversations_are_compact_and_page_without_losing_long_titles() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.db")).await.unwrap();
        let current = store.queue_task("current".into(), "/one", true).await.unwrap();
        let mut expected = std::collections::BTreeSet::new();
        for i in 0..33 {
            let title = format!("topic-{i} {}", "测".repeat(if i == 12 { 1800 } else { 75 }));
            let task = store.queue_task(title, "/one", true).await.unwrap();
            expected.insert(task.to_string());
        }
        for query in ["  ", "topic-"] {
            let mut missing = expected.clone();
            let mut offset = 0;
            loop {
                let page = store.search_conversations(current, query, offset, 8192).await.unwrap();
                let rows = page["conversations"].as_array().unwrap();
                assert!(page.to_string().len() <= 4096 || rows.len() == 1);
                assert!(!rows.is_empty());
                for row in rows {
                    assert!(missing.remove(row["task_id"].as_str().unwrap()));
                }
                let Some(next) = page["next_offset"].as_u64() else { break };
                assert_eq!(next as usize, offset as usize + rows.len());
                offset = next as u32;
            }
            assert!(missing.is_empty());
        }
    }

    #[tokio::test]
    async fn conversation_sources_exclude_host_instructions_and_credit_the_actual_sender() {
        use crate::autonomous::AutonomousTaskOptions;
        use crate::store::InitialImages;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.db")).await.unwrap();
        let current = store.queue_task("current".into(), "/one", true).await.unwrap();
        let mut tasks = Vec::new();
        for (title, note) in [("Patrol", ""), ("Follow-up", "Actual user words")] {
            let options = AutonomousTaskOptions {
                initial_title: Some(title), display_goal: Some(note),
                ..AutonomousTaskOptions::global_patrol(None)
            };
            tasks.push(store.create_submitted_autonomous_task_with_options(
                TaskId::new(), title, "Host-only instructions".into(), "/work", true, false,
                TaskStatus::Running, InitialImages::Pasted(&[]), None, options
            ).await.unwrap());
        }
        let (patrol, follow) = (tasks[0], tasks[1]);
        let results = store.search_conversations(current, "Host-only", 0, 4096).await.unwrap();
        assert_eq!(results["conversations"], json!([]));
        for (query, title) in [("Patrol", "Patrol"), ("user words", "Follow-up")] {
            let page = store.search_conversations(current, query, 0, 4096).await.unwrap();
            assert_eq!(page["conversations"][0]["title"], title);
            assert_eq!(page["conversations"][0]["origin"], "autonomous");
        }
        let page = store.read_conversation(patrol, ConversationCursor::default(), true, 4096, None).await.unwrap();
        assert_eq!(page["messages"], json!([]));
        let hidden = store.locate_messages(follow, None, "Host-only", 0, 4096).await.unwrap();
        assert_eq!(hidden["matches"], json!([]));
        let recipient = store.agents(follow).await.unwrap().remove(0).id;
        let quoted = |text: &str| crate::chat::UserMessage {
            task: follow, id: uuid::Uuid::new_v4(), recipients: vec![recipient],
            broadcast: false, confirmation: None, private: false, images: vec![],
            content: "Follow up".into(),
            quote: Some(polaris_core::ChatQuote {
                source: polaris_core::ChatQuoteSource::Goal, text: text.to_owned(),
            }),
            files: Vec::new(),
        };
        assert!(store.submit_user_message(quoted("Host-only")).await.is_err());
        store.submit_user_message(quoted("Actual user words")).await.unwrap();
        let mut root = store.agents(patrol).await.unwrap().remove(0);
        root.status = polaris_core::AgentStatus::Running;
        store.put_agent(&root).await.unwrap();
        let child = store.queue_owned_task(
            TaskId::new(), TaskOwner { task_id: patrol, agent_id: root.id },
            "Exact delegated instruction".into(), "/work", true
        ).await.unwrap();
        let direct = store.queue_task("[AUTONOMOUS_CYCLE] direct words".into(), "/one", true).await.unwrap();
        for (task, content, sender) in [
            (follow, "Actual user words", json!({"type":"user"})),
            (child, "Exact delegated instruction", json!({"type":"role","role":root.id})),
            (direct, "[AUTONOMOUS_CYCLE] direct words", json!({"type":"user"})),
        ] {
            let located = store.locate_messages(task, None, content, 0, 4096).await.unwrap();
            let hit = &located["matches"][0];
            assert_eq!(hit["sender"], sender);
            let cursor = serde_json::from_value(hit["cursor"].clone()).unwrap();
            let page = store.read_conversation(task, cursor, true, 4096, None).await.unwrap();
            assert_eq!(page["messages"][0]["sender"], sender);
            assert_eq!(page["messages"][0]["content"], content);
        }
    }

    #[tokio::test]
    async fn searches_other_workspaces_and_pages_full_activity() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.db")).await.unwrap();
        let current = TaskId::new();
        let target = TaskId::new();
        for (id, title, workspace) in [
            (current, "Unique marker in current", "/one"),
            (target, "Earlier conversation", "/two"),
        ] {
            let goal = Goal {
                id: GoalId::new(),
                text: title.into(),
            };
            store.put_goal(&goal).await.unwrap();
            store
                .put_task(
                    &TaskState {
                        id,
                        goal_id: goal.id,
                        status: TaskStatus::Succeeded,
                    },
                    workspace,
                )
                .await
                .unwrap();
        }
        let content = format!("Unique marker {}", "测🙂\n\"\\\u{0001}".repeat(8000));
        store
            .role_message(
                target,
                AgentId::new(),
                vec![],
                ChatKind::Tool,
                content.clone(),
                None,
            )
            .await
            .unwrap();
        let recipient = AgentId::new();
        let directed = store
            .role_message(
                target,
                AgentId::new(),
                vec![recipient],
                ChatKind::Tool,
                "Directed sentinel".into(),
                None,
            )
            .await
            .unwrap();
        store
            .role_message(
                target,
                AgentId::new(),
                vec![],
                ChatKind::Tool,
                "Directed reply sentinel".into(),
                Some(directed.id),
            )
            .await
            .unwrap();
        let own = store
            .read_conversation(
                target,
                ConversationCursor::default(),
                true,
                usize::MAX,
                Some(recipient),
            )
            .await
            .unwrap();
        assert!(own["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["content"] == "Directed sentinel"));
        let other = store
            .read_conversation(
                target,
                ConversationCursor::default(),
                true,
                usize::MAX,
                Some(AgentId::new()),
            )
            .await
            .unwrap();
        assert!(!other.to_string().contains("Directed sentinel"));
        let hidden = store
            .search_conversations(current, "Directed", 0, usize::MAX)
            .await
            .unwrap();
        assert!(hidden["conversations"].as_array().unwrap().is_empty());
        let found = store
            .search_conversations(current, "Unique marker", 0, usize::MAX)
            .await
            .unwrap();
        let rows = found["conversations"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["task_id"], target.to_string());
        assert_eq!(rows[0]["workspace"], "/two");

        let page = store
            .read_conversation(
                target,
                ConversationCursor::default(),
                false,
                usize::MAX,
                None,
            )
            .await
            .unwrap();
        assert_eq!(page["messages"].as_array().unwrap().len(), 1);
        let mut cursor = ConversationCursor::default();
        let mut reassembled = String::new();
        loop {
            let page = store
                .read_conversation(target, cursor, true, 8000, None)
                .await
                .unwrap();
            assert!(page.to_string().len() <= 8000);
            for item in page["messages"].as_array().unwrap() {
                if item["kind"] == "tool" {
                    reassembled.push_str(item["content"].as_str().unwrap());
                }
            }
            let Some(next) = page["next"].as_object() else {
                break;
            };
            cursor = serde_json::from_value(Value::Object(next.clone())).unwrap();
        }
        assert_eq!(reassembled, content);
    }

    #[tokio::test]
    async fn read_conversation_strips_inline_images_and_pages_bulky_metadata() {
        use polaris_core::{
            ChatMessage, ChatQuote, ChatQuoteSource, ChatSender, ImageAttachment, ImageMime,
            ToolStep, ToolStepKind,
        };

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.db")).await.unwrap();
        let reader = store.queue_task("reader".into(), "/repo", true).await.unwrap();
        let reader_agent = store.agents(reader).await.unwrap()[0].id;
        let target = store
            .queue_task("引".repeat(10_000), "/repo", true)
            .await
            .unwrap();
        let target_agent = store.agents(target).await.unwrap()[0].id;

        // 1) Image-only follow-up with two large inline base64 screenshots (>16 KiB each).
        let img1_data = "A".repeat(120_000); // 90_000 decoded bytes
        let img2_data = format!("{}=", "B".repeat(120_003)); // 90_002 decoded bytes
        let image_only = ChatMessage {
            id: uuid::Uuid::new_v4(),
            seq: 0,
            task_id: target,
            timestamp: chrono::Utc::now(),
            sender: ChatSender::User,
            recipients: vec![target_agent],
            kind: ChatKind::Message,
            content: String::new(),
            tool: None,
            reply_to: None,
            quote: None,
            private: false,
            images: vec![
                ImageAttachment { mime: ImageMime::Png, data: img1_data },
                ImageAttachment { mime: ImageMime::Webp, data: img2_data },
            ],
            artifacts: vec![],
            review_status: None,
            deliveries: vec![],
        };
        let image_only_id = image_only.id;
        store.append_chat(image_only).await.unwrap();

        // 2) Follow-up with an oversized quote (>16 KiB) and normal text.
        let quoted_msg = ChatMessage {
            id: uuid::Uuid::new_v4(),
            seq: 0,
            task_id: target,
            timestamp: chrono::Utc::now(),
            sender: ChatSender::User,
            recipients: vec![target_agent],
            kind: ChatKind::Message,
            content: "已根据两张截图定位根因".into(),
            tool: None,
            reply_to: None,
            quote: Some(ChatQuote {
                source: ChatQuoteSource::Goal,
                text: "引".repeat(10_000),
            }),
            private: false,
            images: vec![],
            artifacts: vec![],
            review_status: None,
            deliveries: vec![],
        };
        let quoted_id = quoted_msg.id;
        store.append_chat(quoted_msg).await.unwrap();

        // 3) Tool step whose bulky output lives only in tool.output (like ConversationAction::Read).
        let conv_output = format!("BEGIN-{}-END", "x".repeat(28_000));
        let mut conv_tool_msg = store
            .role_draft(
                target,
                target_agent,
                vec![],
                ChatKind::Tool,
                "读取对话 target".into(),
                None,
            )
            .await;
        store
            .attach_tool_step(
                &mut conv_tool_msg,
                ToolStep {
                    kind: ToolStepKind::Conversation,
                    intent: "读取历史记录".into(),
                    phase: None,
                    target: Some("对话 target".into()),
                    command: None,
                    exit_code: None,
                    timeout: None,
                    lines_changed: None,
                    duration_ms: Some(12),
                    required: false,
                    stdout: None,
                    stderr: None,
                    output: Some(conv_output.clone()),
                    diff: None,
                    error: None,
                },
            )
            .await;
        let conv_tool_id = conv_tool_msg.id;
        store.append_chat(conv_tool_msg).await.unwrap();

        // 4) Run tool step where tool.stdout duplicates content; must not bloat metadata or duplicate body.
        let run_stdout = "y".repeat(20_000);
        let mut run_tool_msg = store
            .role_draft(
                target,
                target_agent,
                vec![],
                ChatKind::Tool,
                format!("$ echo test\nrun check\n\nexit=0 stdout={run_stdout} stderr="),
                None,
            )
            .await;
        store
            .attach_tool_step(
                &mut run_tool_msg,
                ToolStep {
                    kind: ToolStepKind::Run,
                    intent: "run check".into(),
                    phase: None,
                    target: None,
                    command: Some("echo test".into()),
                    exit_code: Some(0),
                    timeout: None,
                    lines_changed: None,
                    duration_ms: Some(5),
                    required: false,
                    stdout: Some(run_stdout.clone()),
                    stderr: None,
                    output: None,
                    diff: None,
                    error: None,
                },
            )
            .await;
        let run_tool_id = run_tool_msg.id;
        store.append_chat(run_tool_msg).await.unwrap();

        // Cross-task read uses default conversation_page_kib (16 KiB) when max_bytes is omitted.
        let access = ConversationAccess {
            store: &store,
            current: reader,
            agent: reader_agent,
            dispatch: None,
        };
        let mut cursor = ConversationCursor::default();
        let mut seen_image_only = None;
        let mut seen_quoted = None;
        let mut reassembled_conv_tool = String::new();
        let mut reassembled_run_tool = String::new();
        let mut pages = 0usize;

        loop {
            let page = access
                .execute_with_room(
                    &ConversationAction::Read {
                        task_id: target,
                        cursor,
                        include_activity: true,
                        view: ConversationView::Transcript,
                    },
                    usize::MAX,
                )
                .await
                .unwrap();
            pages += 1;
            assert!(
                page.to_string().len() <= 16 * 1024,
                "page {pages} exceeded default 16 KiB cap"
            );
            for item in page["messages"].as_array().unwrap() {
                let id = item["id"].as_str().unwrap_or_default();
                if id == image_only_id.to_string() {
                    seen_image_only = Some(item.clone());
                } else if id == quoted_id.to_string() {
                    seen_quoted = Some(item.clone());
                } else if id == conv_tool_id.to_string() {
                    assert!(item["tool"].get("output").is_none());
                    reassembled_conv_tool.push_str(item["content"].as_str().unwrap());
                } else if id == run_tool_id.to_string() {
                    assert!(item["tool"].get("stdout").is_none());
                    reassembled_run_tool.push_str(item["content"].as_str().unwrap());
                }
            }
            let Some(next) = page["next"].as_object() else {
                break;
            };
            cursor = serde_json::from_value(Value::Object(next.clone())).unwrap();
        }

        assert!(pages >= 3, "expected multi-page slicing across bulky tool payloads");
        let img_msg = seen_image_only.expect("image-only message must be readable");
        assert_eq!(img_msg["content"], "");
        assert_eq!(
            img_msg["images"],
            json!([
                {"mime": "png", "bytes": 90_000},
                {"mime": "webp", "bytes": 90_002}
            ])
        );

        let quote_msg = seen_quoted.expect("quoted message must be readable");
        assert_eq!(quote_msg["content"], "已根据两张截图定位根因");
        assert!(quote_msg["quote"]["text"].as_str().unwrap().len() <= TRANSCRIPT_METADATA_TEXT_LIMIT + 4);
        assert!(quote_msg.get("images").is_none());

        assert!(reassembled_conv_tool.starts_with("读取对话 target\n\nBEGIN-"));
        assert!(reassembled_conv_tool.ends_with("-END"));
        assert!(reassembled_conv_tool.contains(&conv_output));

        assert_eq!(
            reassembled_run_tool,
            format!("$ echo test\nrun check\n\nexit=0 stdout={run_stdout} stderr=")
        );
    }
}

#[cfg(test)]
mod offset_wire_tests {
    use super::*;

    #[test]
    fn offset_pages_count_envelope_escaped_excerpt_and_final_cursor() {
        let raw = "🧪\\\n\"\u{0001}".repeat(100);
        let item = json!({"id":"one","excerpt":""});
        let reference = json!({"matches":[item],"next_offset":10}).to_string().len();
        let mut page = OffsetPage::new("matches",9,reference + 19).unwrap();
        assert!(page.push(item.clone(),Some(raw.clone()),true).unwrap());
        assert!(!page.push(item.clone(),Some(raw.clone()),false).unwrap());
        let result = page.finish();
        assert_eq!(result["next_offset"],10);
        assert!(result.to_string().len()<=reference+19);
        let fragment=result["matches"][0]["excerpt"].as_str().unwrap();
        assert!(!fragment.is_empty() && raw.starts_with(fragment));
        let mut final_page=OffsetPage::new("matches",10,reference + 19).unwrap();
        assert!(final_page.push(item,Some(raw),false).unwrap());
        assert_eq!(final_page.finish()["next_offset"],Value::Null);
        assert!(OffsetPage::new("matches",0,1).is_err());
    }

    #[tokio::test]
    async fn autonomous_native_tools_persist_and_verify_changes() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_str().unwrap().to_owned();
        let store = Store::open(dir.path().join("test.db")).await.unwrap();
        let task_id = store
            .queue_task("Onboarding".into(), &workspace, true)
            .await
            .unwrap();
        let root_agent = store.agents(task_id).await.unwrap()[0].id;
        let access = ConversationAccess {
            store: &store,
            current: task_id,
            agent: root_agent,
            dispatch: None,
        };

        let mut rx = store.subscribe_autonomous_changed();

        // Update settings via native tool.
        let res = access
            .execute(&ConversationAction::AutonomousUpdateSettings {
                enabled: Some(true),
                host_telemetry_enabled: Some(false),
                onboarding_dismissed: Some(true),
                collaboration_mode: Some(polaris_core::AutonomousCollaborationMode::Preview),
                launchpad_style: Some(polaris_core::AutonomousLaunchpadStyle::Tray),
                daily_token_budget: Some(Some(25_000)),
            })
            .await
            .unwrap();
        assert_eq!(res["verified"], true);
        assert_eq!(res["settings"]["enabled"], true);
        assert_eq!(res["settings"]["collaboration_mode"], "preview");
        assert_eq!(res["settings"]["launchpad_style"], "tray");
        assert_eq!(res["settings"]["daily_token_budget"], 25_000);
        assert!(rx.has_changed().unwrap());
        rx.borrow_and_update();

        // Clear daily_token_budget via explicit None.
        let cleared = access
            .execute(&ConversationAction::AutonomousUpdateSettings {
                enabled: None,
                host_telemetry_enabled: None,
                onboarding_dismissed: None,
                collaboration_mode: None,
                launchpad_style: None,
                daily_token_budget: Some(None),
            })
            .await
            .unwrap();
        assert_eq!(cleared["verified"], true);
        assert!(cleared["settings"]["daily_token_budget"].is_null());
        assert_eq!(cleared["settings"]["collaboration_mode"], "preview");

        // Publish item via native tool.
        let mut proposal = ConversationAction::AutonomousPublishItem {
            kind: polaris_core::AutonomousItemKind::Preview,
            title: "Cleaner CI pipeline".into(),
            summary: "Ready for review".into(),
            workspace: None,
            opportunity_key: None,
            cost_summary: Some("900 tokens".into()),
            preview_artifact_id: None,
            preview_html: Some("<section>Diff preview</section>".into()),
            quick_replies: vec!["Accept".into(), "Dismiss".into()],
            commit_sha: None,
        };
        let published = access.execute(&proposal).await.unwrap();
        assert_eq!(published["verified"], true);
        assert_eq!(published["item"]["task_id"], task_id.to_string());
        assert_eq!(published["item"]["workspace"], workspace);
        assert_eq!(published["item"]["unread"], true);
        assert!(rx.has_changed().unwrap());

        let active = store.list_active_autonomous_items().await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].title, "Cleaner CI pipeline");

        store.act_on_card(active[0].id, polaris_core::AutonomousFeedbackKind::Open).await.unwrap();
        rx.borrow_and_update();
        let replay = access.execute(&proposal).await.unwrap();
        assert_eq!(replay["status"], "duplicate_skipped");
        assert_eq!(replay["existing_item"]["id"], published["item"]["id"]);
        assert_eq!(replay["existing_item"]["unread"], false);
        assert!(!rx.has_changed().unwrap());

        // Two questions can have the same title. A different set of choices
        // is distinct when the tool did not supply an opportunity key.
        if let ConversationAction::AutonomousPublishItem { quick_replies, .. } = &mut proposal {
            quick_replies.push("Explain".into());
        }
        let separate = access.execute(&proposal).await.unwrap();
        assert_eq!(separate["status"], "published");
        assert_ne!(separate["item"]["id"], published["item"]["id"]);

        // Ordinary (non-patrol) tasks cannot probe workspaces or change workspace policy.
        let other_dir = tempfile::tempdir().unwrap();
        std::fs::write(other_dir.path().join("note.txt"), "hello cross-workspace").unwrap();
        let other_ws = other_dir.path().canonicalize().unwrap().to_string_lossy().into_owned();

        assert!(access
            .execute(&ConversationAction::AutonomousProbeWorkspace {
                workspace: other_ws.clone(),
                mode: crate::autonomous::WorkspaceProbeMode::Overview,
                path: None,
                pattern: None,
                offset: 0,
                max_bytes: None,
            })
            .await
            .is_err());
        assert!(access
            .execute(&ConversationAction::AutonomousSetWorkspacePolicy {
                workspace: other_ws.clone(),
                status: crate::autonomous::AutonomousWorkspaceStatus::Ignored,
                note: "普通会话不应修改巡检策略".into(),
            })
            .await
            .is_err());

        // Global patrol cycle CAN probe registered active workspaces and update policies.
        let hub_dir = store.ensure_autonomous_hub_dir().await.unwrap();
        let patrol_id = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-patrol-probe",
                "[AUTONOMOUS_CYCLE]\nGlobal patrol".into(),
                &hub_dir.to_string_lossy(),
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions::global_patrol(None),
            )
            .await
            .unwrap();
        let patrol_agent = store.agents(patrol_id).await.unwrap()[0].id;
        let patrol_access = ConversationAccess {
            store: &store,
            current: patrol_id,
            agent: patrol_agent,
            dispatch: None,
        };

        // Unregistered workspace is refused until registered as an active workspace.
        assert!(patrol_access
            .execute(&ConversationAction::AutonomousProbeWorkspace {
                workspace: other_ws.clone(),
                mode: crate::autonomous::WorkspaceProbeMode::Overview,
                path: None,
                pattern: None,
                offset: 0,
                max_bytes: None,
            })
            .await
            .is_err());

        store
            .set_autonomous_workspace_policy(
                &other_ws,
                crate::autonomous::AutonomousWorkspaceStatus::Active,
                "已登记测试项目",
                "user",
            )
            .await
            .unwrap();

        let probed = patrol_access
            .execute(&ConversationAction::AutonomousProbeWorkspace {
                workspace: other_ws.clone(),
                mode: crate::autonomous::WorkspaceProbeMode::Overview,
                path: None,
                pattern: None,
                offset: 0,
                max_bytes: None,
            })
            .await
            .unwrap();
        assert_eq!(probed["mode"], "overview");
        assert_eq!(probed["has_active_foreground_task"], false);
        assert!(probed["top_entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "note.txt"));

        let policy_res = patrol_access
            .execute(&ConversationAction::AutonomousSetWorkspacePolicy {
                workspace: other_ws.clone(),
                status: crate::autonomous::AutonomousWorkspaceStatus::Ignored,
                note: "一次性测试夹具".into(),
            })
            .await
            .unwrap();
        assert_eq!(policy_res["verified"], true);
        assert_eq!(policy_res["policy"]["status"], "ignored");

        // Once marked ignored, probing that workspace is rejected.
        let ignored_err = patrol_access
            .execute(&ConversationAction::AutonomousProbeWorkspace {
                workspace: other_ws,
                mode: crate::autonomous::WorkspaceProbeMode::Overview,
                path: None,
                pattern: None,
                offset: 0,
                max_bytes: None,
            })
            .await
            .unwrap_err();
        assert!(ignored_err.to_string().contains("ignored"));
    }

    #[tokio::test]
    async fn patrol_todo_access_is_read_only_listed_live_and_root_scoped() {
        use crate::autonomous::{AutonomousTaskOptions, AutonomousWorkspaceStatus};
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().to_str().unwrap();
        let store = Store::open(dir.path().join("patrol.db")).await.unwrap();
        let hub = store.ensure_autonomous_hub_dir().await.unwrap();
        let hub = hub.to_str().unwrap();
        let mut ids = vec![];
        for title in ["listed", "not listed"] {
            let item = polaris_core::ProjectTodo {
                id: uuid::Uuid::new_v4(), title: title.into(), description: "full details".into(),
                workspace: project.into(), source: None, closed: false,
            };
            ids.push(store.create_project_todo(item).await.unwrap().id);
        }
        // Text can name a real item without granting access to it.
        let goal = format!("key=open_todo:{}", ids[1]);
        let task = store.create_submitted_autonomous_task_with_options(
            TaskId::new(), "patrol", goal.clone(), hub, true, false, TaskStatus::Running,
            crate::store::InitialImages::Pasted(&[]), None,
            AutonomousTaskOptions {
                patrol_todos: &ids[..1],
                ..AutonomousTaskOptions::global_patrol(None)
            },
        ).await.unwrap();
        let root = store.agents(task).await.unwrap().remove(0);
        let patrol = ConversationAccess { store: &store, current: task, agent: root.id, dispatch: None };
        let read = ConversationAction::GetTodo { id: ids[0] };
        let first = patrol.execute(&read).await.unwrap();
        assert_eq!(first["todo"]["description"], "full details");
        assert!(patrol.execute(&ConversationAction::GetTodo { id: ids[1] }).await.is_err());
        let write = ConversationAction::UpdateTodo {
            id: ids[0], title: "modified".into(), description: "new".into(), closed: true,
        };
        assert!(patrol.execute(&write).await.is_err());
        let member = AgentId::new();
        store.put_agent(&polaris_core::AgentNode {
            id: member, parent_id: Some(root.id), role: polaris_core::AgentRole::Executor, ..root
        }).await.unwrap();
        let worker = ConversationAccess { agent: member, ..patrol };
        assert!(worker.execute(&read).await.is_err());

        let other = store.queue_task(goal, hub, true).await.unwrap();
        let ordinary = ConversationAccess {
            store: &store, current: other, agent: store.agents(other).await.unwrap()[0].id, dispatch: None,
        };
        assert!(ordinary.execute(&read).await.is_err());
        for (status, allowed) in [(AutonomousWorkspaceStatus::Ignored, false), (AutonomousWorkspaceStatus::Active, true)] {
            store.set_autonomous_workspace_policy(project, status, "", "user").await.unwrap();
            assert_eq!(patrol.execute(&read).await.is_ok(), allowed);
        }
        let own = store.queue_task("review".into(), project, true).await.unwrap();
        let local = ConversationAccess {
            store: &store, current: own, agent: store.agents(own).await.unwrap()[0].id, dispatch: None,
        };
        local.execute(&write).await.unwrap();
        assert!(patrol.execute(&read).await.is_err());
        assert_eq!(local.execute(&read).await.unwrap()["todo"]["closed"], true);
        store.update_project_todo(ids[0], "reopened".into(), "changed".into(), false).await.unwrap();
        assert_eq!(patrol.execute(&read).await.unwrap()["todo"]["description"], "changed");
        store.promote_autonomous_task(task).await.unwrap();
        assert!(patrol.execute(&read).await.is_err());
    }

    #[tokio::test]
    async fn autonomous_publish_item_skips_duplicate_active_card_for_same_opportunity() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_str().unwrap().to_owned();
        let store = Store::open(dir.path().join("dedup.db")).await.unwrap();
        let opp_key = "open_todo:wait-status";

        let cycle_1 = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-c1",
                "[AUTONOMOUS_CYCLE]\nCycle 1".into(),
                &workspace,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions {
                    kind: Some(crate::autonomous::AUTONOMOUS_KIND_CYCLE),
                    category: Some("open_todo"),
                    opportunity_key: Some(opp_key),
                    initial_title: None,
                    display_goal: Some(""),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let agent_1 = store.agents(cycle_1).await.unwrap()[0].id;
        let access_1 = ConversationAccess {
            store: &store,
            current: cycle_1,
            agent: agent_1,
            dispatch: None,
        };

        let cycle_2 = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-c2",
                "[AUTONOMOUS_CYCLE]\nCycle 2".into(),
                &workspace,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions {
                    kind: Some(crate::autonomous::AUTONOMOUS_KIND_CYCLE),
                    category: Some("open_todo"),
                    opportunity_key: Some(opp_key),
                    initial_title: None,
                    display_goal: Some(""),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let agent_2 = store.agents(cycle_2).await.unwrap()[0].id;
        let access_2 = ConversationAccess {
            store: &store,
            current: cycle_2,
            agent: agent_2,
            dispatch: None,
        };

        let proposal = |key: Option<&str>, title: &str| ConversationAction::AutonomousPublishItem {
            kind: polaris_core::AutonomousItemKind::Preview,
            title: title.to_owned(),
            summary: "方案 A/B/C".into(),
            workspace: None,
            opportunity_key: key.map(str::to_owned),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: vec!["方案 A".into()],
            commit_sha: None,
        };
        let first = access_1.execute(&proposal(None, "等待状态方案预览")).await.unwrap();
        assert_eq!(first["status"], "published");
        for access in [&access_2, &access_1] {
            let duplicate = access.execute(&proposal(None, "同一工作项")).await.unwrap();
            assert_eq!(duplicate["status"], "duplicate_skipped");
            assert_eq!(duplicate["opportunity_key"], opp_key);
            assert_eq!(duplicate["existing_item"]["id"], first["item"]["id"]);
        }
        let active = store.list_active_autonomous_items().await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].title, "等待状态方案预览");

        let left = proposal(Some("open_todo:other"), "另一个议题");
        let right = proposal(Some(" open_todo:other "), "同一议题的另一个标题");
        let (left, right) = tokio::join!(access_1.execute(&left), access_2.execute(&right));
        let (left, right) = (left.unwrap(), right.unwrap());
        let (published, skipped) = if left["status"] == "published" {
            (left, right)
        } else {
            (right, left)
        };
        assert_eq!(published["status"], "published");
        assert_eq!(skipped["status"], "duplicate_skipped");
        assert_eq!(skipped["existing_item"], published["item"]);
        assert_eq!(store.list_active_autonomous_items().await.unwrap().len(), 2);

        // Verification must see the initial write, before another reader can
        // acknowledge it. Failed verification must not leave a visible card.
        sqlx::query(
            "CREATE TRIGGER corrupt_publication AFTER INSERT ON autonomous_items
             BEGIN UPDATE autonomous_items SET body=json_set(body,'$.title','changed') WHERE id=NEW.id; END",
        ).execute(&store.pool).await.unwrap();
        let failed = access_1.execute(&proposal(Some("open_todo:third"), "写入校验")).await;
        assert!(failed.is_err());
        assert_eq!(store.list_active_autonomous_items().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn autonomous_publish_item_skips_done_for_promoted_and_sidebar_tasks_but_allows_silent_background() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_str().unwrap().to_owned();
        let store = Store::open(dir.path().join("done-gate.db")).await.unwrap();

        // 1. Regular user sidebar task must not publish a Launchpad `done` card.
        let regular_task = store
            .queue_task("Fix minor bug".into(), &workspace, true)
            .await
            .unwrap();
        let regular_agent = store.agents(regular_task).await.unwrap()[0].id;
        let regular_access = ConversationAccess {
            store: &store,
            current: regular_task,
            agent: regular_agent,
            dispatch: None,
        };
        let regular_res = regular_access
            .execute(&ConversationAction::AutonomousPublishItem {
                kind: polaris_core::AutonomousItemKind::Done,
                title: "Regular done".into(),
                summary: "Should stay in sidebar".into(),
                workspace: None,
                opportunity_key: None,
                cost_summary: None,
                preview_artifact_id: None,
                preview_html: None,
                quick_replies: vec![],
                commit_sha: None,
            })
            .await
            .unwrap();
        assert_eq!(regular_res["status"], "skipped_sidebar_task");
        assert!(store.list_active_autonomous_items().await.unwrap().is_empty());

        // 2. Pure silent background autonomous task IS allowed to publish a quiet `done` item.
        let silent_task = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-silent-done",
                "[AUTONOMOUS_CYCLE]\nSilent hygiene".into(),
                &workspace,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions {
                    kind: Some(crate::autonomous::AUTONOMOUS_KIND_CYCLE),
                    category: Some("open_todo"),
                    opportunity_key: Some("open_todo:silent-1"),
                    initial_title: None,
                    display_goal: Some(""),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let silent_agent = store.agents(silent_task).await.unwrap()[0].id;
        let silent_access = ConversationAccess {
            store: &store,
            current: silent_task,
            agent: silent_agent,
            dispatch: None,
        };
        let silent_res = silent_access
            .execute(&ConversationAction::AutonomousPublishItem {
                kind: polaris_core::AutonomousItemKind::Done,
                title: "Fixed flaky test".into(),
                summary: "Verified with cargo test".into(),
                workspace: None,
                opportunity_key: None,
                cost_summary: None,
                preview_artifact_id: None,
                preview_html: None,
                quick_replies: vec![],
                commit_sha: Some("abc1234".into()),
            })
            .await
            .unwrap();
        assert_eq!(silent_res["status"], "published");
        assert_eq!(store.list_active_autonomous_items().await.unwrap().len(), 1);

        // 3. Once an autonomous task is promoted to the sidebar (e.g. user accepted a Preview),
        // publishing a `done` card is skipped to avoid duplicate strong notifications.
        assert!(store.promote_autonomous_task(silent_task).await.unwrap());
        let promoted_res = silent_access
            .execute(&ConversationAction::AutonomousPublishItem {
                kind: polaris_core::AutonomousItemKind::Done,
                title: "Promoted completion".into(),
                summary: "Already visible in sidebar".into(),
                workspace: None,
                opportunity_key: Some("open_todo:promoted-2".into()),
                cost_summary: None,
                preview_artifact_id: None,
                preview_html: None,
                quick_replies: vec![],
                commit_sha: None,
            })
            .await
            .unwrap();
        assert_eq!(promoted_res["status"], "skipped_sidebar_task");
        assert_eq!(store.list_active_autonomous_items().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn autonomous_set_long_term_task_and_probe_workspace_surface_long_term_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("project-alpha");
        std::fs::create_dir_all(&ws).unwrap();
        let workspace = ws.canonicalize().unwrap().to_string_lossy().into_owned();
        let store = Store::open(dir.path().join("state.db")).await.unwrap();

        let task = store
            .create_submitted_task(
                TaskId::new(),
                "digest-lt-self",
                "灰度优化记忆召回评分并观察长期效果".into(),
                &workspace,
                true,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
            )
            .await
            .unwrap();
        let agent = store.agents(task).await.unwrap()[0].id;
        let access = ConversationAccess {
            store: &store,
            current: task,
            agent,
            dispatch: None,
        };

        // 1. Task model automatically triggers long-term tracking on its own task (task_id omitted).
        let enabled = access
            .execute(&ConversationAction::AutonomousSetLongTermTask {
                enabled: true,
                focus: Some("已上线召回权重调整，巡查时需跟踪 3 天内的命中率与反馈变化".into()),
                task_id: None,
            })
            .await
            .unwrap();
        assert_eq!(enabled["status"], "updated");
        assert_eq!(enabled["enabled"], true);
        assert_eq!(enabled["verified"], true);
        assert_eq!(
            enabled["long_term"]["focus"],
            "已上线召回权重调整，巡查时需跟踪 3 天内的命中率与反馈变化"
        );

        let summaries = store.list_task_summaries().await.unwrap();
        let row = summaries.iter().find(|r| r.id == task).unwrap();
        assert_eq!(
            row.long_term.as_ref().map(|lt| lt.focus.as_str()),
            Some("已上线召回权重调整，巡查时需跟踪 3 天内的命中率与反馈变化")
        );

        // 2. Global patrol hub cycle probes workspace and sees the active long-term task.
        let hub_dir = store.ensure_autonomous_hub_dir().await.unwrap();
        let hub_ws = hub_dir.to_string_lossy().into_owned();
        let patrol_task = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-lt-patrol",
                "[AUTONOMOUS_CYCLE]\nGlobal patrol".into(),
                &hub_ws,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions {
                    kind: Some(crate::autonomous::AUTONOMOUS_KIND_CYCLE),
                    category: Some("global_patrol"),
                    opportunity_key: None,
                    initial_title: None,
                    display_goal: Some(""),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let patrol_agent = store.agents(patrol_task).await.unwrap()[0].id;
        let patrol_access = ConversationAccess {
            store: &store,
            current: patrol_task,
            agent: patrol_agent,
            dispatch: None,
        };

        // Hub cycle itself cannot be marked long-term.
        let hub_err = patrol_access
            .execute(&ConversationAction::AutonomousSetLongTermTask {
                enabled: true,
                focus: Some("不应允许巡查自身设为长期任务".into()),
                task_id: None,
            })
            .await
            .unwrap_err();
        assert!(hub_err.to_string().contains("中立巡查任务本身不能设为长期任务"));

        // Workspace probe surfaces the long-term task details.
        let probe = patrol_access
            .execute(&ConversationAction::AutonomousProbeWorkspace {
                workspace: workspace.clone(),
                mode: crate::autonomous::WorkspaceProbeMode::Overview,
                path: None,
                pattern: None,
                offset: 0,
                max_bytes: None,
            })
            .await
            .unwrap();
        let lt_list = probe["long_term_tasks"].as_array().unwrap();
        assert_eq!(lt_list.len(), 1);
        assert_eq!(lt_list[0]["task_id"], task.to_string());
        assert_eq!(
            lt_list[0]["focus"],
            "已上线召回权重调整，巡查时需跟踪 3 天内的命中率与反馈变化"
        );

        // 3. Patrol updates focus and later concludes tracking on the target task via task_id.
        let updated = patrol_access
            .execute(&ConversationAction::AutonomousSetLongTermTask {
                enabled: true,
                focus: Some("第 2 天巡查：命中率提升 8%，再观察 24 小时确认稳定".into()),
                task_id: Some(task),
            })
            .await
            .unwrap();
        assert_eq!(
            updated["long_term"]["focus"],
            "第 2 天巡查：命中率提升 8%，再观察 24 小时确认稳定"
        );

        let cleared = patrol_access
            .execute(&ConversationAction::AutonomousSetLongTermTask {
                enabled: false,
                focus: None,
                task_id: Some(task),
            })
            .await
            .unwrap();
        assert_eq!(cleared["enabled"], false);
        assert!(cleared["long_term"].is_null());
        assert!(store.task_long_term(task).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn owned_tasks_paginates_within_room_and_prioritizes_active_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("project");
        std::fs::create_dir_all(&ws).unwrap();
        let workspace = ws.canonicalize().unwrap().to_string_lossy().into_owned();
        let store = Store::open(dir.path().join("owned-page.db")).await.unwrap();

        let parent = store
            .queue_task("parent".into(), &workspace, false)
            .await
            .unwrap();
        store
            .set_task_status(parent, TaskStatus::Running)
            .await
            .unwrap();
        let mut parent_node = store.agents(parent).await.unwrap().remove(0);
        parent_node.status = polaris_core::AgentStatus::Running;
        store.put_agent(&parent_node).await.unwrap();
        let parent_agent = parent_node.id;
        let owner = TaskOwner {
            task_id: parent,
            agent_id: parent_agent,
        };

        // Create 12 completed historical owned tasks and 1 active running task.
        for i in 0..12 {
            let child = store
                .queue_owned_task(
                    TaskId::new(),
                    owner,
                    format!("old task {i}"),
                    &workspace,
                    false,
                )
                .await
                .unwrap();
            sqlx::query("UPDATE tasks SET title = ? WHERE id = ?")
                .bind(format!("Finished child #{i}"))
                .bind(child.to_string())
                .execute(&store.pool)
                .await
                .unwrap();
            store
                .set_task_status(child, TaskStatus::Succeeded)
                .await
                .unwrap();
        }
        let active_child = store
            .queue_owned_task(
                TaskId::new(),
                owner,
                "active child".into(),
                &workspace,
                false,
            )
            .await
            .unwrap();
        sqlx::query("UPDATE tasks SET title = ? WHERE id = ?")
            .bind("Running child")
            .bind(active_child.to_string())
            .execute(&store.pool)
            .await
            .unwrap();
        store
            .set_task_status(active_child, TaskStatus::Running)
            .await
            .unwrap();

        let access = ConversationAccess {
            store: &store,
            current: parent,
            agent: parent_agent,
            dispatch: None,
        };

        // Tight room (~350 bytes) previously failed with pagination metadata overflow.
        let tight = access
            .execute_with_room(&ConversationAction::OwnedTasks, 350)
            .await
            .unwrap();
        assert!(tight.to_string().len() <= 350);
        let returned = tight["tasks"].as_array().unwrap();
        assert!(!returned.is_empty());
        assert!(returned.len() < 13);
        assert_eq!(returned[0]["task_id"], active_child.to_string());
        assert_eq!(tight["next_offset"], json!(returned.len() as u64));

        // Large room returns all 13 tasks with null next_offset.
        let full = access
            .execute_with_room(&ConversationAction::OwnedTasks, 32 * 1024)
            .await
            .unwrap();
        assert_eq!(full["tasks"].as_array().unwrap().len(), 13);
        assert!(full["next_offset"].is_null());
    }

    #[tokio::test]
    async fn conversation_send_enforces_size_project_archive_cycle_and_status_guards() {
        let dir = tempfile::tempdir().unwrap();
        let proj_a = dir.path().join("proj-a");
        let proj_b = dir.path().join("proj-b");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();
        let ws_a = proj_a.canonicalize().unwrap().to_string_lossy().into_owned();
        let ws_b = proj_b.canonicalize().unwrap().to_string_lossy().into_owned();
        let store = Store::open(dir.path().join("send-guard.db")).await.unwrap();

        let sender = store.queue_task("sender".into(), &ws_a, false).await.unwrap();
        let sender_agent = store.agents(sender).await.unwrap()[0].id;
        let dispatch = |_: TaskId, _: TaskDispatch| {};
        let access = ConversationAccess {
            store: &store,
            current: sender,
            agent: sender_agent,
            dispatch: Some(&dispatch),
        };

        let active_peer = store.queue_task("peer".into(), &ws_a, false).await.unwrap();
        store
            .set_task_status(active_peer, TaskStatus::Running)
            .await
            .unwrap();

        // 1. Oversized content rejected.
        let oversized = "x".repeat(MAX_CONVERSATION_SEND_BYTES + 1);
        let err = access
            .execute(&ConversationAction::Send {
                task_id: active_peer,
                recipient: None,
                content: oversized,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("字节"));

        // 2. Cross-project target rejected.
        let other_proj = store.queue_task("other".into(), &ws_b, false).await.unwrap();
        store
            .set_task_status(other_proj, TaskStatus::Running)
            .await
            .unwrap();
        let cross_err = access
            .execute(&ConversationAction::Send {
                task_id: other_proj,
                recipient: None,
                content: "cross project".into(),
            })
            .await
            .unwrap_err();
        assert!(cross_err.to_string().contains("同一项目"));

        // 3. Archived target rejected.
        let archived = store.queue_task("archived".into(), &ws_a, false).await.unwrap();
        store
            .set_task_status(archived, TaskStatus::Running)
            .await
            .unwrap();
        sqlx::query("INSERT INTO task_archives(task_id, archived_at) VALUES(?, '2026-01-01T00:00:00Z')")
            .bind(archived.to_string())
            .execute(&store.pool)
            .await
            .unwrap();
        let arch_err = access
            .execute(&ConversationAction::Send {
                task_id: archived,
                recipient: None,
                content: "wake archived".into(),
            })
            .await
            .unwrap_err();
        assert!(arch_err.to_string().contains("归档"));

        // 4. Unpromoted background autonomous cycle rejected.
        let cycle = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-send-cycle",
                "[AUTONOMOUS_CYCLE]\npatrol".into(),
                &ws_a,
                false,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions {
                    kind: Some(crate::autonomous::AUTONOMOUS_KIND_CYCLE),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let cycle_err = access
            .execute(&ConversationAction::Send {
                task_id: cycle,
                recipient: None,
                content: "ping cycle".into(),
            })
            .await
            .unwrap_err();
        assert!(cycle_err.to_string().contains("后台巡检周期"));

        // 5. Terminal historical task rejected.
        let finished = store.queue_task("done".into(), &ws_a, false).await.unwrap();
        store
            .set_task_status(finished, TaskStatus::Succeeded)
            .await
            .unwrap();
        let done_err = access
            .execute(&ConversationAction::Send {
                task_id: finished,
                recipient: None,
                content: "wake finished".into(),
            })
            .await
            .unwrap_err();
        assert!(done_err.to_string().contains("终结"));

        // 6. Active same-project non-archived peer succeeds.
        let ok = access
            .execute(&ConversationAction::Send {
                task_id: active_peer,
                recipient: None,
                content: "coordinate rebuild".into(),
            })
            .await
            .unwrap();
        assert_eq!(ok["status"], "queued");
    }

    #[tokio::test]
    async fn start_task_rejects_blank_goal_polaris_home_and_ignored_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let polaris_dir = dir.path().join("polaris-data");
        std::fs::create_dir_all(&polaris_dir).unwrap();
        let store = Store::open(polaris_dir.join("state.db")).await.unwrap();
        let creds_dir = store.credentials_dir.clone();
        std::fs::create_dir_all(&creds_dir).unwrap();
        let hub_dir = store.ensure_autonomous_hub_dir().await.unwrap();

        let valid_ws = dir.path().join("valid-project");
        let ignored_ws = dir.path().join("ignored-project");
        let ignored_sub = ignored_ws.join("nested");
        std::fs::create_dir_all(&valid_ws).unwrap();
        std::fs::create_dir_all(&ignored_sub).unwrap();

        store
            .set_autonomous_workspace_policy(
                &ignored_ws.to_string_lossy(),
                crate::autonomous::AutonomousWorkspaceStatus::Ignored,
                "fixture",
                "user",
            )
            .await
            .unwrap();

        let parent = store
            .queue_task("root".into(), &valid_ws.to_string_lossy(), false)
            .await
            .unwrap();
        store
            .set_task_status(parent, TaskStatus::Running)
            .await
            .unwrap();
        let mut parent_node = store.agents(parent).await.unwrap().remove(0);
        parent_node.status = polaris_core::AgentStatus::Running;
        store.put_agent(&parent_node).await.unwrap();
        let agent = parent_node.id;
        let dispatch = |_: TaskId, _: TaskDispatch| {};
        let access = ConversationAccess {
            store: &store,
            current: parent,
            agent,
            dispatch: Some(&dispatch),
        };

        // Blank goal rejected.
        let blank_err = access
            .execute(&ConversationAction::StartTask {
                request_id: TaskId::new(),
                goal: "   \n\t  ".into(),
                workspace: valid_ws.to_string_lossy().into_owned(),
                use_memory: false,
            })
            .await
            .unwrap_err();
        assert!(blank_err.to_string().contains("目标不能为空"));

        // Credentials dir and autonomous hub dir rejected.
        for blocked in [&creds_dir, &hub_dir] {
            let err = access
                .execute(&ConversationAction::StartTask {
                    request_id: TaskId::new(),
                    goal: "inspect secrets".into(),
                    workspace: blocked.to_string_lossy().into_owned(),
                    use_memory: false,
                })
                .await
                .unwrap_err();
            assert!(err.to_string().contains("Polaris"));
        }

        // Ignored workspace and its subdirectory rejected.
        for blocked in [&ignored_ws, &ignored_sub] {
            let err = access
                .execute(&ConversationAction::StartTask {
                    request_id: TaskId::new(),
                    goal: "run in ignored".into(),
                    workspace: blocked.to_string_lossy().into_owned(),
                    use_memory: false,
                })
                .await
                .unwrap_err();
            assert!(err.to_string().contains("ignored"));
        }

        // Valid workspace with non-empty goal succeeds.
        let started = access
            .execute(&ConversationAction::StartTask {
                request_id: TaskId::new(),
                goal: "run tests".into(),
                workspace: valid_ws.to_string_lossy().into_owned(),
                use_memory: false,
            })
            .await
            .unwrap();
        assert_eq!(started["status"], "pending");
    }

    #[tokio::test]
    async fn ordinary_task_cannot_cross_update_long_term_task_but_can_update_self() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("project");
        std::fs::create_dir_all(&ws).unwrap();
        let workspace = ws.canonicalize().unwrap().to_string_lossy().into_owned();
        let store = Store::open(dir.path().join("lt-guard.db")).await.unwrap();

        let task_a = store.queue_task("task a".into(), &workspace, false).await.unwrap();
        let task_b = store.queue_task("task b".into(), &workspace, false).await.unwrap();
        let root_a = store.agents(task_a).await.unwrap().remove(0);

        let access_a = ConversationAccess {
            store: &store,
            current: task_a,
            agent: root_a.id,
            dispatch: None,
        };

        // Explicit self target succeeds.
        let ok = access_a
            .execute(&ConversationAction::AutonomousSetLongTermTask {
                enabled: true,
                focus: Some("self monitoring".into()),
                task_id: Some(task_a),
            })
            .await
            .unwrap();
        assert_eq!(ok["enabled"], true);

        // Cross-task target from ordinary session is rejected.
        let err = access_a
            .execute(&ConversationAction::AutonomousSetLongTermTask {
                enabled: true,
                focus: Some("hijack other task".into()),
                task_id: Some(task_b),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("自主巡检上下文"));

        // Non-root worker cannot set long-term state even for its own task.
        let worker = AgentId::new();
        store
            .put_agent(&polaris_core::AgentNode {
                id: worker,
                parent_id: Some(root_a.id),
                role: polaris_core::AgentRole::Executor,
                ..root_a
            })
            .await
            .unwrap();
        let worker_access = ConversationAccess {
            store: &store,
            current: task_a,
            agent: worker,
            dispatch: None,
        };
        assert!(worker_access
            .execute(&ConversationAction::AutonomousSetLongTermTask {
                enabled: true,
                focus: Some("worker attempt".into()),
                task_id: None,
            })
            .await
            .is_err());
    }

    #[tokio::test]
    async fn autonomous_resolve_item_enforces_root_workspace_and_patrol_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let ws_a = dir.path().join("project-a");
        let ws_b = dir.path().join("project-b");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let ws_a_s = ws_a.canonicalize().unwrap().to_string_lossy().into_owned();
        let ws_b_s = ws_b.canonicalize().unwrap().to_string_lossy().into_owned();
        let store = Store::open(dir.path().join("resolve-guard.db")).await.unwrap();

        let task_a = store.queue_task("task a".into(), &ws_a_s, false).await.unwrap();
        let root_a = store.agents(task_a).await.unwrap().remove(0);

        let now = chrono::Utc::now();
        let card_a = polaris_core::AutonomousItem {
            id: uuid::Uuid::new_v4(),
            kind: polaris_core::AutonomousItemKind::Preview,
            status: polaris_core::AutonomousItemStatus::Active,
            workspace: Some(ws_a_s.clone()),
            task_id: None,
            title: "Project A stale preview".into(),
            summary: "Already implemented".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: vec![],
            commit_sha: None,
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        let card_b = polaris_core::AutonomousItem {
            id: uuid::Uuid::new_v4(),
            workspace: Some(ws_b_s.clone()),
            title: "Project B stale preview".into(),
            ..card_a.clone()
        };
        store.put_autonomous_item(&card_a).await.unwrap();
        store.put_autonomous_item(&card_b).await.unwrap();

        // Subagent (non-root Executor) is rejected even in the same project.
        let worker = AgentId::new();
        store
            .put_agent(&polaris_core::AgentNode {
                id: worker,
                parent_id: Some(root_a.id),
                role: polaris_core::AgentRole::Executor,
                ..root_a.clone()
            })
            .await
            .unwrap();
        let worker_access = ConversationAccess {
            store: &store,
            current: task_a,
            agent: worker,
            dispatch: None,
        };
        let err = worker_access
            .execute(&ConversationAction::AutonomousResolveItem {
                item_id: card_a.id,
                reason: "worker trying to close".into(),
                evidence: Some("source verified".into()),
                commit_sha: None,
                superseded_by_task_id: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("根助理"));

        let root_a_access = ConversationAccess {
            store: &store,
            current: task_a,
            agent: root_a.id,
            dispatch: None,
        };

        // Non-patrol root assistant cannot close another project's card.
        let cross_err = root_a_access
            .execute(&ConversationAction::AutonomousResolveItem {
                item_id: card_b.id,
                reason: "cross project attempt".into(),
                evidence: Some("verified".into()),
                commit_sha: None,
                superseded_by_task_id: None,
            })
            .await
            .unwrap_err();
        assert!(cross_err.to_string().contains("当前项目"));

        // Non-patrol root assistant CAN close its own project's card with reason + evidence.
        let res_a = root_a_access
            .execute(&ConversationAction::AutonomousResolveItem {
                item_id: card_a.id,
                reason: "用户确认该建议已在主线落地".into(),
                evidence: Some("经核验主线提交已覆盖此改动".into()),
                commit_sha: Some("1234567".into()),
                superseded_by_task_id: None,
            })
            .await
            .unwrap();
        assert_eq!(res_a["status"], "superseded");
        assert_eq!(res_a["verified"], true);
        let stored_a = store.get_autonomous_item(card_a.id).await.unwrap().unwrap();
        assert_eq!(stored_a.status, polaris_core::AutonomousItemStatus::Superseded);
        assert_eq!(
            stored_a.resolution.as_ref().unwrap().resolved_by_task_id,
            Some(task_a)
        );
        assert!(store
            .list_recent_autonomous_feedback(0, 10)
            .await
            .unwrap()
            .is_empty());

        // Autonomous patrol root assistant CAN close cards across workspaces.
        let hub = store.ensure_autonomous_hub_dir().await.unwrap();
        let patrol_task = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "patrol-resolve-digest",
                "[AUTONOMOUS_CYCLE]\npatrol".into(),
                hub.to_str().unwrap(),
                false,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions::global_patrol(None),
            )
            .await
            .unwrap();
        let patrol_root = store.agents(patrol_task).await.unwrap().remove(0);
        let patrol_access = ConversationAccess {
            store: &store,
            current: patrol_task,
            agent: patrol_root.id,
            dispatch: None,
        };
        let res_b = patrol_access
            .execute(&ConversationAction::AutonomousResolveItem {
                item_id: card_b.id,
                reason: "巡查核验到该提案已被新任务实现".into(),
                evidence: None,
                commit_sha: None,
                superseded_by_task_id: Some(task_a),
            })
            .await
            .unwrap();
        assert_eq!(res_b["status"], "superseded");
        assert_eq!(res_b["verified"], true);
        let stored_b = store.get_autonomous_item(card_b.id).await.unwrap().unwrap();
        assert_eq!(stored_b.status, polaris_core::AutonomousItemStatus::Superseded);
        assert_eq!(
            stored_b.resolution.as_ref().unwrap().superseded_by_task_id,
            Some(task_a)
        );
        assert_eq!(
            stored_b.resolution.as_ref().unwrap().resolved_by_task_id,
            Some(patrol_task)
        );
        assert!(store
            .list_recent_autonomous_feedback(0, 10)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn start_task_blocks_same_workspace_nesting_for_background_patrol_but_allows_other_projects_and_hub() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("patrol-start-guard.db")).await.unwrap();
        let hub_dir = store.ensure_autonomous_hub_dir().await.unwrap();
        let project_a = dir.path().join("project-a");
        let project_b = dir.path().join("project-b");
        std::fs::create_dir_all(&project_a).unwrap();
        std::fs::create_dir_all(&project_b).unwrap();
        let project_a_canon = std::fs::canonicalize(&project_a).unwrap();
        let project_b_canon = std::fs::canonicalize(&project_b).unwrap();

        #[cfg(unix)]
        let project_a_alias = {
            let link = dir.path().join("project-a-link");
            std::os::unix::fs::symlink(&project_a_canon, &link).unwrap();
            link
        };

        // 1. Unpromoted background patrol running directly in project A.
        let direct_patrol = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "patrol-direct-a",
                "[AUTONOMOUS_CYCLE]\nDirect patrol in project A".into(),
                &project_a_canon.to_string_lossy(),
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions::global_patrol(None),
            )
            .await
            .unwrap();
        let mut root_a = store.agents(direct_patrol).await.unwrap().remove(0);
        root_a.status = polaris_core::AgentStatus::Running;
        store.put_agent(&root_a).await.unwrap();
        let dispatch = |_: TaskId, _: TaskDispatch| {};
        let direct_access = ConversationAccess {
            store: &store,
            current: direct_patrol,
            agent: root_a.id,
            dispatch: Some(&dispatch),
        };

        // Same canonical workspace rejected with clear direct-execution guidance.
        let same_err = direct_access
            .execute(&ConversationAction::StartTask {
                request_id: TaskId::new(),
                goal: "redundant nested task in project A".into(),
                workspace: project_a.to_string_lossy().into_owned(),
                use_memory: true,
            })
            .await
            .unwrap_err();
        assert!(same_err.to_string().contains("conversation_start_task"));
        assert!(same_err.to_string().contains("当前工作区"));

        #[cfg(unix)]
        {
            let alias_err = direct_access
                .execute(&ConversationAction::StartTask {
                    request_id: TaskId::new(),
                    goal: "redundant nested task via symlink".into(),
                    workspace: project_a_alias.to_string_lossy().into_owned(),
                    use_memory: true,
                })
                .await
                .unwrap_err();
            assert!(alias_err.to_string().contains("conversation_start_task"));
        }

        // Different project workspace is still allowed.
        let cross_ok = direct_access
            .execute(&ConversationAction::StartTask {
                request_id: TaskId::new(),
                goal: "cross-project follow-up in project B".into(),
                workspace: project_b_canon.to_string_lossy().into_owned(),
                use_memory: true,
            })
            .await
            .unwrap();
        assert!(cross_ok["task_id"].as_str().is_some());

        // 2. Neutral hub fallback patrol is still allowed to dispatch into project A.
        let hub_patrol = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "patrol-hub-fallback",
                "[AUTONOMOUS_CYCLE]\nHub fallback patrol".into(),
                &hub_dir.to_string_lossy(),
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions::global_patrol(None),
            )
            .await
            .unwrap();
        let mut hub_root = store.agents(hub_patrol).await.unwrap().remove(0);
        hub_root.status = polaris_core::AgentStatus::Running;
        store.put_agent(&hub_root).await.unwrap();
        let hub_access = ConversationAccess {
            store: &store,
            current: hub_patrol,
            agent: hub_root.id,
            dispatch: Some(&dispatch),
        };
        let hub_dispatch = hub_access
            .execute(&ConversationAction::StartTask {
                request_id: TaskId::new(),
                goal: "dispatch from neutral hub".into(),
                workspace: project_a_canon.to_string_lossy().into_owned(),
                use_memory: true,
            })
            .await
            .unwrap();
        assert!(hub_dispatch["task_id"].as_str().is_some());

        // 3. Once promoted into a regular user conversation, same-workspace StartTask is allowed again.
        store.promote_autonomous_task(direct_patrol).await.unwrap();
        let promoted_ok = direct_access
            .execute(&ConversationAction::StartTask {
                request_id: TaskId::new(),
                goal: "user-requested parallel task in project A".into(),
                workspace: project_a_canon.to_string_lossy().into_owned(),
                use_memory: false,
            })
            .await
            .unwrap();
        assert!(promoted_ok["task_id"].as_str().is_some());
    }

    #[tokio::test]
    async fn direct_project_patrol_reads_cross_project_shortlist_todos_readonly_and_edits_own_project_todos() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("patrol-direct-todos.db")).await.unwrap();
        let project_a = dir.path().join("project-a");
        let project_b = dir.path().join("project-b");
        std::fs::create_dir_all(&project_a).unwrap();
        std::fs::create_dir_all(&project_b).unwrap();
        let project_a_s = std::fs::canonicalize(&project_a).unwrap().to_string_lossy().into_owned();
        let project_b_s = std::fs::canonicalize(&project_b).unwrap().to_string_lossy().into_owned();

        let own_todo = store
            .create_project_todo(polaris_core::ProjectTodo {
                id: uuid::Uuid::new_v4(),
                title: "Project A todo".into(),
                description: "Editable in current project".into(),
                workspace: project_a_s.clone(),
                source: None,
                closed: false,
            })
            .await
            .unwrap();
        let shortlisted_b = store
            .create_project_todo(polaris_core::ProjectTodo {
                id: uuid::Uuid::new_v4(),
                title: "Project B shortlisted todo".into(),
                description: "Cross-project details".into(),
                workspace: project_b_s.clone(),
                source: None,
                closed: false,
            })
            .await
            .unwrap();
        let unlisted_b = store
            .create_project_todo(polaris_core::ProjectTodo {
                id: uuid::Uuid::new_v4(),
                title: "Project B unlisted todo".into(),
                description: "Should stay inaccessible".into(),
                workspace: project_b_s,
                source: None,
                closed: false,
            })
            .await
            .unwrap();

        let patrol = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "direct-patrol-todos",
                "[AUTONOMOUS_CYCLE]\nDirect patrol in project A".into(),
                &project_a_s,
                true,
                false,
                TaskStatus::Running,
                crate::store::InitialImages::Pasted(&[]),
                None,
                crate::autonomous::AutonomousTaskOptions {
                    patrol_todos: &[own_todo.id, shortlisted_b.id],
                    ..crate::autonomous::AutonomousTaskOptions::global_patrol(None)
                },
            )
            .await
            .unwrap();
        let root = store.agents(patrol).await.unwrap().remove(0);
        let access = ConversationAccess {
            store: &store,
            current: patrol,
            agent: root.id,
            dispatch: None,
        };

        // Own project todo: full read + write (no patrol_read_only flag).
        let own_read = access
            .execute(&ConversationAction::GetTodo { id: own_todo.id })
            .await
            .unwrap();
        assert_eq!(own_read["todo"]["description"], "Editable in current project");
        assert!(own_read.get("patrol_read_only").is_none());
        let own_updated = access
            .execute(&ConversationAction::UpdateTodo {
                id: own_todo.id,
                title: "Project A todo".into(),
                description: "Completed directly".into(),
                closed: true,
            })
            .await
            .unwrap();
        assert_eq!(own_updated["todo"]["closed"], true);

        // Cross-project shortlisted todo: readable as patrol_read_only, NOT writable.
        let cross_read = access
            .execute(&ConversationAction::GetTodo { id: shortlisted_b.id })
            .await
            .unwrap();
        assert_eq!(cross_read["todo"]["description"], "Cross-project details");
        assert_eq!(cross_read["patrol_read_only"], true);
        assert!(access
            .execute(&ConversationAction::UpdateTodo {
                id: shortlisted_b.id,
                title: "Project B shortlisted todo".into(),
                description: "Cannot mutate cross-project".into(),
                closed: true,
            })
            .await
            .is_err());

        // Cross-project unlisted todo: denied.
        assert!(access
            .execute(&ConversationAction::GetTodo { id: unlisted_b.id })
            .await
            .is_err());
    }
}
