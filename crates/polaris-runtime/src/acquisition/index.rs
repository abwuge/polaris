use super::*;
use polaris_core::EmbeddingSettings;
use sha2::{Digest, Sha256};

pub(super) async fn save(
    store: &Store,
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
    let id = anchor
        .clone()
        .unwrap_or(hash(&serde_json::to_string(&(task, agent, topic, &refs))?));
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
    .execute(&store.pool)
    .await?;
    Ok(())
}

pub(super) async fn public_message(
    store: &Store,
    task: TaskId,
    id: &str,
) -> Result<Option<ChatMessage>> {
    let body:Option<String>=sqlx::query_scalar("SELECT m.body FROM chat_messages m JOIN tasks t ON t.id=m.task_id
        LEFT JOIN memory_tasks mt ON mt.task_id=t.id WHERE m.id=? AND t.workspace=(SELECT workspace FROM tasks WHERE id=?)
        AND coalesce(mt.enabled,1)=1 AND coalesce(json_extract(m.body,'$.private'),0)=0
        AND json_array_length(m.body,'$.recipients')=0 AND json_extract(m.body,'$.reply_to') IS NULL")
        .bind(id).bind(task.to_string()).fetch_optional(&store.pool).await?;
    body.map(|s| serde_json::from_str(&s).map_err(Into::into))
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
        SELECT json_extract(n.body,'$.parent_id') FROM agent_nodes n JOIN branch b ON n.id=b.id
        WHERE n.task_id=? AND json_extract(n.body,'$.parent_id') IS NOT NULL)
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
          UNION SELECT r.node,r.topic FROM acquisition_reads r JOIN tasks owner ON r.task_id=owner.id LEFT JOIN memory_tasks consent ON consent.task_id=r.task_id
             WHERE r.topic!='' AND coalesce(consent.enabled,1)=1 AND owner.workspace=(SELECT workspace FROM tasks WHERE id=?2)","v.vector","LEFT JOIN acquisition_vectors v ON v.topic=l.topic AND v.space=?1")
    };
    let sql=format!("WITH labels(id,topic) AS ({labels})
        SELECT n.id,n.task_id AS owner, g.text=?4 AS same_original_question,l.topic,n.sources,{vector} AS vector,
        (n.anchor IS NULL OR json_array_length(m.body,'$.recipients')=0) AS public
        FROM acquisitions n JOIN labels l ON l.id=n.id {joins} JOIN tasks t ON n.task_id=t.id JOIN goals g ON g.id=t.goal_id LEFT JOIN memory_tasks mt ON mt.task_id=t.id
        LEFT JOIN chat_messages m ON m.id=n.anchor WHERE t.workspace=(SELECT workspace FROM tasks WHERE id=?2)
        AND coalesce(mt.enabled,1)=1 AND (n.anchor IS NULL OR
             (m.task_id=t.id AND coalesce(json_extract(m.body,'$.private'),0)=0 AND json_extract(m.body,'$.reply_to') IS NULL
             AND (json_array_length(m.body,'$.recipients')=0 OR json_extract(n.sources,'$[0].source')='file')))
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
    tokio::task::spawn_blocking(move || {
        let (_, path) = crate::executor::resolve_workspace_path(&root, &file).ok()?;
        if !std::fs::metadata(&path).ok()?.is_file() {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        (format!("{:x}", Sha256::digest(&bytes)) == digest).then_some(bytes)
    })
    .await
    .ok()
    .flatten()
}

/// The task owns its historical observations. Build derived search metadata from
/// public receipts that predate the operation hook, without guessing file hashes.
pub(crate) async fn index_history(store: &Store) -> Result<usize> {
    let rows=sqlx::query("SELECT m.body FROM chat_messages m JOIN tasks t ON t.id=m.task_id
        LEFT JOIN memory_tasks mt ON mt.task_id=t.id WHERE coalesce(mt.enabled,1)=1
        AND json_extract(m.body,'$.kind')='tool' AND json_array_length(m.body,'$.recipients')=0
        AND coalesce(json_extract(m.body,'$.private'),0)=0 AND json_extract(m.body,'$.reply_to') IS NULL
        AND NOT EXISTS(SELECT 1 FROM acquisitions a WHERE a.anchor=m.id) ORDER BY m.task_id,m.seq")
        .fetch_all(&store.pool).await?;
    let mut count = 0;
    for row in rows {
        let m: ChatMessage = serde_json::from_str(&row.get::<String, _>("body"))?;
        let Some((header, body)) = m.content.split_once("\n\n") else {
            continue;
        };
        if body.trim().is_empty()
            || !(header.starts_with("读取 ")
                || header.starts_with("检查 ")
                || header.starts_with("$ "))
        {
            continue;
        }
        let Some((_, intent)) = header.split_once('\n') else {
            continue;
        };
        let actor = match &m.sender {
            polaris_core::ChatSender::Role(id) => id.to_string(),
            _ => continue,
        };
        let reference =
            if let Some(path) = header.lines().next().and_then(|s| s.strip_prefix("读取 ")) {
                Source::File(FileRead {
                    path: path.to_owned(),
                    digest: hash(body),
                    offset: 0,
                    bytes: body.len(),
                    complete: true,
                })
            } else {
                Source::Message {
                    id: m.id.to_string(),
                    digest: hash(&m.content),
                    start: 0,
                    end: m.content.len(),
                }
            };
        save(
            store,
            m.task_id,
            &actor,
            intent,
            &[reference],
            Some(m.id.to_string()),
        )
        .await?;
        count += 1;
    }
    Ok(count)
}

/// One distinct demand per scheduler turn; all sources answering that demand
/// share its encoding. Foreground retrieval does not wait for corpus backfill.
pub(crate) async fn index_next(
    service: &MemoryService,
    settings: &EmbeddingSettings,
) -> Result<bool> {
    if !service.embeddings.available(settings) {
        return Ok(false);
    }
    let space = service.embeddings.key(settings);
    let topic: Option<String> = sqlx::query_scalar(
        "SELECT n.topic FROM acquisition_labels n
        LEFT JOIN acquisition_vectors v ON n.topic=v.topic AND v.space=?
        WHERE v.topic IS NULL OR v.retry_after<=unixepoch() ORDER BY v.retry_after LIMIT 1",
    )
    .bind(&space)
    .fetch_optional(&service.store.pool)
    .await?;
    let Some(topic) = topic else { return Ok(false) };
    encode_topic(service, settings, &topic).await
}

pub(super) async fn encode_topic(
    service: &MemoryService,
    settings: &EmbeddingSettings,
    topic: &str,
) -> Result<bool> {
    if !service.embeddings.available(settings) {
        return Ok(false);
    }
    let space = service.embeddings.key(settings);
    let encoded = service
        .embeddings
        .embed_billed(settings, vec![topic.to_owned()], true)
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
        SELECT ?1,?2,?3,?4,CASE WHEN length(?3)=0 THEN unixepoch()+60 ELSE NULL END
        WHERE EXISTS(SELECT 1 FROM acquisition_labels WHERE topic=?1)
        ON CONFLICT(topic) DO UPDATE SET space=excluded.space,vector=excluded.vector,tokens=excluded.tokens,retry_after=excluded.retry_after")
        .bind(topic).bind(space).bind(bytes).bind(i64::from(tokens)).execute(&service.store.pool).await?;
    Ok(true)
}

pub(crate) async fn initialize(store: &Store) -> Result<()> {
    sqlx::raw_sql(include_str!("schema.sql"))
        .execute(&store.pool)
        .await?;
    Ok(())
}
