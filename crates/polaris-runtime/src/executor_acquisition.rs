use super::*;
use crate::acquisition::{FileRead, Frame, ToolAcquisition};

#[derive(Default)]
pub(super) struct ObservedSources {
    through: usize,
    edit_receipt: Option<uuid::Uuid>,
    seen: Arc<std::collections::BTreeSet<String>>,
    files: Arc<std::collections::BTreeMap<String, FileRead>>,
}

impl Executor {
    pub(super) fn acquisition_frame(&mut self) -> Frame {
        // The orchestrator assigns the addressed user's message or the child
        // role's instruction. Prompt wrappers, QA commentary and control-flow
        // notices guide execution but do not create a new historical question.
        let need = self
            .state
            .assignment_need
            .as_ref()
            .unwrap_or(&self.state.goal_text)
            .clone();
        for entry in &self.history[self.evidence.through..] {
            if entry.truncated && entry.recovery_hint.is_none() {
                continue;
            }
            if let Some(id) = entry.activity_id {
                Arc::make_mut(&mut self.evidence.seen).insert(id.to_string());
                if matches!(entry.step, ExecutorStep::Edit { .. } | ExecutorStep::Replace { .. }) {
                    // This is a cheap signal to check the persisted host receipt,
                    // not evidence that a write succeeded or changed any bytes.
                    self.evidence.edit_receipt = Some(id);
                }
            }
            if let Some(id) = &entry.evidence_id {
                Arc::make_mut(&mut self.evidence.seen).insert(id.clone());
            }
            if entry.truncated {
                continue;
            }
            if let (ExecutorStep::Read { file, .. }, Some(digest)) =
                (&entry.step, &entry.content_digest)
            {
                Arc::make_mut(&mut self.evidence.files).insert(
                    file.clone(),
                    FileRead {
                        path: file.clone(),
                        digest: digest.clone(),
                        offset: 0,
                        bytes: entry.observation.len(),
                        complete: true,
                    },
                );
            }
        }
        self.evidence.through = self.history.len();
        Frame {
            workspace: self.state.workspace.clone(),
            background_need: (self.state.goal_text != need).then(|| self.state.goal_text.clone()),
            need,
            follows_delivery: self.state.followup.is_some()
                || self.state.active_assignment.is_some(),
            task_tokens_left: self.task_tokens_left,
            opening_delegation: self.inherited_activity_ids.is_some()
                && self.state.active_assignment.as_ref().map_or(0, |(after, _)| *after) == self.history.len(),
            nominated: self.inherited_activity_ids.clone().unwrap_or_default(),
            seen: self.evidence.seen.clone(),
            edit_receipt: self.evidence.edit_receipt,
            files: self.evidence.files.clone(),
            ..Frame::default()
        }
    }

    pub(crate) fn tool_acquisition(&self) -> Option<ToolAcquisition> {
        let h = self.history.last()?;
        let mut file_read = None;
        let mut history = Vec::new();
        let intent = match &h.step {
            ExecutorStep::Read {
                file,
                intent,
                offset,
                ..
            } => {
                let digest = h.content_digest.clone()?;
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
                    return None;
                };
                let messages = report["messages"].as_array()?;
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
                    return None;
                }
                intent
            }
            _ => return None,
        };
        Some(ToolAcquisition {
            file: file_read,
            history,
            intent: intent.clone(),
        })
    }
}
