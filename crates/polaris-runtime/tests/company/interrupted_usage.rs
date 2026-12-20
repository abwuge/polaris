use super::*;

#[tokio::test]
async fn cancelled_command_keeps_the_billed_decision_once() {
    interrupted_command_usage(TaskStatus::Aborted).await;
}

#[tokio::test]
async fn wall_clock_timeout_keeps_the_billed_decision_once() {
    interrupted_command_usage(TaskStatus::Halted).await;
}

async fn interrupted_command_usage(expected: TaskStatus) {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        edit("prepared.txt", "completed prerequisite"),
        json!({"step":"run","command":interruptible_shell(work.path()),"intent":"run the fixture"}),
    ]);
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let role = binding(root.clone(), "gpt-6.1-sol");
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget {
                max_steps: Some(50),
                max_tokens: Some(10000),
                max_wall_clock_secs: Some(if expected == TaskStatus::Halted { 3 } else { 15 }),
            },
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            max_revisions: Some(2),
            roles: RoleClients::static_roles(role.clone(), role.clone(), role.clone(), role),
        },
    );
    let cancel = runner.cancel_handle();
    let task = runner.prepare("Prepare and run the fixture".into()).await.unwrap();
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    let log = work.path().join("dispatch-log");
    tokio::time::timeout(Duration::from_secs(5), async {
        while std::fs::read_to_string(&log).unwrap_or_default().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    if expected == TaskStatus::Aborted {
        cancel.cancel();
    }
    let report = tokio::time::timeout(Duration::from_secs(6), running)
        .await.unwrap().unwrap().unwrap();
    assert_eq!(report.status, expected);
    assert_eq!(store.agents(task).await.unwrap()[0].status, AgentStatus::Cancelled);
    assert_eq!(report.usage.steps, 1);
    assert_eq!(report.usage.tokens_used, 20);
    assert_eq!(root.calls.lock().unwrap().len(), 2);

    // Read the same receipts as a reconnected client, independently of the
    // round budget. The interrupted tool has no result, but its decision did.
    let usage = store.recorded_usage(task, store.last_event_seq(task).await.unwrap()).await.unwrap();
    assert_eq!(usage.metered_events, 2);
    assert_eq!((usage.input_tokens, usage.output_tokens), (14, 6));
    assert_eq!(usage.input_tokens_without_cache_breakdown, 14);
    let (rows, _) = store.model_usage_page(task, None).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].role, AgentRole::Assistant);
    assert_eq!(rows[0].model, "gpt-6.1-sol");
    assert_eq!(rows[0].cached_input_tokens, None);
    drop(store);

    let after = Script::new(vec![done()]);
    let (runner, store) = setup(&work, &db, after.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    assert!(store.resume_submitted_task(TaskId::new(), "continue", task).await.unwrap());
    let resumed = runner.run_continued(task).await.unwrap();
    assert_eq!(resumed.status, TaskStatus::Succeeded);
    assert_eq!(resumed.usage.tokens_used, 20);
    assert_eq!(after.calls.lock().unwrap().len(), 1);
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().collect::<Vec<_>>(), ["started"]);
    let usage = store.recorded_usage(task, store.last_event_seq(task).await.unwrap()).await.unwrap();
    assert_eq!(usage.metered_events, 4);
    assert_eq!((usage.input_tokens, usage.output_tokens), (28, 12));
}

#[tokio::test]
async fn cancelled_owned_task_wait_keeps_the_billed_decision_once() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![json!({
        "step":"conversation", "action":"start_task", "request_id":TaskId::new(),
        "goal":"Inspect the fixture", "workspace":work.path(), "intent":"start a child task"
    })]);
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    // Keep the child pending in the temporary store. No real task is dispatched.
    let assistant = root.clone();
    let runner = runner.with_chat_dispatch(move |task, action| {
        if matches!(action, polaris_runtime::TaskDispatch::Wake) {
            assistant.actions.lock().unwrap().push_back(json!({
                "step":"conversation", "action":"await_task", "task_id":task, "intent":"wait for the child"
            }));
        }
    });
    let task = runner.prepare("Start an independent inspection and wait".into()).await.unwrap();
    let cancel = runner.cancel_handle();
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agents(task).await.unwrap()[0].wait_reason != Some(AgentWaitReason::OwnedTask) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    cancel.cancel();
    let report = running.await.unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Aborted);
    assert_eq!(root.calls.lock().unwrap().len(), 2);
    assert_eq!((report.usage.steps, report.usage.tokens_used), (1, 20));
    let (rows, _) = store.model_usage_page(task, None).await.unwrap();
    assert_eq!(rows.len(), 2);

    // Finish the simulated stop. Retry must not replay the already billed
    // await_task decision from the durable model receipt.
    let owner = TaskOwner { task_id: task, agent_id: store.agents(task).await.unwrap()[0].id };
    let child = store.owned_tasks(owner).await.unwrap()[0].id;
    store.set_task_status(child, TaskStatus::Aborted).await.unwrap();
    assert!(store.model_usage_page(child, None).await.unwrap().0.is_empty());
    drop(store);
    let (runner, store) = setup(&work, &db, Script::new(vec![done()]), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    assert!(store.resume_submitted_task(TaskId::new(), "retry", task).await.unwrap());
    let retry = runner.run_retry(task).await.unwrap();
    assert_eq!(retry.status, TaskStatus::Succeeded);
    assert_eq!(retry.usage.tokens_used, 20);
    assert_eq!(store.model_usage_page(task, None).await.unwrap().0.len(), 4);
}

fn cached_usage() -> TokenUsage {
    TokenUsage {
        input_tokens: 7,
        output_tokens: 3,
        cached_input_tokens: Some(4),
        ..TokenUsage::default()
    }
}

#[test]
fn cancelled_streamed_inspection_keeps_its_settled_decision_once_on_resume() {
    // Hold the filesystem worker until cancellation. The SQLite workers
    // are independent, so the streamed decision can still commit.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(interrupted_inspection());
}

async fn interrupted_inspection() {
    struct Inspector {
        gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        settled: Arc<Notify>,
    }
    #[async_trait]
    impl LlmClient for Inspector {
        fn supports_native_tools(&self) -> bool { true }
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let mut input = request.replay.as_ref().map(|r| r.input.clone()).unwrap_or_default();
            input.extend(request.response_input());
            let sent_len = input.len();
            let mut output = response(Value::Null);
            let gate = self.gate.lock().unwrap().take();
            if let Some(gate) = gate {
                tokio::task::spawn_blocking(move || { let _ = gate.recv_timeout(Duration::from_secs(10)); });
                let call = FunctionCall {
                    name: "inspect".into(), call_id: "inspection".into(),
                    arguments: json!({"path":".","intent":"check files"}).to_string(),
                };
                let sink = STREAM_SINK.with(Arc::downgrade);
                stream_event(StreamEvent::ToolDone(call.clone()));
                tokio::task::yield_now().await;
                // The sink lives through the durable commit. Wait for it to
                // drop so the stop lands after the charge has been published.
                let settled = self.settled.clone();
                tokio::spawn(async move {
                    while sink.strong_count() != 0 { tokio::task::yield_now().await; }
                    settled.notify_one();
                });
                input.push(json!({"type":"function_call","name":call.name,"call_id":call.call_id,"arguments":call.arguments}));
                output.tool_calls.push(call);
                output.usage = cached_usage();
                output.text.clear();
            } else {
                assert_eq!(input.iter().filter(|i| i["type"] == "function_call_output" && i["call_id"] == "inspection").count(), 1);
                output.text = "The inspection was interrupted.".into();
                input.push(json!({"type":"message","role":"assistant","content":output.text}));
            }
            output.replay = Some(ReplayHistory {
                scope: "inspection".into(),
                parameters: json!({"model":request.model.id,"tools":request.tools}),
                input, sent_len,
            });
            Ok(output)
        }
    }
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let (release, gate) = std::sync::mpsc::channel();
    let inspector = Arc::new(Inspector { gate: Mutex::new(Some(gate)), settled: Arc::new(Notify::new()) });
    let make = || setup(&work, &db, inspector.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality));
    let (runner, store) = make().await;
    let task = runner.prepare("Inspect project files".into()).await.unwrap();
    let cancel = runner.cancel_handle();
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), inspector.settled.notified()).await.unwrap();
    cancel.cancel();
    release.send(()).unwrap();
    let report = running.await.unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Aborted);
    assert_eq!((report.usage.steps, report.usage.tokens_used), (0, 10));
    drop(store);

    let (runner, store) = make().await;
    assert!(store.resume_submitted_task(TaskId::new(), "continue", task).await.unwrap());
    let resumed = runner.run_continued(task).await.unwrap();
    assert_eq!(resumed.status, TaskStatus::Succeeded);
    let usage = store.recorded_usage(task, store.last_event_seq(task).await.unwrap()).await.unwrap();
    assert_eq!(usage.cached_input_tokens, 4);
    assert!(!store.events_after(task, EventSeq::ZERO).await.unwrap().iter().any(|event| matches!(
        &event.kind, EventKind::ToolCall(call) if call.tool == "inspect"
    )));
}

#[tokio::test]
async fn cancelled_unanswered_request_has_no_metered_or_failed_activity() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let entered = Arc::new(Barrier::new(2));
    let root = Arc::new(WaitingWorkers { entered: entered.clone() });
    let (runner, store) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    let task = runner.prepare("Summarize progress".into()).await.unwrap();
    let cancel = runner.cancel_handle();
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), entered.wait()).await.unwrap();
    cancel.cancel();
    let report = running.await.unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Aborted);
    assert_eq!((report.usage.steps, report.usage.tokens_used), (0, 0));
    assert!(store.model_usage_page(task, None).await.unwrap().0.is_empty());
    assert!(!store.events_after(task, EventSeq::ZERO).await.unwrap().iter().any(|event| matches!(
        event.kind, EventKind::RoleActivity { status: RoleStatus::Failed, .. }
    )));
}

#[tokio::test]
async fn cancelled_repair_keeps_only_the_billed_attempt() {
    struct Repair {
        attempts: AtomicUsize,
        waiting: Notify,
    }
    #[async_trait]
    impl LlmClient for Repair {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(LlmError::Incomplete { usage: Some(cached_usage()) });
            }
            self.waiting.notify_one();
            std::future::pending().await
        }
    }
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Arc::new(Repair { attempts: AtomicUsize::new(0), waiting: Notify::new() });
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    let task = runner.prepare("Summarize progress".into()).await.unwrap();
    let cancel = runner.cancel_handle();
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), root.waiting.notified()).await.unwrap();
    cancel.cancel();
    let report = running.await.unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Aborted);
    assert_eq!((report.usage.steps, report.usage.tokens_used), (0, 10));
    assert_eq!(root.attempts.load(Ordering::SeqCst), 2);
    let (rows, _) = store.model_usage_page(task, None).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].input_tokens, rows[0].output_tokens, rows[0].cached_input_tokens), (7, 3, Some(4)));
}

#[tokio::test]
async fn refused_waiting_request_keeps_the_billed_attempt_without_failing_the_task() {
    struct Supervisor(AtomicUsize);
    #[async_trait]
    impl LlmClient for Supervisor {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(response(delegate(vec![subtask("inspect", "executor", "inspect trace", SUCCESS_COMMAND)]))),
                1 => Err(LlmError::Refused { usage: Some(cached_usage()) }),
                _ => Ok(response(done())),
            }
        }
    }
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Arc::new(Supervisor(AtomicUsize::new(0)));
    let worker = Arc::new(RepairingWorker {
        script: Script::new(vec![verify(SUCCESS_COMMAND), done()]),
        entered: Notify::new(), resume: Notify::new(),
    });
    let (runner, store) = setup(&work, &db, root.clone(), worker.clone(), Script::new(vec![]), Arc::new(Quality)).await;
    let task = runner.prepare("Inspect the trace".into()).await.unwrap();
    let assistant = store.agents(task).await.unwrap()[0].id;
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), worker.entered.notified()).await.unwrap();
    store.send_user_message(task, uuid::Uuid::new_v4(), "Where is the trace?".into(),
        vec![assistant], false, None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !store.events_after(task, EventSeq::ZERO).await.unwrap().iter().any(|event| matches!(
            &event.kind, EventKind::RoleActivity { role: AgentRole::Assistant, status: RoleStatus::Failed, .. }
        )) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    worker.resume.notify_one();
    let report = running.await.unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(root.0.load(Ordering::SeqCst), 3);
    let usage = store.recorded_usage(task, store.last_event_seq(task).await.unwrap()).await.unwrap();
    assert_eq!(usage.cached_input_tokens, 4);
    assert_eq!(usage.input_tokens + usage.output_tokens, report.usage.tokens_used);
}
