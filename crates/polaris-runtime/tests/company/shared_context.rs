use super::*;
use polaris_plugin_sdk::agent::{
    AgentAssignment, AgentClient, AgentEvent, AgentInput, AgentSession, SharedSession,
};

enum Common {
    Available,
    Unsupported,
    Failed,
    PollFailed,
    TransientThenAvailable,
    Empty,
    Stalled(Notify),
}

struct Native {
    starts: Mutex<Vec<AgentAssignment>>,
    shared: AtomicUsize,
    forgotten: Mutex<Vec<String>>,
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
    async fn forget(&self, session_key: &str) -> anyhow::Result<()> {
        self.forgotten.lock().unwrap().push(session_key.to_owned());
        Ok(())
    }

    async fn start_shared(&self, req: AgentAssignment) -> anyhow::Result<Option<SharedSession>> {
        let attempt = self.shared.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(req.goal.starts_with("Locate the current input files"));
        assert!(req.goal.contains(r#"["first","second"]"#));
        assert!(!req.goal.contains("PRIVATE"));
        assert!(req.images.is_empty() && req.session_key.is_none() && req.fork_from.is_none() && !req.resume);
        assert!(!req.instructions.contains("PRIVATE"));
        assert_eq!(req.tools.len(), 2);
        assert!(req.tools.iter().all(|t| matches!(t["name"].as_str(), Some("read" | "inspect"))));
        let read = |file: &str| json!({"step":"read","file":file,"intent":"check input"});
        let id = format!("ephemeral-checkpoint-{attempt}");
        match &self.common {
            Common::Available => Ok(Some(SharedSession {
                id,
                session: Session::scripted(vec![read("a.txt"), read("b.txt")], 431),
            })),
            Common::Unsupported => Ok(None),
            Common::Failed => anyhow::bail!("native fork unavailable"),
            Common::PollFailed => Ok(Some(SharedSession {
                id,
                session: Box::new(Session {
                    events: Mutex::new(VecDeque::from([AgentEvent::Failed(
                        "simulated poll failure".into(),
                    )])),
                }),
            })),
            Common::TransientThenAvailable => {
                if attempt == 1 {
                    Ok(Some(SharedSession {
                        id,
                        session: Box::new(Session {
                            events: Mutex::new(VecDeque::from([AgentEvent::Transient {
                                kind: polaris_plugin_sdk::llm::TransientKind::Http(429),
                                message: "temporary blip".into(),
                                retry_after: Some(Duration::from_millis(1)),
                            }])),
                        }),
                    }))
                } else {
                    Ok(Some(SharedSession {
                        id,
                        session: Session::scripted(vec![read("a.txt"), read("b.txt")], 431),
                    }))
                }
            }
            Common::Empty => Ok(Some(SharedSession {
                id,
                session: Session::scripted(vec![], 431),
            })),
            Common::Stalled(entered) => {
                entered.notify_one();
                std::future::pending().await
            }
        }
    }

    async fn start(&self, req: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
        let expected_fork = match &self.common {
            Common::Available => Some("ephemeral-checkpoint-1"),
            Common::TransientThenAvailable => Some("ephemeral-checkpoint-2"),
            _ => None,
        };
        assert_eq!(req.fork_from.as_deref(), expected_fork);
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
        forgotten: Mutex::new(vec![]),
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
    let expected_shared = if matches!(worker.common, Common::TransientThenAvailable) {
        2
    } else {
        1
    };
    assert_eq!(worker.shared.load(Ordering::SeqCst), expected_shared);
    let forgotten = worker.forgotten.lock().unwrap().clone();
    match &worker.common {
        Common::Available | Common::Empty | Common::PollFailed => {
            assert_eq!(forgotten, vec!["ephemeral-checkpoint-1".to_owned()]);
        }
        Common::TransientThenAvailable => {
            assert_eq!(
                forgotten,
                vec![
                    "ephemeral-checkpoint-1".to_owned(),
                    "ephemeral-checkpoint-2".to_owned(),
                ]
            );
        }
        Common::Unsupported | Common::Failed | Common::Stalled(_) => {
            assert!(forgotten.is_empty());
        }
    }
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
        usize::from(matches!(
            worker.common,
            Common::Available | Common::TransientThenAvailable | Common::Empty
        ))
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
    exercise(Common::TransientThenAvailable).await;
}

#[tokio::test]
async fn unavailable_discovery_falls_back_to_independent_assignments() {
    for mode in [Common::Unsupported, Common::Failed, Common::PollFailed, Common::Empty] {
        exercise(mode).await;
    }
}

#[tokio::test]
async fn stopping_the_scout_releases_peers_without_repeating_discovery() {
    exercise(Common::Stalled(Notify::new())).await;
}

#[tokio::test]
async fn native_shared_discovery_bounds_rounds_and_recovers_cleanly() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("a.txt"), "orig-a").unwrap();
    std::fs::write(work.path().join("b.txt"), "orig-b").unwrap();

    // Native worker client: during shared discovery keeps requesting `read` forever (never READY)
    // to prove `gather_native` caps rounds and gracefully falls back; for ordinary workers edits its file.
    struct EndlessScoutWorker {
        discovery_turns: AtomicUsize,
        worker_turns: Mutex<std::collections::HashMap<String, (String, usize)>>,
    }
    #[async_trait]
    impl LlmClient for EndlessScoutWorker {
        fn supports_native_tools(&self) -> bool {
            true
        }
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let cache_key = req.prompt_cache_key.clone().unwrap_or_default();
            if cache_key.starts_with("polaris:shared:") {
                let n = self.discovery_turns.fetch_add(1, Ordering::SeqCst) + 1;
                // Even on the closing round, keep trying to call a tool to exercise forced graceful fallback.
                return Ok(LlmResponse {
                    text: String::new(),
                    tool_calls: vec![FunctionCall {
                        call_id: format!("disc-call-{n}"),
                        name: "read".into(),
                        arguments: json!({"file":"a.txt","intent":"keep reading"}).to_string(),
                    }],
                    usage: TokenUsage::default(),
                    replay: None,
                });
            }
            let prompt = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let (file, turn) = {
                let mut map = self.worker_turns.lock().unwrap();
                let entry = map.entry(cache_key).or_insert_with(|| {
                    let f = if prompt.contains("PRIVATE-A") { "a.txt" } else { "b.txt" };
                    (f.to_owned(), 0)
                });
                let current = entry.1;
                entry.1 += 1;
                (entry.0.clone(), current)
            };
            let step = match turn {
                0 => json!({"step":"read","file":file,"intent":"read target"}),
                1 => edit(&file, "changed"),
                2 => verify(&check_file(&file)),
                _ => done(),
            };
            let mut obj = step.as_object().unwrap().clone();
            let name = obj.remove("step").unwrap().as_str().unwrap().to_owned();
            Ok(LlmResponse {
                text: String::new(),
                tool_calls: vec![FunctionCall {
                    call_id: format!("w-{}", uuid::Uuid::new_v4()),
                    name,
                    arguments: Value::Object(obj).to_string(),
                }],
                usage: TokenUsage::default(),
                replay: None,
            })
        }
    }

    let mut delegated = delegate(vec![
        subtask("first", "executor", "PRIVATE-A", &check_file("a.txt")),
        subtask("second", "executor", "PRIVATE-B", &check_file("b.txt")),
    ]);
    delegated["shared_context"] = json!("Inspect input files");
    let root = Script::new(vec![delegated, done()]);
    let worker = Arc::new(EndlessScoutWorker {
        discovery_turns: AtomicUsize::new(0),
        worker_turns: Mutex::new(std::collections::HashMap::new()),
    });
    let quality = Script::new(vec![json!({"passed":true,"reason":"Verified"}); 3]);
    let (runner, _store) =
        setup_with_allowance(&work, &db, root, worker.clone(), Script::new(vec![]), quality, None)
            .await;
    let report = tokio::time::timeout(
        Duration::from_secs(10),
        runner.run("Run bounded native discovery".into()),
    )
    .await
    .expect("native shared discovery must not loop forever")
    .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    // 8 tool rounds + 1 closing round = 9 total discovery turns.
    assert_eq!(worker.discovery_turns.load(Ordering::SeqCst), 9);
    assert_eq!(std::fs::read_to_string(work.path().join("a.txt")).unwrap(), "changed");
    assert_eq!(std::fs::read_to_string(work.path().join("b.txt")).unwrap(), "changed");
}

#[tokio::test]
async fn delegate_returns_paused_for_update_without_persisting_error_trace() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("a.txt"), "orig").unwrap();

    let (update_tx, update_rx) = tokio::sync::watch::channel(false);

    struct FlipUpdateOnDelegate {
        tx: tokio::sync::watch::Sender<bool>,
        step: Value,
    }
    #[async_trait]
    impl LlmClient for FlipUpdateOnDelegate {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            // Trigger graceful update signal right as root emits `delegate` so
            // `delegate()` observes `is_updating()` before dispatching children.
            self.tx.send_replace(true);
            Ok(LlmResponse {
                text: self.step.to_string(),
                usage: TokenUsage::default(),
                replay: None,
                tool_calls: Vec::new(),
            })
        }
    }

    let delegated = delegate(vec![subtask(
        "first",
        "executor",
        "edit a.txt",
        &check_file("a.txt"),
    )]);
    let root = Arc::new(FlipUpdateOnDelegate {
        tx: update_tx,
        step: delegated,
    });
    let worker = Script::new(vec![]);
    let quality = Script::new(vec![]);
    let (runner, store) =
        setup_with_allowance(&work, &db, root, worker, Script::new(vec![]), quality, None).await;
    let runner = runner.with_update_signal(update_rx);
    let task = runner.prepare("Trigger update during delegate".into()).await.unwrap();

    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(
        report.status,
        TaskStatus::Pending,
        "PausedForUpdate must return task to Pending for automatic resume, got {report:?}"
    );
    // Must not persist a synthetic "服务更新，子任务尚未启动" observation into root's tool history.
    let chat = store.chat_messages(task).await.unwrap();
    assert!(
        chat.iter().all(|m| !m.content.contains("子任务尚未启动")),
        "update pause must not be baked into error trace"
    );
    let agents = store.agents(task).await.unwrap();
    assert!(
        agents.iter().all(|a| a.parent_id.is_none()),
        "no child agents should have been spawned after update signal"
    );
}

#[tokio::test]
async fn delegate_drains_remaining_siblings_when_one_child_panics() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("a.txt"), "orig-a").unwrap();
    std::fs::write(work.path().join("b.txt"), "orig-b").unwrap();

    struct PanicOneSibling {
        healthy_finished: Arc<std::sync::atomic::AtomicBool>,
    }
    #[async_trait]
    impl LlmClient for PanicOneSibling {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let prompt = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if prompt.contains("PANIC-SIBLING") {
                panic!("simulated worker panic");
            }
            // Delay slightly so the panicking sibling hits JoinError first while this sibling is still running.
            tokio::time::sleep(Duration::from_millis(80)).await;
            let step = if prompt.contains("wrote ") {
                if prompt.contains("exit=0") {
                    self.healthy_finished.store(true, Ordering::SeqCst);
                    done()
                } else {
                    verify(&check_file("b.txt"))
                }
            } else {
                edit("b.txt", "changed")
            };
            Ok(LlmResponse {
                text: step.to_string(),
                usage: TokenUsage::default(),
                replay: None,
                tool_calls: Vec::new(),
            })
        }
    }

    let delegated = delegate(vec![
        subtask("panicking", "executor", "PANIC-SIBLING", &check_file("a.txt")),
        subtask("healthy", "executor", "HEALTHY-SIBLING", &check_file("b.txt")),
    ]);
    let root = Script::new(vec![delegated, done()]);
    let healthy_finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker = Arc::new(PanicOneSibling {
        healthy_finished: healthy_finished.clone(),
    });
    let quality = Script::new(vec![json!({"passed":true,"reason":"Verified"}); 3]);
    let (runner, _store) =
        setup_with_allowance(&work, &db, root.clone(), worker, Script::new(vec![]), quality, None)
            .await;

    let report = tokio::time::timeout(
        Duration::from_secs(10),
        runner.run("Drain siblings despite one panic".into()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(
        healthy_finished.load(Ordering::SeqCst),
        "healthy sibling must be drained to completion instead of aborted on peer JoinError"
    );
    assert_eq!(std::fs::read_to_string(work.path().join("b.txt")).unwrap(), "changed");
    assert_eq!(std::fs::read_to_string(work.path().join("a.txt")).unwrap(), "orig-a");
    let root_prompts = root
        .calls
        .lock()
        .unwrap()
        .iter()
        .flat_map(|r| &r.messages)
        .map(|m| m.content.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        root_prompts.contains("子任务执行异常中止"),
        "expected JoinError failure to be recorded in parent observations"
    );
}
