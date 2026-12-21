use super::*;

#[derive(Default)]
struct InteractiveNativeActor {
    calls: Mutex<Vec<LlmRequest>>,
    step: AtomicUsize,
}

#[async_trait]
impl LlmClient for InteractiveNativeActor {
    fn supports_native_tools(&self) -> bool {
        true
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.calls.lock().unwrap().push(request);
        let idx = self.step.fetch_add(1, Ordering::SeqCst);
        let (text, call) = match idx {
            0 => (
                String::new(),
                FunctionCall {
                    call_id: "call_init_guess".into(),
                    name: "send_update".into(),
                    arguments: json!({
                        "message": "初步猜测是配置未同步（猜测，正在核实），我先修改并跑校验。"
                    })
                    .to_string(),
                },
            ),
            1 => (
                "正在写入配置变更，稍后同步核查结果。".into(),
                FunctionCall {
                    call_id: "call_edit".into(),
                    name: "edit".into(),
                    arguments: json!({
                        "file": "result.txt",
                        "contents": "verified",
                        "intent": "写入配置修复"
                    })
                    .to_string(),
                },
            ),
            2 => (
                String::new(),
                FunctionCall {
                    call_id: "call_check".into(),
                    name: "run".into(),
                    arguments: json!({
                        "command": SUCCESS_COMMAND,
                        "required": true,
                        "intent": "验证修复结果"
                    })
                    .to_string(),
                },
            ),
            3 => (
                String::new(),
                FunctionCall {
                    call_id: "call_milestone".into(),
                    name: "send_update".into(),
                    arguments: json!({
                        "message": "核实完成：根因已确认且校验通过，正在整理最终结论。"
                    })
                    .to_string(),
                },
            ),
            4 => (
                String::new(),
                FunctionCall {
                    call_id: "call_done_1".into(),
                    name: "done".into(),
                    arguments: json!({
                        "summary": "第一版交付说明（缺少细节）。"
                    })
                    .to_string(),
                },
            ),
            _ => (
                String::new(),
                FunctionCall {
                    call_id: "call_done_2".into(),
                    name: "done".into(),
                    arguments: json!({
                        "summary": "最终交付说明：已写入 result.txt 并通过全部核查。"
                    })
                    .to_string(),
                },
            ),
        };
        Ok(LlmResponse {
            tool_calls: vec![call],
            text,
            usage: TokenUsage {
                input_tokens: 12,
                output_tokens: 6,
                ..Default::default()
            },
            replay: None,
        })
    }
}

#[tokio::test]
async fn quick_initial_reply_updates_and_qa_retry_preserve_progress_messages() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let actor = Arc::new(InteractiveNativeActor::default());
    // Independent QA rejects the first candidate and approves the revised candidate.
    let qa = Script::new(vec![
        json!({"passed": false, "reason": "补充写入文件与校验细节"}),
        json!({"passed": true, "reason": "核验通过"}),
    ]);
    let (runner, store) = setup_with_allowance(
        &work,
        &db,
        actor.clone(),
        actor.clone(),
        actor.clone(),
        qa.clone(),
        None,
    )
    .await;

    let report = run_checked_fixture(
        &runner,
        &store,
        "排查配置同步问题并修复".into(),
        dod(&[SUCCESS_COMMAND]),
    )
    .await
    .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    let root_id = store.agents(report.task_id).await.unwrap()[0].id;
    let chat = store.chat_messages(report.task_id).await.unwrap();
    let root_public: Vec<_> = chat
        .iter()
        .filter(|m| {
            m.sender == ChatSender::Role(root_id)
                && m.recipients.is_empty()
                && !m.private
                && matches!(m.kind, ChatKind::Reply | ChatKind::Delivery)
        })
        .collect();

    // Expected sequence:
    // 1. Initial guess via send_update (Reply, review_status=None)
    // 2. Accompanying text alongside edit (Reply, review_status=None)
    // 3. Milestone update via send_update (Reply, review_status=None)
    // 4. First QA preview (Reply, review_status=Superseded)
    // 5. Final QA-approved message upgraded in place (Delivery, review_status=None)
    assert_eq!(
        root_public.len(),
        5,
        "unexpected root public messages: {:#?}",
        root_public
            .iter()
            .map(|m| (&m.kind, &m.review_status, &m.content))
            .collect::<Vec<_>>()
    );

    assert_eq!(root_public[0].kind, ChatKind::Reply);
    assert_eq!(root_public[0].review_status, None);
    assert!(root_public[0].content.contains("初步猜测是配置未同步"));

    assert_eq!(root_public[1].kind, ChatKind::Reply);
    assert_eq!(root_public[1].review_status, None);
    assert!(root_public[1].content.contains("正在写入配置变更"));

    assert_eq!(root_public[2].kind, ChatKind::Reply);
    assert_eq!(root_public[2].review_status, None);
    assert!(root_public[2].content.contains("核实完成：根因已确认"));

    assert_eq!(root_public[3].kind, ChatKind::Reply);
    assert_eq!(
        root_public[3].review_status,
        Some(ChatReviewStatus::Superseded)
    );
    assert!(root_public[3].content.contains("第一版交付说明"));

    assert_eq!(root_public[4].kind, ChatKind::Delivery);
    assert_eq!(root_public[4].review_status, None);
    assert!(root_public[4].content.contains("最终交付说明"));
}

#[tokio::test]
async fn mid_task_user_message_defers_unexecuted_step_and_prioritizes_reply() {
    struct DeferActor {
        target: Mutex<Option<(Arc<Store>, TaskId, AgentId)>>,
        calls: Mutex<Vec<LlmRequest>>,
        step: AtomicUsize,
    }

    #[async_trait]
    impl LlmClient for DeferActor {
        fn supports_native_tools(&self) -> bool {
            true
        }

        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            self.calls.lock().unwrap().push(request);
            let idx = self.step.fetch_add(1, Ordering::SeqCst);
            if idx == 0 {
                // Simulate a user follow-up arriving while the model is still deciding step 0.
                let (store, task, root) = self
                    .target
                    .lock()
                    .unwrap()
                    .clone()
                    .expect("task initialized");
                store
                    .send_user_message(
                        task,
                        uuid::Uuid::new_v4(),
                        "先别改文件，先告诉我你初步判断的原因是什么？".into(),
                        vec![root],
                        false,
                        None,
                    )
                    .await
                    .unwrap();
                return Ok(LlmResponse {
                    tool_calls: vec![FunctionCall {
                        call_id: "call_stale_edit".into(),
                        name: "edit".into(),
                        arguments: json!({
                            "file": "should_not_exist.txt",
                            "contents": "stale write",
                            "intent": "修改文件"
                        })
                        .to_string(),
                    }],
                    text: "我先修改文件。".into(),
                    usage: TokenUsage {
                        input_tokens: 10,
                        output_tokens: 5,
                        ..Default::default()
                    },
                    replay: None,
                });
            }
            if idx == 1 {
                return Ok(LlmResponse {
                    tool_calls: vec![FunctionCall {
                        call_id: "call_quick_reply".into(),
                        name: "send_update".into(),
                        arguments: json!({
                            "message": "收到，我已暂停改文件。初步估计是启动顺序问题（猜测，正在核实）。"
                        })
                        .to_string(),
                    }],
                    text: String::new(),
                    usage: TokenUsage {
                        input_tokens: 10,
                        output_tokens: 5,
                        ..Default::default()
                    },
                    replay: None,
                });
            }
            Ok(LlmResponse {
                tool_calls: vec![FunctionCall {
                    call_id: "call_done".into(),
                    name: "done".into(),
                    arguments: json!({
                        "summary": "已先回复初步判断，并按要求未改动文件。"
                    })
                    .to_string(),
                }],
                text: String::new(),
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..Default::default()
                },
                replay: None,
            })
        }
    }

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let actor = Arc::new(DeferActor {
        target: Mutex::new(None),
        calls: Mutex::new(Vec::new()),
        step: AtomicUsize::new(0),
    });
    let qa = Script::new(vec![json!({"passed": true, "reason": "ok"})]);
    let (runner, store) = setup_with_allowance(
        &work,
        &db,
        actor.clone(),
        actor.clone(),
        actor.clone(),
        qa,
        None,
    )
    .await;

    let task = runner.prepare("帮我排查启动失败".into()).await.unwrap();
    let root = store.agents(task).await.unwrap()[0].id;
    *actor.target.lock().unwrap() = Some((store.clone(), task, root));

    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    // Step 0 (`edit("should_not_exist.txt")`) must have been deferred before execution.
    assert!(
        !work.path().join("should_not_exist.txt").exists(),
        "unexecuted step 0 must be skipped when an unseen user message arrives"
    );

    // Decision #2 must receive the deferral feedback (prioritizing user reply) and the new user message.
    {
        let calls = actor.calls.lock().unwrap();
        assert!(calls.len() >= 2);
        let second_wire = serde_json::to_string(&calls[1].response_input()).unwrap();
        assert!(
            second_wire.contains("Prioritize replying to the user's latest message promptly"),
            "expected priority-reply deferral feedback in second request: {second_wire}"
        );
        assert!(
            second_wire.contains("先别改文件，先告诉我你初步判断的原因是什么"),
            "expected new user follow-up in second request: {second_wire}"
        );
    }

    // Stale commentary for the skipped edit must NOT be published; the quick reply & final delivery must be.
    let chat = store.chat_messages(task).await.unwrap();
    assert!(
        !chat.iter().any(|m| m.content.contains("我先修改文件")),
        "stale commentary for deferred step must not be published"
    );
    assert!(
        chat.iter()
            .any(|m| m.kind == ChatKind::Reply && m.content.contains("初步估计是启动顺序问题")),
        "expected quick update reply to user follow-up"
    );
    assert!(
        chat.iter()
            .any(|m| m.kind == ChatKind::Delivery && m.content.contains("按要求未改动文件")),
        "expected final delivery"
    );
}

#[tokio::test]
async fn mid_task_user_message_interrupts_batch_with_root_reply_priority() {
    struct BatchActor {
        calls: Mutex<Vec<LlmRequest>>,
        step: AtomicUsize,
        cmd: String,
    }

    #[async_trait]
    impl LlmClient for BatchActor {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            self.calls.lock().unwrap().push(request);
            let idx = self.step.fetch_add(1, Ordering::SeqCst);
            let next = match idx {
                0 => json!({
                    "steps": [
                        {"step": "run", "command": self.cmd, "intent": "wait for follow-up"},
                        {"step": "edit", "file": "batch_suffix.txt", "contents": "stale", "intent": "unexecuted suffix"}
                    ]
                }),
                1 => json!({
                    "step": "send_update",
                    "message": "收到新问题，已暂停后续批量操作，初步判断是锁竞争（猜测，正在核实）。"
                }),
                _ => json!({
                    "step": "done",
                    "summary": "已优先回应新问题并完成核实。"
                }),
            };
            Ok(response(next))
        }
    }

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let ready_file = work.path().join("step0.ready");
    let release_file = work.path().join("step0.go");
    let cmd = if cfg!(windows) {
        format!(
            "echo ok > \"{}\" & :wait & if not exist \"{}\" (ping -n 1 127.0.0.1 > nul & goto wait)",
            ready_file.display(),
            release_file.display()
        )
    } else {
        format!(
            "touch '{}' && while [ ! -f '{}' ]; do sleep 0.02; done",
            ready_file.display(),
            release_file.display()
        )
    };

    let actor = Arc::new(BatchActor {
        calls: Mutex::new(Vec::new()),
        step: AtomicUsize::new(0),
        cmd,
    });
    let qa = Script::new(vec![json!({"passed": true, "reason": "ok"})]);
    let (runner, store) = setup_with_allowance(
        &work,
        &db,
        actor.clone(),
        actor.clone(),
        actor.clone(),
        qa,
        None,
    )
    .await;

    let task = runner.prepare("执行批处理任务".into()).await.unwrap();
    let root = store.agents(task).await.unwrap()[0].id;

    let store_bg = store.clone();
    let ready_bg = ready_file.clone();
    let release_bg = release_file.clone();
    let sender = tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !ready_bg.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for step 0 to start"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        store_bg
            .send_user_message(
                task,
                uuid::Uuid::new_v4(),
                "中途追问：大概是什么原因？".into(),
                vec![root],
                false,
                None,
            )
            .await
            .unwrap();
        std::fs::write(&release_bg, "go").unwrap();
    });

    let report = runner.run_prepared(task).await.unwrap();
    sender.await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    // Step 1 of the batch must have been discarded.
    assert!(
        !work.path().join("batch_suffix.txt").exists(),
        "batch suffix edit must be discarded after user message arrived"
    );

    {
        let calls = actor.calls.lock().unwrap();
        assert!(calls.len() >= 2);
        let second_wire = serde_json::to_string(&calls[1].response_input()).unwrap();
        assert!(
            second_wire.contains("Prioritize replying to the user's latest message promptly"),
            "expected root priority-reply intervention after batch interruption: {second_wire}"
        );
        assert!(
            second_wire.contains("中途追问：大概是什么原因？"),
            "expected user follow-up in next decision: {second_wire}"
        );
    }

    let chat = store.chat_messages(task).await.unwrap();
    assert!(chat
        .iter()
        .any(|m| m.kind == ChatKind::Reply && m.content.contains("初步判断是锁竞争")));
    assert!(chat
        .iter()
        .any(|m| m.kind == ChatKind::Delivery && m.content.contains("已优先回应新问题")));
}
