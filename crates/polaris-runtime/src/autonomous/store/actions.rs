//! A card decision, its feedback and the corresponding message or new task
//! share one write transaction. A failed submission leaves the card actionable.

use chrono::Utc;
use polaris_core::{
    AutonomousFeedbackKind as Action, AutonomousItem, AutonomousItemKind,
    AutonomousItemResolution, AutonomousItemStatus as Status, ChatQuote, ChatQuoteSource, TaskId,
};
use sqlx::{Sqlite, Transaction};
use uuid::Uuid;

use super::{feedback_str, status_str};
use crate::store::{Result, Store, StoreError};

const MAX_RESOLUTION_REASON_CHARS: usize = 500;
const MAX_RESOLUTION_EVIDENCE_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, Default)]
pub struct ResolveAutonomousItemInput {
    pub reason: String,
    pub evidence: Option<String>,
    pub commit_sha: Option<String>,
    pub superseded_by_task_id: Option<TaskId>,
    pub resolved_by_task_id: Option<TaskId>,
}

#[derive(Debug, Clone, Copy)]
pub enum CardResponse {
    Accept(Uuid),
    Reply(Uuid),
}

impl CardResponse {
    fn identity(self) -> (Uuid, Action) {
        match self {
            Self::Accept(id) => (id, Action::Accept),
            Self::Reply(id) => (id, Action::Reply),
        }
    }

    /// Two questions can have identical quick replies in the same conversation.
    /// Bind a retry to the original card and action, independent of later edits.
    pub(crate) async fn matches_receipt(
        self,
        tx: &mut Transaction<'_, Sqlite>,
        quote: Option<&ChatQuote>,
    ) -> Result<bool> {
        let (id, action) = self.identity();
        let source = ChatQuoteSource::AutonomousItem { item_id: id };
        if quote.map(|q| &q.source) != Some(&source) {
            return Ok(false);
        }
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM autonomous_feedback WHERE item_id=? AND kind=?)",
        )
        .bind(id.to_string())
        .bind(feedback_str(action))
        .fetch_one(&mut **tx)
        .await?)
    }

    pub(crate) async fn record(
        self,
        tx: &mut Transaction<'_, Sqlite>,
        conversation: Option<TaskId>,
    ) -> Result<AutonomousItem> {
        let (id, action) = self.identity();
        let item = apply_in_tx(tx, id, action).await?;
        if conversation.is_some() && conversation != item.task_id {
            return Err(StoreError::Invalid("这张卡片属于其他对话".into()));
        }
        Ok(item)
    }
}

impl Store {
    /// Only quote the public card heading and a bounded excerpt. Never copy
    /// the publishing tool receipt, preview markup, or absolute workspace.
    pub fn autonomous_card_quote(&self, item: &AutonomousItem) -> ChatQuote {
        let mut text = item.title.trim().to_owned();
        // Workspace labels are display data. Do not access the filesystem
        // (possibly a disconnected volume) during the write transaction.
        let project = item.workspace.as_deref().and_then(|workspace| {
            let path = workspace.trim().trim_end_matches(['/', '\\']);
            let name = path.rsplit(['/', '\\']).next()?;
            (!name.is_empty() && !name.chars().any(char::is_control)).then_some((path, name))
        });
        if let Some((_, name)) =
            project.filter(|(path, _)| std::path::Path::new(path) != self.autonomous_hub_dir())
        {
            text.push_str(" · ");
            text.push_str(name);
        }
        if let Some(line) = item
            .summary
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .filter(|line| {
                *line != item.title.trim() && !line.starts_with('<') && !line.starts_with("```")
            })
        {
            text.push('\n');
            text.push_str(line);
        }
        if let Some((path, name)) = project {
            text = text.replace(path, name);
        }
        if let Some((end, _)) = text
            .char_indices()
            .nth(self.tuning().match_excerpt_chars as usize)
        {
            text.truncate(end);
            text.pop();
            text.push('…');
        }
        ChatQuote {
            source: ChatQuoteSource::AutonomousItem { item_id: item.id },
            text,
        }
    }

    /// Actions without a message or task, including acknowledgement of completed work.
    pub async fn act_on_card(&self, id: Uuid, action: Action) -> Result<AutonomousItem> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let item = apply_in_tx(&mut tx, id, action).await?;
        let promoted = match item.task_id {
            Some(task) if action == Action::Accept && item.kind != AutonomousItemKind::Done => {
                Self::promote_autonomous_task_tx(&mut tx, task).await?
            }
            _ => false,
        };
        tx.commit().await?;
        if promoted {
            self.notify_task_metadata();
        }
        self.notify_autonomous_changed();
        Ok(item)
    }

    /// Close an active Launchpad item as `Superseded` with auditable reason and evidence,
    /// without recording negative dismissal feedback into `autonomous_feedback`.
    pub async fn resolve_autonomous_item(
        &self,
        id: Uuid,
        input: ResolveAutonomousItemInput,
    ) -> Result<AutonomousItem> {
        let reason = self.redact(&input.reason).await.trim().to_owned();
        if reason.is_empty()
            || reason.chars().count() > MAX_RESOLUTION_REASON_CHARS
            || reason.chars().any(|c| c.is_control() && c != '\n')
        {
            return Err(StoreError::Invalid(
                "收口原因须为 1–500 字的有效文本".into(),
            ));
        }

        let evidence = match input.evidence {
            Some(raw) => {
                let clean = self.redact(&raw).await.trim().to_owned();
                if clean.is_empty() {
                    None
                } else if clean.len() > MAX_RESOLUTION_EVIDENCE_BYTES
                    || clean
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                {
                    return Err(StoreError::Invalid(
                        "核验依据不能超过 4 KB 且不能包含非法控制字符".into(),
                    ));
                } else {
                    Some(clean)
                }
            }
            None => None,
        };

        let commit_sha = input
            .commit_sha
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if commit_sha
            .as_deref()
            .is_some_and(|sha| !crate::worktree::is_commit_hash(sha))
        {
            return Err(StoreError::Invalid(
                "收口卡片只能关联明确的提交哈希，请勿填写分支名或 HEAD".into(),
            ));
        }

        if evidence.is_none() && commit_sha.is_none() && input.superseded_by_task_id.is_none() {
            return Err(StoreError::Invalid(
                "收口过时卡片需至少提供一项核验依据（evidence、commit_sha 或 superseded_by_task_id）".into(),
            ));
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let raw: String = sqlx::query_scalar("SELECT body FROM autonomous_items WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| StoreError::NotFound("找不到该自主协作卡片".into()))?;
        let mut item: AutonomousItem = serde_json::from_str(&raw)?;
        match item.status {
            Status::Active => {}
            Status::Superseded => {
                return Err(StoreError::Invalid(
                    "该卡片已被收口（superseded），无需重复关闭".into(),
                ));
            }
            other => {
                return Err(StoreError::Invalid(format!(
                    "该卡片已处理（当前状态：{}），仅允许收口 active 状态卡片",
                    status_str(other)
                )));
            }
        }

        let now = Utc::now();
        item.status = Status::Superseded;
        item.unread = false;
        item.updated_at = now;
        item.resolution = Some(AutonomousItemResolution {
            reason,
            evidence,
            commit_sha,
            superseded_by_task_id: input.superseded_by_task_id,
            resolved_by_task_id: input.resolved_by_task_id,
            resolved_at: now,
        });
        let encoded = serde_json::to_string(&item)?;
        sqlx::query(
            "UPDATE autonomous_items SET status = ?, unread = 0, updated_at = ?, body = ? WHERE id = ?",
        )
        .bind(status_str(Status::Superseded))
        .bind(item.updated_at.to_rfc3339())
        .bind(&encoded)
        .bind(item.id.to_string())
        .execute(&mut *tx)
        .await?;

        let readback_raw: Option<String> =
            sqlx::query_scalar("SELECT body FROM autonomous_items WHERE id = ?")
                .bind(item.id.to_string())
                .fetch_optional(&mut *tx)
                .await?;
        let readback = readback_raw
            .as_deref()
            .map(serde_json::from_str::<AutonomousItem>)
            .transpose()?;
        if readback.as_ref() != Some(&item) {
            return Err(StoreError::Invalid("自主协作卡片收口回读不一致".into()));
        }

        tx.commit().await?;
        self.notify_autonomous_changed();
        Ok(item)
    }

    /// A follow-up in a multi-project hub may still concern a previous card,
    /// even if only one other question remains open.
    pub(crate) async fn resolve_direct_card_reply(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        task: TaskId,
    ) -> Result<bool> {
        let cards: Vec<(String, String)> = sqlx::query_as(
            "SELECT i.id, t.workspace FROM autonomous_items i JOIN tasks t ON i.task_id = t.id
             WHERE i.task_id = ? AND i.status = 'active' LIMIT 2",
        )
        .bind(task.to_string())
        .fetch_all(&mut **tx)
        .await?;
        let [(id, workspace)] = cards.as_slice() else {
            return Ok(false);
        };
        if self.is_autonomous_hub_workspace(workspace) {
            return Ok(false);
        }
        let id = Uuid::parse_str(id).map_err(|e| StoreError::Invalid(e.to_string()))?;
        apply_in_tx(tx, id, Action::Reply).await?;
        Ok(true)
    }

    pub(crate) async fn dismiss_task_cards(
        tx: &mut Transaction<'_, Sqlite>,
        task: &str,
    ) -> Result<bool> {
        let rows = sqlx::query_scalar(
            "SELECT body FROM autonomous_items WHERE task_id = ? AND status = 'active'",
        )
        .bind(task)
        .fetch_all(&mut **tx)
        .await?;
        close_cards(tx, rows, Status::Dismissed).await
    }

    pub(super) async fn dismiss_orphan_cards(&self) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let rows = sqlx::query_scalar(
            "SELECT body FROM autonomous_items i
             WHERE status = 'active' AND task_id IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM tasks WHERE id = i.task_id)",
        )
        .fetch_all(&mut *tx)
        .await?;
        close_cards(&mut tx, rows, Status::Dismissed).await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn apply_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: Uuid,
    action: Action,
) -> Result<AutonomousItem> {
    let (raw, key): (String, Option<String>) =
        sqlx::query_as("SELECT body, opportunity_key FROM autonomous_items WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| StoreError::NotFound("找不到该自主协作卡片".into()))?;
    let mut item: AutonomousItem = serde_json::from_str(&raw)?;
    if action == Action::Open && !item.unread {
        return Ok(item);
    }
    if item.status != Status::Active {
        return Err(StoreError::Invalid("该卡片已处理".into()));
    }
    let status = match action {
        Action::Open => Status::Active,
        Action::Dismiss => Status::Dismissed,
        Action::Reply | Action::Accept => Status::Accepted,
        Action::Revert => Status::Reverted,
    };
    save_card(tx, &mut item, status).await?;
    sqlx::query(
        "INSERT INTO autonomous_feedback(item_id, kind, category, workspace, opportunity_key, created_at)
         SELECT id, ?, kind, workspace, opportunity_key, ? FROM autonomous_items WHERE id = ?",
    )
    .bind(feedback_str(action))
    .bind(item.updated_at.timestamp())
    .bind(id.to_string())
    .execute(&mut **tx)
    .await?;

    if let Some(key) =
        key.filter(|key| !key.is_empty() && matches!(status, Status::Accepted | Status::Dismissed))
    {
        let rows = sqlx::query_scalar(
            "SELECT body FROM autonomous_items WHERE status = 'active' AND opportunity_key = ?",
        )
        .bind(key)
        .fetch_all(&mut **tx)
        .await?;
        close_cards(tx, rows, status).await?;
    }
    Ok(item)
}

async fn close_cards(
    tx: &mut Transaction<'_, Sqlite>,
    rows: Vec<String>,
    status: Status,
) -> Result<bool> {
    let changed = !rows.is_empty();
    for raw in rows {
        let mut item = serde_json::from_str(&raw)?;
        save_card(tx, &mut item, status).await?;
    }
    Ok(changed)
}

async fn save_card(
    tx: &mut Transaction<'_, Sqlite>,
    item: &mut AutonomousItem,
    status: Status,
) -> Result<()> {
    item.status = status;
    item.unread = false;
    item.updated_at = Utc::now();
    sqlx::query(
        "UPDATE autonomous_items SET status = ?, unread = 0, updated_at = ?, body = ? WHERE id = ?",
    )
    .bind(status_str(status))
    .bind(item.updated_at.to_rfc3339())
    .bind(serde_json::to_string(item)?)
    .bind(item.id.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(())
}
