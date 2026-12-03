use std::collections::HashMap;

use serde::Serialize;

use super::{hash, scope, scrub_with_secrets, Row, Sqlite, Transaction, Uuid};
use crate::{store::Result, Store};
use polaris_core::*;

pub(in crate::memory) const CHAT_CORRECTION_PREFIX: &str = "chat-correction:";
pub(super) const PROJECT_KIND: &str = "project_chat_correction";
pub(super) const PRIVATE_KIND: &str = "assistant_private_chat_correction";
const PROJECT_HEADER: &str = "Project correction:";
const PRIVATE_HEADER: &str = "Remember privately for this project:";

fn standing_chat_body(content: &str, private: bool) -> Option<&str> {
    let content = content.trim();
    let marked = if private {
        content.strip_prefix(PRIVATE_HEADER).or_else(|| content.strip_prefix("请私下记住本项目规则："))
    } else {
        content.strip_prefix("项目纠正：").or_else(|| {
            let (header, body) = content.split_at_checked(PROJECT_HEADER.len())?;
            header.eq_ignore_ascii_case(PROJECT_HEADER).then_some(body)
        })
    };
    if let Some(body) = marked {
        let body = body.trim();
        return (!body.is_empty()).then_some(body);
    }
    // Do not infer consent to reuse private messages from a future-tense request.
    if private || content.chars().count() > 1000 || content.contains("```") {
        return None;
    }
    // Match a standing directive, not a mere mention of future work or a
    // quotation. Keep the complete user statement as the record's source.
    content.split(['。', '！', '？', '!', '?', '\n']).any(|clause| {
        let clause = clause.trim().trim_start_matches("请").trim_start_matches("记住：").trim();
        let lower = clause.to_ascii_lowercase();
        let zh_future = ["以后", "今后", "往后", "从现在起", "每次", "每回"];
        let en_future = ["from now on", "going forward", "in future", "in the future", "every time"];
        (zh_future.iter().any(|marker| clause.starts_with(marker))
            && ["要", "必须", "不要", "别", "都得", "都先", "默认", "一律"].iter().any(|word| clause.contains(word)))
            || (en_future.iter().any(|marker| lower.starts_with(marker))
                && ["always ", "never ", "must ", "do not ", "don't ", "make sure "].iter().any(|word| lower.contains(word)))
    }).then_some(content)
}

// Keep the authorization scope with the source, independently of record edits
// or later changes to the originating task's workspace.
#[derive(Serialize)]
struct CorrectionEvidence {
    #[serde(flatten)]
    evidence: MemoryEvidence,
    project: String,
}

impl Store {
    pub(crate) async fn ingest_chat_correction(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        message: &ChatMessage,
    ) -> Result<()> {
        if !matches!(message.sender, ChatSender::User) || !matches!(message.kind, ChatKind::Message)
        {
            return Ok(());
        }
        let Some(body) = standing_chat_body(&message.content, message.private) else {
            return Ok(());
        };
        let task = message.task_id.to_string();
        if message.private {
            let [recipient] = message.recipients.as_slice() else {
                return Ok(());
            };
            let node: Option<String> = sqlx::query_scalar(
                "SELECT body FROM agent_nodes WHERE task_id=?
                 AND json_extract(body,'$.role')='assistant'
                 AND json_type(body,'$.parent_id')='null' ORDER BY rowid LIMIT 1",
            )
            .bind(&task)
            .fetch_optional(&mut **tx)
            .await?;
            let Some(root) = node.and_then(|body| serde_json::from_str::<AgentNode>(&body).ok())
            else {
                return Ok(());
            };
            if root.id != *recipient
                || root.task_id != message.task_id
                || root.parent_id.is_some()
                || root.role != AgentRole::Assistant
            {
                return Ok(());
            }
        }

        let settings: Option<String> =
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key='app'")
                .fetch_optional(&mut **tx)
                .await?;
        let enabled = match settings {
            Some(raw) => serde_json::from_str::<AppSettings>(&raw).is_ok_and(|s| s.memory.enabled),
            None => AppSettings::default().memory.enabled,
        };
        if !enabled {
            return Ok(());
        }
        let workspace: Option<String> = sqlx::query_scalar(
            "SELECT t.workspace FROM tasks t LEFT JOIN memory_tasks m ON m.task_id=t.id
             WHERE t.id=? AND COALESCE(m.enabled,1)=1",
        )
        .bind(&task)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(workspace) = workspace.filter(|workspace| !workspace.trim().is_empty()) else {
            return Ok(());
        };
        let project = scope(&workspace);
        let source_id = message.id.to_string();
        let record_id = format!("{CHAT_CORRECTION_PREFIX}{source_id}");
        let secrets = self.cached_secrets(&mut **tx).await;
        let original = scrub_with_secrets(&message.content, &secrets);
        let kind = if message.private {
            PRIVATE_KIND
        } else {
            PROJECT_KIND
        };
        // A new UUID is a separate declaration even when the user repeats the same text.
        let digest = hash(&format!("{source_id}:{original}"));
        let source = CorrectionEvidence {
            evidence: MemoryEvidence {
                id: source_id.clone(),
                task_id: message.task_id,
                kind: kind.into(),
                content: original,
                content_hash: digest.clone(),
                truncated: false,
                created_at: message.timestamp.to_rfc3339(),
            },
            project: project.clone(),
        };
        sqlx::query("INSERT INTO memory_evidence VALUES(?,?,?,?,?)")
            .bind(&source_id)
            .bind(&task)
            .bind(kind)
            .bind(&digest)
            .bind(serde_json::to_string(&source)?)
            .execute(&mut **tx)
            .await?;
        let record = MemoryRecord {
            id: record_id,
            version: 0,
            scope: project,
            title: "Standing project correction".into(),
            content: scrub_with_secrets(body, &secrets),
            status: "active".into(),
            confidence: 1.0,
            source_ids: vec![source_id],
            inference: false,
            scope_reason: "Explicit correction in project chat".into(),
            valid_from: None,
            valid_until: None,
            supersedes: vec![],
            roles: if message.private {
                vec![AgentRole::Assistant]
            } else {
                vec![]
            },
            locked: true,
            created_at: String::new(),
            updated_at: String::new(),
            paths: vec![],
            related_ids: vec![],
        };
        Self::write_memory_change(tx, record, 0, "user", "Standing project correction".into())
            .await?;
        Ok(())
    }

    pub(in crate::memory) async fn memory_chat_correction_scopes(
        &self,
        project: &str,
    ) -> Result<HashMap<String, bool>> {
        let project = scope(project);
        let rows = sqlx::query(
            "SELECT s.memory_id,e.id,e.kind FROM memory_evidence e
             JOIN memory_sources s ON s.source_id=e.id AND s.memory_id=? || e.id
             JOIN memory_records r ON r.id=s.memory_id
             WHERE e.kind IN (?,?) AND CASE WHEN json_valid(e.body) THEN
                 json_extract(e.body,'$.project')=?
                 AND json_extract(e.body,'$.id')=e.id
                 AND json_extract(e.body,'$.kind')=e.kind
                 AND json_extract(e.body,'$.task_id')=e.task_id
             ELSE 0 END",
        )
        .bind(CHAT_CORRECTION_PREFIX)
        .bind(PROJECT_KIND)
        .bind(PRIVATE_KIND)
        .bind(project)
        .fetch_all(&self.pool)
        .await?;
        let mut matching = HashMap::new();
        for row in rows {
            let id: &str = row.get("id");
            if Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
                matching.insert(
                    row.get("memory_id"),
                    row.get::<&str, _>("kind") == PRIVATE_KIND,
                );
            }
        }
        Ok(matching)
    }
}

#[cfg(test)]
#[test]
fn standing_chat_marker() {
    assert_eq!(
        standing_chat_body("pRoJeCt CoRrEcTiOn:\nKeep  exact spacing.", false),
        Some("Keep  exact spacing.")
    );
    assert_eq!(
        standing_chat_body("Remember privately for this project: Use this.", true),
        Some("Use this.")
    );
    for (text, private) in [
        ("Ordinary project chat.", false),
        ("Please note: Project correction: Use this.", false),
        ("Project correction:\n ", false),
        ("Project correction: Use this.", true),
        ("Remember privately for this project: Use this.", false),
        ("remember privately for this project: Use this.", true),
    ] {
        assert_eq!(standing_chat_body(text, private), None, "{text}");
    }
}
