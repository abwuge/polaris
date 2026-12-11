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
    let row: Option<(i64, String)> = sqlx::query_as("SELECT m.seq, m.body FROM chat_messages m JOIN tasks t ON t.id=m.task_id
        LEFT JOIN memory_tasks mt ON mt.task_id=t.id WHERE m.id=? AND t.workspace=(SELECT workspace FROM tasks WHERE id=?)
        AND coalesce(mt.enabled,1)=1 AND coalesce(json_extract(m.body,'$.private'),0)=0
        AND json_array_length(m.body,'$.recipients')=0 AND json_extract(m.body,'$.reply_to') IS NULL")
        .bind(id).bind(task.to_string()).fetch_optional(&store.pool).await?;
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

/// Shell commands and intents can both contain newlines. Match the renderer’s
/// complete operation header, actor and shell status against typed event data.
#[derive(Default)]
struct RunWitnesses {
    owner: Option<(TaskId, AgentId)>,
    headers: BTreeMap<String, Vec<(String, i64)>>,
    longest: usize,
}

impl RunWitnesses {
    async fn for_role(
        &mut self,
        db: &mut sqlx::SqliteConnection,
        task: TaskId,
        actor: AgentId,
        secrets: &[String],
    ) -> Result<()> {
        if self.owner == Some((task, actor)) {
            return Ok(());
        }
        self.owner = Some((task, actor));
        self.headers.clear();
        self.longest = 0;
        let events:Vec<(String,String,i64)>=sqlx::query_as(
            "SELECT json_extract(e.kind_json,'$.command'),e.executor_intent,json_extract(e.kind_json,'$.exit_code')
             FROM event_agents a JOIN events e ON e.task_id=a.task_id AND e.seq=a.seq
             WHERE a.task_id=? AND a.agent_id=? AND json_extract(e.kind_json,'$.type')='tool_call'
             AND json_extract(e.kind_json,'$.tool')='run' AND json_type(e.kind_json,'$.command')='text'
             AND json_type(e.kind_json,'$.exit_code')='integer' AND e.executor_intent IS NOT NULL")
             .bind(task.to_string()).bind(actor.to_string()).fetch_all(db).await?;
        for (command, intent, code) in events {
            // Chat storage redacts both configured credentials and credential-like values.
            // Compare the same public rendering, never store an unsanitized event intent.
            let header = crate::secrets::redact_with_secrets(
                &format!("$ {command}\n{intent}"),
                Some(secrets),
            );
            let intent = crate::secrets::redact_with_secrets(&intent, Some(secrets));
            self.longest = self.longest.max(header.len());
            self.headers.entry(header).or_default().push((intent, code));
        }
        Ok(())
    }

    fn intent<'a>(&'a self, content: &str) -> Option<&'a str> {
        let mut found = None;
        for (end, _) in content
            .match_indices("\n\n")
            .take_while(|(end, _)| *end <= self.longest)
        {
            let Some(matches) = self.headers.get(&content[..end]) else {
                continue;
            };
            let Some(code) = shell_code(&content[end + 2..]) else {
                continue;
            };
            for (intent, expected) in matches {
                if *expected != code {
                    continue;
                }
                let intent = intent.trim();
                if found.is_some_and(|s| s != intent) {
                    return None;
                }
                found = Some(intent);
            }
        }
        found.filter(|s| !s.is_empty())
    }
}

fn shell_code(observation: &str) -> Option<i64> {
    observation
        .strip_prefix("exit=")?
        .split_once(" stdout=")?
        .0
        .parse()
        .ok()
}

/// Some early tools predate role-linked events. A complete two-line header
/// with exactly one possible rendered result boundary identifies its own
/// single-line intent. A second marker or a multiline header is ambiguous.
fn simple_run_intent(content: &str) -> Option<&str> {
    let (head, result) = content.split_once("\n\n")?;
    let (op, intent) = head.split_once('\n')?;
    if op.strip_prefix("$ ")?.trim().is_empty()
        || intent.contains('\n')
        || intent.trim().is_empty()
        || shell_code(result).is_none()
        || !result.contains(" stderr=")
    {
        return None;
    }
    if result.match_indices("\n\nexit=").any(|(at, _)| {
        shell_code(&result[at + 2..]).is_some() && result[at + 2..].contains(" stderr=")
    }) {
        return None;
    }
    Some(intent.trim())
}

pub(crate) async fn index_history(store: &Store) -> Result<usize> {
    let Some(secrets) = store.cached_secrets().await else {
        return Ok(0);
    };
    let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
    let db = &mut *tx;
    let rows=sqlx::query("SELECT m.seq,m.body,m.id,m.task_id FROM chat_messages m JOIN tasks t ON t.id=m.task_id
        LEFT JOIN memory_tasks mt ON mt.task_id=t.id WHERE coalesce(mt.enabled,1)=1
        AND json_extract(m.body,'$.kind')='tool' AND json_array_length(m.body,'$.recipients')=0
        AND coalesce(json_extract(m.body,'$.private'),0)=0 AND json_extract(m.body,'$.reply_to') IS NULL
        AND NOT EXISTS(SELECT 1 FROM acquisitions a WHERE a.anchor=m.id)
        ORDER BY m.task_id,json_extract(m.body,'$.sender.role'),m.seq")
        .fetch_all(&mut *db).await?;
    let mut witnesses = RunWitnesses::default();
    let mut count = 0;
    for row in rows {
        let mut m: ChatMessage = serde_json::from_str(row.get::<&str, _>("body"))?;
        m.seq = row.get::<i64, _>("seq") as u64;
        let polaris_core::ChatSender::Role(actor) = m.sender else {
            continue;
        };
        let id = m.id.to_string();
        if id != row.get::<&str, _>("id") || m.task_id.to_string() != row.get::<&str, _>("task_id")
        {
            continue;
        }
        let (intent, source) = if m.content.starts_with("$ ") {
            witnesses.for_role(db, m.task_id, actor, &secrets).await?;
            let typed = witnesses.intent(&m.content);
            let Some(intent) = typed.or_else(|| {
                let (head, _) = m.content.split_once("\n\n")?;
                if witnesses.headers.contains_key(head) {
                    return None;
                }
                simple_run_intent(&m.content)
            }) else {
                continue;
            };
            (
                intent,
                Source::Message {
                    id: id.clone(),
                    digest: hash(&m.content),
                    start: 0,
                    end: m.content.len(),
                },
            )
        } else {
            let parts = m.content.split_once("\n\n").and_then(|(head, body)| {
                head.split_once('\n').map(|(op, intent)| (op, intent, body))
            });
            let Some((op, intent, body)) = parts else {
                continue;
            };
            if intent.trim().is_empty() || intent.contains('\n') || body.trim().is_empty() {
                continue;
            }
            let reference = if let Some(path) = op.strip_prefix("读取 ") {
                Source::File(FileRead {
                    path: path.into(),
                    digest: hash(body),
                    offset: 0,
                    bytes: body.len(),
                    complete: true,
                })
            } else if op.starts_with("检查 ") {
                Source::Message {
                    id: id.clone(),
                    digest: hash(&m.content),
                    start: 0,
                    end: m.content.len(),
                }
            } else {
                continue;
            };
            (intent.trim(), reference)
        };
        let topic = crate::secrets::redact_with_secrets(intent, Some(&secrets));
        sqlx::query("INSERT INTO acquisitions(id,task_id,agent_id,topic,sources,anchor) VALUES(?1,?2,?3,?4,?5,?1)")
                .bind(&id).bind(m.task_id.to_string()).bind(actor.to_string()).bind(topic)
                .bind(serde_json::to_string(&[source])?).execute(&mut *db).await?;
        count += 1;
    }
    tx.commit().await?;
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

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
