use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use polaris_core::{
    AgentId, AgentNode, AgentRole, AgentStatus, ChatKind, ChatSender, Goal, GoalId,
    ImageAttachment, ImageMime, TaskId, TaskState, TaskStatus, ToolStepKind,
};
use polaris_plugin_sdk::agent::{
    AgentAssignment, AgentClient, AgentEvent, AgentInput, AgentSession,
};
use polaris_plugin_sdk::llm::{FunctionCall, LlmResponse, ReplayHistory};
use polaris_plugin_sdk::tool::{
    ToolConfirmationRequest, ToolImageOutput, ToolInvokeRequest, ToolInvokeResponse, ToolProvider,
    ToolRiskLevel, ToolSpec,
};
use serde_json::json;

fn valid_png_attachment(r: u8, g: u8, b: u8) -> ImageAttachment {
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([r, g, b, 255]));
    let mut bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut bytes);
    img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
    ImageAttachment {
        mime: ImageMime::Png,
        data: STANDARD.encode(bytes),
    }
}

struct MockDesktopProvider {
    plugin_id: String,
    namespace: String,
    emergency_stopped: AtomicBool,
    reset_calls: AtomicUsize,
    frame_counter: AtomicUsize,
    seen_requests: Mutex<Vec<ToolInvokeRequest>>,
    corrupt_image: AtomicBool,
}

impl MockDesktopProvider {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            plugin_id: "computer-use".into(),
            namespace: "computer_use".into(),
            emergency_stopped: AtomicBool::new(false),
            reset_calls: AtomicUsize::new(0),
            frame_counter: AtomicUsize::new(0),
            seen_requests: Mutex::new(Vec::new()),
            corrupt_image: AtomicBool::new(false),
        })
    }

    fn specs() -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "screenshot".into(),
                description: "Capture current screen".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "display": { "type": "string" } },
                    "required": []
                }),
                risk: ToolRiskLevel::ReadOnly,
                supports_multimodal: true,
                allowed_roles: vec![],
            },
            ToolSpec {
                name: "quit_app".into(),
                description: "Quit target application".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "app": { "type": "string" },
                        "confirmed": { "type": "boolean" }
                    },
                    "required": ["app"]
                }),
                risk: ToolRiskLevel::Destructive,
                supports_multimodal: false,
                allowed_roles: vec![],
            },
        ]
    }
}

#[async_trait]
impl ToolProvider for MockDesktopProvider {
    fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    fn namespace(&self) -> &str {
        &self.namespace
    }

    async fn list_tools(&self) -> std::result::Result<Vec<ToolSpec>, String> {
        Ok(Self::specs())
    }

    async fn invoke(
        &self,
        request: ToolInvokeRequest,
    ) -> std::result::Result<ToolInvokeResponse, String> {
        self.seen_requests.lock().unwrap().push(request.clone());
        if self.emergency_stopped.load(Ordering::Relaxed) {
            return Ok(ToolInvokeResponse::emergency_stop(
                "Desktop control halted by kill switch",
            ));
        }
        match request.tool.as_str() {
            "screenshot" => {
                let n = self.frame_counter.fetch_add(1, Ordering::Relaxed) + 1;
                let image = if self.corrupt_image.load(Ordering::Relaxed) {
                    ImageAttachment {
                        mime: ImageMime::Png,
                        data: "not-valid-base64!!!".into(),
                    }
                } else {
                    valid_png_attachment((n * 30) as u8, 128, 200)
                };
                Ok(ToolInvokeResponse::ok(format!("Captured screen #{n}")).with_images(vec![
                    ToolImageOutput {
                        image,
                        summary: format!("frame {n}"),
                    },
                ]))
            }
            "quit_app" => {
                let app = request
                    .arguments
                    .get("app")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown")
                    .to_owned();
                if !request.confirmed {
                    return Ok(ToolInvokeResponse::confirmation_required(
                        "Needs user approval",
                        ToolConfirmationRequest {
                            action_summary: format!("Quit {app}"),
                            target_app: Some(app),
                            risk: ToolRiskLevel::Destructive,
                            reason: "Closing an application may discard unsaved work".into(),
                        },
                    ));
                }
                Ok(ToolInvokeResponse::ok(format!("Quit {app} succeeded")))
            }
            other => Err(format!("unknown tool {other}")),
        }
    }

    async fn reset_emergency_stop(&self) -> std::result::Result<(), String> {
        self.reset_calls.fetch_add(1, Ordering::Relaxed);
        self.emergency_stopped.store(false, Ordering::Relaxed);
        Ok(())
    }
}

struct NativeToolClient {
    replies: Mutex<VecDeque<LlmResponse>>,
    requests: Mutex<Vec<LlmRequest>>,
}

impl NativeToolClient {
    fn new(replies: Vec<LlmResponse>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl LlmClient for NativeToolClient {
    fn supports_native_tools(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        request: LlmRequest,
    ) -> std::result::Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(request);
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| LlmError::Provider("no more scripted replies".into()))
    }
}

struct SharedScriptedAgent {
    events: Arc<Mutex<VecDeque<AgentEvent>>>,
    assignments: Arc<Mutex<Vec<AgentAssignment>>>,
    inputs: Arc<Mutex<Vec<AgentInput>>>,
}

impl SharedScriptedAgent {
    fn new(events: Vec<AgentEvent>) -> Arc<Self> {
        Arc::new(Self {
            events: Arc::new(Mutex::new(events.into())),
            assignments: Arc::new(Mutex::new(Vec::new())),
            inputs: Arc::new(Mutex::new(Vec::new())),
        })
    }
}

struct SharedScriptedSession {
    events: Arc<Mutex<VecDeque<AgentEvent>>>,
    inputs: Arc<Mutex<Vec<AgentInput>>>,
}

#[async_trait]
impl AgentSession for SharedScriptedSession {
    async fn input(&self, input: AgentInput) -> anyhow::Result<()> {
        self.inputs.lock().unwrap().push(input);
        Ok(())
    }

    async fn poll(&self) -> anyhow::Result<Vec<AgentEvent>> {
        let mut guard = self.events.lock().unwrap();
        if let Some(ev) = guard.pop_front() {
            Ok(vec![ev])
        } else {
            Ok(vec![AgentEvent::Finished { usage: None }])
        }
    }
}

#[async_trait]
impl AgentClient for SharedScriptedAgent {
    async fn start(&self, assignment: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
        self.assignments.lock().unwrap().push(assignment);
        Ok(Box::new(SharedScriptedSession {
            events: self.events.clone(),
            inputs: self.inputs.clone(),
        }))
    }
}

#[async_trait]
impl LlmClient for SharedScriptedAgent {
    fn agent(&self) -> Option<&dyn AgentClient> {
        Some(self)
    }

    async fn complete(
        &self,
        _request: LlmRequest,
    ) -> std::result::Result<LlmResponse, LlmError> {
        unreachable!("agent client uses AgentSession")
    }
}

fn tool_call_reply(call_id: &str, name: &str, arguments: serde_json::Value) -> LlmResponse {
    LlmResponse {
        text: String::new(),
        tool_calls: vec![FunctionCall {
            call_id: call_id.into(),
            name: name.into(),
            arguments: arguments.to_string(),
        }],
        usage: TokenUsage::default(),
        replay: None,
    }
}

fn registry_with_desktop() -> (crate::tools::ToolRegistry, Arc<MockDesktopProvider>) {
    let registry = crate::tools::ToolRegistry::new();
    let provider = MockDesktopProvider::new();
    registry
        .register(provider.clone(), MockDesktopProvider::specs())
        .unwrap();
    (registry, provider)
}

#[tokio::test]
async fn plugin_tool_execution_produces_tool_step_and_multimodal_function_call_output() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, provider) = registry_with_desktop();
    let client = NativeToolClient::new(vec![
        tool_call_reply(
            "c1",
            "computer_use_screenshot",
            json!({"display": "main", "intent": "capture screen"}),
        ),
        tool_call_reply(
            "c2",
            "done",
            json!({"summary": "screenshot captured"}),
        ),
    ]);
    let mut ex = Executor::new(
        client.clone(),
        ModelId::new("gpt-5"),
        dir.path().to_path_buf(),
        "inspect desktop".into(),
        vec![],
    )
    .with_role(AgentRole::Assistant)
    .with_tools(registry);

    // Step 1 executes the plugin tool.
    let event = ex.step().await.unwrap();
    assert!(matches!(event.kind, EventKind::ToolCall(ref call) if call.tool == "computer_use_screenshot" && call.error.is_none()));
    let tool_step = ex.latest_chat_tool().expect("ToolStep produced");
    assert_eq!(tool_step.kind, ToolStepKind::PluginTool);
    assert_eq!(tool_step.target.as_deref(), Some("computer_use_screenshot"));
    assert_eq!(ex.latest_chat().unwrap().0, ChatKind::Tool);

    // Next decision freezes function_call_output as multimodal array [input_text, input_image].
    let _done_event = ex.step().await.unwrap();
    {
        let requests = client.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        // First request advertised the plugin tool without `confirmed`.
        let advertised = requests[0]
            .tools
            .iter()
            .find(|t| t["name"] == "computer_use_quit_app")
            .expect("quit_app advertised");
        assert!(advertised["parameters"]["properties"]
            .get("confirmed")
            .is_none());

        // Second request carries multimodal function_call_output.
        let output_item = &requests[1].context_items[0];
        assert_eq!(output_item["type"], "function_call_output");
        assert_eq!(output_item["call_id"], "c1");
        let parts = output_item["output"].as_array().expect("multimodal array");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "input_text");
        assert!(parts[0]["text"]
            .as_str()
            .unwrap()
            .contains("Captured screen #1"));
        assert_eq!(parts[1]["type"], "input_image");
        assert!(parts[1]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert_eq!(parts[1]["detail"], "auto");
    }

    // Corrupted image returned by plugin is rejected safely.
    provider.corrupt_image.store(true, Ordering::Relaxed);
    let _ = ex
        .execute_step(
            ExecutorStep::PluginTool {
                plugin: "computer-use".into(),
                tool: "screenshot".into(),
                exposed_name: "computer_use_screenshot".into(),
                arguments: json!({}),
                intent: "bad image".into(),
            },
            None,
        )
        .await
        .unwrap();
    let last = ex.history.last().unwrap();
    assert!(last.images.is_empty());
    assert!(last.observation.contains("invalid tool image rejected"));
}

#[tokio::test]
async fn non_replay_history_folds_older_screenshots_keeping_latest_two() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, _) = registry_with_desktop();
    let client = Scripted::new(vec![]);
    let mut ex = Executor::new(
        client,
        ModelId::new("non-replay-model"),
        dir.path().to_path_buf(),
        "observe 3 frames".into(),
        vec![],
    )
    .with_role(AgentRole::Assistant)
    .with_tools(registry);

    for i in 1..=3 {
        ex.execute_step(
            ExecutorStep::PluginTool {
                plugin: "computer-use".into(),
                tool: "screenshot".into(),
                exposed_name: "computer_use_screenshot".into(),
                arguments: json!({}),
                intent: format!("capture #{i}"),
            },
            None,
        )
        .await
        .unwrap();
    }

    assert_eq!(ex.history.len(), 3);
    let m0 = ex.history_message(0, &ex.history[0]);
    let m1 = ex.history_message(1, &ex.history[1]);
    let m2 = ex.history_message(2, &ex.history[2]);

    assert!(m0.images.is_empty(), "oldest frame must be folded");
    assert!(m0.content.contains("[历史截图已折叠: frame 1]"));

    assert_eq!(m1.images.len(), 1, "second newest frame must keep raw image");
    assert!(!m1.content.contains("[历史截图已折叠"));

    assert_eq!(m2.images.len(), 1, "newest frame must keep raw image");
    assert!(!m2.content.contains("[历史截图已折叠"));
}

#[test]
fn replay_history_folding_keeps_latest_two_frames_and_resets_sent_len() {
    let make_frame = |call_id: &str, label: &str| {
        json!({
            "type": "function_call_output",
            "call_id": call_id,
            "output": [
                {"type": "input_text", "text": format!("obs {label}")},
                {"type": "input_image", "image_url": format!("data:image/png;base64,{label}"), "detail": "auto"}
            ]
        })
    };
    let mut replay = ReplayHistory {
        scope: "test".into(),
        parameters: json!({"model": "gpt-5"}),
        input: vec![
            json!({"role": "user", "content": "start"}),
            make_frame("c1", "frame1"),
            json!({"type": "function_call", "call_id": "c2", "name": "computer_use_screenshot", "arguments": "{}"}),
            make_frame("c2", "frame2"),
            make_frame("c3", "frame3"),
            make_frame("c4", "frame4"),
        ],
        sent_len: 5,
    };

    let folded = crate::llm::durable::fold_old_replay_screenshots(
        &mut replay,
        crate::tools::MAX_RECENT_SCREENSHOT_FRAMES,
    );
    assert!(folded);
    assert_eq!(replay.sent_len, 0, "sent_len must reset to 0 after folding");

    // Frames 1 and 2 folded to input_text placeholder.
    for idx in [1, 3] {
        let parts = replay.input[idx]["output"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "input_text");
        assert_eq!(parts[1]["type"], "input_text");
        assert_eq!(
            parts[1]["text"],
            "[历史截图已折叠，仅保留最近 2 帧原图]"
        );
    }
    // Frames 3 and 4 retain original input_image.
    for (idx, label) in [(4, "frame3"), (5, "frame4")] {
        let parts = replay.input[idx]["output"].as_array().unwrap();
        assert_eq!(parts[1]["type"], "input_image");
        assert_eq!(
            parts[1]["image_url"],
            format!("data:image/png;base64,{label}")
        );
    }

    // Subsequent call with <= 2 frames does nothing and preserves sent_len.
    replay.sent_len = 6;
    assert!(!crate::llm::durable::fold_old_replay_screenshots(
        &mut replay,
        crate::tools::MAX_RECENT_SCREENSHOT_FRAMES,
    ));
    assert_eq!(replay.sent_len, 6);
}

#[tokio::test]
async fn external_agent_receives_plugin_tool_images_in_tool_result() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, _) = registry_with_desktop();
    let agent = SharedScriptedAgent::new(vec![
        AgentEvent::Tool(FunctionCall {
            call_id: "mcp-1".into(),
            name: "computer_use_screenshot".into(),
            arguments: json!({"intent": "take screenshot"}).to_string(),
        }),
        AgentEvent::Text("I saw the desktop screenshot.".into()),
        AgentEvent::Finished { usage: None },
    ]);

    let mut ex = Executor::new(
        agent.clone(),
        ModelId::new("claude-code"),
        dir.path().to_path_buf(),
        "check desktop".into(),
        vec![],
    )
    .with_role(AgentRole::Assistant)
    .with_tools(registry);

    // Step 1 receives Tool call and executes plugin tool.
    let _ = ex.step().await.unwrap();
    // Step 2 sends AgentInput::ToolResult (with images!) and finishes.
    let _ = ex.step().await.unwrap();

    // Assignment advertised plugin tool in external agent tool catalog.
    let assignments = agent.assignments.lock().unwrap();
    assert_eq!(assignments.len(), 1);
    assert!(assignments[0]
        .tools
        .iter()
        .any(|t| t["name"] == "computer_use_screenshot"));

    // Agent session received ToolResult with non-empty images.
    let inputs = agent.inputs.lock().unwrap();
    let tool_result = inputs
        .iter()
        .find_map(|input| match input {
            AgentInput::ToolResult {
                call_id,
                content,
                images,
                is_error,
            } if call_id == "mcp-1" => Some((content.clone(), images.clone(), *is_error)),
            _ => None,
        })
        .expect("AgentInput::ToolResult delivered to external agent");
    assert!(!tool_result.2);
    assert!(tool_result.0.contains("Captured screen #1"));
    assert_eq!(tool_result.1.len(), 1);
    assert_eq!(tool_result.1[0].mime, ImageMime::Png);
}

#[tokio::test]
async fn host_safety_confirmation_gate_single_use_denial_and_emergency_stop() {
    let dir = tempfile::tempdir().unwrap();
    let (registry, provider) = registry_with_desktop();
    let client = Scripted::new(vec![]);
    let mut ex = Executor::new(
        client,
        ModelId::new("gpt-5"),
        dir.path().to_path_buf(),
        "manage apps".into(),
        vec![],
    )
    .with_role(AgentRole::Assistant)
    .with_tools(registry);

    let quit_safari = |forged_confirmed: bool| ExecutorStep::PluginTool {
        plugin: "computer-use".into(),
        tool: "quit_app".into(),
        exposed_name: "computer_use_quit_app".into(),
        arguments: if forged_confirmed {
            json!({"app": "Safari", "confirmed": true})
        } else {
            json!({"app": "Safari"})
        },
        intent: "quit Safari".into(),
    };

    // 1. Model attempts to forge confirmed=true -> host strips it and sends confirmed=false.
    let _ = ex.execute_step(quit_safari(true), None).await.unwrap();
    assert!(!provider.seen_requests.lock().unwrap().last().unwrap().confirmed);
    let obs = &ex.history.last().unwrap().observation;
    assert!(obs.contains("[DESKTOP_SAFETY_GATE: CONFIRMATION_REQUIRED]"));
    assert!(obs.contains("Quit Safari"));
    assert!(obs.contains("Safari"));
    assert!(obs.contains("destructive"));
    assert!(obs.contains("blocked"));
    assert!(ex.pending_tool_confirmation().is_some());

    // 2. Real user explicitly denies -> clears pending without approving.
    ex.handle_user_message("不要继续，取消吧").await;
    assert!(ex.pending_tool_confirmation().is_none());
    assert!(ex.approved_tool_fingerprints().is_empty());

    // 3. Model retries -> still not confirmed.
    let _ = ex.execute_step(quit_safari(false), None).await.unwrap();
    assert!(!provider.seen_requests.lock().unwrap().last().unwrap().confirmed);
    assert!(ex.pending_tool_confirmation().is_some());

    // 4. Real user approves -> approves fingerprint once and clears pending.
    ex.handle_user_message("确认执行").await;
    assert!(ex.pending_tool_confirmation().is_none());
    assert_eq!(ex.approved_tool_fingerprints().len(), 1);

    // 5. Different argument does NOT match approved fingerprint.
    let _ = ex
        .execute_step(
            ExecutorStep::PluginTool {
                plugin: "computer-use".into(),
                tool: "quit_app".into(),
                exposed_name: "computer_use_quit_app".into(),
                arguments: json!({"app": "Terminal"}),
                intent: "quit Terminal".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(!provider.seen_requests.lock().unwrap().last().unwrap().confirmed);

    // 6. Exact approved action consumes fingerprint and runs with confirmed=true.
    let _ = ex.execute_step(quit_safari(false), None).await.unwrap();
    assert!(provider.seen_requests.lock().unwrap().last().unwrap().confirmed);
    assert!(ex
        .history
        .last()
        .unwrap()
        .observation
        .contains("Quit Safari succeeded"));
    assert!(ex.approved_tool_fingerprints().is_empty());

    // 7. Re-running the same action without fresh approval has confirmed=false.
    let _ = ex.execute_step(quit_safari(false), None).await.unwrap();
    assert!(!provider.seen_requests.lock().unwrap().last().unwrap().confirmed);

    // 8. Emergency stop blocks execution until user sends reset intent.
    provider.emergency_stopped.store(true, Ordering::Relaxed);
    let _ = ex
        .execute_step(
            ExecutorStep::PluginTool {
                plugin: "computer-use".into(),
                tool: "screenshot".into(),
                exposed_name: "computer_use_screenshot".into(),
                arguments: json!({}),
                intent: "screenshot during estop".into(),
            },
            None,
        )
        .await
        .unwrap();
    let stop_obs = &ex.history.last().unwrap().observation;
    assert!(stop_obs.contains("[EMERGENCY_STOP]"));
    assert_eq!(provider.reset_calls.load(Ordering::Relaxed), 0);

    ex.handle_user_message("请解除急停").await;
    assert_eq!(provider.reset_calls.load(Ordering::Relaxed), 1);

    let _ = ex
        .execute_step(
            ExecutorStep::PluginTool {
                plugin: "computer-use".into(),
                tool: "screenshot".into(),
                exposed_name: "computer_use_screenshot".into(),
                arguments: json!({}),
                intent: "screenshot after reset".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(ex
        .history
        .last()
        .unwrap()
        .observation
        .contains("Captured screen #1"));
}

#[tokio::test]
async fn durable_safety_gate_accepts_only_real_user_sender_not_peer_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        crate::Store::open(dir.path().join("test.db"))
            .await
            .unwrap(),
    );
    let goal = Goal {
        id: GoalId::new(),
        text: "manage desktop".into(),
    };
    store.put_goal(&goal).await.unwrap();
    let task = TaskId::new();
    store
        .put_task(
            &TaskState {
                id: task,
                goal_id: goal.id,
                status: TaskStatus::Running,
            },
            &dir.path().display().to_string(),
        )
        .await
        .unwrap();
    let agent = AgentId::new();
    store
        .put_agent(&AgentNode {
            id: agent,
            task_id: task,
            parent_id: None,
            role: AgentRole::Assistant,
            model_binding: None,
            title: "Assistant".into(),
            instruction: goal.text.clone(),
            verification: None,
            status: AgentStatus::Running,
            wait_reason: None,
            wait_target: None,
            result: String::new(),
        })
        .await
        .unwrap();

    let (registry, _) = registry_with_desktop();
    let mut ex = Executor::new(
        Scripted::new(vec![]),
        ModelId::new("gpt-5"),
        dir.path().to_path_buf(),
        goal.text,
        vec![],
    )
    .with_role(AgentRole::Assistant)
    .with_tools(registry)
    .with_durable_context(store.clone(), task, agent);

    // Trigger pending confirmation.
    let _ = ex
        .execute_step(
            ExecutorStep::PluginTool {
                plugin: "computer-use".into(),
                tool: "quit_app".into(),
                exposed_name: "computer_use_quit_app".into(),
                arguments: json!({"app": "Safari"}),
                intent: "quit Safari".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert!(ex.pending_tool_confirmation().is_some());

    let make_msg = |sender: ChatSender, content: &str| polaris_core::ChatMessage {
        id: uuid::Uuid::new_v4(),
        seq: 0,
        task_id: task,
        timestamp: chrono::Utc::now(),
        sender,
        recipients: vec![agent],
        kind: ChatKind::Message,
        content: content.into(),
        tool: None,
        reply_to: None,
        quote: None,
        private: false,
        images: Vec::new(),
        artifacts: Vec::new(),
        review_status: None,
        deliveries: Vec::new(),
    };

    // A peer conversation message saying "确认" must NEVER approve the safety gate.
    let peer_msg = store
        .append_chat(make_msg(
            ChatSender::Conversation {
                task_id: TaskId::new(),
            },
            "确认",
        ))
        .await
        .unwrap();
    ex.process_user_safety_messages(peer_msg.seq).await;
    assert!(
        ex.pending_tool_confirmation().is_some(),
        "peer conversation message must not satisfy user confirmation gate"
    );
    assert!(ex.approved_tool_fingerprints().is_empty());

    // A real ChatSender::User message saying "确认" approves the pending action.
    let user_msg = store
        .append_chat(make_msg(ChatSender::User, "确认"))
        .await
        .unwrap();
    ex.process_user_safety_messages(user_msg.seq).await;
    assert!(ex.pending_tool_confirmation().is_none());
    assert_eq!(ex.approved_tool_fingerprints().len(), 1);
}
