use super::*;
use polaris_plugin_sdk::agent::{
    AgentAssignment, AgentClient, AgentEvent, AgentInput, AgentSession, SharedSession,
};

enum Common {
    Available,
    Unsupported,
    Failed,
    Empty,
    Stalled(Notify),
}

struct Native {
    starts: Mutex<Vec<AgentAssignment>>,
    shared: AtomicUsize,
    overlap: Barrier,
    common: Common,
}

struct Session {
    events: Mutex<VecDeque<AgentEvent>>,
}

impl Session {
    fn scripted(steps: Vec<Value>, input_tokens: u32) -> Box<dyn AgentSession> {
        let mut events = VecDeque::new();
        for (i, mut step) in steps.into_iter().enumerate() {
            let name = step.as_object_mut().unwrap().remove("step").unwrap();
            events.push_back(AgentEvent::Tool(FunctionCall {
                call_id: format!("call-{i}"),
                name: name.as_str().unwrap().into(),
                arguments: step.to_string(),
            }));
        }
        events.push_back(AgentEvent::Finished {
            usage: Some(TokenUsage {
                input_tokens,
                output_tokens: 17,
                cached_input_tokens: Some(5),
                ..Default::default()
            }),
        });
        Box::new(Self { events: Mutex::new(events) })
    }
}

#[async_trait]
impl AgentSession for Session {
    async fn input(&self, input: AgentInput) -> anyhow::Result<()> {
        if let AgentInput::ToolResult { content, is_error, .. } = input {
            assert!(!is_error, "{content}");
        }
        Ok(())
    }
    async fn poll(&self) -> anyhow::Result<Vec<AgentEvent>> {
        Ok(vec![self.events.lock().unwrap().pop_front().expect("unexpected extra turn")])
    }
}

#[async_trait]
impl LlmClient for Native {
    fn agent(&self) -> Option<&dyn AgentClient> {
        Some(self)
    }
    async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
        unreachable!("agent-only provider")
    }
}

#[async_trait]
impl AgentClient for Native {
    async fn start_shared(&self, req: AgentAssignment) -> anyhow::Result<Option<SharedSession>> {
        self.shared.fetch_add(1, Ordering::SeqCst);
        assert!(req.goal.starts_with("Locate the current input files"));
        assert!(req.goal.contains(r#"["first","second"]"#));
        assert!(!req.goal.contains("PRIVATE"));
        assert!(req.images.is_empty() && req.session_key.is_none() && req.fork_from.is_none() && !req.resume);
        assert!(!req.instructions.contains("PRIVATE"));
        assert_eq!(req.tools.len(), 2);
        assert!(req.tools.iter().all(|t| matches!(t["name"].as_str(), Some("read" | "inspect"))));
        let read = |file: &str| json!({"step":"read","file":file,"intent":"check input"});
        let steps = match &self.common {
            Common::Available => vec![read("a.txt"), read("b.txt")],
            Common::Unsupported => return Ok(None),
            Common::Failed => anyhow::bail!("native fork unavailable"),
            Common::Empty => vec![],
            Common::Stalled(entered) => {
                entered.notify_one();
                return std::future::pending().await;
            }
        };
        Ok(Some(SharedSession { id: "ephemeral-checkpoint".into(), session: Session::scripted(steps, 431) }))
    }

    async fn start(&self, req: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
        assert_eq!(
            req.fork_from.as_deref(),
            matches!(self.common, Common::Available).then_some("ephemeral-checkpoint")
        );
        assert!(req.session_key.is_some() && !req.resume);
        assert!(!req.goal.contains("workspace-only-original"));
        let file = if req.goal.contains("PRIVATE-A") { "a.txt" } else { "b.txt" };
        let req_without_fork = req.fork_from.is_none();
        self.starts.lock().unwrap().push(req);
        self.overlap.wait().await;
        let mut steps = vec![];
        if req_without_fork {
            steps.push(json!({"step":"read","file":file,"intent":"read independently"}));
        }
        steps.extend([edit(file, "changed"), verify(&check_file(file)), done()]);
        Ok(Session::scripted(steps, 83))
    }
}

async fn exercise(common: Common) {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    for file in ["a.txt", "b.txt"] {
        std::fs::write(work.path().join(file), "workspace-only-original").unwrap();
    }
    let mut delegated = delegate(vec![
        subtask("first", "executor", "PRIVATE-A", &check_file("a.txt")),
        subtask("second", "executor", "PRIVATE-B", &check_file("b.txt")),
    ]);
    delegated["shared_context"] = json!("Locate the current input files");
    let root = Script::new(vec![delegated, done()]);
    let worker = Arc::new(Native {
        shared: AtomicUsize::new(0),
        starts: Mutex::new(vec![]),
        overlap: Barrier::new(if matches!(common, Common::Stalled(_)) { 1 } else { 2 }),
        common,
    });
    let quality = Script::new(vec![json!({"passed":true,"reason":"Verified"}); 3]);
    let (runner, store) =
        setup_with_allowance(&work, &db, root.clone(), worker.clone(), root.clone(), quality, None).await;
    let task = runner.prepare("Use both workers".into()).await.unwrap();
    let cancel = runner.cancel_handle();
    let run = tokio::spawn(async move { runner.run_prepared(task).await });
    let stopped = if let Common::Stalled(entered) = &worker.common {
        let leader = tokio::time::timeout(Duration::from_secs(5), async {
            entered.notified().await;
            loop {
                let children: Vec<_> =
                    store.agents(task).await.unwrap().into_iter().filter(|n| n.parent_id.is_some()).collect();
                if let Some(leader) = children.iter().find(|n| n.status == AgentStatus::Running).cloned() {
                    if let Some(peer) = children.iter().find(|n| n.status == AgentStatus::Waiting) {
                        if peer.wait_reason == Some(AgentWaitReason::PeerDiscovery)
                            && peer.wait_target.as_deref() == Some(leader.title.as_str())
                        {
                            break leader;
                        }
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(worker.starts.lock().unwrap().is_empty());
        assert!(cancel.stop_agent(leader.id));
        Some(leader)
    } else {
        None
    };
    let report = tokio::time::timeout(Duration::from_secs(8), run).await.unwrap().unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(worker.shared.load(Ordering::SeqCst), 1);
    for agent in store.agents(task).await.unwrap() {
        assert_eq!(agent.wait_reason, None, "wait_reason should be cleared after completion: {agent:?}");
        assert_eq!(agent.wait_target, None, "wait_target should be cleared after completion: {agent:?}");
    }
    if let Some(leader) = stopped {
        let saved_leader = store.agent(task, leader.id).await.unwrap();
        assert_eq!(saved_leader.status, AgentStatus::Cancelled);
        assert_eq!(saved_leader.wait_reason, None);
        assert_eq!(saved_leader.wait_target, None);
        assert_eq!(worker.starts.lock().unwrap().len(), 1);
        let (original, edited) =
            if leader.title == "first" { ("a.txt", "b.txt") } else { ("b.txt", "a.txt") };
        assert_eq!(std::fs::read_to_string(work.path().join(original)).unwrap(), "workspace-only-original");
        assert_eq!(std::fs::read_to_string(work.path().join(edited)).unwrap(), "changed");
        return;
    }
    let chat = store.chat_messages(task).await.unwrap();
    assert_eq!(chat.iter().filter(|m| m.kind == ChatKind::Tool && m.content.starts_with("读取 ")).count(), 2);
    let events = store.events_after(task, EventSeq::ZERO).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                &e.kind,
                EventKind::RoleActivity {
                    input_tokens: 431,
                    output_tokens: 17,
                    cached_input_tokens: Some(5),
                    ..
                }
            ))
            .count(),
        usize::from(matches!(worker.common, Common::Available | Common::Empty))
    );
    for file in ["a.txt", "b.txt"] {
        assert_eq!(std::fs::read_to_string(work.path().join(file)).unwrap(), "changed");
    }
    let starts = worker.starts.lock().unwrap();
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0].session_key, starts[1].session_key);
    assert!(starts.iter().all(|s| s.goal.contains("PRIVATE-A") ^ s.goal.contains("PRIVATE-B")));
    assert!(root
        .calls
        .lock()
        .unwrap()
        .iter()
        .flat_map(|r| &r.messages)
        .all(|m| !m.content.contains("workspace-only-original")));
}

#[tokio::test]
async fn forks_once_before_parallel_private_goals_and_merges_both_edits() {
    exercise(Common::Available).await;
}

#[tokio::test]
async fn unavailable_discovery_falls_back_to_independent_assignments() {
    for mode in [Common::Unsupported, Common::Failed, Common::Empty] {
        exercise(mode).await;
    }
}

#[tokio::test]
async fn stopping_the_scout_releases_peers_without_repeating_discovery() {
    exercise(Common::Stalled(Notify::new())).await;
}
