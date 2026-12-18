//! The shared phase has its own short-lived executor. The provider or the
//! durable model window owns its transcript; the executor inherits read guards.
use super::*;
use polaris_plugin_sdk::{
    agent::{AgentAssignment, AgentInput, SharedSession},
    llm::FunctionCall,
};

/// Store paths relative to the original checkout so edit guards also work in
/// siblings. The scheduler admits only identical checkout snapshots.
pub(crate) struct SharedReads(Vec<FileObservation>);

pub(super) struct PendingFork {
    pub(super) seed: Arc<SharedSession>,
    files: Vec<FileObservation>,
}

impl Executor {
    pub(crate) fn discovery_request(&self, question: &str) -> AgentAssignment {
        let mut tools = native::tools(AgentRole::Executor, false, false, false, false);
        tools.retain(|tool| matches!(tool["name"].as_str(), Some("read" | "inspect")));
        AgentAssignment {
            model: self.model.clone(),
            instructions: {
                let finish = if has_functions(self.client.as_ref()) {
                    "When ready to split, finish this turn with READY."
                } else {
                    r#"Reply with one JSON object per turn: {"step":"read","file":"path","intent":"why"}, {"step":"inspect","path":".","pattern":"literal","intent":"why"} (omit pattern to list), or {"step":"ready"} to split. Use offset for paging."#
                };
                format!("Investigate the workspace question common to the parallel assignments. \
                    Use read and inspect up to the point where their paths diverge. \
                    Leave branch-specific files to the individual workers. Write tool intent in the user's language. {finish} \
                    These instructions end at the split; follow your next assignment and its tools.")
            },
            goal: question.into(),
            images: Vec::new(),
            tools,
            session_key: None,
            resume: false,
            fork_from: None,
        }
    }

    pub(crate) async fn discovery_tool(
        &mut self,
        call: FunctionCall,
        tools: &[serde_json::Value],
    ) -> std::result::Result<(StepEvent, AgentInput), String> {
        let args = native::decision(&call, tools)?;
        let step: ExecutorStep = serde_json::from_value(args).map_err(|e| e.to_string())?;
        if !matches!(step, ExecutorStep::Read { .. } | ExecutorStep::Inspect { .. }) {
            return Err("公共调查只允许读取工作区".into());
        }
        let event = self.execute_step(step, None).await.map_err(|e| e.to_string())?;
        let is_error = matches!(&event.kind, EventKind::ToolCall(c) if c.error.is_some());
        let index = self.history.len() - 1;
        let content = self.history_message(index, &self.history[index]).content;
        Ok((event, AgentInput::ToolResult { call_id: call.call_id, content, is_error }))
    }

    pub(crate) fn shared_reads(&self) -> io::Result<SharedReads> {
        let root = self.state.workspace.canonicalize()?;
        let relative = |path: &Path| path.strip_prefix(&root).map(Path::to_owned).map_err(io::Error::other);
        self.pending_files
            .iter()
            .map(|file| {
                Ok(FileObservation {
                    path: relative(&file.path)?,
                    target: relative(&file.target)?,
                    version: file.version.clone(),
                })
            })
            .collect::<io::Result<Vec<_>>>()
            .map(SharedReads)
    }

    pub(crate) fn inherit_discovery(
        &mut self,
        seed: &Arc<SharedSession>,
        reads: &SharedReads,
    ) -> io::Result<()> {
        let files = self.rebase_reads(reads)?;
        self.pending_fork = Some(PendingFork { seed: seed.clone(), files });
        Ok(())
    }

    pub(crate) async fn fork_discovery(
        &mut self,
        seed: &crate::llm::durable::SharedWindow,
        reads: &SharedReads,
    ) -> io::Result<()> {
        let files = self.rebase_reads(reads)?;
        let (store, task, agent) = self.durable.as_ref()
            .ok_or_else(|| io::Error::other("共同调查需要持久化执行窗口"))?;
        seed.fork(store, *task, *agent, &self.prompt_cache_key).await.map_err(io::Error::other)?;
        for file in files {
            self.observe_file(file.path, file.target, file.version);
        }
        Ok(())
    }

    fn rebase_reads(&self, reads: &SharedReads) -> io::Result<Vec<FileObservation>> {
        let root = self.state.workspace.canonicalize()?;
        Ok(reads
            .0
            .iter()
            .map(|file| FileObservation {
                path: root.join(&file.path),
                target: root.join(&file.target),
                version: file.version.clone(),
            })
            .collect())
    }

    /// Commit read guards with the provider's first acknowledged session key.
    /// An interrupted fork must not authorize an edit in an empty new session.
    pub(super) fn accept_fork(&mut self) {
        if let Some(fork) = self.pending_fork.take() {
            for file in fork.files {
                self.observe_file(file.path, file.target, file.version);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::agent_evidence::fixture::Script;
    use polaris_plugin_sdk::agent::AgentClient;
    use serde_json::json;

    #[tokio::test]
    async fn shares_paging_and_file_guards_without_replaying_private_history() {
        let original = tempfile::tempdir().unwrap();
        let sibling = tempfile::tempdir().unwrap();
        let worker = |dir: &tempfile::TempDir| {
            Executor::new(
                Script::new(vec![]),
                ModelId::new("agent"),
                dir.path().into(),
                "branch only".into(),
                vec![],
            )
        };
        for dir in [&original, &sibling] {
            std::fs::write(dir.path().join("file"), "abcdef").unwrap();
        }
        let mut scout = worker(&original);
        let request = scout.discovery_request("read index");
        let call = |name: &str, args: serde_json::Value| FunctionCall {
            name: name.into(),
            call_id: "1".into(),
            arguments: args.to_string(),
        };
        let (_, reply) = scout
            .discovery_tool(
                call(
                    "read",
                    json!({
                        "intent":"first page", "file":"file", "max_bytes":3
                    }),
                ),
                &request.tools,
            )
            .await
            .unwrap();
        assert!(matches!(reply, AgentInput::ToolResult{content, ..} if content.contains("next_offset=3")));
        assert!(scout
            .discovery_tool(
                call(
                    "edit",
                    json!({
                        "intent":"change", "file":"file", "contents":"wrong"
                    })
                ),
                &request.tools
            )
            .await
            .is_err());
        assert_eq!(std::fs::read_to_string(original.path().join("file")).unwrap(), "abcdef");
        let mut other = worker(&sibling);
        let seed = Arc::new(SharedSession {
            id: "seed".into(),
            session: Script::new(vec![vec![]]).start(request).await.unwrap(),
        });
        let weak = Arc::downgrade(&seed);
        other.inherit_discovery(&seed, &scout.shared_reads().unwrap()).unwrap();
        assert!(other.history.is_empty() && other.pending_files.is_empty());
        drop(seed);
        assert!(weak.upgrade().is_some());
        other.accept_fork();
        assert!(weak.upgrade().is_none());
        assert_eq!(other.pending_files.len(), 1);
        std::fs::write(sibling.path().join("file"), "newer").unwrap();
        let event = other
            .execute_step(
                ExecutorStep::Edit { file: "file".into(), contents: "stale".into(), intent: "edit".into() },
                None,
            )
            .await
            .unwrap();
        assert!(
            matches!(&event.kind, EventKind::ToolCall(c) if c.error.as_deref().is_some_and(|s| s.contains("changed")))
        );
        assert_eq!(std::fs::read_to_string(sibling.path().join("file")).unwrap(), "newer");
    }
}
