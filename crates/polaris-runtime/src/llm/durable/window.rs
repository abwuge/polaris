//! The projection stores metadata and a sequence of physical input batches.
//! The latest committed window stays local to its transport until the version changes.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Batch {
    // Only the first batch of a new role can reference a sealed investigation
    // or a verified cross-task warm prefix checkpoint. Compaction materializes
    // a standalone window.
    Fork {
        source_task: TaskId,
        owner: AgentId,
        source_stream: String,
        version: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix_hash: Option<String>,
    },
    // A fresh window, compaction, revocation, or changed provider envelope
    // carries its own exact scope and parameters. Never read the audit log.
    Native(ReplayHistory),
    NativeAppend {
        start: usize,
        sent_len: usize,
        input: Vec<Value>,
    },
    Messages {
        system: Option<String>,
        messages: Vec<Message>,
        items: Vec<Value>,
    },
}

/// A private, one-use stream in the first worker's scope. Its producer drops
/// the transport before handing the handle to any sibling.
pub(crate) struct SharedWindow {
    owner: AgentId,
    id: Uuid,
}

impl SharedWindow {
    pub(crate) fn new(owner: AgentId) -> Self {
        Self {
            owner,
            id: Uuid::new_v4(),
        }
    }

    pub(crate) fn owner(&self) -> AgentId {
        self.owner
    }

    pub(super) fn key(id: Uuid) -> String {
        format!("polaris:shared:{id}")
    }

    pub(crate) fn cache_key(&self) -> String {
        Self::key(self.id)
    }

    /// Return the committed window version of this shared discovery stream if
    /// sealed and ready for cross-session/sibling forking.
    pub(crate) async fn committed_version(
        &self,
        store: &Store,
        task: TaskId,
    ) -> Result<Option<Uuid>, LlmError> {
        let source = format!("model:{}", self.cache_key());
        let state = store
            .context_state::<Timeline>(task, self.owner, &source)
            .await
            .map_err(storage)?;
        Ok(state
            .filter(|s| s.shared_cache.is_none() && s.has_history() && s.receipt.is_some())
            .map(|s| s.version))
    }

    pub(crate) async fn fork(
        &self,
        store: &Store,
        task: TaskId,
        child: AgentId,
        key: &str,
    ) -> Result<(), LlmError> {
        self.fork_from_task(store, task, task, child, key, None).await
    }

    /// Fork a committed `SharedWindow` from `source_task` into `target_task`'s
    /// `child` agent, optionally guarded by a logical `prefix_hash` so tree
    /// invalidation immediately prevents stale cross-task forks.
    pub(crate) async fn fork_from_task(
        &self,
        store: &Store,
        source_task: TaskId,
        target_task: TaskId,
        child: AgentId,
        key: &str,
        prefix_hash: Option<String>,
    ) -> Result<(), LlmError> {
        let source_stream = format!("model:{}", self.cache_key());
        let mut state = store
            .context_state::<Timeline>(source_task, self.owner, &source_stream)
            .await
            .map_err(storage)?
            .filter(|s| s.shared_cache.is_none() && s.has_history() && s.receipt.is_some())
            .ok_or_else(|| LlmError::Parse("共同调查缺少已提交的上下文".into()))?;
        if let Some(ref hash) = prefix_hash {
            if !store.prefix_hash_valid(hash).await.map_err(storage)? {
                return Err(LlmError::Parse("分叉引用的逻辑前缀已失效".into()));
            }
        }
        let fork = Batch::Fork {
            source_task,
            owner: self.owner,
            source_stream,
            version: state.version,
            prefix_hash,
        };
        state.version = Uuid::new_v4();
        state.receipt = None;
        state.shared_cache = Some(self.id);
        // CAS against a missing stream. Never overwrite a resumed child.
        store
            .commit_model_turn(
                target_task,
                child,
                &format!("model:{key}"),
                ("fork", &fork),
                &state,
                &BTreeMap::new(),
                (true, None, &fork),
            )
            .await
            .map_err(storage)
    }

    /// Fork a verified cross-task warm prefix checkpoint registered in
    /// `context_cache_slots` into `target_task`'s `child` agent.
    pub(crate) async fn fork_warm_checkpoint(
        store: &Store,
        checkpoint: &crate::memory::tree::cache::WarmForkCheckpoint,
        target_task: TaskId,
        child: AgentId,
        key: &str,
    ) -> Result<(), LlmError> {
        let (_, source_workspace) = store
            .get_task(checkpoint.source_task)
            .await
            .map_err(storage)?;
        let (_, target_workspace) = store
            .get_task(target_task)
            .await
            .map_err(storage)?;
        if crate::util::scope(&source_workspace) != crate::util::scope(&target_workspace) {
            return Err(LlmError::Parse("禁止跨项目执行热分叉检查点".into()));
        }
        if !store
            .prefix_hash_valid(&checkpoint.prefix_hash)
            .await
            .map_err(storage)?
        {
            return Err(LlmError::Parse("跨任务分叉引用的逻辑前缀已失效".into()));
        }
        let mut state = store
            .context_state::<Timeline>(
                checkpoint.source_task,
                checkpoint.source_agent,
                &checkpoint.source_stream,
            )
            .await
            .map_err(storage)?
            .filter(|s| {
                s.version == checkpoint.source_version
                    && s.has_history()
                    && s.receipt.is_some()
            })
            .ok_or_else(|| LlmError::Parse("跨任务分叉源检查点已变更或不存在".into()))?;
        let fork = Batch::Fork {
            source_task: checkpoint.source_task,
            owner: checkpoint.source_agent,
            source_stream: checkpoint.source_stream.clone(),
            version: state.version,
            prefix_hash: Some(checkpoint.prefix_hash.clone()),
        };
        state.version = Uuid::new_v4();
        state.receipt = None;
        state.shared_cache = None;
        state.routed_cache_key = Some(checkpoint.prompt_cache_key.clone());
        store
            .commit_model_turn(
                target_task,
                child,
                &format!("model:{key}"),
                ("fork", &fork),
                &state,
                &BTreeMap::new(),
                (true, None, &fork),
            )
            .await
            .map_err(storage)
    }
}

#[derive(Default)]
pub(super) struct Offset {
    native: usize,
    inherit_envelope: bool,
    messages: usize,
    items: usize,
}

// Compare the exact JSON envelope without serializing the entire schema twice.
// Plain Value equality can ignore key order and treats -0.0 and 0.0 as equal.
fn same_parameters(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|((k, v), (l, w))| k == l && same_parameters(v, w))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(v, w)| same_parameters(v, w))
        }
        (Value::Number(a), Value::Number(b)) => {
            a == b && a.as_f64().map(f64::to_bits) == b.as_f64().map(f64::to_bits)
        }
        _ => a == b,
    }
}

impl Timeline {
    pub(super) fn offset(&self, next: Option<&ReplayHistory>) -> Offset {
        let inherit_envelope = self.replay.as_ref().zip(next).is_some_and(|(old, new)| {
            old.scope == new.scope && same_parameters(&old.parameters, &new.parameters)
        });
        Offset {
            inherit_envelope,
            native: self.replay.as_ref().map_or(0, |r| r.input.len()),
            messages: self.messages.len(),
            items: self.items.len(),
        }
    }

    fn delta(&self, start: Offset) -> Batch {
        match &self.replay {
            Some(native) if start.inherit_envelope => Batch::NativeAppend {
                start: start.native,
                sent_len: native.sent_len,
                input: native.input[start.native..].to_vec(),
            },
            Some(native) => Batch::Native(ReplayHistory {
                scope: native.scope.clone(),
                parameters: native.parameters.clone(),
                sent_len: native.sent_len,
                input: native.input[start.native..].to_vec(),
            }),
            None => Batch::Messages {
                system: if start.messages == 0 {
                    self.system.clone()
                } else {
                    None
                },
                messages: self.messages[start.messages..].to_vec(),
                items: self.items[start.items..].to_vec(),
            },
        }
    }

    fn restore(&mut self, batches: Vec<Batch>) -> Result<(), LlmError> {
        if batches.is_empty() {
            return Err(LlmError::Parse("模型上下文缺少已提交的窗口".into()));
        }
        for batch in batches {
            match batch {
                Batch::Native(mut native) if self.messages.is_empty() && self.items.is_empty() => {
                    if let Some(previous) = &mut self.replay {
                        previous.input.append(&mut native.input);
                        native.input = std::mem::take(&mut previous.input);
                    }
                    if native.sent_len > native.input.len() {
                        return Err(LlmError::Parse("模型上下文长度不一致".into()));
                    }
                    self.replay = Some(native);
                }
                Batch::NativeAppend {
                    start,
                    sent_len,
                    input,
                } => {
                    let history = self
                        .replay
                        .as_mut()
                        .filter(|r| r.input.len() == start)
                        .ok_or_else(|| LlmError::Parse("模型上下文缺少匹配的原生前缀".into()))?;
                    if sent_len < start || sent_len - start > input.len() {
                        return Err(LlmError::Parse("模型上下文长度不一致".into()));
                    }
                    history.input.extend(input);
                    history.sent_len = sent_len;
                }
                Batch::Messages {
                    system,
                    messages,
                    items,
                } if self.replay.is_none() => {
                    if self.messages.is_empty() {
                        self.system = system;
                    }
                    self.messages.extend(messages);
                    self.items.extend(items);
                }
                _ => return Err(LlmError::Parse("模型上下文格式不一致".into())),
            }
        }
        Ok(())
    }
}

impl DurableTransport {
    async fn version(&self, stream: &str) -> Result<Option<Uuid>, LlmError> {
        let version = self
            .store
            .context_state_text_field(self.task, self.agent, stream, "$.version")
            .await
            .map_err(storage)?;
        version
            .map(|v| Uuid::parse_str(&v).map_err(|e| LlmError::Parse(e.to_string())))
            .transpose()
    }

    pub(super) async fn window(&self, stream: &str, revoked: bool) -> Result<Timeline, LlmError> {
        let cached = self.cache.lock().unwrap().remove(stream);
        if revoked {
            // Keep the expected version for the atomic replacement, but no old content.
            return Ok(Timeline {
                version: self.version(stream).await?.unwrap_or_default(),
                ..Default::default()
            });
        }
        if let Some(state) = cached {
            if Some(state.version) == self.version(stream).await? {
                return Ok(state);
            }
        }
        let Some(mut state) = self
            .store
            .context_state::<Timeline>(self.task, self.agent, stream)
            .await
            .map_err(storage)?
        else {
            return Ok(Timeline::default());
        };
        let mut batches = self
            .store
            .context_batches(self.task, self.agent, stream)
            .await
            .map_err(storage)?;
        if let Some(Batch::Fork {
            source_task,
            owner,
            source_stream,
            version,
            prefix_hash,
        }) = batches.first()
        {
            if let Some(hash) = prefix_hash {
                if !self.store.prefix_hash_valid(hash).await.map_err(storage)? {
                    return Err(LlmError::Parse("分叉引用的逻辑前缀已失效".into()));
                }
            }
            let mut prefix = self
                .store
                .context_batches(*source_task, *owner, source_stream)
                .await
                .map_err(storage)?;
            let committed = self
                .store
                .context_state_text_field(*source_task, *owner, source_stream, "$.version")
                .await
                .map_err(storage)?;
            if prefix.is_empty() || committed != Some(version.to_string()) {
                return Err(LlmError::Parse("分叉引用的共同调查已改变".into()));
            }
            prefix.extend(batches.into_iter().skip(1));
            batches = prefix;
        }
        if Some(state.version) != self.version(stream).await? {
            return Err(LlmError::Provider("模型上下文已更新，请重试".into()));
        }
        state.restore(batches)?;
        Ok(state)
    }

    pub(super) async fn commit_window(
        &self,
        stream: &str,
        event: (&str, &Value),
        state: &mut Timeline,
        updates: &BTreeMap<String, Value>,
        offset: Option<Offset>,
    ) -> Result<(), LlmError> {
        let previous = (!state.version.is_nil()).then_some(state.version);
        state.version = Uuid::new_v4();
        let reset = offset.is_none();
        let batch = state.delta(offset.unwrap_or_default());
        self.store
            .commit_model_turn(
                self.task,
                self.agent,
                stream,
                event,
                state,
                updates,
                (reset, previous, &batch),
            )
            .await
            .map_err(storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::native_fixture::NativeFixture;

    #[test]
    fn only_exact_native_envelopes_are_shared_and_appends_require_their_prefix() {
        let mut state = Timeline::default();
        let mut restored = Timeline::default();
        let mut rows = vec![];
        for (scope, tool, temperature, append) in [
            ("one", "read", 0.0, false),
            ("one", "read", 0.0, true),
            ("one", "edit", 0.0, false),
            ("one", "edit", -0.0, false),
            ("two", "edit", -0.0, false),
            ("two", "edit", -0.0, true),
        ] {
            let mut input = state
                .replay
                .as_ref()
                .map(|r| r.input.clone())
                .unwrap_or_default();
            input.push(json!({"role":"user","content":"请求"}));
            let sent_len = input.len();
            input.push(json!({"type":"reasoning","encrypted_content":"opaque"}));
            let next = ReplayHistory {
                scope: scope.into(),
                parameters: json!({"tools":[{"name":tool}],"temperature":temperature}),
                input,
                sent_len,
            };
            let start = state.offset(Some(&next));
            state.replay = Some(next);
            let batch = state.delta(start);
            assert_eq!(matches!(batch, Batch::NativeAppend { .. }), append);
            let row = serde_json::to_vec(&batch).unwrap();
            restored
                .restore(vec![serde_json::from_slice(&row).unwrap()])
                .unwrap();
            assert_eq!(
                serde_json::to_vec(&restored.replay).unwrap(),
                serde_json::to_vec(&state.replay).unwrap()
            );
            rows.push(row);
        }
        let read = |i: usize| serde_json::from_slice(&rows[i]).unwrap();
        assert!(Timeline::default().restore(vec![read(1)]).is_err());
        assert!(Timeline::default().restore(vec![read(0), read(5)]).is_err());
        for sent_len in [1, 5] {
            let mut invalid = read(1);
            let Batch::NativeAppend { sent_len: n, .. } = &mut invalid else {
                unreachable!()
            };
            *n = sent_len;
            assert!(Timeline::default().restore(vec![read(0), invalid]).is_err());
        }
    }

    #[tokio::test]
    async fn fork_is_pinned_durable_and_independent_after_compaction_or_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.db");
        let store = Arc::new(Store::open(&path).await.unwrap());
        let task = store.queue_task("split".into(), ".", false).await.unwrap();
        let owner = AgentId::new();
        let peer = AgentId::new();
        let seed = SharedWindow::new(owner);
        let provider = Arc::new(NativeFixture::default());
        let transport = |store: &Arc<Store>, agent| {
            DurableTransport::new(provider.clone(), store.clone(), task, agent, None, None)
        };
        let request = |key: &str, text: &str| {
            crate::roles::message_request(
                &"test".into(),
                "instructions",
                Some(key.into()),
                vec![Message {
                    role: Role::User,
                    content: text.to_owned(),
                    images: vec![],
                }],
            )
        };
        let stream = "model:branch";
        let source = seed.cache_key();
        transport(&store, owner)
            .complete(request(&source, "original observation"))
            .await
            .unwrap();
        let common = provider.windows.lock().unwrap()[0].clone();
        for child in [owner, peer] {
            seed.fork(&store, task, child, "branch").await.unwrap();
            assert!(seed.fork(&store, task, child, "branch").await.is_err());
            let state = transport(&store, child)
                .window(stream, false)
                .await
                .unwrap();
            assert!(state.receipt.is_none());
            assert_eq!(state.replay.as_ref(), Some(&common));
            let batches = store
                .context_batches::<Batch>(task, child, stream)
                .await
                .unwrap();
            assert!(matches!(batches.as_slice(), [Batch::Fork { .. }]));
        }
        transport(&store, peer)
            .complete(request("branch", "private to peer"))
            .await
            .unwrap();
        let private = provider.windows.lock().unwrap()[1].clone();
        let reopened = Arc::new(Store::open(&path).await.unwrap());
        assert_eq!(
            transport(&reopened, peer)
                .window(stream, false)
                .await
                .unwrap()
                .replay,
            Some(private)
        );
        assert_eq!(
            transport(&reopened, owner)
                .window(stream, false)
                .await
                .unwrap()
                .replay,
            Some(common)
        );
        let settings = ContextSettings {
            trigger_bytes: Some(1),
            ..Default::default()
        };
        let compact = transport(&reopened, peer);
        let (result, _, compacted) = complete_window(
            &settings,
            None,
            Uuid::new_v4(),
            compact.complete(request("branch", "after compact")),
        )
        .await;
        result.unwrap();
        assert!(compacted);
        let current = transport(&reopened, peer)
            .window(stream, false)
            .await
            .unwrap()
            .replay
            .unwrap();
        assert_eq!(current.input[0]["type"], "compaction");
        assert_eq!(current.parameters["prompt_cache_key"], source);
        assert!(!serde_json::to_string(&current)
            .unwrap()
            .contains("original observation"));
        // A mutated source must never silently replace the sealed parent.
        transport(&store, owner)
            .complete(request(&source, "changed"))
            .await
            .unwrap();
        assert!(transport(&store, owner)
            .window(stream, false)
            .await
            .is_err());
        assert_eq!(
            transport(&store, peer)
                .window(stream, false)
                .await
                .unwrap()
                .replay,
            Some(current)
        );
        in_turn(transport(&store, owner).execute(
            request("branch", "fresh"),
            &BTreeMap::new(),
            Some("revoked"),
            None,
        ))
        .await
        .unwrap();
        let fresh = transport(&store, owner)
            .window(stream, false)
            .await
            .unwrap()
            .replay
            .unwrap();
        assert_eq!(fresh.parameters["prompt_cache_key"], "branch");
        assert!(!serde_json::to_string(&fresh)
            .unwrap()
            .contains("original observation"));
    }

    #[tokio::test]
    async fn long_window_appends_only_new_items_and_replaces_revoked_batches_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("window.db")).await.unwrap());
        let task = store.queue_task("window".into(), ".", false).await.unwrap();
        let agent = AgentId::new();
        let provider = Arc::new(NativeFixture::default());
        let transport =
            || DurableTransport::new(provider.clone(), store.clone(), task, agent, None, None);
        let client = transport();
        let request = |content| LlmRequest {
            tools: vec![],
            replay: None,
            context_items: vec![],
            prompt_cache_key: Some("test".into()),
            model: "test".into(),
            system: None,
            messages: vec![Message {
                role: Role::User,
                content,
                images: vec![],
            }],
            temperature: None,
            max_tokens: None,
        };
        let stream = "model:test";
        let settings = ContextSettings::default();
        let mut last = Uuid::nil();
        for i in 0..16 {
            last = Uuid::new_v4();
            let text = format!("observation {i:02} {}", "x".repeat(4096));
            complete_window(&settings, None, last, client.complete(request(text)))
                .await
                .0
                .unwrap();
        }
        let batches: Vec<String> =
            sqlx::query_scalar("SELECT body FROM context_batches WHERE stream=? ORDER BY seq")
                .bind(stream)
                .fetch_all(&store.pool)
                .await
                .unwrap();
        assert_eq!(batches.len(), 16);
        for (i, row) in batches.iter().enumerate() {
            assert_eq!(row.contains("\"parameters\""), i == 0);
            assert_eq!(row.matches("observation").count(), 1);
            assert!(row.contains(&format!("observation {i:02}")));
        }
        let metadata: Value = store
            .context_state(task, agent, stream)
            .await
            .unwrap()
            .unwrap();
        assert!(metadata.get("replay").is_none());
        assert!(!metadata.to_string().contains("observation"));

        let resumed = transport();
        let mut stale = resumed.window(stream, false).await.unwrap();
        assert_eq!(
            stale.replay.as_ref(),
            provider.windows.lock().unwrap().last()
        );
        complete_window(
            &settings,
            None,
            last,
            resumed.complete(request("duplicate".into())),
        )
        .await
        .0
        .unwrap();
        assert_eq!(provider.requests.lock().unwrap().len(), 16);

        // A failed last insert must roll back the receipt and all earlier
        // writes in this transaction, even when replacing the whole window.
        sqlx::query(
            "CREATE TRIGGER fail_batch BEFORE INSERT ON context_batches
                     BEGIN SELECT RAISE(ABORT, 'simulated interruption'); END",
        )
        .execute(&store.pool)
        .await
        .unwrap();
        for revoked in [None, Some("revoked")] {
            let attempt = in_turn(client.execute(
                request("not committed".into()),
                &BTreeMap::new(),
                revoked,
                None,
            ))
            .await;
            assert!(
                matches!(attempt, Err(LlmError::Provider(e)) if e.contains("simulated interruption"))
            );
            let current = transport().window(stream, false).await.unwrap();
            assert_eq!(current.version, stale.version);
            assert_eq!(current.replay, stale.replay);
            assert_eq!(current.receipt.unwrap().id, last);
        }
        sqlx::query("DROP TRIGGER fail_batch")
            .execute(&store.pool)
            .await
            .unwrap();
        let journal: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM context_events WHERE stream=? AND kind='response'
             AND json_extract(body,'$.provider.parameters.prompt_cache_key')='test'",
        )
        .bind(stream)
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!(journal, 16);
        let other = DurableTransport::new(
            provider.clone(),
            store.clone(),
            task,
            AgentId::new(),
            None,
            None,
        );
        assert!(other.window(stream, false).await.unwrap().replay.is_none());
        assert!(client
            .window("model:other", false)
            .await
            .unwrap()
            .replay
            .is_none());

        in_turn(client.execute(
            request("new epoch".into()),
            &BTreeMap::new(),
            Some("revoked"),
            None,
        ))
        .await
        .unwrap();
        assert!(provider
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .replay
            .is_none());
        assert!(resumed
            .commit_window(
                stream,
                ("response", &Value::Null),
                &mut stale,
                &BTreeMap::new(),
                None
            )
            .await
            .is_err());
        let restored = transport()
            .window(stream, false)
            .await
            .unwrap()
            .replay
            .unwrap();
        assert_eq!(restored.input[0]["content"], "new epoch");
        assert_eq!(restored.input.len(), 3);

        let compact = ContextSettings {
            enabled: true,
            trigger_bytes: Some(1),
            keep_recent_steps: 1,
        };
        let (result, _, compacted) = complete_window(
            &compact,
            None,
            Uuid::new_v4(),
            client.complete(request("after compact".into())),
        )
        .await;
        result.unwrap();
        assert!(compacted);
        let reopened = transport()
            .window(stream, false)
            .await
            .unwrap()
            .replay
            .unwrap();
        assert_eq!(reopened.input[0]["type"], "compaction");
        assert_eq!(reopened.input[1]["content"], "after compact");
        assert_eq!(Some(&reopened), provider.windows.lock().unwrap().last());
    }

    #[tokio::test]
    async fn fork_warm_checkpoint_rejects_cross_project_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let ws_a = dir.path().join("project-a");
        let ws_b = dir.path().join("project-b");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();
        let task_a = store
            .create_submitted_task_with_attachments(
                TaskId::new(),
                "sig-source",
                "source task".into(),
                &ws_a.display().to_string(),
                false,
                false,
                polaris_core::TaskStatus::Pending,
                crate::store::InitialImages::Pasted(&[]),
                &[],
                None,
            )
            .await
            .unwrap();
        let task_b = store
            .create_submitted_task_with_attachments(
                TaskId::new(),
                "sig-target",
                "target task".into(),
                &ws_b.display().to_string(),
                false,
                false,
                polaris_core::TaskStatus::Pending,
                crate::store::InitialImages::Pasted(&[]),
                &[],
                None,
            )
            .await
            .unwrap();
        let source_agent = store.agents(task_a).await.unwrap()[0].id;
        let target_agent = store.agents(task_b).await.unwrap()[0].id;
        let domain = crate::memory::tree::cache::PhysicalCacheDomain {
            scope: crate::util::scope(&ws_a.display().to_string()),
            node_id: None,
            prefix_hash: "shared-prefix-hash".into(),
            provider_protocol: "openai_responses".into(),
            auth_domain: "auth-1".into(),
            model: "gpt-5".into(),
            config_hash: "cfg-1".into(),
        };
        let source_version = Uuid::new_v4();
        store
            .register_warm_fork_checkpoint(
                &domain,
                task_a,
                source_agent,
                "model:main",
                source_version,
            )
            .await
            .unwrap();
        let checkpoint = store
            .find_warm_fork_checkpoint(&domain)
            .await
            .unwrap()
            .unwrap();

        let err = SharedWindow::fork_warm_checkpoint(
            &store,
            &checkpoint,
            task_b,
            target_agent,
            "main",
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("禁止跨项目"),
            "unexpected error: {err}"
        );
    }
}
