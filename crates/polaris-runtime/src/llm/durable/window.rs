//! The projection stores metadata and a sequence of physical input batches.
//! The latest committed window stays local to its transport until the version changes.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Batch {
    Native(ReplayHistory),
    Messages {
        system: Option<String>,
        messages: Vec<Message>,
        items: Vec<Value>,
    },
}

#[derive(Default)]
pub(super) struct Offset {
    native: usize,
    messages: usize,
    items: usize,
}

impl Timeline {
    pub(super) fn offset(&self) -> Offset {
        Offset {
            native: self.replay.as_ref().map_or(0, |r| r.input.len()),
            messages: self.messages.len(),
            items: self.items.len(),
        }
    }

    fn delta(&self, start: Offset) -> Batch {
        match &self.replay {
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
        let cached = self.cache.lock().unwrap().take();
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
        let batches = self
            .store
            .context_batches(self.task, self.agent, stream)
            .await
            .map_err(storage)?;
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
        let request = |content| LlmRequest { tools: vec![],
            replay: None,
            context_items: vec![],
            prompt_cache_key: Some("test".into()),
            reasoning_effort: None,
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
    }
}
