//! A native scout uses the same durable wire history as an ordinary role.
//! No private guidance, goal or memory may enter the shared prefix.
use super::*;
use crate::llm::{
    durable::{self, DurableTransport},
    retry, LlmResponse, Message, Role,
};
use crate::roles::{message_request, parse_response};
use serde_json::json;
use uuid::Uuid;

fn user(content: String) -> Message {
    Message {
        role: Role::User,
        content,
        images: Vec::new(),
    }
}

enum DiscoveryAction {
    Ready,
    Calls(Vec<FunctionCall>),
}

fn strip_ready_wrapper(line: &str) -> &str {
    line.trim()
        .trim_matches(['`', '*', '_', '"', '\'', '「', '」', '【', '】'])
        .trim()
        .trim_end_matches(['.', '!', '。', '！', ':', '：', ';', '；'])
        .trim()
}

fn is_ready_signal(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut lines = trimmed.lines().map(str::trim).filter(|line| !line.is_empty());
    let Some(first) = lines.next() else {
        return false;
    };
    let last = lines.next_back().unwrap_or(first);
    if strip_ready_wrapper(first).eq_ignore_ascii_case("READY")
        || strip_ready_wrapper(last).eq_ignore_ascii_case("READY")
    {
        return true;
    }
    let unwrapped = first
        .trim_start_matches(['`', '*', '_', '"', '\'', '「', '【'])
        .trim_start();
    if unwrapped
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("READY"))
    {
        let rest = unwrapped
            .get(5..)
            .unwrap_or_default()
            .trim_start_matches(['`', '*', '"', '\'', '」', '】']);
        if rest.is_empty()
            || rest.starts_with(|c: char| {
                c.is_whitespace()
                    || matches!(c, '.' | '!' | ':' | ';' | ',' | '-' | '—' | '。' | '！' | '：' | '，')
            })
        {
            return true;
        }
    }
    false
}

/// JSON backends don't implement native function calls. The ID is local to
/// validation and bookkeeping; only the actual messages enter their history.
fn action(
    response: LlmResponse,
    native: bool,
) -> std::result::Result<DiscoveryAction, RoleError> {
    match (native, response.tool_calls.len()) {
        (true, n) if n >= 1 => Ok(DiscoveryAction::Calls(response.tool_calls)),
        (true, 0) if is_ready_signal(&response.text) => Ok(DiscoveryAction::Ready),
        (false, 0) => {
            let (mut args, _) = parse_response::<Value>(response)?;
            let step = args
                .as_object_mut()
                .and_then(|fields| fields.remove("step"));
            match step
                .as_ref()
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("ready") => {
                    let valid_meta = args.as_object().is_some_and(|fields| {
                        fields
                            .keys()
                            .all(|key| matches!(key.as_str(), "intent" | "summary" | "reason"))
                    });
                    if valid_meta {
                        Ok(DiscoveryAction::Ready)
                    } else {
                        Err(RoleError::new("共同调查结束参数无效"))
                    }
                }
                Some(name @ ("read" | "inspect")) => Ok(DiscoveryAction::Calls(vec![FunctionCall {
                    name: name.to_owned(),
                    arguments: args.to_string(),
                    call_id: Uuid::new_v4().to_string(),
                }])),
                _ => Err(RoleError::new("共同调查需要一个读取操作或明确结束")),
            }
        }
        _ => Err(RoleError::new("共同调查调用未正确完成")),
    }
}

pub(super) const MAX_NATIVE_DISCOVERY_ROUNDS: usize = 8;

impl RunContext {
    pub(super) async fn gather_native(
        &self,
        node: &AgentNode,
        binding: &RoleClient,
        scout: &mut Executor,
        question: &str,
    ) -> Result<Option<Seed>> {
        let seed = SharedWindow::new(node.id);
        let client = binding
            .client
            .execution_session()
            .unwrap_or_else(|| binding.client.clone());
        let native = client.supports_native_tools();
        let transport = DurableTransport::new(
            client,
            self.runner.store.clone(),
            self.task,
            node.id,
            self.allowance.clone(),
            scout.model_limits.and_then(|limits| limits.output),
        );
        let assignment = scout.discovery_request(question);
        let mut request = message_request(
            scout.model(),
            &assignment.instructions,
            Some(seed.cache_key()),
            vec![user(assignment.goal)],
        );
        if native {
            request.tools = assignment.tools.clone();
        }
        let mut queries = Queries::default();
        let mut rounds = 0usize;
        let mut closing_round = false;
        self.role_event(
            node,
            scout.model(),
            RoleStatus::Running,
            "正在收集并行任务的共同材料".into(),
            TokenUsage::default(),
        )
        .await?;
        loop {
            self.check_budget().await?;
            self.check_request_admission()?;
            let (response, mut usage, _) = durable::complete_discovery_window(
                &self.runner.config.context,
                scout.model_limits,
                Uuid::new_v4(),
                retry::retry(
                    self.runner.store.tuning(),
                    Some((self.task, node.id)),
                    || transport.complete(request.clone()),
                ),
            )
            .await;
            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    let error = RoleError::from_model(error, usage);
                    self.charge(error.usage, 0).await?;
                    self.role_event(
                        node,
                        scout.model(),
                        RoleStatus::Failed,
                        "共同调查中断".into(),
                        error.usage,
                    )
                    .await?;
                    return Err(error.into());
                }
            };
            usage.add(response.usage);
            let tool_call_count = response.tool_calls.len();
            let text_preview: String = response.text.trim().chars().take(80).collect();
            let next = action(response, native);
            self.charge(usage, u64::from(matches!(&next, Ok(DiscoveryAction::Ready))))
                .await?;
            let (ready, status, summary) = match &next {
                Ok(DiscoveryAction::Ready) => {
                    let (ready, label) = queries.outcome(true);
                    (ready, RoleStatus::Completed, label)
                }
                _ => (false, RoleStatus::Running, "共同调查".into()),
            };
            self.role_event(node, scout.model(), status, summary, usage)
                .await?;
            let calls = match next {
                Ok(DiscoveryAction::Ready) => {
                    if ready {
                        if let Ok(Some(version)) =
                            seed.committed_version(&self.runner.store, self.task).await
                        {
                            let scope = crate::util::scope(&scout.workspace().to_string_lossy());
                            let prefix_hash = crate::util::hash(&format!(
                                "discovery|{}|{}|{}",
                                scope,
                                question.trim(),
                                crate::util::hash(&assignment.instructions),
                            ));
                            let config_hash = crate::memory::tree::cache::config_fingerprint(
                                scout.model().effort.as_str(),
                                &request.tools,
                                Some(&assignment.instructions),
                            );
                            let domain = crate::memory::tree::cache::PhysicalCacheDomain {
                                scope,
                                node_id: None,
                                prefix_hash,
                                provider_protocol: binding
                                    .client
                                    .provider_protocol()
                                    .unwrap_or("generic")
                                    .to_owned(),
                                auth_domain: crate::memory::tree::cache::auth_domain_from_identity(
                                    binding.client.provider_protocol(),
                                    binding.client.execution_identity(),
                                ),
                                model: scout.model().id.clone(),
                                config_hash,
                            };
                            if let Ok(Some(slot_key)) = self
                                .runner
                                .store
                                .register_warm_fork_checkpoint(
                                    &domain,
                                    self.task,
                                    seed.owner(),
                                    &format!("model:{}", seed.cache_key()),
                                    version,
                                )
                                .await
                            {
                                let _ = self
                                    .runner
                                    .store
                                    .record_cache_slot_observation(
                                        &slot_key,
                                        self.task,
                                        seed.owner(),
                                        usage.input_tokens,
                                        usage.cached_input_tokens,
                                    )
                                    .await;
                            }
                        }
                    }
                    return Ok(ready.then_some(Seed::Native(seed)));
                }
                Ok(DiscoveryAction::Calls(_)) if closing_round => {
                    tracing::info!(
                        task = %self.task,
                        agent = %node.id,
                        rounds,
                        observed = queries.observed,
                        "native shared discovery exceeded round limit during closing turn; falling back cleanly"
                    );
                    self.role_event(
                        node,
                        scout.model(),
                        RoleStatus::Completed,
                        "共同调查已达轮次上限，改为独立执行".into(),
                        TokenUsage::default(),
                    )
                    .await?;
                    return Ok(None);
                }
                Ok(DiscoveryAction::Calls(calls)) => calls,
                Err(error) if closing_round => {
                    tracing::info!(
                        task = %self.task,
                        agent = %node.id,
                        rounds,
                        observed = queries.observed,
                        %error,
                        "native shared discovery closing turn did not signal READY; falling back cleanly"
                    );
                    self.role_event(
                        node,
                        scout.model(),
                        RoleStatus::Completed,
                        "共同调查已达轮次上限，改为独立执行".into(),
                        TokenUsage::default(),
                    )
                    .await?;
                    return Ok(None);
                }
                Err(error) => {
                    tracing::warn!(
                        task = %self.task,
                        agent = %node.id,
                        native,
                        tool_calls = tool_call_count,
                        text_preview = %text_preview,
                        error = %error,
                        reason = "invalid_discovery_response",
                        "rejected native shared discovery response"
                    );
                    return Err(error.into());
                }
            };
            // Pre-validate every call in a parallel batch before executing any read.
            let mut batch_ids = HashSet::with_capacity(calls.len());
            for call in &calls {
                if !matches!(call.name.as_str(), "read" | "inspect") {
                    return Err(RoleError::new("公共调查只允许读取工作区").into());
                }
                if call.call_id.trim().is_empty()
                    || queries.calls.contains(&call.call_id)
                    || !batch_ids.insert(call.call_id.as_str())
                {
                    return Err(RoleError::new("共同调查工具调用标识为空或重复").into());
                }
            }
            request.messages.clear();
            if native {
                let mut outputs = Vec::with_capacity(calls.len());
                for call in calls {
                    let reply = self
                        .observe_shared(node, scout, &mut queries, call, &assignment.tools)
                        .await?;
                    let AgentInput::ToolResult {
                        call_id, content, ..
                    } = reply
                    else {
                        return Err(RoleError::new("共同调查缺少工具结果").into());
                    };
                    outputs.push(json!({
                        "type":"function_call_output", "call_id":call_id, "output":content
                    }));
                }
                request.context_items = outputs;
            } else {
                for call in calls {
                    let reply = self
                        .observe_shared(node, scout, &mut queries, call, &assignment.tools)
                        .await?;
                    let AgentInput::ToolResult { content, .. } = reply else {
                        return Err(RoleError::new("共同调查缺少工具结果").into());
                    };
                    request.messages.push(user(content));
                }
            }
            rounds += 1;
            if rounds >= MAX_NATIVE_DISCOVERY_ROUNDS {
                closing_round = true;
                if native {
                    request.tools.clear();
                    request.messages.push(user(
                        "Shared discovery reached the round limit. Stop calling tools and reply READY now to hand off to workers.".into(),
                    ));
                } else {
                    request.messages.push(user(
                        "Shared discovery reached the round limit. Stop calling tools and reply {\"step\":\"ready\"} now.".into(),
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(text: &str, calls: Vec<FunctionCall>) -> LlmResponse {
        LlmResponse {
            text: text.into(),
            tool_calls: calls,
            usage: TokenUsage::default(),
            replay: None,
        }
    }

    #[test]
    fn ready_signal_accepts_common_variants_and_rejects_negations() {
        for ok in [
            "READY",
            "READY.",
            "  ready!  ",
            "**READY**",
            "`READY`",
            "READY。",
            "READY: 已收集共同上下文",
            "READY - ready to split",
            "已读完相关文件。\nREADY.",
            "READY\nAll shared files have been read.",
        ] {
            assert!(is_ready_signal(ok), "expected ready for {ok:?}");
        }
        for bad in [
            "",
            "   ",
            "NOT READY",
            "I am not ready yet",
            "READY_TO_CONTINUE",
            "READ",
            "我还需要继续读文件",
            "需要进一步查看代码",
            r#"{"step":"edit","file":"a.txt"}"#,
        ] {
            assert!(!is_ready_signal(bad), "expected non-ready for {bad:?}");
        }
    }

    #[test]
    fn action_accepts_parallel_native_calls_and_lenient_ready_responses() {
        let calls = vec![
            FunctionCall {
                name: "read".into(),
                arguments: json!({"file":"a.txt","intent":"读 a"}).to_string(),
                call_id: "c1".into(),
            },
            FunctionCall {
                name: "inspect".into(),
                arguments: json!({"path":".","intent":"列目录"}).to_string(),
                call_id: "c2".into(),
            },
        ];
        match action(resp("", calls), true).unwrap() {
            DiscoveryAction::Calls(items) => assert_eq!(items.len(), 2),
            DiscoveryAction::Ready => panic!("expected parallel tool calls"),
        }
        assert!(matches!(
            action(resp("READY.", Vec::new()), true).unwrap(),
            DiscoveryAction::Ready
        ));
        assert!(action(resp("NOT READY", Vec::new()), true).is_err());

        assert!(matches!(
            action(resp(r#"{"step":"ready","intent":"done"}"#, Vec::new()), false).unwrap(),
            DiscoveryAction::Ready
        ));
        assert!(matches!(
            action(resp(r#"{"step":"READY"}"#, Vec::new()), false).unwrap(),
            DiscoveryAction::Ready
        ));
        assert!(action(resp(r#"{"step":"ready","file":"a.txt"}"#, Vec::new()), false).is_err());
    }
}
