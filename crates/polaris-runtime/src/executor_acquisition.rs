use super::*;
use crate::acquisition::{FileRead, Frame};
use crate::memory::MemoryService;
use polaris_core::ChatMessage;

impl Executor {
    pub(super) fn acquisition_frame(&self) -> Frame {
        let need = self
            .latest_intervention
            .as_ref()
            .filter(|(at, _)| {
                self.active_assignment
                    .as_ref()
                    .is_none_or(|(assigned, _)| at >= assigned)
            })
            .map(|(_, text)| text.clone())
            .or_else(|| self.assignment_need.clone())
            .or_else(|| {
                self.active_assignment
                    .as_ref()
                    .map(|(_, text)| text.clone())
            })
            .or_else(|| self.followup.clone())
            .unwrap_or_else(|| self.goal_text.clone());
        let mut frame = Frame {
            workspace: self.workspace.clone(),
            background_need: (self.goal_text != need).then(|| self.goal_text.clone()),
            need,
            follows_delivery: self.followup.is_some() || self.active_assignment.is_some(),
            task_tokens_left: self.task_tokens_left,
            nominated: self.inherited_activity_ids.clone(),
            ..Frame::default()
        };
        for entry in self.history.iter().filter(|h| !h.truncated) {
            if let Some(id) = entry.activity_id {
                frame.seen.insert(id.to_string());
            }
            if let Some(id) = &entry.evidence_id {
                frame.seen.insert(id.clone());
            }
            if let (ExecutorStep::Read { file, .. }, Some(_)) = (&entry.step, entry.read_total) {
                frame.files.push(FileRead {
                    path: file.clone(),
                    digest: crate::util::hash(&entry.observation),
                    offset: 0,
                    bytes: entry.observation.len(),
                    complete: true,
                });
            }
        }
        frame
    }

    /// A connection with no declared context window can reject a single
    /// recent tool result before there is any older history to compact.
    /// Reproject only recoverable observations, never instructions or checks.
    pub(super) async fn reduce_tool_observation(&mut self) -> Result<bool> {
        let Some((store, task, _)) = &self.durable else {
            return Ok(false);
        };
        let mut candidates: Vec<_> = self
            .history
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                !entry.observation.is_empty()
                    && (matches!(entry.step, ExecutorStep::Read { .. })
                        && entry.read_total.is_some()
                        || matches!(
                            entry.step,
                            ExecutorStep::Inspect { .. } | ExecutorStep::Run { .. }
                        ) && entry.activity_id.is_some())
            })
            .map(|(i, entry)| (entry.observation.len(), i))
            .collect();
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        for (size, index) in candidates {
            let entry = &self.history[index];
            let hint = if let Some(hint) = &entry.recovery_hint {
                hint.clone()
            } else if let ExecutorStep::Read { file, .. } = &entry.step {
                format!(
                    " [Use read on {} at next_offset for further bytes.]",
                    serde_json::to_string(file).unwrap_or_default()
                )
            } else {
                let seq: Option<i64> =
                    sqlx::query_scalar("SELECT seq FROM chat_messages WHERE id=? AND task_id=?")
                        .bind(entry.activity_id.unwrap().to_string())
                        .bind(task.to_string())
                        .fetch_optional(&store.pool)
                        .await
                        .map_err(crate::store::StoreError::from)?;
                let Some(seq) = seq else { continue };
                format!(" [Read the original using conversation.read task_id={task}, include_activity=true, cursor.seq={seq}.]")
            };
            let retained = truncate(&entry.observation, size / 2);
            if retained.len() + hint.len()
                >= size + entry.recovery_hint.as_ref().map_or(0, String::len)
            {
                continue;
            }
            let retained = retained.to_owned();
            let entry = &mut self.history[index];
            entry.observation = retained;
            entry.truncated = true;
            entry.recovery_hint = Some(hint);
            self.context_changed = true;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) async fn publish_acquisition(
        &self,
        service: &MemoryService,
        message: &ChatMessage,
    ) -> crate::store::Result<()> {
        let Some(h) = self.history.last() else {
            return Ok(());
        };
        let mut file_read = None;
        let mut history = Vec::new();
        let intent = match &h.step {
            ExecutorStep::Read {
                file,
                intent,
                offset,
                ..
            } => {
                if h.read_total.is_none() {
                    return Ok(());
                }
                let Ok((logical, _)) = resolve_workspace_path(&self.workspace, file) else {
                    return Ok(());
                };
                let Some(FileObservation {
                    version: FileVersion::Present(version),
                    ..
                }) = self.file_observations.iter().find(|f| f.path == logical)
                else {
                    return Ok(());
                };
                let digest = version
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>();
                if !h.truncated && crate::util::hash(&h.observation) != digest {
                    return Ok(());
                }
                file_read = Some(FileRead {
                    path: file.clone(),
                    digest,
                    offset: *offset,
                    bytes: h.observation.len(),
                    complete: !h.truncated,
                });
                intent
            }
            ExecutorStep::Inspect { intent, .. } | ExecutorStep::Run { intent, .. } => intent,
            ExecutorStep::Conversation {
                action: ConversationAction::Read { cursor, .. },
                intent,
            } => {
                let Ok(report) = serde_json::from_str::<serde_json::Value>(&h.observation) else {
                    return Ok(());
                };
                let Some(messages) = report["messages"].as_array() else {
                    return Ok(());
                };
                for item in messages {
                    if let (Some(id), Some(text), Some(seq)) = (
                        item["id"].as_str(),
                        item["content"].as_str(),
                        item["seq"].as_i64(),
                    ) {
                        let start = if seq == cursor.seq { cursor.offset } else { 0 };
                        history.push((id.to_owned(), start, start.saturating_add(text.len())));
                    }
                }
                if history.is_empty() {
                    return Ok(());
                }
                intent
            }
            _ => return Ok(()),
        };
        crate::acquisition::remember_tool(service, message, file_read, history, intent).await
    }
}
