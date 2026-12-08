//! Project-visible tool receipts already live in chat_messages. Branches keep
//! only message IDs, and resolve them with current visibility on each request.
use super::*;
use uuid::Uuid;

const PUBLIC_ACTIVITY: &str = "FROM chat_messages m
    JOIN tasks t ON t.id=m.task_id
    LEFT JOIN memory_tasks mt ON mt.task_id=t.id
    WHERE t.workspace=(SELECT workspace FROM tasks WHERE id=?1)
      AND coalesce(mt.enabled,1)=1
      AND json_extract(m.body,'$.kind')='tool'
      AND coalesce(json_extract(m.body,'$.private'),0)=0
      AND json_array_length(m.body,'$.recipients')=0
      AND json_extract(m.body,'$.reply_to') IS NULL";

impl Store {
    async fn activity_enabled(&self, current: TaskId) -> Result<bool> {
        Ok(self.memory_task_enabled(current).await?
            && self.load_app_settings().await?.memory.enabled)
    }

    pub(super) async fn find_project_activity(
        &self,
        current: TaskId,
        query: &str,
        offset: u32,
    ) -> Result<Value> {
        let query = query.trim();
        if query.is_empty() || !self.activity_enabled(current).await? {
            return Ok(json!({"matches":[],"next_offset":null}));
        }
        let sql = format!("SELECT m.id,m.seq,m.task_id,json_extract(m.body,'$.timestamp') AS at,
            substr(json_extract(m.body,'$.content'),max(1,instr(lower(json_extract(m.body,'$.content')),lower(?2))-100),600) AS excerpt
            {PUBLIC_ACTIVITY} AND instr(lower(json_extract(m.body,'$.content')),lower(?2))>0
            ORDER BY at DESC,m.id LIMIT ?3 OFFSET ?4");
        let rows = sqlx::query(&sql)
            .bind(current.to_string())
            .bind(query)
            .bind((PAGE_SIZE + 1) as i64)
            .bind(i64::from(offset))
            .fetch_all(&self.pool)
            .await?;
        let mut matches = Vec::new();
        for row in rows.iter().take(PAGE_SIZE) {
            matches.push(json!({"id":row.get::<String,_>("id"),"task_id":row.get::<String,_>("task_id"),
                "cursor":{"seq":row.get::<i64,_>("seq"),"offset":0},"observed_at":row.get::<String,_>("at"),
                "excerpt":self.redact(row.get("excerpt")).await}));
        }
        Ok(
            json!({"matches":matches,"next_offset":(rows.len()>PAGE_SIZE).then(||offset.saturating_add(PAGE_SIZE as u32))}),
        )
    }

    pub(crate) async fn inherited_activity(
        &self,
        current: TaskId,
        ids: &[Uuid],
    ) -> Result<Option<String>> {
        if ids.is_empty() || !self.activity_enabled(current).await? {
            return Ok(None);
        }
        let sql = format!(
            "SELECT m.id,m.seq,m.task_id,json_extract(m.body,'$.timestamp') AS at,
            substr(json_extract(m.body,'$.content'),1,?3) AS excerpt,
            length(cast(json_extract(m.body,'$.content') AS blob)) AS bytes
            {PUBLIC_ACTIVITY} AND m.id IN (SELECT value FROM json_each(?2))"
        );
        let rows = sqlx::query(&sql)
            .bind(current.to_string())
            .bind(serde_json::to_string(&ids)?)
            .bind(PAGE_BYTES as i64)
            .fetch_all(&self.pool)
            .await?;
        let mut by_id: std::collections::HashMap<String, _> =
            rows.into_iter().map(|r| (r.get("id"), r)).collect();
        let mut remaining = PAGE_BYTES;
        let mut observations = Vec::new();
        for id in ids {
            let Some(row) = by_id.remove(&id.to_string()) else {
                continue;
            };
            let text = self.redact(row.get("excerpt")).await;
            let excerpt = crate::executor::truncate(&text, remaining);
            if excerpt.is_empty() {
                break;
            }
            remaining -= excerpt.len();
            observations.push(json!({"id":id,"task_id":row.get::<String,_>("task_id"),
                "seq":row.get::<i64,_>("seq"),"observed_at":row.get::<String,_>("at"),
                "historical_tool_output":excerpt,"partial":excerpt.len() < row.get::<i64,_>("bytes") as usize}));
        }
        Ok((!observations.is_empty()).then(|| format!("Public tool observations supplied by the delegating role. Verify mutable facts in this workspace before acting.\n{}",json!(observations))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::ChatKind;

    #[tokio::test]
    async fn shared_activity_resolves_public_sources_per_branch_and_honors_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db")).await.unwrap();
        let source = store
            .queue_task("source".into(), "/same", true)
            .await
            .unwrap();
        let current = store
            .queue_task("branch".into(), "/same", true)
            .await
            .unwrap();
        let foreign = store
            .queue_task("foreign".into(), "/different", true)
            .await
            .unwrap();
        let child = AgentId::new();
        let a = store
            .role_message(
                source,
                AgentId::new(),
                vec![],
                ChatKind::Tool,
                "proof alpha".into(),
                None,
            )
            .await
            .unwrap();
        let b = store
            .role_message(
                foreign,
                AgentId::new(),
                vec![],
                ChatKind::Tool,
                "proof foreign".into(),
                None,
            )
            .await
            .unwrap();
        let directed = store
            .role_message(
                source,
                AgentId::new(),
                vec![AgentId::new()],
                ChatKind::Tool,
                "proof directed".into(),
                None,
            )
            .await
            .unwrap();
        let private = store
            .role_message(
                source,
                AgentId::new(),
                vec![],
                ChatKind::Tool,
                "proof private".into(),
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "UPDATE chat_messages SET body=json_set(body,'$.private',json('true')) WHERE id=?",
        )
        .bind(private.id.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
        let matches = store
            .find_project_activity(current, "proof", 0)
            .await
            .unwrap();
        assert_eq!(matches["matches"].as_array().unwrap().len(), 1);
        store
            .put_context_state(
                current,
                child,
                "inherited-activity",
                &[a.id, b.id, private.id, directed.id, a.id],
            )
            .await
            .unwrap();
        let ids: Vec<Uuid> = store
            .context_state(current, child, "inherited-activity")
            .await
            .unwrap()
            .unwrap();
        let text = store
            .inherited_activity(current, &ids)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(text.matches("proof alpha").count(), 1);
        assert!(
            !text.contains("proof foreign")
                && !text.contains("proof private")
                && !text.contains("proof directed")
        );
        assert!(store
            .inherited_activity(current, &[])
            .await
            .unwrap()
            .is_none());
        use crate::llm::{LlmClient, LlmError, LlmRequest, LlmResponse, ModelId, TokenUsage};
        use std::sync::{Arc, Mutex};
        struct Capture(Mutex<Vec<LlmRequest>>);
        #[async_trait::async_trait]
        impl LlmClient for Capture {
            async fn complete(
                &self,
                request: LlmRequest,
            ) -> std::result::Result<LlmResponse, LlmError> {
                self.0.lock().unwrap().push(request);
                Ok(LlmResponse {
                    text: r#"{"step":"reply","summary":"received"}"#.into(),
                    usage: TokenUsage::default(),
                    replay: None,
                })
            }
        }
        let store = Arc::new(store);
        let capture = Arc::new(Capture(Mutex::new(vec![])));
        let mut executor = crate::executor::Executor::new(
            capture.clone(),
            ModelId::from("test"),
            dir.path().to_owned(),
            "review source".into(),
            vec![],
        )
        .with_durable_context(store.clone(), current, child);
        executor.inherit_activity(ids.clone());
        executor.step().await.unwrap();
        let wire = serde_json::to_string(&capture.0.lock().unwrap()[0].response_input()).unwrap();
        assert!(
            wire.contains("proof alpha")
                && !wire.contains("proof foreign")
                && !wire.contains("proof private")
                && !wire.contains("proof directed")
        );
        store.set_memory_task_enabled(source, false).await.unwrap();
        assert!(store
            .inherited_activity(current, &ids)
            .await
            .unwrap()
            .is_none());
        executor.step().await.unwrap();
        let wire = serde_json::to_string(&capture.0.lock().unwrap()[1].response_input()).unwrap();
        assert!(!wire.contains("proof alpha"));
    }
}
