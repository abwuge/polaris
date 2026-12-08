//! A role can open a named task's own published outcomes without paging through
//! its tool transcript. No derived body or separate index is maintained.
use super::*;

const VISIBLE_REPORTS: &str = "SELECT m.id,m.seq,m.task_id,json_extract(m.body,'$.timestamp') AS at,
    json_extract(m.body,'$.sender.role') AS role,json_extract(m.body,'$.kind') AS kind
    FROM chat_messages m JOIN tasks t ON t.id=m.task_id JOIN tasks reader ON reader.id=?1
    LEFT JOIN memory_tasks owner ON owner.task_id=t.id LEFT JOIN memory_tasks consumer ON consumer.task_id=reader.id
    WHERE t.id=?2 AND t.workspace=reader.workspace AND coalesce(owner.enabled,1)=1 AND coalesce(consumer.enabled,1)=1
      AND json_extract(m.body,'$.sender.type')='role' AND json_extract(m.body,'$.kind') IN ('delivery','reply')
      AND coalesce(json_extract(m.body,'$.private'),0)=0 AND json_array_length(m.body,'$.recipients')=0
      AND json_extract(m.body,'$.reply_to') IS NULL";

impl Store {
    pub(super) async fn read_publications(
        &self,
        current: TaskId,
        task: TaskId,
        cursor: ConversationCursor,
        room: usize,
    ) -> Result<Value> {
        self.read_project_history(current, task, cursor, room, None)
            .await
    }

    /// A publication names a source task and a point in an author's investigation.
    /// Its tool list is computed from existing records. It implies chronology,
    /// not that every operation succeeded or supported the published conclusion.
    pub(super) async fn read_project_history(
        &self,
        current: TaskId,
        task: TaskId,
        cursor: ConversationCursor,
        room: usize,
        report: Option<uuid::Uuid>,
    ) -> Result<Value> {
        let room = room.min(cursor.max_bytes.unwrap_or(usize::MAX));
        let mut page = json!({"task_id":task,"view":"publications","messages":[],"next":null});
        if let Some(id) = report {
            page["view"] = json!("investigation");
            page["report_id"] = json!(id);
        }
        let mut used = page.to_string().len();
        if used > room {
            return Err(StoreError::Invalid("上下文不足以容纳公开交付分页".into()));
        }
        if !self.load_app_settings().await?.memory.enabled {
            return Ok(page);
        }
        // A linked reply may derive from a directed exchange. Only original,
        // stand-alone public role statements enter this optional project view.
        let statement = if report.is_some() {
            // Never render a directed/private tool intent, including file reads
            // that can be acquired elsewhere under the file's own identity.
            format!("WITH reports AS ({VISIBLE_REPORTS}), anchor AS (SELECT * FROM reports WHERE id=?4)
                SELECT m.id,m.seq,json_extract(m.body,'$.timestamp') AS at,a.agent_id AS role,
                       'activity_intent' AS kind,a.topic AS content
                FROM anchor JOIN acquisitions a ON a.task_id=anchor.task_id AND a.agent_id=anchor.role
                JOIN chat_messages m ON m.id=a.anchor AND m.task_id=anchor.task_id
                WHERE m.seq<anchor.seq AND m.seq>coalesce((SELECT max(p.seq) FROM reports p
                    WHERE p.role=anchor.role AND p.seq<anchor.seq),0)
                  AND (?3=0 OR m.seq<=?3) AND json_extract(m.body,'$.kind')='tool'
                  AND json_extract(m.body,'$.sender.role')=anchor.role
                  AND coalesce(json_extract(m.body,'$.private'),0)=0
                  AND json_array_length(m.body,'$.recipients')=0 AND json_extract(m.body,'$.reply_to') IS NULL
                ORDER BY m.seq DESC")
        } else {
            format!(
                "WITH reports AS ({VISIBLE_REPORTS})
                SELECT r.id,r.seq,r.at,r.role,r.kind,json_extract(m.body,'$.content') AS content
                FROM reports r JOIN chat_messages m ON m.id=r.id
                WHERE (?3=0 OR r.seq<=?3) ORDER BY r.seq DESC"
            )
        };
        let mut query = sqlx::query(&statement)
            .bind(current.to_string())
            .bind(task.to_string())
            .bind(cursor.seq);
        if let Some(id) = report {
            query = query.bind(id.to_string());
        }
        let mut rows = query.fetch(&self.pool);
        let mut pending = rows.try_next().await?;
        let mut messages = Vec::new();
        while let Some(row) = pending {
            let seq: i64 = row.get("seq");
            let start = if seq == cursor.seq { cursor.offset } else { 0 };
            let text = self.redact(row.get("content")).await;
            let rest = text
                .get(start..)
                .ok_or_else(|| StoreError::Invalid("无效的公开交付分页位置".into()))?;
            let mut item = json!({"id":row.get::<String,_>("id"),"seq":seq,"timestamp":row.get::<String,_>("at"),
                "role":row.get::<String,_>("role"),"kind":row.get::<String,_>("kind"),"content":""});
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
                used + item_base + serde_json::to_string(fragment).expect("string JSON").len() - 2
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
            // with its exact resume cursor. Long reports stay reopenable.
            let (mut lo, mut hi) = (0, rest.len().min(room.saturating_sub(used)));
            while lo < hi {
                let candidate = lo + (hi - lo).div_ceil(2);
                let fragment = crate::executor::truncate(rest, candidate);
                if size(fragment, &next(seq, start + fragment.len())) <= room {
                    lo = candidate;
                } else {
                    hi = candidate - 1;
                }
            }
            let fragment = crate::executor::truncate(rest, lo);
            if fragment.is_empty() {
                if messages.is_empty() {
                    return Err(StoreError::Invalid(
                        "可用空间不足以容纳公开交付的来源和内容".into(),
                    ));
                }
            } else {
                item["content"] = json!(fragment);
                messages.push(item);
                page["next"] = next(seq, start + fragment.len());
            }
            break;
        }
        let has_publications = report.is_none() && !messages.is_empty();
        page["messages"] = Value::Array(messages);
        if has_publications {
            // This action is discoverable only after the role has actually
            // obtained a report. An optional hint never displaces its evidence.
            let hint = json!({"action":"trace_publication","task_id":task,
                "report_id":"use a returned message id","returns":"the author's tool intentions before that publication; read the original observation to check a claim"});
            let extra = ",\"trace\":".len() + hint.to_string().len();
            if page.to_string().len().saturating_add(extra) <= room {
                page["trace"] = hint;
            }
        }
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::{AgentId, ChatKind};
    use std::collections::BTreeMap;

    #[tokio::test]
    async fn publication_pages_resolve_exact_public_sources_and_recheck_consent() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db")).await.unwrap();
        let current = store
            .queue_task("consumer".into(), "/same", true)
            .await
            .unwrap();
        let source = store
            .queue_task("owner".into(), "/same", true)
            .await
            .unwrap();
        let other = store
            .queue_task("another project".into(), "/other", true)
            .await
            .unwrap();
        let actor = AgentId::new();
        let write = |kind, text: String, recipients: Vec<AgentId>, reply| {
            store.role_message(source, actor, recipients, kind, text, reply)
        };
        let original = "汉字🙂\n\"\\\u{0001}".repeat(49);
        let first = write(ChatKind::Delivery, original.clone(), vec![], None)
            .await
            .unwrap();
        let correction = write(ChatKind::Reply, "New qualification.".into(), vec![], None)
            .await
            .unwrap();
        let hidden = write(ChatKind::Reply, "DIRECTED".into(), vec![actor], None)
            .await
            .unwrap();
        write(ChatKind::Delivery, "LINKED".into(), vec![], Some(hidden.id))
            .await
            .unwrap();
        let private = write(ChatKind::Delivery, "PRIVATE".into(), vec![], None)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE chat_messages SET body=json_set(body,'$.private',json('true')) WHERE id=?",
        )
        .bind(private.id.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
        write(ChatKind::Tool, "TOOL".into(), vec![], None)
            .await
            .unwrap();
        let oral = ConversationAccess {
            store: &store,
            current,
            agent: actor,
            dispatch: None,
        };
        let action = |cursor| ConversationAction::Read {
            task_id: source,
            cursor,
            include_activity: true,
            view: ConversationView::Publications,
        };
        let whole = oral.execute(&action(Default::default())).await.unwrap();
        assert_eq!(whole["messages"][0]["id"], correction.id.to_string());
        assert_eq!(whole["messages"][1]["content"], original);
        assert_eq!(whole["messages"].as_array().unwrap().len(), 2);
        assert_eq!(whole["trace"]["action"], "trace_publication");
        let mut no_hint = whole.clone();
        no_hint.as_object_mut().unwrap().remove("trace");
        let exact = oral
            .execute_with_room(&action(Default::default()), no_hint.to_string().len())
            .await
            .unwrap();
        assert_eq!(exact, no_hint);
        let ceiling = whole.to_string().len() / 3;
        let mut cursor = ConversationCursor {
            max_bytes: Some(ceiling),
            ..Default::default()
        };
        let mut restored = BTreeMap::<String, String>::new();
        loop {
            let page = oral
                .execute_with_room(&action(cursor), ceiling)
                .await
                .unwrap();
            assert!(page.to_string().len() <= ceiling);
            for row in page["messages"].as_array().unwrap() {
                restored
                    .entry(row["id"].as_str().unwrap().into())
                    .or_default()
                    .push_str(row["content"].as_str().unwrap());
            }
            if page["next"].is_null() {
                break;
            }
            cursor = serde_json::from_value(page["next"].clone()).unwrap();
            store.set_memory_task_enabled(source, false).await.unwrap();
            let revoked = oral.execute(&action(cursor)).await.unwrap();
            assert_eq!(revoked["messages"], json!([]));
            assert!(revoked.get("trace").is_none());
            store.set_memory_task_enabled(source, true).await.unwrap();
        }
        assert_eq!(restored[&first.id.to_string()], original);
        assert_eq!(restored[&correction.id.to_string()], "New qualification.");
        let elsewhere = ConversationAccess {
            current: other,
            ..oral
        };
        assert_eq!(
            elsewhere
                .execute(&action(Default::default()))
                .await
                .unwrap()["messages"],
            json!([])
        );
        store.set_memory_task_enabled(current, false).await.unwrap();
        assert_eq!(
            oral.execute(&action(Default::default())).await.unwrap()["messages"],
            json!([])
        );
        assert!(
            oral.execute_with_room(&action(Default::default()), 1)
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod investigation_window_tests {
    use super::*;
    use polaris_core::ChatKind;

    #[tokio::test]
    async fn trace_reopens_only_this_public_authors_observations_in_the_publication_interval() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("db")).await.unwrap();
        let reader = store
            .queue_task("reader".into(), "/project", true)
            .await
            .unwrap();
        let owner = store
            .queue_task("owner".into(), "/project", true)
            .await
            .unwrap();
        let foreign = store
            .queue_task("foreign".into(), "/another", true)
            .await
            .unwrap();
        let author = AgentId::new();
        let sibling = AgentId::new();
        let post = |author, kind, text: &str, recipients| {
            store.role_message(owner, author, recipients, kind, text.to_owned(), None)
        };
        let old = post(author, ChatKind::Tool, "old body", vec![])
            .await
            .unwrap();
        post(author, ChatKind::Delivery, "old publication", vec![])
            .await
            .unwrap();
        let first = post(author, ChatKind::Tool, "first original", vec![])
            .await
            .unwrap();
        post(
            sibling,
            ChatKind::Delivery,
            "other author's publication",
            vec![],
        )
        .await
        .unwrap();
        let hidden = post(author, ChatKind::Tool, "directed original", vec![sibling])
            .await
            .unwrap();
        let other = post(sibling, ChatKind::Tool, "other author's original", vec![])
            .await
            .unwrap();
        let second = post(author, ChatKind::Tool, "second original", vec![])
            .await
            .unwrap();
        let publication = post(author, ChatKind::Delivery, "our report", vec![])
            .await
            .unwrap();
        let later = post(author, ChatKind::Tool, "later original", vec![])
            .await
            .unwrap();
        for observation in [&old, &first, &hidden, &other, &second, &later] {
            let polaris_core::ChatSender::Role(actor) = &observation.sender else {
                unreachable!()
            };
            sqlx::query("INSERT INTO acquisitions(id,task_id,agent_id,topic,sources,anchor) VALUES(?1,?2,?3,?4,'[]',?1)")
                .bind(observation.id.to_string()).bind(owner.to_string()).bind(actor.to_string())
                .bind(format!("目的: {}🙂",observation.seq)).execute(&store.pool).await.unwrap();
        }
        let action = ConversationAction::TracePublication {
            task_id: owner,
            report_id: publication.id,
            cursor: ConversationCursor::default(),
        };
        let access = ConversationAccess {
            store: &store,
            current: reader,
            agent: sibling,
            dispatch: None,
        };
        let page = access.execute(&action).await.unwrap();
        let messages = page["messages"].as_array().unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|m| m["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [second.id.to_string(), first.id.to_string()]
        );
        assert_eq!(messages[0]["kind"], "activity_intent");
        assert!(!page.to_string().contains("original"));
        let baseline_bytes = page.to_string().len();
        let smaller = access
            .execute_with_room(&action, baseline_bytes - 1)
            .await
            .unwrap();
        assert!(smaller.to_string().len() < baseline_bytes && !smaller["next"].is_null());
        let resume: ConversationCursor = serde_json::from_value(smaller["next"].clone()).unwrap();
        let next = access
            .execute(&ConversationAction::TracePublication {
                task_id: owner,
                report_id: publication.id,
                cursor: resume,
            })
            .await
            .unwrap();
        assert!(!next["messages"].as_array().unwrap().is_empty());
        let crossing = ConversationAccess {
            store: &store,
            current: foreign,
            agent: sibling,
            dispatch: None,
        };
        assert!(
            crossing.execute(&action).await.unwrap()["messages"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        store.set_memory_task_enabled(owner, false).await.unwrap();
        assert!(
            access.execute(&action).await.unwrap()["messages"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        store.set_memory_task_enabled(owner, true).await.unwrap();
        store.set_memory_task_enabled(reader, false).await.unwrap();
        assert!(
            access.execute(&action).await.unwrap()["messages"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        store.set_memory_task_enabled(reader, true).await.unwrap();
        sqlx::query(
            "UPDATE chat_messages SET body=json_set(body,'$.private',json('true')) WHERE id=?",
        )
        .bind(publication.id.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
        assert!(
            access.execute(&action).await.unwrap()["messages"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}
