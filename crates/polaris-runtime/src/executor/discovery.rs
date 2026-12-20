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

impl SharedReads {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EvidenceStep {
    pub step: usize,
    pub action: serde_json::Value,
    pub observation: String,
}

/// Structured, provider-neutral evidence handoff built from verified host tool
/// observations and SHA-256 workspace file locks. Used when crossing model or
/// agent boundaries where native KV cache / session prefixes cannot be reused.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EvidenceManifest {
    pub source: String,
    pub files: Vec<files::ObservedFileLock>,
    pub steps: Vec<EvidenceStep>,
}

impl EvidenceManifest {
    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.steps.is_empty()
    }

    pub(crate) fn render(&self) -> String {
        let mut out = format!(
            "## Inherited Evidence Manifest ({})\n\
            Verified workspace observations and SHA-256 file locks carried across agent/model boundary. \
            Polaris enforces these file version locks on structured edits; re-read a file only if you need unread ranges or if it changed on disk.",
            self.source
        );
        if !self.files.is_empty() {
            let locks = serde_json::to_string(&self.files).unwrap_or_else(|_| "[]".into());
            out.push_str("\n\nObserved file locks (SHA-256): ");
            out.push_str(&locks);
        }
        if !self.steps.is_empty() {
            out.push_str(&format!("\n\nVerified prior observations ({}):", self.steps.len()));
            for item in &self.steps {
                out.push_str(&format!(
                    "\nstep {}: {}\nobservation: {}",
                    item.step, item.action, item.observation
                ));
            }
        }
        out
    }
}

pub(super) struct PendingFork {
    pub(super) seed: Arc<SharedSession>,
    files: Vec<FileObservation>,
}

impl Executor {
    pub(crate) fn discovery_request(&self, question: &str) -> AgentAssignment {
        let tools = native::discovery_tools();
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
        let args = native::decision(&call, tools, &[])?;
        let step: ExecutorStep = serde_json::from_value(args).map_err(|e| e.to_string())?;
        if !matches!(step, ExecutorStep::Read { .. } | ExecutorStep::Inspect { .. }) {
            return Err("公共调查只允许读取工作区".into());
        }
        let event = self.execute_step(step, None).await.map_err(|e| e.to_string())?;
        let is_error = matches!(&event.kind, EventKind::ToolCall(c) if c.error.is_some());
        let index = self.history.len() - 1;
        let content = self.history_message(index, &self.history[index]).content;
        Ok((event, AgentInput::ToolResult { call_id: call.call_id, content, images: Vec::new(), is_error }))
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

    pub(crate) fn evidence_manifest(
        &self,
        source: &str,
        exclude_from: usize,
        max_bytes: usize,
    ) -> EvidenceManifest {
        const MAX_OBSERVATION_BYTES: usize = 1200;
        const MAX_FILES: usize = 64;

        let files = self
            .file_observations
            .observed_file_locks(&self.state.workspace, MAX_FILES);
        let total = exclude_from.min(self.history.len());
        let mut selected = Vec::new();
        let mut used = 0usize;
        for index in (0..total).rev() {
            let entry = &self.history[index];
            let obs = truncate_utf8(&entry.observation, MAX_OBSERVATION_BYTES);
            let observation = if obs.len() < entry.observation.len() {
                format!("{obs}… [truncated]")
            } else {
                obs.to_owned()
            };
            let action = serde_json::to_value(&entry.step).unwrap_or(serde_json::Value::Null);
            let cost = observation.len() + action.to_string().len() + 32;
            if used.saturating_add(cost) > max_bytes && !selected.is_empty() {
                break;
            }
            used = used.saturating_add(cost);
            selected.push(EvidenceStep {
                step: index + 1,
                action,
                observation,
            });
        }
        selected.reverse();
        EvidenceManifest {
            source: source.to_owned(),
            files,
            steps: selected,
        }
    }

    pub(crate) fn inherit_evidence_manifest(
        &mut self,
        manifest: &EvidenceManifest,
        reads: &SharedReads,
    ) -> io::Result<()> {
        let files = self.rebase_reads(reads)?;
        for file in files {
            self.observe_file(file.path, file.target, file.version);
        }
        if !manifest.is_empty() {
            self.append_context(manifest.render());
        }
        Ok(())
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

    #[tokio::test]
    async fn heterogeneous_peer_inherits_evidence_manifest_and_sha256_file_locks() {
        let original = tempfile::tempdir().unwrap();
        let sibling = tempfile::tempdir().unwrap();
        for dir in [&original, &sibling] {
            std::fs::write(dir.path().join("config.toml"), "mode = \"v1\"\n").unwrap();
        }
        let mut scout = Executor::new(
            Script::new(vec![]),
            ModelId::new("antigravity-pro"),
            original.path().into(),
            "scout".into(),
            vec![],
        );
        let request = scout.discovery_request("inspect config");
        scout
            .discovery_tool(
                FunctionCall {
                    name: "read".into(),
                    call_id: "c1".into(),
                    arguments: json!({"intent":"read config","file":"config.toml"}).to_string(),
                },
                &request.tools,
            )
            .await
            .unwrap();

        let reads = scout.shared_reads().unwrap();
        let manifest = scout.evidence_manifest("shared discovery by antigravity-pro", usize::MAX, 24 * 1024);
        assert_eq!(manifest.files.len(), 1);
        assert_eq!(manifest.files[0].path, "config.toml");
        assert_eq!(manifest.files[0].kind, "full");
        assert!(manifest.files[0].sha256.as_ref().is_some_and(|s| s.len() == 64));
        assert_eq!(manifest.steps.len(), 1);

        // Heterogeneous child (different model/agent) inherits both manifest and file locks.
        let mut child = Executor::new(
            Script::new(vec![]),
            ModelId::new("claude-sonnet-4-6"),
            sibling.path().into(),
            "update config".into(),
            vec![],
        );
        child.inherit_evidence_manifest(&manifest, &reads).unwrap();
        // Context carries the rendered manifest with SHA-256 lock metadata.
        let pending_text = child
            .state
            .pending_input
            .iter()
            .filter_map(|item| match item {
                PendingInput::Message(m) => Some(m.content.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(pending_text.contains("## Inherited Evidence Manifest"));
        assert!(pending_text.contains("config.toml"));
        assert!(pending_text.contains(manifest.files[0].sha256.as_deref().unwrap()));

        // Editing an unchanged inherited file succeeds without a redundant re-read.
        let ok_edit = child
            .execute_step(
                ExecutorStep::Replace {
                    file: "config.toml".into(),
                    old: "v1".into(),
                    new: "v2".into(),
                    intent: "bump config".into(),
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(&ok_edit.kind, EventKind::ToolCall(c) if c.error.is_none()));
        assert_eq!(
            std::fs::read_to_string(sibling.path().join("config.toml")).unwrap(),
            "mode = \"v2\"\n"
        );

        // External modification breaks the inherited SHA-256 lock and blocks stale writes.
        std::fs::write(sibling.path().join("config.toml"), "mode = \"external\"\n").unwrap();
        let stale_edit = child
            .execute_step(
                ExecutorStep::Edit {
                    file: "config.toml".into(),
                    contents: "mode = \"stale\"\n".into(),
                    intent: "stale write".into(),
                },
                None,
            )
            .await
            .unwrap();
        assert!(
            matches!(&stale_edit.kind, EventKind::ToolCall(c) if c.error.as_deref().is_some_and(|s| s.contains("changed")))
        );
        assert_eq!(
            std::fs::read_to_string(sibling.path().join("config.toml")).unwrap(),
            "mode = \"external\"\n"
        );
    }
}
