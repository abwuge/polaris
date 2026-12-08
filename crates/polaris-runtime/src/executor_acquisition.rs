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
            need,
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
