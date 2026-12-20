use std::path::Path;

use polaris_core::ProjectTodo;
use uuid::Uuid;

use crate::{
    store::{Result, StoreError},
    Store,
};

fn workspace_key(path: &str) -> Result<String> {
    if path.trim().is_empty() {
        return Err(StoreError::Invalid("请选择项目目录".into()));
    }
    let dir = Path::new(path)
        .canonicalize()
        .map_err(|_| StoreError::Invalid("项目目录不可访问".into()))?;
    if !dir.is_dir() {
        return Err(StoreError::Invalid("项目路径不是目录".into()));
    }
    Ok(dir.to_string_lossy().into_owned())
}

impl Store {
    pub(crate) async fn initialize_todo_schema(&self) -> Result<()> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS project_todos (
            id TEXT PRIMARY KEY, workspace TEXT NOT NULL, created TEXT NOT NULL, body TEXT NOT NULL
        )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS project_todos_workspace ON project_todos(workspace)",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn project_todos(&self, workspace: &str) -> Result<Vec<ProjectTodo>> {
        let workspace = workspace_key(workspace)?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM project_todos WHERE workspace=? ORDER BY rowid DESC",
        )
        .bind(workspace)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|body| Ok(serde_json::from_str(&body)?))
            .collect()
    }

    pub(crate) async fn scoped_project_todo(&self, workspace: &str, id: Uuid) -> Result<Option<ProjectTodo>> {
        let body: Option<String> = sqlx::query_scalar("SELECT body FROM project_todos WHERE id=? AND workspace=?")
            .bind(id.to_string())
            .bind(workspace_key(workspace)?)
            .fetch_optional(&self.pool)
            .await?;
        Ok(body.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub async fn project_todo(&self, id: Uuid) -> Result<ProjectTodo> {
        let body: Option<String> = sqlx::query_scalar("SELECT body FROM project_todos WHERE id=?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        Ok(serde_json::from_str(&body.ok_or_else(|| {
            StoreError::NotFound("待办不存在".into())
        })?)?)
    }

    pub async fn create_project_todo(&self, mut todo: ProjectTodo) -> Result<ProjectTodo> {
        todo.workspace = workspace_key(&todo.workspace)?;
        todo.closed = false;
        normalize(&mut todo)?;
        let id = todo.id.to_string();
        let body = serde_json::to_string(&todo)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing: Option<(String, String)> =
            sqlx::query_as("SELECT created,body FROM project_todos WHERE id=?")
                .bind(&id)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some((created, current)) = existing {
            if created != body {
                return Err(StoreError::Invalid("待办编号已用于其他内容".into()));
            }
            return Ok(serde_json::from_str(&current)?);
        }
        if let Some(source) = &todo.source {
            let task = source.task_id.to_string();
            let from: Option<String> = sqlx::query_scalar("SELECT workspace FROM tasks WHERE id=?")
                .bind(&task)
                .fetch_optional(&mut *tx)
                .await?;
            if from
                .as_deref()
                .and_then(|path| workspace_key(path).ok())
                .as_deref()
                != Some(&todo.workspace)
            {
                return Err(StoreError::Invalid("来源会话不属于此项目".into()));
            }
            if let Some(message) = source.message_id {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM chat_messages WHERE id=? AND task_id=? AND private=0
                     AND (kind IN ('message','handoff','delivery')
                          OR (kind='reply' AND EXISTS(SELECT 1 FROM chat_messages parent
                              WHERE parent.task_id=chat_messages.task_id AND parent.id=chat_messages.reply_to
                                AND parent.sender_type='user' AND parent.kind='message' AND parent.private=0))))",
                )
                    .bind(message.to_string()).bind(&task).fetch_one(&mut *tx).await?;
                if !exists {
                    return Err(StoreError::Invalid("来源消息不存在或不可共享".into()));
                }
            }
        }
        sqlx::query("INSERT INTO project_todos(id,workspace,created,body) VALUES(?,?,?,?)")
            .bind(id)
            .bind(&todo.workspace)
            .bind(&body)
            .bind(&body)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(todo)
    }

    pub async fn update_project_todo(
        &self,
        id: Uuid,
        title: String,
        description: String,
        closed: bool,
    ) -> Result<ProjectTodo> {
        let id = id.to_string();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let body: Option<String> = sqlx::query_scalar("SELECT body FROM project_todos WHERE id=?")
            .bind(&id)
            .fetch_optional(&mut *tx)
            .await?;
        let mut todo: ProjectTodo =
            serde_json::from_str(&body.ok_or_else(|| StoreError::NotFound("待办不存在".into()))?)?;
        todo.title = title;
        todo.description = description;
        todo.closed = closed;
        normalize(&mut todo)?;
        sqlx::query("UPDATE project_todos SET body=? WHERE id=?")
            .bind(serde_json::to_string(&todo)?)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(todo)
    }
}

fn normalize(todo: &mut ProjectTodo) -> Result<()> {
    todo.title = todo.title.trim().to_owned();
    todo.description = todo.description.trim().to_owned();
    if todo.title.is_empty()
        || todo.title.chars().count() > 120
        || todo.title.chars().any(char::is_control)
        || todo.description.len() > 32 * 1024
    {
        return Err(StoreError::Invalid(
            "待办标题须为 1–120 字的单行文字，说明不能超过 32 KB".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::TodoSource;

    #[tokio::test]
    async fn project_todo_survives_reopen_without_creating_a_task() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_str().unwrap();
        let db = dir.path().join("test.db");
        let store = Store::open(&db).await.unwrap();
        let origin = store
            .queue_task("original".into(), workspace, false)
            .await
            .unwrap();
        let todo = ProjectTodo {
            id: Uuid::new_v4(),
            workspace: workspace.into(),
            title: "Follow up".into(),
            description: "Later".into(),
            source: Some(TodoSource {
                task_id: origin,
                message_id: None,
            }),
            closed: false,
        };
        let saved = store.create_project_todo(todo.clone()).await.unwrap();
        assert_eq!(
            store.create_project_todo(todo.clone()).await.unwrap(),
            saved
        );
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
        drop(store);
        let store = Store::open(&db).await.unwrap();
        assert!(store
            .project_todos(other.path().to_str().unwrap())
            .await
            .unwrap()
            .is_empty());
        assert_eq!(store.project_todos(workspace).await.unwrap(), vec![saved]);
        let closed = store
            .update_project_todo(todo.id, "Reviewed".into(), "Later".into(), true)
            .await
            .unwrap();
        assert_eq!(store.create_project_todo(todo).await.unwrap(), closed);
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
    }
}
