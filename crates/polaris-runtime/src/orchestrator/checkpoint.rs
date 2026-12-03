//! The journal records one boundary per root round. A dispatched effect stays
//! uncertain until its result and the next logical execution state are committed.
use std::path::Path;

use super::*;
use crate::executor::ExecutorCheckpoint;

#[derive(Serialize, Deserialize)]
pub(super) struct SavedRound {
    pub(super) executor: ExecutorCheckpoint,
    pub(super) boundary: FailureBoundary,
    root: AgentId,
}

pub(super) async fn load(store: &Store, task: TaskId) -> Result<Option<SavedRound>> {
    match store.execution_checkpoint(task).await? {
        None => Ok(None),
        Some((_, true)) => Err(OrchestratorError::Checkpoint(
            "an interrupted action may have changed the workspace or another system; it was not replayed".into(),
        )),
        Some((payload, false)) => serde_json::from_str(&payload).map(Some)
            .map_err(|error| OrchestratorError::Checkpoint(error.to_string())),
    }
}

// Use the same visible-file rules as acceptance, but compare the full workspace
// instead of a diff against a baseline that only exists in the old process.
pub(super) async fn fingerprint(workspace: &Path) -> Result<Option<[u8; 32]>> {
    let empty = tempfile::tempdir()?;
    let baseline = Snapshot::capture(empty.path())?;
    Ok(baseline.evidence_async(workspace.to_owned()).await?.map(|evidence| evidence.fingerprint))
}

impl Orchestrator {
    pub async fn durable_checkpoint_available(store: &Store, id: TaskId, workspace: &Path) -> Result<bool> {
        let Some(saved) = load(store, id).await? else { return Ok(false); };
        Ok(saved.executor.workspace() == workspace
            && saved.boundary.workspace_fingerprint == fingerprint(workspace).await?)
    }

    pub(super) async fn restore_checkpoint(&self, id: TaskId, saved: SavedRound) -> Result<FailureCheckpoint> {
        if saved.executor.workspace() != self.config.workspace ||
            saved.boundary.workspace_fingerprint != fingerprint(&self.config.workspace).await? {
            return Err(OrchestratorError::Checkpoint("the workspace differs from the saved boundary".into()));
        }
        let root = self.store.agents(id).await?.into_iter()
            .find(|node| node.id == saved.root && node.role == AgentRole::Assistant && node.parent_id.is_none())
            .ok_or_else(|| OrchestratorError::Checkpoint("the original assistant is missing".into()))?;
        let binding = &self.config.assistant;
        if &binding.model != saved.executor.model() {
            return Err(OrchestratorError::Checkpoint("the assigned assistant model differs from the saved boundary".into()));
        }
        let client = binding.client.execution_session().unwrap_or_else(|| binding.client.clone());
        let executor = Executor::from_checkpoint(
            saved.executor,
            self.scoped_client(id, &root, client),
            crate::llm::retry::scoped(binding.client.clone(), id, root.id),
        );
        Ok(FailureCheckpoint { executor, boundary: saved.boundary })
    }
}

impl RunContext {
    pub(super) async fn journal(
        &self, executor: &Executor, round: execution::ExecutionRound,
        workspace_fingerprint: Option<[u8; 32]>, uncertain: bool,
    ) -> Result<()> {
        let saved = SavedRound {
            root: self.root,
            executor: executor.checkpoint(),
            boundary: FailureBoundary {
                event_start: self.event_start,
                chat_start: self.chat_start,
                usage: *self.usage.lock().await,
                workspace_fingerprint,
                quality: self.qa_node.lock().await.as_ref().map(|node| node.id),
                round,
            },
        };
        let payload = serde_json::to_string(&saved)
            .map_err(|error| OrchestratorError::Checkpoint(error.to_string()))?;
        self.runner.store.save_execution_checkpoint(self.task, &payload, uncertain).await?;
        Ok(())
    }
}
