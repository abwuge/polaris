//! Directory of public results the current role's ancestors actually obtained.
//! A file entry names a historical receipt, not the current checkout's contents.
use super::publications::VISIBLE_ORIGINS;
use super::*;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BranchCursor {
    pub node: String,
    pub source: i64,
}

impl Store {
    /// Use the same authority path for the single availability hint and for
    /// explicit pages. Prefix ownership follows the role tree, never siblings.
    pub(crate) async fn ancestor_sources(
        &self,
        task: TaskId,
        agent: AgentId,
        after: Option<&BranchCursor>,
        room: usize,
        availability_only: bool,
    ) -> Result<Value> {
        let mut page = json!({"sources":[],"next":null});
        if page.to_string().len() > room && !availability_only {
            return Err(StoreError::Invalid("可用上下文不足以容纳来源目录".into()));
        }
        if !self.load_app_settings().await?.memory.enabled
            || !self.memory_task_enabled(task).await?
        {
            return Ok(page);
        }
        let sql = format!("WITH RECURSIVE parents(id) AS (
            SELECT json_extract(body,'$.parent_id') FROM agent_nodes WHERE id=?2 AND task_id=?1
            UNION SELECT json_extract(p.body,'$.parent_id') FROM agent_nodes p JOIN parents ON p.id=parents.id WHERE p.task_id=?1
        ), inherited(id) AS (
            SELECT id FROM acquisitions WHERE task_id=?1 AND agent_id IN parents
            UNION SELECT node FROM acquisition_reads WHERE task_id=?1 AND agent_id IN parents
        )
        SELECT n.id AS node,CAST(j.key AS INTEGER) AS idx,n.topic,src.task_id,src.seq,
            json_extract(j.value,'$.source') AS kind,json_extract(j.value,'$.path') AS path,
            json_extract(j.value,'$.digest') AS digest,json_extract(j.value,'$.start') AS start,
            json_extract(src.body,'$.content') AS content
        FROM inherited JOIN acquisitions n ON n.id=inherited.id JOIN chat_messages m ON m.id=n.anchor AND m.task_id=n.task_id
        JOIN tasks t ON t.id=n.task_id JOIN tasks reader ON reader.id=?1
        LEFT JOIN memory_tasks consent ON consent.task_id=t.id JOIN json_each(n.sources) j
        JOIN chat_messages src ON src.id=CASE json_extract(j.value,'$.source')
            WHEN 'message' THEN json_extract(j.value,'$.id') WHEN 'file' THEN n.anchor END
        JOIN tasks source_owner ON source_owner.id=src.task_id LEFT JOIN memory_tasks sc ON sc.task_id=src.task_id
        WHERE t.workspace=reader.workspace AND source_owner.workspace=reader.workspace AND coalesce(consent.enabled,1)=1 AND coalesce(sc.enabled,1)=1
            AND coalesce(json_extract(m.body,'$.private'),0)=0 AND json_array_length(m.body,'$.recipients')=0 AND json_extract(m.body,'$.reply_to') IS NULL
            AND coalesce(json_extract(src.body,'$.private'),0)=0 AND json_array_length(src.body,'$.recipients')=0 AND json_extract(src.body,'$.reply_to') IS NULL
            AND json_extract(src.body,'$.sender.type')='role' AND json_extract(src.body,'$.kind') IN ('tool','delivery','reply')
            AND {VISIBLE_ORIGINS} AND (n.id>?3 OR (n.id=?3 AND CAST(j.key AS INTEGER)>?4))
        ORDER BY n.id,CAST(j.key AS INTEGER)");
        let mut rows = sqlx::query(&sql)
            .bind(task.to_string())
            .bind(agent.to_string())
            .bind(after.map_or("", |c| c.node.as_str()))
            .bind(after.map_or(-1, |c| c.source))
            .fetch(&self.pool);
        let mut entries = Vec::new();
        let mut used = page.to_string().len();
        let mut last = None;
        let mut pending = None;
        loop {
            // Look ahead to the next *visible* source. A terminal record uses
            // the existing null marker; revoked or stale records are skipped.
            let next = loop {
                let Some(row) = rows.try_next().await? else {
                    break None;
                };
                let kind: String = row.get("kind");
                if kind == "message"
                    && crate::util::hash(row.get::<&str, _>("content"))
                        != row.get::<&str, _>("digest")
                {
                    continue;
                }
                if availability_only {
                    return Ok(json!({"available":true}));
                }
                let topic = self.redact(row.get("topic")).await;
                let mut item = json!({"investigated":topic,"task_id":row.get::<String,_>("task_id"),
                    "cursor":{"seq":row.get::<i64,_>("seq"), "offset":row.get::<Option<i64>,_>("start").unwrap_or(0)}});
                if kind == "file" {
                    item["historical_file"] = json!(self.redact(row.get("path")).await);
                }
                break Some((
                    item,
                    BranchCursor {
                        node: row.get("node"),
                        source: row.get("idx"),
                    },
                ));
            };
            let follows = next.is_some();
            let Some((mut item, cursor)) = std::mem::replace(&mut pending, next) else {
                if follows {
                    continue;
                } else {
                    break;
                }
            };
            let cursor_len = if follows {
                serde_json::to_string(&cursor)?.len()
            } else {
                "null".len()
            };
            let fits = |val: &Value| {
                used.saturating_add(
                    val.to_string().len() + usize::from(!entries.is_empty()) + cursor_len
                        - "null".len(),
                ) <= room
            };
            if !fits(&item) {
                if !entries.is_empty() {
                    page["next"] = json!(last);
                    break;
                }
                item.as_object_mut().unwrap().remove("investigated");
                if !fits(&item) {
                    return Err(StoreError::Invalid(
                        "可用上下文不足以容纳祖先来源的位置".into(),
                    ));
                }
            }
            used += item.to_string().len() + usize::from(!entries.is_empty());
            entries.push(item);
            last = Some(cursor);
            if !follows {
                break;
            }
        }
        page["sources"] = json!(entries);
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::{AgentNode, AgentRole, AgentStatus, ChatKind};

    #[tokio::test]
    async fn directory_follows_ancestors_and_rechecks_each_page_and_original() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().join("db")).await.unwrap();
        let task = store
            .queue_task("branch study".into(), "workspace", true)
            .await
            .unwrap();
        let other = store
            .queue_task("source".into(), "workspace", true)
            .await
            .unwrap();
        let parent = AgentId::new();
        let child = AgentId::new();
        let sibling = AgentId::new();
        for (id, ancestor) in [
            (parent, None),
            (child, Some(parent)),
            (sibling, Some(parent)),
        ] {
            store
                .put_agent(&AgentNode {
                    id,
                    task_id: task,
                    parent_id: ancestor,
                    role: AgentRole::Executor,
                    model_binding: None,
                    title: "role".into(),
                    instruction: "work".into(),
                    verification: None,
                    status: AgentStatus::Running,
                    result: String::new(),
                })
                .await
                .unwrap();
        }
        let lookup = |after| ConversationAction::AncestorSources { after };
        let access = ConversationAccess {
            store: &store,
            current: task,
            agent: child,
            dispatch: None,
        };
        let empty = access.execute(&lookup(None)).await.unwrap();
        assert_eq!(empty["sources"], json!([]));
        let mut ids = Vec::new();
        for (i, actor) in [parent, parent, parent, sibling].into_iter().enumerate() {
            let raw = format!("SOURCE BODY {i}");
            let original = store
                .role_message(other, actor, vec![], ChatKind::Delivery, raw.clone(), None)
                .await
                .unwrap();
            let anchor = store
                .role_message(task, actor, vec![], ChatKind::Tool, "pointer".into(), None)
                .await
                .unwrap();
            let refs = json!([{"source":"message","id":original.id,"digest":crate::util::hash(&raw),"start":0,"end":raw.len()}]);
            sqlx::query("INSERT INTO acquisitions(id,task_id,agent_id,topic,sources,anchor) VALUES(?,?,?,?,?,?)")
                .bind(anchor.id.to_string()).bind(task.to_string()).bind(actor.to_string()).bind(format!("Investigated question {i}")).bind(refs.to_string()).bind(anchor.id.to_string()).execute(&store.pool).await.unwrap();
            ids.push((original.id, original.seq));
        }
        let full = access.execute(&lookup(None)).await.unwrap();
        assert_eq!(full["sources"].as_array().unwrap().len(), 3);
        assert!(!full.to_string().contains("SOURCE BODY"));
        assert!(!full.to_string().contains("Investigated question 3"));
        assert!(!store
            .ancestor_sources(task, parent, None, usize::MAX, true)
            .await
            .unwrap()["available"]
            .as_bool()
            .unwrap_or(false));
        let budget = full.to_string().len() * 2 / 3;
        let mut after = None;
        let mut listed = Vec::new();
        loop {
            let page = access
                .execute_with_room(&lookup(after), budget)
                .await
                .unwrap();
            assert!(page.to_string().len() <= budget);
            listed.extend(
                page["sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| item["cursor"]["seq"].as_u64().unwrap()),
            );
            if page["next"].is_null() {
                break;
            }
            after = Some(serde_json::from_value(page["next"].clone()).unwrap());
            store.set_memory_task_enabled(other, false).await.unwrap();
            let revoked = access.execute(&lookup(after.clone())).await.unwrap();
            assert_eq!(revoked["sources"], json!([]));
            store.set_memory_task_enabled(other, true).await.unwrap();
        }
        listed.sort_unstable();
        assert_eq!(listed, ids[..3].iter().map(|r| r.1).collect::<Vec<_>>());
        sqlx::query(
            "UPDATE chat_messages SET body=json_set(body,'$.private',json('true')) WHERE id=?",
        )
        .bind(ids[1].0.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE chat_messages SET body=json_set(body,'$.content','changed later') WHERE id=?",
        )
        .bind(ids[0].0.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
        let remaining = access.execute(&lookup(None)).await.unwrap();
        assert_eq!(remaining["sources"].as_array().unwrap().len(), 1);
        assert_eq!(remaining["sources"][0]["cursor"]["seq"], ids[2].1);
        // A sole final row exactly fits including escaped strings; its topic
        // and historical pathname must use today's credential redaction.
        let key = "sk-testonlynotarealcredential";
        let topic = format!(
            "定位 {q}引号{q} 和换行{newline}{key}",
            q = char::from(34),
            newline = char::from(10)
        );
        let path = format!("目录/{key}/quoted\\\".txt");
        let anchor = sqlx::query_scalar::<_, String>(
            "SELECT anchor FROM acquisitions WHERE json_extract(sources,'$[0].id')=?",
        )
        .bind(ids[2].0.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
        let refs = json!([{"source":"file","path":path,"digest":crate::util::hash("selected historical file")}]);
        sqlx::query("UPDATE acquisitions SET topic=?,sources=? WHERE anchor=?")
            .bind(&topic)
            .bind(refs.to_string())
            .bind(&anchor)
            .execute(&store.pool)
            .await
            .unwrap();
        let one = access.execute(&lookup(None)).await.unwrap();
        assert_eq!(
            one["sources"][0]["investigated"],
            store.redact(&topic).await
        );
        assert_eq!(
            one["sources"][0]["historical_file"],
            store.redact(&path).await
        );
        assert!(!one.to_string().contains(key));
        assert!(one["next"].is_null());
        let exact = access
            .execute_with_room(&lookup(None), one.to_string().len())
            .await
            .unwrap();
        assert_eq!(exact, one);
        let smaller = access
            .execute_with_room(&lookup(None), one.to_string().len() - 1)
            .await
            .unwrap();
        assert!(smaller["sources"][0].get("investigated").is_none());
    }
}
