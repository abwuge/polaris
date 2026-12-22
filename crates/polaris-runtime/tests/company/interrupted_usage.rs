use super::*;

fn cached_usage() -> TokenUsage {
    TokenUsage { input_tokens: 7, output_tokens: 3, cached_input_tokens: Some(4), ..Default::default() }
}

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
            roles: RoleClients::static_roles(role.clone(), role.clone(), role),
        },
    );
    let cancel = runner.control_handle();
    let task = runner.prepare("Prepare and run the fixture".into()).await.unwrap();
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    let log = work.path().join("dispatch-log");
    tokio::time::timeout(Duration::from_secs(5), async {
        while std::fs::read_to_string(&log).unwrap_or_default().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    if expected == TaskStatus::Aborted {
        cancel.cancel_task();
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
    assert_eq!(resumed.usage.tokens_used, 10);
    assert_eq!(after.calls.lock().unwrap().len(), 1);
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().collect::<Vec<_>>(), ["started"]);
    let usage = store.recorded_usage(task, store.last_event_seq(task).await.unwrap()).await.unwrap();
    assert_eq!(usage.metered_events, 3);
    assert_eq!((usage.input_tokens, usage.output_tokens), (21, 9));
}

#[tokio::test]
async fn cancelled_unanswered_request_has_no_metered_or_failed_activity() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let entered = Arc::new(Barrier::new(2));
    let root = Arc::new(WaitingWorkers { entered: entered.clone() });
    let (runner, store) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    let task = runner.prepare("Summarize progress".into()).await.unwrap();
    let cancel = runner.control_handle();
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), entered.wait()).await.unwrap();
    cancel.cancel_task();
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
    let cancel = runner.control_handle();
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), root.waiting.notified()).await.unwrap();
    cancel.cancel_task();
    let report = running.await.unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Aborted);
    assert_eq!((report.usage.steps, report.usage.tokens_used), (0, 10));
    assert_eq!(root.attempts.load(Ordering::SeqCst), 2);
    let (rows, _) = store.model_usage_page(task, None).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].input_tokens, rows[0].output_tokens, rows[0].cached_input_tokens), (7, 3, Some(4)));
}

#[tokio::test]
async fn refused_actor_request_keeps_the_billed_attempt_and_stops_children() {
    struct Supervisor(AtomicUsize);
    #[async_trait]
    impl LlmClient for Supervisor {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(response(delegate(vec![subtask(
                    "inspect",
                    "executor",
                    "inspect trace",
                    SUCCESS_COMMAND,
                )]))),
                1 => Ok(response(idle())),
                2 => Err(LlmError::Refused {
                    usage: Some(cached_usage()),
                }),
                _ => Ok(response(done())),
            }
        }
    }
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Arc::new(Supervisor(AtomicUsize::new(0)));
    let worker = Arc::new(RepairingWorker {
        script: Script::new(vec![verify(SUCCESS_COMMAND), done()]),
        entered: Notify::new(),
        resume: Notify::new(),
    });
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        worker.clone(),
        Script::new(vec![]),
        Arc::new(Quality),
    )
    .await;
    let task = runner.prepare("Inspect the trace".into()).await.unwrap();
    let assistant = store.agents(task).await.unwrap()[0].id;
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), worker.entered.notified())
        .await
        .unwrap();
    // Wait until root enters Idle before sending P1 user message.
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agent(task, assistant).await.unwrap().status != AgentStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    store
        .send_user_message(
            task,
            uuid::Uuid::new_v4(),
            "Where is the trace?".into(),
            vec![assistant],
            false,
            None,
        )
        .await
        .unwrap();
    let result = running.await.unwrap();
    assert!(result.is_err(), "root refusal must terminate the task cleanly");
    assert_eq!(root.0.load(Ordering::SeqCst), 3);
    let usage = store
        .recorded_usage(task, store.last_event_seq(task).await.unwrap())
        .await
        .unwrap();
    assert_eq!(usage.cached_input_tokens, 4);
}
