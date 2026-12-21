use std::collections::HashSet;

use serde::Serialize;

use super::{hash, scope, Row, Sqlite, Transaction, Uuid};
use crate::{secrets::redact_with_secrets, store::Result, Store};
use polaris_core::*;

pub(in crate::memory) const CHAT_CORRECTION_PREFIX: &str = "chat-correction:";
pub(super) const PROJECT_KIND: &str = "project_chat_correction";
pub(super) const PRIVATE_KIND: &str = "assistant_private_chat_correction";
const PROJECT_HEADER: &str = "Project correction:";
const PRIVATE_HEADER: &str = "Remember privately for this project:";

pub(in crate::memory) fn quoted_rule(quote: &str, description: &str) -> String {
    format!("Original user wording: {quote}\nRetrieval description: {description}")
}

fn correction_title(text: &str) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = compact.trim();
    if trimmed.is_empty() {
        return "Standing project correction".into();
    }
    const MAX_CHARS: usize = 64;
    let mut chars = trimmed.chars();
    let summary: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("Project rule: {summary}…")
    } else {
        format!("Project rule: {summary}")
    }
}

fn parse_quoted_rules(content: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for block in content.split("\n\n") {
        let Some(rest) = block.strip_prefix("Original user wording: ") else {
            continue;
        };
        let Some((quote, desc)) = rest.split_once("\nRetrieval description: ") else {
            continue;
        };
        let (quote, desc) = (quote.trim(), desc.trim());
        if !quote.is_empty() && !desc.is_empty() {
            out.push((quote.to_owned(), desc.to_owned()));
        }
    }
    out
}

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
    if private || content.contains("```") {
        return None;
    }
    // Match a standing directive, not a mere mention of future work or a
    // quotation. Keep the complete user statement as the record's source.
    // Keep the full user statement, including preceding corrections and
    // qualification clauses, when a declarative standing directive is present.
    content.split(['。','！','？','!','?','\n']).any(|clause| {
        let clause = clause.trim().trim_start_matches("请").trim_start_matches("记住：").trim();
        let lower = clause.to_ascii_lowercase();
        let zh_future = ["以后", "今后", "往后", "从现在起", "每次", "每回"];
        let en_future = ["from now on", "going forward", "in future", "in the future", "every time"];
        let repeated_directive = ["我已经反复说过", "我已经多次说过", "我反复说过"]
            .iter().any(|marker| clause.starts_with(marker))
            && ["要", "必须", "不要"].iter().any(|word| clause.contains(word));
        // A first-person report of repeatedly correcting the assistant also
        // describes a standing direction, even without an opening future marker.
        let repeated_correction = clause.starts_with('我')
            && ["每条对话都纠正你", "每次都纠正你", "每次都提醒你"]
                .iter().any(|marker| clause.split_once(marker)
                    .is_some_and(|(_, direction)| !direction.trim().is_empty()));
        repeated_directive || repeated_correction
            || (zh_future.iter().any(|marker| clause.starts_with(marker))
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
        let title = correction_title(body);
        self.ingest_chat_correction_body(tx, message, &title, body)
            .await
    }

    /// Capture a standing rule recognized in the root assistant's ordinary
    /// execution response. The source must be an addressed, public user
    /// message and the evidence quote must occur verbatim in that message.
    /// No separate model call, private-message inference, or fabricated source.
    pub(crate) async fn capture_semantic_chat_correction(
        &self,
        task: TaskId,
        role: AgentId,
        source: Uuid,
        candidates: &[(&str, &str)],
    ) -> Result<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let is_root: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_nodes WHERE id=? AND task_id=?
             AND role='assistant' AND parent_id IS NULL)",
        ).bind(role.to_string()).bind(task.to_string()).fetch_one(&mut *tx).await?;
        if !is_root { return Ok(false); }
        let raw: Option<(i64, String)> = sqlx::query_as(
            "SELECT seq, body FROM chat_messages WHERE id=? AND task_id=?"
        ).bind(source.to_string()).bind(task.to_string()).fetch_optional(&mut *tx).await?;
        let Some((seq, raw)) = raw else { return Ok(false); };
        let mut message: ChatMessage = serde_json::from_str(&raw)?;
        message.seq = seq as u64;
        if message.id != source || message.task_id != task || message.private
            || message.sender != ChatSender::User || message.kind != ChatKind::Message
            || !message.recipients.contains(&role) {
            return Ok(false);
        }
        // One source statement owns one evidence record. Retain all distinct,
        // grounded clauses in source order, including qualifications.
        let mut parts: Vec<(usize, String, String)> = Vec::new();
        for &(quote, rule) in candidates {
            let (quote, rule) = (quote.trim(), rule.trim());
            if quote.is_empty() || rule.is_empty() { continue; }
            if let Some(start) = message.content.find(quote) {
                parts.push((start, quote.to_owned(), rule.to_owned()));
            }
        }
        parts.sort();
        parts.dedup_by(|a, b| a.1 == b.1 && a.2 == b.2);
        if parts.is_empty() { return Ok(false); }

        let source_id = source.to_string();
        let existing_kind: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM memory_evidence WHERE id=?",
        )
        .bind(&source_id)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(kind) = existing_kind {
            if kind != PROJECT_KIND {
                return Ok(false);
            }
            let record_id = format!("{CHAT_CORRECTION_PREFIX}{source_id}");
            let existing_body: Option<String> = sqlx::query_scalar(
                "SELECT body FROM memory_records WHERE id=?",
            )
            .bind(&record_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(existing_body) = existing_body else {
                return Ok(false);
            };
            let existing: MemoryRecord = serde_json::from_str(&existing_body)?;
            if existing.status == "deleted" {
                return Ok(false);
            }
            let secrets = self.cached_secrets().await;
            let mut merged: Vec<(usize, String, String)> = parse_quoted_rules(&existing.content)
                .into_iter()
                .map(|(q, r)| {
                    let pos = message.content.find(&q).unwrap_or(usize::MAX);
                    (pos, q, r)
                })
                .collect();
            for (pos, quote, rule) in parts {
                let redacted_quote = redact_with_secrets(&quote, secrets.as_deref());
                let redacted_rule = redact_with_secrets(&rule, secrets.as_deref());
                if !merged
                    .iter()
                    .any(|(_, eq, er)| *eq == redacted_quote && *er == redacted_rule)
                {
                    merged.push((pos, redacted_quote, redacted_rule));
                }
            }
            merged.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
            merged.dedup_by(|a, b| a.1 == b.1 && a.2 == b.2);
            if merged.is_empty() {
                return Ok(false);
            }
            let merged_content = merged
                .iter()
                .map(|(_, q, r)| quoted_rule(q, r))
                .collect::<Vec<_>>()
                .join("\n\n");
            let merged_title = correction_title(&merged[0].2);
            if merged_content == existing.content && merged_title == existing.title {
                return Ok(false);
            }
            let mut updated = existing.clone();
            updated.title = merged_title;
            updated.content = merged_content;
            Self::write_memory_change(
                &mut tx,
                updated,
                existing.version,
                "user",
                "Standing project correction".into(),
            )
            .await?;
            tx.commit().await?;
            return Ok(true);
        }

        let title = correction_title(&parts[0].2);
        let content = parts
            .iter()
            .map(|(_, quote, rule)| quoted_rule(quote, rule))
            .collect::<Vec<_>>()
            .join("\n\n");
        self.ingest_chat_correction_body(&mut tx, &message, &title, &content)
            .await?;
        let saved: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_evidence WHERE id=? AND kind=?)")
            .bind(&source_id).bind(PROJECT_KIND).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(saved)
    }

    async fn ingest_chat_correction_body(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        message: &ChatMessage,
        title: &str,
        body: &str,
    ) -> Result<()> {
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
            "SELECT workspace FROM tasks WHERE id=? AND memory_enabled=1",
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
        let secrets = self.cached_secrets().await;
        let original = redact_with_secrets(&message.content, secrets.as_deref());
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
            purpose: Some(polaris_core::MemoryPurpose::UserPreference), source_locator: None,
            id: record_id,
            version: 0,
            scope: project,
            title: redact_with_secrets(title, secrets.as_deref()),
            content: redact_with_secrets(body, secrets.as_deref()),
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
            created_at: String::new(),
            updated_at: String::new(),
            paths: vec![],
            related_ids: vec![],
        };
        Self::write_memory_change(tx, record, 0, "user", "Standing project correction".into())
            .await?;
        Ok(())
    }

    pub(in crate::memory) async fn allowed_chat_corrections<'a>(
        &self,
        project: &str,
        role: AgentRole,
        ids: impl Iterator<Item = &'a str>,
    ) -> Result<HashSet<String>> {
        let ids: Vec<_> = ids.filter(|id| id.starts_with(CHAT_CORRECTION_PREFIX)).collect();
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        Self::matching_chat_corrections(&mut *self.pool.acquire().await?, project, role, &ids).await
    }

    pub(in crate::memory) async fn matching_chat_corrections(
        db: &mut sqlx::SqliteConnection,
        project: &str,
        role: AgentRole,
        ids: &[&str],
    ) -> Result<HashSet<String>> {
        let rows = sqlx::query(
            "SELECT s.memory_id,e.id,e.kind FROM json_each(?) i
             JOIN memory_sources s ON s.memory_id=i.value
             JOIN memory_evidence e ON e.id=s.source_id AND s.memory_id=? || e.id
             JOIN tasks origin ON origin.id=e.task_id AND origin.memory_enabled=1
             WHERE e.kind IN (?,?) AND CASE WHEN json_valid(e.body) THEN
                 json_extract(e.body,'$.project')=?
                 AND json_extract(e.body,'$.id')=e.id
                 AND json_extract(e.body,'$.kind')=e.kind
                 AND json_extract(e.body,'$.task_id')=e.task_id
             ELSE 0 END",
        )
        .bind(serde_json::to_string(&ids)?)
        .bind(CHAT_CORRECTION_PREFIX)
        .bind(PROJECT_KIND)
        .bind(PRIVATE_KIND)
        .bind(project)
        .fetch_all(db)
        .await?;
        let mut matching = HashSet::new();
        for row in rows {
            let id: &str = row.get("id");
            if (role == AgentRole::Assistant || row.get::<&str, _>("kind") != PRIVATE_KIND)
                && Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
            {
                matching.insert(row.get("memory_id"));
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
    let repeated = "我已经反复说过，交付前要重启";
    assert_eq!(standing_chat_body(repeated, false), Some(repeated));
    for (text, private) in [
        (repeated, true),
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
