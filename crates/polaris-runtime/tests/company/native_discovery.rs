//! Run both real runtime protocols through delegation, file guards, QA + merge.
//! Only provider decisions are scripted.
use super::*;

struct Worker {
    native: bool,
    invalid: bool,
    overlap: Barrier,
    scout: AtomicUsize,
    branches: [AtomicUsize; 2],
    prefix: Mutex<Option<Vec<Value>>>,
    key: Mutex<Option<String>>,
}

impl Worker {
    fn output(
        &self,
        req: &LlmRequest,
        mut input: Vec<Value>,
        mut step: Value,
        scout: bool,
    ) -> LlmResponse {
        let mut output = response(step.clone());
        if scout {
            output.usage = TokenUsage {
                input_tokens: 7,
                output_tokens: 3,
                cached_input_tokens: Some(5),
                ..Default::default()
            };
        }
        let ready = step["step"] == "ready";
        let sent_len = input.len();
        if self.native {
            input.push(json!({"type":"reasoning","encrypted_content":"original secret blob"}));
            if ready {
                output.text = "READY".into();
                input.push(json!({"type":"message","role":"assistant","content":"READY"}));
            } else {
                let name = step.as_object_mut().unwrap().remove("step").unwrap();
                let call_id = format!("wire-{}", input.len());
                input.push(json!({"type":"function_call","name":name,"call_id":call_id,"arguments":step.to_string()}));
                output.text.clear();
                output.tool_calls.push(FunctionCall {
                    name: name.as_str().unwrap().to_owned(),
                    call_id,
                    arguments: step.to_string(),
                });
            }
            output.replay = Some(ReplayHistory {
                input: input.clone(),
                scope: "endpoint:connection".into(),
                sent_len,
                parameters: json!({"model":req.model.id,"prompt_cache_key":req.prompt_cache_key,"tools":req.tools}),
            });
        } else {
            input.push(json!({"role":"assistant","content":output.text}));
        }
        if ready {
            *self.prefix.lock().unwrap() = Some(input);
        }
        output
    }
}

#[async_trait]
impl LlmClient for Worker {
    fn supports_native_tools(&self) -> bool {
        self.native
    }

    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let mut input = request
            .replay
            .as_ref()
            .map(|r| r.input.clone())
            .unwrap_or_default();
        if let Some(prefix) = &request.replay {
            assert!(self.native);
            assert_eq!(prefix.scope, "endpoint:connection");
            assert_eq!(
                prefix.parameters["prompt_cache_key"],
                json!(request.prompt_cache_key)
            );
            if let Some(call) = prefix.input.last().filter(|i| i["type"] == "function_call") {
                assert_eq!(request.context_items[0]["type"], "function_call_output");
                assert_eq!(request.context_items[0]["call_id"], call["call_id"]);
            }
        }
        if !self.native {
            assert!(request.context_items.is_empty() && request.tools.is_empty());
        }
        input.extend(request.response_input());
        let body = serde_json::to_string(&input).unwrap();
        let read = |file: &str| json!({"step":"read","file":file,"intent":"check input"});
        let (a, b) = (body.contains("PRIVATE-A"), body.contains("PRIVATE-B"));
        if !a && !b {
            assert!(body.contains("Locate the current input files") && body.contains("second"));
            if self.native {
                assert_eq!(request.tools.len(), 2);
                assert!(request
                    .tools
                    .iter()
                    .all(|t| matches!(t["name"].as_str(), Some("read" | "inspect"))));
            }
            let key = request.prompt_cache_key.clone().unwrap();
            assert!(key.starts_with("polaris:shared:"));
            assert_eq!(self.key.lock().unwrap().get_or_insert(key.clone()), &key);
            let step = match self.scout.fetch_add(1, Ordering::SeqCst) {
                0 => read("a.txt"),
                1 if self.invalid => edit("forbidden.txt", "never write from discovery"),
                1 => read("b.txt"),
                2 => json!({"step":"ready"}),
                _ => panic!("duplicate discovery"),
            };
            return Ok(self.output(&request, input, step, true));
        }
        assert_ne!(a, b, "sibling goal leaked");
        let index = usize::from(b);
        let file = ["a.txt", "b.txt"][index];
        let turn = self.branches[index].fetch_add(1, Ordering::SeqCst);
        if self.invalid {
            assert!(!body.contains("Locate the current input files"));
            assert_ne!(request.prompt_cache_key, *self.key.lock().unwrap());
        } else {
            let prefix = self.prefix.lock().unwrap();
            assert!(input.starts_with(prefix.as_ref().unwrap()));
            assert_eq!(request.prompt_cache_key, *self.key.lock().unwrap());
            assert!(body.contains("original-a.txt") && body.contains("original-b.txt"));
            if self.native {
                assert!(request.tools.iter().any(|t| t["name"] == "edit"));
            }
        }
        if turn == 0 {
            self.overlap.wait().await;
        }
        let step = match turn.checked_sub(usize::from(self.invalid)) {
            None => read(file),
            Some(0) => edit(file, "changed"),
            Some(1) => verify(&check_file(file)),
            Some(2) => done(),
            _ => panic!("extra private turn"),
        };
        Ok(self.output(&request, input, step, false))
    }
}

async fn exercise(native: bool, invalid: bool) {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    for file in ["a.txt", "b.txt"] {
        std::fs::write(work.path().join(file), format!("original-{file}")).unwrap();
    }
    let mut delegated = delegate(vec![
        subtask("first", "executor", "PRIVATE-A", &check_file("a.txt")),
        subtask("second", "executor", "PRIVATE-B", &check_file("b.txt")),
    ]);
    delegated["shared_context"] = json!("Locate the current input files");
    let root = Script::new(vec![delegated, await_children(), done()]);
    let worker = Arc::new(Worker {
        native,
        invalid,
        scout: AtomicUsize::new(0),
        overlap: Barrier::new(2),
        branches: Default::default(),
        prefix: Mutex::new(None),
        key: Mutex::new(None),
    });
    let quality = Script::new(vec![json!({"passed":true,"reason":"Verified"}); 3]);
    let (runner, store) = setup_with_allowance(
        &work,
        &db,
        root.clone(),
        worker.clone(),
        root.clone(),
        quality,
        Some(1_000_000),
    )
    .await;
    let task = runner.prepare("Use both workers".into()).await.unwrap();
    let report = tokio::time::timeout(Duration::from_secs(10), runner.run_prepared(task))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let turns = if invalid { 2 } else { 3 };
    assert_eq!(worker.scout.load(Ordering::SeqCst), turns);
    let events = store.events_after(task, EventSeq::ZERO).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                &e.kind,
                EventKind::RoleActivity {
                    input_tokens: 7,
                    output_tokens: 3,
                    cached_input_tokens: Some(5),
                    ..
                }
            ))
            .count(),
        turns
    );
    let chat = store.chat_messages(task).await.unwrap();
    assert_eq!(
        chat.iter()
            .filter(|m| m.kind == ChatKind::Tool && m.content.starts_with("读取 "))
            .count(),
        if invalid { 3 } else { 2 }
    );
    assert!(!work.path().join("forbidden.txt").exists());
    for file in ["a.txt", "b.txt"] {
        assert_eq!(
            std::fs::read_to_string(work.path().join(file)).unwrap(),
            "changed"
        );
    }
}

#[tokio::test]
async fn responses_forks_exact_wire_prefix_and_allows_parallel_guarded_edits() {
    exercise(true, false).await;
}

#[tokio::test]
async fn json_forks_original_messages_and_allows_parallel_guarded_edits() {
    exercise(false, false).await;
}

#[tokio::test]
async fn invalid_discovery_never_writes_or_hands_off_a_partial_window() {
    for native in [true, false] {
        exercise(native, true).await;
    }
}

#[tokio::test]
async fn responses_scout_allows_parallel_read_batch_and_punctuated_ready() {
    struct ParallelBatchWorker {
        overlap: Barrier,
        scout_turns: AtomicUsize,
        branches: [AtomicUsize; 2],
        prefix: Mutex<Option<Vec<Value>>>,
        key: Mutex<Option<String>>,
    }

    #[async_trait]
    impl LlmClient for ParallelBatchWorker {
        fn supports_native_tools(&self) -> bool {
            true
        }

        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let mut input = request
                .replay
                .as_ref()
                .map(|r| r.input.clone())
                .unwrap_or_default();
            input.extend(request.response_input());
            let body = serde_json::to_string(&input).unwrap();
            let (a, b) = (body.contains("PRIVATE-A"), body.contains("PRIVATE-B"));
            let sent_len = input.len();
            if !a && !b {
                let key = request.prompt_cache_key.clone().unwrap();
                assert!(key.starts_with("polaris:shared:"));
                assert_eq!(self.key.lock().unwrap().get_or_insert(key.clone()), &key);
                match self.scout_turns.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        let calls = vec![
                            FunctionCall {
                                name: "read".into(),
                                call_id: "batch-read-a".into(),
                                arguments: json!({"file":"a.txt","intent":"并行读取 a.txt"}).to_string(),
                            },
                            FunctionCall {
                                name: "read".into(),
                                call_id: "batch-read-b".into(),
                                arguments: json!({"file":"b.txt","intent":"并行读取 b.txt"}).to_string(),
                            },
                        ];
                        for call in &calls {
                            input.push(json!({
                                "type": "function_call",
                                "name": call.name,
                                "call_id": call.call_id,
                                "arguments": call.arguments,
                            }));
                        }
                        Ok(LlmResponse {
                            text: String::new(),
                            tool_calls: calls,
                            usage: TokenUsage {
                                input_tokens: 9,
                                output_tokens: 4,
                                ..Default::default()
                            },
                            replay: Some(ReplayHistory {
                                input,
                                scope: "endpoint:connection".into(),
                                sent_len,
                                parameters: json!({
                                    "model": request.model.id,
                                    "prompt_cache_key": request.prompt_cache_key,
                                    "tools": request.tools,
                                }),
                            }),
                        })
                    }
                    1 => {
                        // Both parallel function_call_outputs must be delivered together.
                        assert_eq!(request.context_items.len(), 2);
                        assert_eq!(request.context_items[0]["type"], "function_call_output");
                        assert_eq!(request.context_items[0]["call_id"], "batch-read-a");
                        assert_eq!(request.context_items[1]["type"], "function_call_output");
                        assert_eq!(request.context_items[1]["call_id"], "batch-read-b");
                        let ready_text = "READY.\n已并发读取 a.txt 与 b.txt。";
                        input.push(json!({"type":"message","role":"assistant","content":ready_text}));
                        *self.prefix.lock().unwrap() = Some(input.clone());
                        Ok(LlmResponse {
                            text: ready_text.into(),
                            tool_calls: Vec::new(),
                            usage: TokenUsage {
                                input_tokens: 11,
                                output_tokens: 3,
                                cached_input_tokens: Some(6),
                                ..Default::default()
                            },
                            replay: Some(ReplayHistory {
                                input,
                                scope: "endpoint:connection".into(),
                                sent_len,
                                parameters: json!({
                                    "model": request.model.id,
                                    "prompt_cache_key": request.prompt_cache_key,
                                    "tools": request.tools,
                                }),
                            }),
                        })
                    }
                    _ => panic!("unexpected extra scout turn"),
                }
            } else {
                assert_ne!(a, b);
                let index = usize::from(b);
                let file = ["a.txt", "b.txt"][index];
                {
                    let prefix = self.prefix.lock().unwrap();
                    assert!(input.starts_with(prefix.as_ref().unwrap()));
                }
                assert_eq!(request.prompt_cache_key, *self.key.lock().unwrap());
                assert!(body.contains("original-a.txt") && body.contains("original-b.txt"));
                let turn = self.branches[index].fetch_add(1, Ordering::SeqCst);
                if turn == 0 {
                    self.overlap.wait().await;
                }
                let mut step = match turn {
                    0 => edit(file, "batch-changed"),
                    1 => verify(&check_file(file)),
                    2 => done(),
                    _ => panic!("unexpected extra branch turn"),
                };
                let name = step.as_object_mut().unwrap().remove("step").unwrap();
                let call_id = format!("branch-{index}-{turn}");
                let arguments = step.to_string();
                input.push(json!({
                    "type": "function_call",
                    "name": name,
                    "call_id": call_id,
                    "arguments": arguments,
                }));
                Ok(LlmResponse {
                    text: String::new(),
                    tool_calls: vec![FunctionCall {
                        name: name.as_str().unwrap().to_owned(),
                        call_id,
                        arguments,
                    }],
                    usage: TokenUsage::default(),
                    replay: Some(ReplayHistory {
                        input,
                        scope: "endpoint:connection".into(),
                        sent_len,
                        parameters: json!({
                            "model": request.model.id,
                            "prompt_cache_key": request.prompt_cache_key,
                            "tools": request.tools,
                        }),
                    }),
                })
            }
        }
    }

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    for file in ["a.txt", "b.txt"] {
        std::fs::write(work.path().join(file), format!("original-{file}")).unwrap();
    }
    let mut delegated = delegate(vec![
        subtask("first", "executor", "PRIVATE-A", &check_file("a.txt")),
        subtask("second", "executor", "PRIVATE-B", &check_file("b.txt")),
    ]);
    delegated["shared_context"] = json!("并发读取共享输入文件");
    let root = Script::new(vec![delegated, await_children(), done()]);
    let worker = Arc::new(ParallelBatchWorker {
        overlap: Barrier::new(2),
        scout_turns: AtomicUsize::new(0),
        branches: Default::default(),
        prefix: Mutex::new(None),
        key: Mutex::new(None),
    });
    let quality = Script::new(vec![json!({"passed":true,"reason":"Verified"}); 3]);
    let (runner, _store) = setup_with_allowance(
        &work,
        &db,
        root.clone(),
        worker.clone(),
        root.clone(),
        quality,
        Some(1_000_000),
    )
    .await;
    let task = runner.prepare("Batch parallel discovery".into()).await.unwrap();
    let report = tokio::time::timeout(Duration::from_secs(10), runner.run_prepared(task))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    // 2 turns total: turn 0 issued both reads in parallel, turn 1 emitted "READY.\n..."
    assert_eq!(worker.scout_turns.load(Ordering::SeqCst), 2);
    for file in ["a.txt", "b.txt"] {
        assert_eq!(
            std::fs::read_to_string(work.path().join(file)).unwrap(),
            "batch-changed"
        );
    }
}
