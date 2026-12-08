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

// A tool receipt can refer to results originally read from another task.
// Evaluate dependencies in this same SQL read, including referrals of referrals.
pub(super) const VISIBLE_ORIGINS: &str = "NOT EXISTS (
    WITH RECURSIVE refs(id) AS (
        SELECT m.id UNION
        SELECT json_extract(j.value,'$.id') FROM refs r JOIN acquisitions n ON n.anchor=r.id,
            json_each(n.sources) j WHERE json_extract(j.value,'$.source')='message'
    )
    SELECT 1 FROM refs r LEFT JOIN chat_messages origin ON origin.id=r.id
    LEFT JOIN tasks t ON t.id=origin.task_id
    LEFT JOIN memory_tasks consent ON consent.task_id=t.id
    WHERE r.id!=m.id AND (origin.id IS NULL OR coalesce(consent.enabled,1)=0
        OR coalesce((SELECT enabled FROM memory_tasks WHERE task_id=?1),1)=0
        OR t.workspace!=(SELECT workspace FROM tasks WHERE id=?1)
        OR coalesce(json_extract(origin.body,'$.private'),0)!=0
        OR json_array_length(origin.body,'$.recipients')!=0
        OR json_extract(origin.body,'$.reply_to') IS NOT NULL))";

pub(super) enum HistorySource {
    Publications,
    Investigation(uuid::Uuid),
    Observation(AgentId),
}

impl Store {
    /// A publication names a source task and a point in an author's investigation.
    /// Its tool list is computed from existing records. It implies chronology,
    /// not that every operation succeeded or supported the published conclusion.
    pub(super) async fn read_project_history(
        &self,
        current: TaskId,
        task: TaskId,
        cursor: ConversationCursor,
        room: usize,
        source: HistorySource,
    ) -> Result<Value> {
        let room = room.min(cursor.max_bytes.unwrap_or(usize::MAX));
        let mut page = json!({"task_id":task,"view":"publications","messages":[],"next":null});
        if let HistorySource::Investigation(id) = source {
            page["view"] = json!("investigation");
            page["report_id"] = json!(id);
            page["open_view"] = json!("observation");
        } else if matches!(source, HistorySource::Observation(_)) {
            page["view"] = json!("observation");
        }
        let mut used = page.to_string().len();
        if used > room {
            return Err(StoreError::Invalid("上下文不足以容纳公开交付分页".into()));
        }
        let own_observation = current == task && matches!(source, HistorySource::Observation(_));
        if !own_observation && !self.load_app_settings().await?.memory.enabled {
            return Ok(page);
        }
        // A linked reply may derive from a directed exchange. Only original,
        // stand-alone public role statements enter this optional project view.
        let statement = match source {
            HistorySource::Investigation(_) => {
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
                AND {VISIBLE_ORIGINS} ORDER BY m.seq DESC")
            }
            HistorySource::Publications => {
                format!(
                    "WITH reports AS ({VISIBLE_REPORTS})
                SELECT r.id,r.seq,r.at,r.role,r.kind,json_extract(m.body,'$.content') AS content
                FROM reports r JOIN chat_messages m ON m.id=r.id
                WHERE (?3=0 OR r.seq<=?3) ORDER BY r.seq DESC"
                )
            }
            HistorySource::Observation(_) => {
                // Within a task an observation belongs to its own exchange. A
                // cross-task lookup is shared project evidence and needs live consent.
                format!("SELECT m.id,m.seq,json_extract(m.body,'$.timestamp') AS at,
                json_extract(m.body,'$.sender.role') AS role,json_extract(m.body,'$.kind') AS kind,
                json_extract(m.body,'$.content') AS content
                FROM chat_messages m JOIN tasks t ON t.id=m.task_id JOIN tasks reader ON reader.id=?1
                LEFT JOIN memory_tasks owner ON owner.task_id=t.id LEFT JOIN memory_tasks consumer ON consumer.task_id=reader.id
                WHERE t.id=?2 AND m.seq=?3 AND json_extract(m.body,'$.kind') IN ('tool','delivery','reply') AND {VISIBLE_ORIGINS}
                AND json_extract(m.body,'$.sender.type')='role' AND (
                    (reader.id=t.id AND (({PUBLIC_TRANSCRIPT}) OR json_extract(m.body,'$.sender.role')=?4 OR
                        EXISTS(SELECT 1 FROM json_each(m.body,'$.recipients') r WHERE r.value=?4)))
                    OR (reader.id!=t.id AND t.workspace=reader.workspace AND coalesce(owner.enabled,1)=1
                        AND coalesce(consumer.enabled,1)=1 AND coalesce(json_extract(m.body,'$.private'),0)=0
                        AND json_array_length(m.body,'$.recipients')=0 AND json_extract(m.body,'$.reply_to') IS NULL))")
            }
        };
        let mut query = sqlx::query(&statement)
            .bind(current.to_string())
            .bind(task.to_string())
            .bind(cursor.seq);
        query = match source {
            HistorySource::Investigation(id) => query.bind(id.to_string()),
            HistorySource::Observation(actor) => query.bind(actor.to_string()),
            HistorySource::Publications => query,
        };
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
        let has_publications =
            matches!(source, HistorySource::Publications) && !messages.is_empty();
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
        assert!(oral
            .execute_with_room(&action(Default::default()), 1)
            .await
            .is_err());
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
        assert!(crossing.execute(&action).await.unwrap()["messages"]
            .as_array()
            .unwrap()
            .is_empty());
        store.set_memory_task_enabled(owner, false).await.unwrap();
        assert!(access.execute(&action).await.unwrap()["messages"]
            .as_array()
            .unwrap()
            .is_empty());
        store.set_memory_task_enabled(owner, true).await.unwrap();
        store.set_memory_task_enabled(reader, false).await.unwrap();
        assert!(access.execute(&action).await.unwrap()["messages"]
            .as_array()
            .unwrap()
            .is_empty());
        store.set_memory_task_enabled(reader, true).await.unwrap();
        sqlx::query(
            "UPDATE chat_messages SET body=json_set(body,'$.private',json('true')) WHERE id=?",
        )
        .bind(publication.id.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
        assert!(access.execute(&action).await.unwrap()["messages"]
            .as_array()
            .unwrap()
            .is_empty());
    }
}

#[cfg(test)]
mod observation_tests {
    use super::*;
    use polaris_core::ChatKind;

    #[tokio::test]
    async fn exact_sources_enforce_serialized_room_and_transitive_origin_visibility() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db")).await.unwrap();
        let current = store
            .queue_task("child".into(), "/same", true)
            .await
            .unwrap();
        let owner = store
            .queue_task("historical".into(), "/same", true)
            .await
            .unwrap();
        let other = store
            .queue_task("elsewhere".into(), "/different", true)
            .await
            .unwrap();
        let actor = AgentId::new();
        let peer = AgentId::new();
        let raw = "🙂汉字\\\"\n".repeat(90);
        let observation = store
            .role_message(owner, actor, vec![], ChatKind::Tool, raw.clone(), None)
            .await
            .unwrap();
        let receipt = store
            .role_message(
                current,
                peer,
                vec![],
                ChatKind::Tool,
                "parent acquisition".into(),
                None,
            )
            .await
            .unwrap();
        let chain = store
            .role_message(
                current,
                peer,
                vec![],
                ChatKind::Tool,
                "next referral".into(),
                None,
            )
            .await
            .unwrap();
        for (anchor, origin) in [(&receipt, &observation), (&chain, &receipt)] {
            let sources = json!([{"source":"message","id":origin.id.to_string()}]);
            sqlx::query("INSERT INTO acquisitions(id,task_id,agent_id,topic,sources,anchor) VALUES(?1,?2,?3,'declared source',?4,?1)")
                .bind(anchor.id.to_string()).bind(current.to_string()).bind(peer.to_string()).bind(sources.to_string())
                .execute(&store.pool).await.unwrap();
        }
        store
            .role_message(
                owner,
                actor,
                vec![],
                ChatKind::Tool,
                "later, unrelated".into(),
                None,
            )
            .await
            .unwrap();
        let directed = store
            .role_message(
                current,
                peer,
                vec![peer],
                ChatKind::Tool,
                "peer only".into(),
                None,
            )
            .await
            .unwrap();
        let eligible = ConversationAccess {
            store: &store,
            current,
            agent: actor,
            dispatch: None,
        };
        let open = |task, seq, offset| ConversationAction::Read {
            task_id: task,
            view: ConversationView::Observation,
            include_activity: true,
            cursor: ConversationCursor {
                seq,
                offset,
                max_bytes: None,
            },
        };
        let whole = eligible
            .execute(&open(owner, observation.seq as i64, 0))
            .await
            .unwrap();
        assert_eq!(whole["messages"].as_array().unwrap().len(), 1);
        assert_eq!(whole["messages"][0]["content"], raw);
        assert!(whole["next"].is_null());
        let max = whole.to_string().len() / 3;
        let mut offset = 0;
        let mut restored = String::new();
        loop {
            let page = eligible
                .execute_with_room(&open(owner, observation.seq as i64, offset), max)
                .await
                .unwrap();
            assert!(page.to_string().len() <= max);
            restored.push_str(page["messages"][0]["content"].as_str().unwrap());
            if page["next"].is_null() {
                break;
            }
            let next: ConversationCursor = serde_json::from_value(page["next"].clone()).unwrap();
            assert!(next.offset > offset);
            assert_eq!(next.seq as u64, observation.seq);
            offset = next.offset;
        }
        assert_eq!(restored, raw);
        assert!(eligible
            .execute(&open(current, directed.seq as i64, 0))
            .await
            .unwrap()["messages"]
            .as_array()
            .unwrap()
            .is_empty());
        assert_eq!(
            eligible
                .execute(&open(current, chain.seq as i64, 0))
                .await
                .unwrap()["messages"][0]["content"],
            "next referral"
        );
        let foreign = ConversationAccess {
            store: &store,
            current: other,
            agent: actor,
            dispatch: None,
        };
        assert!(foreign
            .execute(&open(owner, observation.seq as i64, 0))
            .await
            .unwrap()["messages"]
            .as_array()
            .unwrap()
            .is_empty());
        sqlx::query("INSERT INTO memory_tasks(task_id,enabled) VALUES(?,0) ON CONFLICT(task_id) DO UPDATE SET enabled=0").bind(owner.to_string()).execute(&store.pool).await.unwrap();
        for (task, seq) in [
            (current, chain.seq),
            (current, receipt.seq),
            (owner, observation.seq),
        ] {
            assert!(
                eligible.execute(&open(task, seq as i64, 0)).await.unwrap()["messages"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        let owning = ConversationAccess {
            store: &store,
            current,
            agent: peer,
            dispatch: None,
        };
        assert_eq!(
            owning
                .execute(&open(current, directed.seq as i64, 0))
                .await
                .unwrap()["messages"][0]["content"],
            "peer only"
        );
    }
}
