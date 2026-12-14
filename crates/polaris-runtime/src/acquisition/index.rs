use super::*;
use polaris_core::EmbeddingSettings;
use sha2::{Digest, Sha256};

pub(super) async fn save<'e>(
    db: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    task: TaskId,
    agent: &str,
    topic: &str,
    sources: &[Source],
    anchor: Option<String>,
) -> Result<()> {
    let topic = topic.trim();
    if topic.is_empty() {
        return Ok(());
    }
    let refs = serde_json::to_string(sources)?;
    let id = match &anchor {
        Some(id) => id.clone(),
        None => hash(&serde_json::to_string(&(task, agent, topic, &refs))?),
    };
    sqlx::query(
        "INSERT INTO acquisitions(id,task_id,agent_id,topic,sources,anchor) VALUES(?,?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET sources=excluded.sources,topic=excluded.topic
        WHERE acquisitions.sources!=excluded.sources OR acquisitions.topic!=excluded.topic",
    )
    .bind(id)
    .bind(task.to_string())
    .bind(agent)
    .bind(topic)
    .bind(refs)
    .bind(anchor)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn public_message<'e>(
    db: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    task: TaskId,
    id: &str,
) -> Result<Option<ChatMessage>> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT m.seq, m.body FROM chat_messages m JOIN tasks t ON t.id=m.task_id
         WHERE m.id=? AND t.workspace=(SELECT workspace FROM tasks WHERE id=?)
           AND t.memory_enabled=1 AND m.private=0
           AND m.recipient_count=0 AND m.reply_to IS NULL",
    )
        .bind(id).bind(task.to_string()).fetch_optional(db).await?;
    row.map(|(seq, s)| {
        let mut msg: ChatMessage = serde_json::from_str(&s)?;
        msg.seq = seq as u64;
        Ok(msg)
    })
    .transpose()
}

pub(super) async fn branch_prefix(
    store: &Store,
    task: TaskId,
    agent: AgentId,
) -> Result<BTreeSet<String>> {
    // Only the active role's ancestor chain supplies the inherited prefix.
    // Siblings write independent reads and can discover the same public sources.
    let ids: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE branch(id) AS (SELECT ? UNION
        SELECT n.parent_id FROM agent_nodes n JOIN branch b ON n.id=b.id
        WHERE n.task_id=? AND n.parent_id IS NOT NULL)
        SELECT id FROM acquisitions WHERE task_id=? AND agent_id IN branch
        UNION SELECT node FROM acquisition_reads WHERE task_id=? AND agent_id IN branch",
    )
    .bind(agent.to_string())
    .bind(task.to_string())
    .bind(task.to_string())
    .bind(task.to_string())
    .fetch_all(&store.pool)
    .await?;
    Ok(ids.into_iter().collect())
}

pub(super) async fn nodes(
    service: &MemoryService,
    task: TaskId,
    settings: &EmbeddingSettings,
    ids: Option<&[String]>,
    need: &str,
) -> Result<Vec<Node>> {
    let key = service.embeddings.key(settings);
    let (labels, vector, joins) = if ids.is_some() {
        // A live branch already chose the eligible IDs. Re-open those primary
        // keys only, without fetching the workspace's topic vectors again.
        (
            "SELECT id,topic FROM acquisitions WHERE id IN (SELECT value FROM json_each(?3))",
            "NULL",
            "",
        )
    } else {
        ("SELECT id,topic FROM acquisitions WHERE task_id IN (SELECT id FROM tasks WHERE workspace=(SELECT workspace FROM tasks WHERE id=?2))
          UNION SELECT r.node,r.topic FROM acquisition_reads r JOIN tasks owner ON r.task_id=owner.id
             WHERE r.topic!='' AND owner.memory_enabled=1 AND owner.workspace=(SELECT workspace FROM tasks WHERE id=?2)","v.vector","LEFT JOIN acquisition_vectors v ON v.topic=l.topic AND v.space=?1")
    };
    let sql=format!("WITH labels(id,topic) AS ({labels})
        SELECT n.id,n.task_id AS owner, g.text=?4 AS same_original_question,l.topic,n.sources,{vector} AS vector,
        (n.anchor IS NULL OR m.recipient_count=0) AS public
        FROM acquisitions n JOIN labels l ON l.id=n.id {joins} JOIN tasks t ON n.task_id=t.id JOIN goals g ON g.id=t.goal_id
        LEFT JOIN chat_messages m ON m.id=n.anchor WHERE t.workspace=(SELECT workspace FROM tasks WHERE id=?2)
        AND t.memory_enabled=1 AND (n.anchor IS NULL OR
             (m.task_id=t.id AND m.private=0 AND m.reply_to IS NULL
             AND (m.recipient_count=0 OR json_extract(n.sources,'$[0].source')='file')))
        ORDER BY n.id");
    let mut query = sqlx::query(&sql).bind(key).bind(task.to_string());
    if let Some(ids) = ids {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        query = query.bind(serde_json::to_string(ids)?);
    } else {
        query = query.bind(Option::<String>::None);
    }
    let rows = query
        .bind(need.trim())
        .fetch_all(&service.store.pool)
        .await?;
    rows.into_iter()
        .map(|r| {
            let bytes = r.get::<Option<Vec<u8>>, _>("vector").unwrap_or_default();
            Ok(Node {
                id: r.get("id"),
                owner: r.get("owner"),
                same_original_question: r.get("same_original_question"),
                topic: r.get("topic"),
                sources: serde_json::from_str(&r.get::<String, _>("sources"))?,
                public: r.get("public"),
                vector: bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b))
                    .collect(),
            })
        })
        .collect()
}

pub(super) async fn current_file(dir: &std::path::Path, proof: &FileRead) -> Option<Vec<u8>> {
    let root = dir.to_owned();
    let file = proof.path.clone();
    let digest = proof.digest.clone();
    let expected_bytes = proof.complete.then_some(proof.bytes as u64);
    tokio::task::spawn_blocking(move || {
        let (_, path) = crate::executor::resolve_workspace_path(&root, &file).ok()?;
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || expected_bytes.is_some_and(|n| meta.len() != n) {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        (format!("{:x}", Sha256::digest(&bytes)) == digest).then_some(bytes)
    })
    .await
    .ok()
    .flatten()
}

pub(super) async fn current_file_unchanged(dir: &std::path::Path, proof: &FileRead) -> bool {
    let root = dir.to_owned();
    let file = proof.path.clone();
    let digest = proof.digest.clone();
    let expected_bytes = proof.complete.then_some(proof.bytes as u64);
    tokio::task::spawn_blocking(move || {
        let Ok((_, path)) = crate::executor::resolve_workspace_path(&root, &file) else {
            return false;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            return false;
        };
        if !meta.is_file() || expected_bytes.is_some_and(|n| meta.len() != n) {
            return false;
        }
        let Ok(mut f) = std::fs::File::open(path) else {
            return false;
        };
        let mut hasher = Sha256::new();
        if std::io::copy(&mut f, &mut hasher).is_err() {
            return false;
        }
        format!("{:x}", hasher.finalize()) == digest
    })
    .await
    .unwrap_or(false)
}

/// Walk the indexed topics in order. A label added behind the cursor or a
/// failed encoding that becomes retryable is picked up on the next pass.
pub(super) async fn index_next(
    service: &MemoryService,
    settings: &EmbeddingSettings,
    cursor: &mut String,
) -> Result<bool> {
    if !service.embeddings.available(settings) {
        return Ok(false);
    }
    let space = service.embeddings.key(settings);
    let topic = loop {
        let next: Option<String> = sqlx::query_scalar(
            "SELECT n.topic FROM acquisition_labels n
             WHERE n.topic > ? AND NOT EXISTS (
               SELECT 1 FROM acquisition_vectors v WHERE v.topic=n.topic AND v.space=?
               AND (v.retry_after IS NULL OR v.retry_after>unixepoch()))
             ORDER BY n.topic LIMIT 1",
        )
        .bind(cursor.as_str())
        .bind(&space)
        .fetch_optional(&service.store.pool)
        .await?;
        match next {
            Some(topic) => break topic,
            None if cursor.is_empty() => return Ok(false),
            None => cursor.clear(),
        }
    };
    *cursor = topic;
    let encoded = service
        .embeddings
        .embed_billed(settings, vec![cursor.clone()], true)
        .await;
    let (bytes, tokens) = match encoded {
        Ok((vectors, tokens)) if vectors.first().is_some_and(|v| !v.is_empty()) => (
            vectors[0]
                .iter()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<_>>(),
            tokens,
        ),
        _ => (vec![], 0),
    };
    if space != service.embeddings.key(settings) {
        return Ok(false);
    }
    // Failed work yields to other topics until the embedding worker's next
    // health retry. Empty encodings are never treated as usable vectors.
    sqlx::query("INSERT INTO acquisition_vectors(topic,space,vector,tokens,retry_after)
        SELECT ?1,?2,?3,?4,CASE WHEN length(?3)=0 THEN unixepoch()+?5 ELSE NULL END
        WHERE EXISTS(SELECT 1 FROM acquisition_labels WHERE topic=?1)
        ON CONFLICT(topic) DO UPDATE SET space=excluded.space,vector=excluded.vector,tokens=excluded.tokens,retry_after=excluded.retry_after")
        .bind(cursor.as_str()).bind(space).bind(bytes).bind(i64::from(tokens))
        .bind(service.store.tuning().embedding_retry_secs).execute(&service.store.pool).await?;
    Ok(true)
}

pub(crate) async fn initialize(store: &Store) -> Result<()> {
    sqlx::raw_sql(include_str!("schema.sql"))
        .execute(&store.pool)
        .await?;
    Ok(())
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
