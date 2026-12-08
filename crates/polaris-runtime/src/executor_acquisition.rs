use super::*;
use crate::acquisition::{FileRead, Frame};
use crate::memory::MemoryService;
use polaris_core::ChatMessage;

impl Executor {
    pub(super) fn acquisition_frame(&self) -> Frame {
        // The orchestrator assigns the addressed user's message or the child
        // role's instruction. Prompt wrappers, QA commentary and control-flow
        // notices guide execution but do not create a new historical question.
        let need = self.assignment_need.as_ref().unwrap_or(&self.goal_text).clone();
        let mut frame = Frame {
            workspace: self.workspace.clone(),
            background_need: (self.goal_text != need).then(|| self.goal_text.clone()),
            need,
            follows_delivery: self.followup.is_some() || self.active_assignment.is_some(),
            task_tokens_left: self.task_tokens_left,
            nominated: self.inherited_activity_ids.clone(),
            ..Frame::default()
        };
        for entry in &self.history {
            if entry.truncated && entry.recovery_hint.is_none() { continue; }
            if let Some(id) = entry.activity_id {
                frame.seen.insert(id.to_string());
            }
            if let Some(id) = &entry.evidence_id {
                frame.seen.insert(id.clone());
            }
            if entry.truncated { continue; }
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

    /// Adjust only archived/reopenable evidence. Keep the latest batch and its
    /// most recent evidence, required checks, corrections and verification instructions.
    pub(super) async fn project_saved_tool_observation(&mut self) -> Result<bool> {
        let Some((store, task, agent)) = &self.durable else {
            return Ok(false);
        };
        let latest = self.history.iter().rposition(|entry| {
            matches!(
                entry.step,
                ExecutorStep::Read { .. } | ExecutorStep::Inspect { .. } | ExecutorStep::Run { .. }
            )
        });
        let Some(latest) = latest else {
            return Ok(false);
        };
        let before = self.last_decision_step.map_or(latest, |step| {
            step.saturating_sub(self.archived_steps).min(latest)
        });
        let mut candidates: Vec<_> = self.history[..before]
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                !entry.observation.is_empty()
                    && entry.activity_id.is_some()
                    && matches!(
                        entry.step,
                        ExecutorStep::Read { .. }
                            | ExecutorStep::Inspect { .. }
                            | ExecutorStep::Run {
                                required: false,
                                ..
                            }
                    )
            })
            .map(|(i, entry)| (entry.observation.len(), i))
            .collect();
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        for (size, index) in candidates {
            let entry = &self.history[index];
            let Some(seq) = saved_observation_seq(store, *task, *agent, entry).await? else {
                continue;
            };
            let hint = |seq| {
                format!(" [Reopen the saved tool result with conversation.read task_id={task}, view=observation, include_activity=true, cursor.seq={seq}, cursor.offset=0.]")
            };
            let original = hint(seq);
            if original.len() >= size {
                continue;
            }
            let recent = &self.history[latest];
            let recent_hint = if recent.recovery_hint.is_none() {
                saved_observation_seq(store, *task, *agent, recent)
                    .await?
                    .map(hint)
            } else {
                None
            };
            if original.len() + recent_hint.as_ref().map_or(0, String::len) + " (truncated)".len()
                >= size
            {
                continue;
            }
            let entry = &mut self.history[index];
            entry.observation.clear();
            entry.truncated = true;
            entry.read_total = None;
            entry.recovery_hint = Some(original);
            if let Some(hint) = recent_hint {
                self.history[latest].recovery_hint = Some(hint);
            }
            self.context_changed = true;
            return Ok(true);
        }
        Ok(false)
    }

    /// A connection with no declared context window can reject a single
    /// recent tool result before there is any older history to compact.
    /// Reproject only recoverable observations, never instructions or checks.
    pub(super) async fn reduce_tool_observation(&mut self, shortfall: Option<usize>) -> Result<bool> {
        let Some((store, task, agent)) = &self.durable else {
            return Ok(false);
        };
        let mut candidates: Vec<_> = self
            .history
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                !entry.observation.is_empty()
                    && !(shortfall.is_some() && matches!(entry.step, ExecutorStep::Run { required:true, .. }))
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
                let seq = saved_observation_seq(store, *task, *agent, entry).await?;
                let Some(seq) = seq else { continue };
                format!(" [Read the original using conversation.read task_id={task}, view=observation, include_activity=true, cursor.seq={seq}.]")
            };
            let bytes = shortfall.map_or(size / 2, |missing| {
                size.saturating_sub(missing).saturating_sub(hint.len()).saturating_sub(" (truncated)".len())
            });
            let retained = truncate(&entry.observation, bytes);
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

async fn saved_observation_seq(
    store: &crate::Store,
    task: polaris_core::TaskId,
    agent: polaris_core::AgentId,
    entry: &HistoryEntry,
) -> Result<Option<i64>> {
    let Some(id) = entry.activity_id else {
        return Ok(None);
    };
    // Same-task conversation.read authorizes the sender to reopen its own tool
    // receipt, including directed output. Never substitute a peer's receipt.
    let original = sqlx::query_as::<_, (i64, String)>(
        "SELECT seq, json_extract(body,'$.content') FROM chat_messages WHERE task_id=? AND id=?
         AND json_extract(body,'$.kind')='tool' AND json_extract(body,'$.sender.role')=?",
    )
    .bind(task.to_string())
    .bind(id.to_string())
    .bind(agent.to_string())
    .fetch_optional(&store.pool)
    .await
    .map_err(crate::store::StoreError::from)?;
    if let Some((seq, content)) = original {
        // conversation.read reapplies current redactions.
        if store.redact(&content).await.contains(&entry.observation) {
            return Ok(Some(seq));
        }
    }
    Ok(None)
}
