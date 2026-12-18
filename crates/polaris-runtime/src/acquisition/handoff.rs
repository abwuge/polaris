//! A delegated role can open a relevant investigation directly. This is a
//! directory of public tool receipts in this task, never a file observation.
use super::*;
use crate::llm::capacity::Room;
use serde_json::json;
use std::cmp::Reverse;
use std::path::Path;

fn path_score(need: &str, path: &str) -> u8 {
    let path = Path::new(path);
    let named = |value: &str| {
        let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
        !value.is_empty()
            && need.match_indices(value).any(|(i, _)| {
                let tail = &need[i + value.len()..];
                let after = tail.strip_prefix(['/', '\\', '.']).unwrap_or(tail);
                !need[..i].ends_with(part) && !after.starts_with(part)
            })
    };
    if path.to_str().is_some_and(named) {
        3
    } else if path.file_name().and_then(|p| p.to_str()).is_some_and(named) {
        2
    } else if path
        .ancestors()
        .skip(1)
        .any(|p| p.components().count() >= 2 && p.to_str().is_some_and(named))
    {
        1
    } else {
        0
    }
}

pub(super) async fn append_directory(
    store: &Store,
    task: TaskId,
    agent: AgentId,
    need: &str,
    mut room: Room,
    result: &mut Acquired,
) -> Result<()> {
    let tuning = store.tuning();
    room.bytes = room.bytes.min(tuning.handoff_kib * 1024);
    if room.ceiling() == 0 {
        return Ok(());
    }
    // Only direct observations. A conversation read or a reference to any
    // other origin must go through the explicit ancestor directory.
    let rows = sqlx::query(
        "WITH RECURSIVE parents(id) AS (
            SELECT parent_id FROM agent_nodes WHERE id=?2 AND task_id=?1
            UNION SELECT p.parent_id FROM agent_nodes p JOIN parents ON p.id=parents.id WHERE p.task_id=?1
        )
        SELECT n.id, n.topic, m.seq,
            coalesce(json_extract(n.sources,'$[0].path'),json_extract(m.body,'$.tool.target')) AS path,
            json_extract(m.body,'$.tool.command') AS command
        FROM acquisitions n JOIN chat_messages m ON m.id=n.anchor AND m.task_id=n.task_id
        JOIN tasks t ON n.task_id=t.id
        WHERE n.task_id=?1 AND n.agent_id IN parents AND m.sender_role=n.agent_id
          AND t.memory_enabled=1 AND m.sender_type='role' AND m.kind='tool'
          AND m.private=0 AND m.recipient_count=0 AND m.reply_to IS NULL
          AND json_array_length(n.sources)=1 AND (
              json_extract(n.sources,'$[0].source')='file'
              OR json_extract(n.sources,'$[0].id')=m.id)",
    )
    .bind(task.to_string())
    .bind(agent.to_string())
    .fetch_all(&store.pool)
    .await?;

    let mut candidates = Vec::new();
    for row in &rows {
        let id: &str = row.get("id");
        if result.known_source_ids.contains(id)
            || result.sources.iter().any(|s| s.source_ids.contains(id))
        {
            continue;
        }
        let target = row
            .get::<Option<&str>, _>("path")
            .map(|s| s.split_once(" (").map_or(s, |(path, _)| path));
        let command: Option<&str> = row.get("command");
        // A path mentioned by a command is only a search clue. No inference
        // about the operation, whether it ran successfully or what it read.
        let mentions = command
            .unwrap_or_default()
            .split(|c: char| !c.is_alphanumeric() && !matches!(c, '.' | '_' | '-' | '/' | '\\'))
            .filter(|p| p.contains(['.', '/', '\\']) && p.chars().any(char::is_alphanumeric));
        let best = target
            .into_iter()
            .chain(mentions)
            .map(|path| path.trim_start_matches("./"))
            .filter(|p| p.len() > 1 && *p != "..")
            .map(|path| (path_score(need, path), path))
            .max_by_key(|(score, _)| *score);
        if let Some((score @ 1.., path)) = best {
            candidates.push((
                Reverse(score),
                Reverse(row.get::<i64, _>("seq")),
                id,
                path,
                row.get::<&str, _>("topic"),
            ));
        }
    }
    candidates.sort_unstable();
    // Keep the unsolicited directory small. The full paged catalog and all
    // explicit reads remain available independently of this preview.
    let mut listed = BTreeSet::new();
    for (_, Reverse(seq), id, path, topic) in candidates {
        if !listed.insert(path) {
            continue;
        }
        let path = store.redact(path).await;
        let topic = crate::project_peers::abbreviate(
            &store.redact(topic).await, tuning.peer_goal_chars as usize,
        );
        // Keep the locator if the remaining window fits it but not its topic.
        for investigated in [topic.as_str(), "…"] {
            let message = evidence_message(json!({
                "ancestor_activity_id":id, "mentioned_path":path, "investigated":investigated,
                "task_id":task,"view":"observation","cursor":{"seq":seq,"offset":0,"max_bytes":tuning.conversation_list_kib * 1024}
            }));
            let wire = serde_json::to_string(&message)?;
            if room.covers(&wire) {
                room.charge(&wire);
                result.sources.push(AcquiredSource {
                    node_id: id.to_owned(),
                    directory_entry: true,
                    message,
                    file_read: None,
                    files: BTreeSet::new(),
                    source_ids: BTreeSet::new(),
                });
                break;
            }
        }
    }
    Ok(())
}

#[test]
fn names_point_to_files_or_explicit_directories() {
    let path = "src/member/execution.rs";
    assert_eq!(path_score("检查 src/member/execution.rs 的行为", path), 3);
    assert_eq!(path_score("Inspect execution.rs.", path), 2);
    assert_eq!(path_score("检查 src/member 下的修改", path), 1);
    assert_eq!(path_score("Inspect src/member/other.rs", path), 0);
    assert_eq!(
        path_score("Inspect nonexecution.rs or execution.rs.bak", path),
        0
    );
    assert_eq!(path_score("Inspect the member implementation", path), 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use polaris_core::{AgentNode, AgentRole, AgentStatus, ChatKind};

    #[tokio::test]
    async fn only_own_public_ancestors_appear_and_their_locations_can_be_revoked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("db")).await.unwrap());
        let task = store
            .queue_task("Review".into(), "/repo", true)
            .await
            .unwrap();
        let parent = AgentId::new();
        let child = AgentId::new();
        let sibling = AgentId::new();
        for (id, parent_id) in [
            (parent, None),
            (child, Some(parent)),
            (sibling, Some(parent)),
        ] {
            store
                .put_agent(&AgentNode {
                    id,
                    task_id: task,
                    parent_id,
                    role: AgentRole::Executor,
                    model_binding: None,
                    title: "test".into(),
                    status: AgentStatus::Running,
                    wait_reason: None,
                    wait_target: None,
                    instruction: String::new(),
                    result: String::new(),
                    verification: None,
                })
                .await
                .unwrap();
        }
        let topic = format!("{}检查最终交付", "查证".repeat(30));
        for (actor, recipients, file) in [
            (parent, vec![], "visible.rs"),
            (sibling, vec![], "sibling.rs"),
            (parent, vec![sibling], "directed.rs"),
        ] {
            let message = store
                .role_message(task, actor, recipients, ChatKind::Tool, "body".into(), None)
                .await
                .unwrap();
            let mut tx = store.pool.begin().await.unwrap();
            remember_tool(
                &mut tx,
                &message,
                ToolAcquisition {
                    file: Some(FileRead {
                        path: file.into(),
                        digest: hash("body"),
                        offset: 0,
                        bytes: 4,
                        complete: true,
                    }),
                    history: vec![],
                    intent: topic.clone(),
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        let mut found = Acquired::default();
        let assignment = "Review visible.rs sibling.rs directed.rs";
        append_directory(&store, task, child, assignment, Room::from(10), &mut found)
            .await
            .unwrap();
        assert!(found.sources.is_empty());
        append_directory(&store, task, child, assignment, Room::default(), &mut found)
            .await
            .unwrap();
        assert_eq!(found.sources.len(), 1);
        let item = &found.sources[0];
        assert!(item.message.content.contains("visible.rs"));
        assert!(item.file_read.is_none() && item.source_ids.is_empty() && item.files.is_empty());
        let payload = |entry: &AcquiredSource| {
            let (_, body) = entry.message.content.split_once('\n').unwrap();
            serde_json::from_str::<serde_json::Value>(body).unwrap()
        };
        let first = payload(item);
        assert_eq!(first["investigated"], topic);
        let mut settings = store.load_app_settings().await.unwrap();
        settings.tuning.peer_goal_chars = 5;
        store.save_app_settings(&settings).await.unwrap();
        let mut short = Acquired::default();
        append_directory(&store, task, child, assignment, Room::default(), &mut short)
            .await.unwrap();
        let shortened = payload(&short.sources[0]);
        assert_eq!(shortened["investigated"], "查证查证…");
        assert_eq!(shortened["cursor"], first["cursor"]);
        assert_eq!(shortened["ancestor_activity_id"], first["ancestor_activity_id"]);
        // A short remaining window should still fit a locator, not part of a JSON field.
        let bound = serde_json::to_string(&short.sources[0].message).unwrap().len() - 1;
        let mut tight = Acquired::default();
        append_directory(&store, task, child, assignment, Room { bytes: bound as u32, ..Room::default() }, &mut tight)
            .await.unwrap();
        assert_eq!(payload(&tight.sources[0])["investigated"], "…");
        assert!(serde_json::to_string(&tight.sources[0].message).unwrap().len() <= bound);
        settings.tuning.handoff_kib = 0;
        store.save_app_settings(&settings).await.unwrap();
        let mut disabled = Acquired::default();
        append_directory(&store, task, child, assignment, Room::default(), &mut disabled)
            .await.unwrap();
        assert!(disabled.sources.is_empty());
        assert_eq!(payload(item), first);
        let service = MemoryService::new(store.clone(), dir.path().into());
        let settings = store.load_app_settings().await.unwrap().memory;
        assert!(sources_authorized(&service, task, &found.sources, &settings).await.unwrap());
        sqlx::query("UPDATE chat_messages SET recipient_count=1 WHERE id=?")
            .bind(&item.node_id)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(!sources_authorized(&service, task, &found.sources, &settings).await.unwrap());
    }
}
