//! End-to-end Wave 3 regression matrix for the unified asynchronous Actor kernel,
//! true parent/child parallelism, Git Worktree atomic 3-way merges, P1 preemption,
//! real-time steering/hard-stop, Agent MCP non-blocking delegation, natural Idle,
//! Continue/Retry context continuity, and DrainForUpdate hot resume.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use polaris_core::*;
use polaris_plugin_sdk::agent::{AgentAssignment, AgentClient, AgentEvent, AgentInput, AgentSession};
use polaris_runtime::llm::*;
use polaris_runtime::orchestrator::RoleClient;
use polaris_runtime::{Orchestrator, OrchestratorConfig, RoleClients, Store};
use serde_json::{json, Value};
use tokio::sync::Notify;

const SUCCESS_CMD: &str = if cfg!(windows) { "exit /b 0" } else { "true" };

fn ok_response(value: Value) -> LlmResponse {
    LlmResponse {
        tool_calls: Vec::new(),
        replay: None,
        text: value.to_string(),
        usage: TokenUsage {
            input_tokens: 7,
            output_tokens: 3,
            ..TokenUsage::default()
        },
    }
}

struct Metered(Arc<dyn LlmClient>);

#[async_trait]
impl LlmClient for Metered {
    fn agent(&self) -> Option<&dyn AgentClient> {
        self.0.agent()
    }
    fn supports_native_tools(&self) -> bool {
        self.0.supports_native_tools()
    }
    async fn input_token_bound(&self, _: &LlmRequest) -> Option<u64> {
        Some(7)
    }
    fn output_token_ceiling(&self, _: &ModelId) -> Option<u32> {
        Some(3)
    }
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.0.complete(request).await
    }
}

fn role_client(client: Arc<dyn LlmClient>, model: &str) -> RoleClient {
    RoleClient {
        client: Arc::new(Metered(client)),
        model: model.into(),
    }
}

async fn make_orchestrator(
    workspace: &Path,
    db_path: &Path,
    root: Arc<dyn LlmClient>,
    worker: Arc<dyn LlmClient>,
    technical: Arc<dyn LlmClient>,
) -> (Orchestrator, Arc<Store>) {
    let store = Arc::new(Store::open(db_path).await.unwrap());
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: workspace.to_path_buf(),
            budget: Budget {
                max_steps: Some(60),
                max_tokens: Some(50_000),
                max_wall_clock_secs: Some(30),
            },
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            roles: RoleClients::static_roles(
                role_client(root, "mock-root"),
                role_client(worker, "mock-worker"),
                role_client(technical, "mock-tech"),
            ),
        },
    );
    (runner, store)
}

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git command failed");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Polaris Test"]);
    run(&["config", "user.email", "test@polaris.local"]);
    run(&["config", "commit.gpgsign", "false"]);
    run(&["config", "core.autocrlf", "false"]);
    std::fs::write(
        dir.join("shared.txt"),
        "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\n",
    )
    .unwrap();
    std::fs::write(dir.join("conflict.txt"), "original-line-1\nline-2\n").unwrap();
    run(&["add", "-A"]);
    run(&["-c", "commit.gpgsign=false", "commit", "-m", "init: base fixture"]);
}

fn has_unsettled_children(request: &LlmRequest) -> bool {
    let Some((idx, msg)) = request
        .messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| m.content.contains("\"spawned\":["))
    else {
        return false;
    };
    let mut ids = Vec::new();
    let mut rest = msg.content.as_str();
    while let Some(pos) = rest.find("\"agent_id\":\"") {
        let after = &rest[pos + "\"agent_id\":\"".len()..];
        let Some(end) = after.find('"') else {
            break;
        };
        ids.push(&after[..end]);
        rest = &after[end + 1..];
    }
    let after_msgs = &request.messages[idx + 1..];
    ids.into_iter().any(|id| {
        !after_msgs.iter().any(|m| {
            (m.content.contains("[Child completed]")
                || m.content.contains("[Child failed]")
                || m.content.contains("[Child cancelled]"))
                && m.content.contains(id)
        })
    })
}

fn extract_spawned_id_by_title(request: &LlmRequest, title: &str) -> Option<String> {
    for msg in request.messages.iter().rev() {
        let Some(pos) = msg.content.find("observation: ") else {
            continue;
        };
        let raw = &msg.content[pos + "observation: ".len()..];
        let first_line = raw.lines().next().unwrap_or(raw).trim();
        let Ok(val) = serde_json::from_str::<Value>(first_line) else {
            continue;
        };
        let Some(spawned) = val.get("spawned").and_then(Value::as_array) else {
            continue;
        };
        for item in spawned {
            if item.get("title").and_then(Value::as_str) == Some(title) {
                if let Some(id) = item.get("agent_id").and_then(Value::as_str) {
                    return Some(id.to_owned());
                }
            }
        }
    }
    None
}

// ============================================================================
// Scenario 1: True Parent/Child Parallelism
// Parent delegates a child blocked on a barrier and immediately edits a file
// and runs a shell command BEFORE the child unblocks.
// ============================================================================
#[tokio::test]
async fn parent_edits_and_runs_shell_in_parallel_before_blocked_child_completes() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();

    struct BlockedChild {
        entered: Notify,
        release: Notify,
        step: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for BlockedChild {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            match self.step.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    self.entered.notify_one();
                    self.release.notified().await;
                    Ok(ok_response(json!({
                        "step": "edit",
                        "file": "child_work.txt",
                        "contents": "written by child",
                        "intent": "write child file"
                    })))
                }
                _ => Ok(ok_response(json!({
                    "step": "done",
                    "summary": "child completed"
                }))),
            }
        }
    }

    struct ParallelParent {
        parallel_done: Notify,
        step: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for ParallelParent {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let cmd = if cfg!(windows) {
                "echo parallel-ok> parent_cmd.txt"
            } else {
                "printf 'parallel-ok' > parent_cmd.txt"
            };
            let action = match n {
                0 => json!({
                    "step": "delegate",
                    "intent": "spawn parallel child",
                    "tasks": [{
                        "title": "blocked-child",
                        "role": "executor",
                        "instruction": "write child_work.txt",
                        "dod": {"criteria": ["child_work.txt created"], "checks": []}
                    }]
                }),
                1 => json!({
                    "step": "edit",
                    "file": "parent_work.txt",
                    "contents": "written by parent while child blocked",
                    "intent": "parent parallel file edit"
                }),
                2 => json!({
                    "step": "run",
                    "command": cmd,
                    "intent": "parent parallel shell command"
                }),
                _ => {
                    self.parallel_done.notify_one();
                    if has_unsettled_children(&req) {
                        json!({"step": "idle", "reason": "parent finished own parallel work, awaiting child"})
                    } else {
                        json!({"step": "done", "summary": "parent and child completed in parallel"})
                    }
                }
            };
            Ok(ok_response(action))
        }
    }

    let parent = Arc::new(ParallelParent {
        parallel_done: Notify::new(),
        step: AtomicUsize::new(0),
    });
    let child = Arc::new(BlockedChild {
        entered: Notify::new(),
        release: Notify::new(),
        step: AtomicUsize::new(0),
    });
    let (runner, _store) = make_orchestrator(
        work.path(),
        &db.path().join("test.db"),
        parent.clone(),
        child.clone(),
        parent.clone(),
    )
    .await;

    let task = runner.prepare("Parallel parent and child".into()).await.unwrap();
    let run = tokio::spawn(async move { runner.run_prepared(task).await });

    // Wait for child to block AND parent to finish its own file edit + shell command while child is still blocked!
    tokio::time::timeout(Duration::from_secs(5), async {
        child.entered.notified().await;
        parent.parallel_done.notified().await;
    })
    .await
    .expect("parent must finish parallel edit & shell while child is still blocked");

    assert_eq!(
        std::fs::read_to_string(work.path().join("parent_work.txt")).unwrap(),
        "written by parent while child blocked"
    );
    assert_eq!(
        std::fs::read_to_string(work.path().join("parent_cmd.txt")).unwrap().trim(),
        "parallel-ok"
    );
    assert!(
        !work.path().join("child_work.txt").exists(),
        "child is still blocked so child_work.txt must not exist yet"
    );
    assert!(!run.is_finished());

    // Now unblock child and verify clean completion and auto-merge.
    child.release.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("child_work.txt")).unwrap(),
        "written by child"
    );
}

// ============================================================================
// Scenario 2: Agent MCP Non-blocking `delegate`
// Under Agent MCP, `delegate` returns spawned handles without "Stop now" and
// the parent invokes another tool in the exact same turn.
// ============================================================================
#[tokio::test]
async fn agent_mcp_delegate_returns_handles_without_stop_now_and_continues_same_turn() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();

    struct MockAgentSession {
        turn: Arc<AtomicUsize>,
        observed_tool_results: Arc<Mutex<Vec<(String, String, bool)>>>,
        same_turn_edit_done: Arc<Notify>,
        events_turn1: Mutex<VecDeque<AgentEvent>>,
        events_turn2: Mutex<VecDeque<AgentEvent>>,
    }

    #[async_trait]
    impl AgentSession for MockAgentSession {
        async fn input(&self, input: AgentInput) -> anyhow::Result<()> {
            if let AgentInput::ToolResult {
                call_id,
                content,
                is_error,
                ..
            } = input
            {
                if call_id == "call-edit-same-turn" && !is_error {
                    self.same_turn_edit_done.notify_one();
                }
                self.observed_tool_results
                    .lock()
                    .unwrap()
                    .push((call_id, content, is_error));
            }
            Ok(())
        }

        async fn poll(&self) -> anyhow::Result<Vec<AgentEvent>> {
            let mut q = if self.turn.load(Ordering::SeqCst) == 0 {
                self.events_turn1.lock().unwrap()
            } else {
                self.events_turn2.lock().unwrap()
            };
            if let Some(ev) = q.pop_front() {
                if matches!(ev, AgentEvent::Finished { .. }) {
                    self.turn.fetch_add(1, Ordering::SeqCst);
                }
                Ok(vec![ev])
            } else {
                Ok(vec![AgentEvent::Finished {
                    usage: Some(TokenUsage {
                        input_tokens: 5,
                        output_tokens: 2,
                        ..Default::default()
                    }),
                }])
            }
        }
    }

    struct MockAgentClient {
        observed_tool_results: Arc<Mutex<Vec<(String, String, bool)>>>,
        same_turn_edit_done: Arc<Notify>,
        starts: AtomicUsize,
    }

    #[async_trait]
    impl LlmClient for MockAgentClient {
        fn agent(&self) -> Option<&dyn AgentClient> {
            Some(self)
        }
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            unreachable!("agent client uses AgentSession")
        }
    }

    #[async_trait]
    impl AgentClient for MockAgentClient {
        async fn start(&self, _req: AgentAssignment) -> anyhow::Result<Box<dyn AgentSession>> {
            let start_idx = self.starts.fetch_add(1, Ordering::SeqCst);
            let mut turn1 = VecDeque::new();
            let mut turn2 = VecDeque::new();
            if start_idx == 0 {
                // Single turn: delegate -> edit (SAME turn!) -> idle -> Finished
                turn1.push_back(AgentEvent::Tool(FunctionCall {
                    call_id: "call-delegate".into(),
                    name: "delegate".into(),
                    arguments: json!({
                        "intent": "spawn async worker",
                        "tasks": [{
                            "title": "mcp-child",
                            "role": "executor",
                            "instruction": "write mcp_child.txt",
                            "dod": {"criteria": ["mcp_child.txt"], "checks": []}
                        }]
                    })
                    .to_string(),
                }));
                turn1.push_back(AgentEvent::Tool(FunctionCall {
                    call_id: "call-edit-same-turn".into(),
                    name: "edit".into(),
                    arguments: json!({
                        "file": "same_turn.txt",
                        "contents": "edited in exact same Agent MCP turn after delegate",
                        "intent": "continue working in same turn"
                    })
                    .to_string(),
                }));
                turn1.push_back(AgentEvent::Tool(FunctionCall {
                    call_id: "call-idle".into(),
                    name: "idle".into(),
                    arguments: json!({"reason": "wait for mcp-child"}).to_string(),
                }));
                turn1.push_back(AgentEvent::Finished {
                    usage: Some(TokenUsage {
                        input_tokens: 7,
                        output_tokens: 3,
                        ..Default::default()
                    }),
                });
                // Second turn (after waking on ChildCompleted): done!
                turn2.push_back(AgentEvent::Tool(FunctionCall {
                    call_id: "call-done".into(),
                    name: "done".into(),
                    arguments: json!({"summary": "mcp parent completed"}).to_string(),
                }));
                turn2.push_back(AgentEvent::Finished {
                    usage: Some(TokenUsage {
                        input_tokens: 7,
                        output_tokens: 3,
                        ..Default::default()
                    }),
                });
            }
            Ok(Box::new(MockAgentSession {
                turn: Arc::new(AtomicUsize::new(0)),
                observed_tool_results: self.observed_tool_results.clone(),
                same_turn_edit_done: self.same_turn_edit_done.clone(),
                events_turn1: Mutex::new(turn1),
                events_turn2: Mutex::new(turn2),
            }))
        }
    }

    struct BlockedMcpChild {
        entered: Notify,
        release: Notify,
        step: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for BlockedMcpChild {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            match self.step.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    self.entered.notify_one();
                    self.release.notified().await;
                    Ok(ok_response(json!({
                        "step": "edit",
                        "file": "mcp_child.txt",
                        "contents": "child mcp done",
                        "intent": "write child file"
                    })))
                }
                _ => Ok(ok_response(json!({"step": "done", "summary": "done"}))),
            }
        }
    }

    let observed = Arc::new(Mutex::new(Vec::new()));
    let same_turn_edit_done = Arc::new(Notify::new());
    let agent_root = Arc::new(MockAgentClient {
        observed_tool_results: observed.clone(),
        same_turn_edit_done: same_turn_edit_done.clone(),
        starts: AtomicUsize::new(0),
    });
    let child = Arc::new(BlockedMcpChild {
        entered: Notify::new(),
        release: Notify::new(),
        step: AtomicUsize::new(0),
    });
    let store = Arc::new(Store::open(&db.path().join("test.db")).await.unwrap());
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().to_path_buf(),
            budget: Budget {
                max_steps: Some(60),
                max_tokens: None,
                max_wall_clock_secs: Some(30),
            },
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            roles: RoleClients::static_roles(
                role_client(agent_root.clone(), "mock-agent-root"),
                role_client(child.clone(), "mock-worker"),
                role_client(child.clone(), "mock-tech"),
            ),
        },
    );

    let task = runner.prepare("Agent MCP non-blocking delegate".into()).await.unwrap();
    let run = tokio::spawn(async move { runner.run_prepared(task).await });

    tokio::time::timeout(Duration::from_secs(5), async {
        child.entered.notified().await;
        same_turn_edit_done.notified().await;
    })
    .await
    .expect("Agent MCP parent must execute edit in the same turn while child is blocked");

    // Verify delegate returned spawned handles WITHOUT "Stop now" or "Request queued".
    {
        let results = observed.lock().unwrap();
        let (_, delegate_res, is_err) = results
            .iter()
            .find(|(id, _, _)| id == "call-delegate")
            .expect("missing delegate tool result");
        assert!(!is_err, "delegate returned error: {delegate_res}");
        assert!(delegate_res.contains("\"spawned\""), "missing spawned handles: {delegate_res}");
        assert!(!delegate_res.contains("Stop now"), "must not inject Stop now: {delegate_res}");
        assert!(
            !delegate_res.contains("Request queued"),
            "must not inject Request queued: {delegate_res}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(work.path().join("same_turn.txt")).unwrap(),
        "edited in exact same Agent MCP turn after delegate"
    );
    assert!(!work.path().join("mcp_child.txt").exists());

    child.release.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("mcp_child.txt")).unwrap(),
        "child mcp done"
    );
    // Only 1 AgentSession was ever started for root (same continuous session across turns!).
    assert_eq!(agent_root.starts.load(Ordering::SeqCst), 1);
}

// ============================================================================
// Scenario 3: P1 User Message Preemption during Child Run
// User message wakes root immediately in its ORIGINAL Executor context while
// child continues with zero interruption.
// ============================================================================
#[tokio::test]
async fn p1_user_message_wakes_root_in_original_context_without_interrupting_child() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();

    struct ContextRoot {
        calls: Mutex<Vec<LlmRequest>>,
    }
    #[async_trait]
    impl LlmClient for ContextRoot {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let mut calls = self.calls.lock().unwrap();
            let idx = calls.len();
            let saw_user_msg = req
                .messages
                .iter()
                .any(|m| m.content.contains("Status check while child runs?"));
            let unsettled = has_unsettled_children(&req);
            calls.push(req);
            let step = match idx {
                0 => json!({
                    "step": "edit",
                    "file": "root_seed.txt",
                    "contents": "SECRET_ROOT_CONTEXT_SEED",
                    "intent": "establish prior root context"
                }),
                1 => json!({
                    "step": "delegate",
                    "intent": "spawn child",
                    "tasks": [{
                        "title": "steady-child",
                        "role": "executor",
                        "instruction": "write steady.txt",
                        "dod": {"criteria": ["steady.txt"], "checks": []}
                    }]
                }),
                2 => json!({"step": "idle", "reason": "awaiting steady-child"}),
                _ if saw_user_msg && unsettled => json!({
                    "step": "reply",
                    "summary": "Still working; steady-child is running undisturbed."
                }),
                _ if unsettled => json!({"step": "idle", "reason": "still waiting"}),
                _ => json!({"step": "done", "summary": "all finished"}),
            };
            Ok(ok_response(step))
        }
    }

    struct SteadyChild {
        entered: Notify,
        release: Notify,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for SteadyChild {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                self.entered.notify_one();
                self.release.notified().await;
                Ok(ok_response(json!({
                    "step": "edit",
                    "file": "steady.txt",
                    "contents": "uninterrupted",
                    "intent": "write steady.txt"
                })))
            } else {
                Ok(ok_response(json!({"step": "done", "summary": "steady done"})))
            }
        }
    }

    let root = Arc::new(ContextRoot {
        calls: Mutex::new(Vec::new()),
    });
    let child = Arc::new(SteadyChild {
        entered: Notify::new(),
        release: Notify::new(),
        calls: AtomicUsize::new(0),
    });
    let (runner, store) = make_orchestrator(
        work.path(),
        &db.path().join("test.db"),
        root.clone(),
        child.clone(),
        child.clone(),
    )
    .await;

    let task = runner.prepare("P1 preemption test".into()).await.unwrap();
    let root_id = store.agents(task).await.unwrap()[0].id;
    let run = tokio::spawn(async move { runner.run_prepared(task).await });

    tokio::time::timeout(Duration::from_secs(5), child.entered.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agent(task, root_id).await.unwrap().status != AgentStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let user_msg = store
        .send_user_message(
            task,
            uuid::Uuid::new_v4(),
            "Status check while child runs?".into(),
            vec![root_id],
            false,
            None,
        )
        .await
        .unwrap();

    // Wait for root to publish reply while child is STILL blocked!
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msgs = store.chat_messages(task).await.unwrap();
            if msgs
                .iter()
                .any(|m| m.kind == ChatKind::Reply && m.reply_to == Some(user_msg.id))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("root must wake on P1 user message and reply immediately");

    // Verify child was zero-interrupted and root kept its exact original Executor context + prompt_cache_key.
    assert_eq!(child.calls.load(Ordering::SeqCst), 1);
    assert!(!work.path().join("steady.txt").exists());
    {
        let calls = root.calls.lock().unwrap();
        let reply_req = &calls[3];
        assert_eq!(reply_req.prompt_cache_key, calls[0].prompt_cache_key);
        assert!(
            reply_req
                .messages
                .iter()
                .any(|m| m.content.contains("root_seed.txt")),
            "P1 wakeup must preserve prior Executor history"
        );
        assert!(reply_req
            .messages
            .iter()
            .any(|m| m.content.contains("Status check while child runs?")));
    }

    child.release.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("steady.txt")).unwrap(),
        "uninterrupted"
    );
}

// ============================================================================
// Scenario 4: `agent_send` Real-time Steering & `agent_cancel` / `StopAgent` Hard Stop
// ============================================================================
#[tokio::test]
async fn agent_send_steers_running_child_and_agent_cancel_and_stop_agent_hard_stop_independently() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();

    struct SteeringAndCancelRoot {
        step: AtomicUsize,
        sent_and_cancelled: Notify,
        stuck_parent_entered: Arc<Notify>,
    }
    #[async_trait]
    impl LlmClient for SteeringAndCancelRoot {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let step = match n {
                0 => json!({
                    "step": "delegate",
                    "intent": "spawn three children",
                    "tasks": [
                        {
                            "title": "steered-child",
                            "role": "executor",
                            "instruction": "wait for parent directive and write steered.txt",
                            "dod": {"criteria": ["steered.txt"], "checks": []}
                        },
                        {
                            "title": "stuck-by-parent",
                            "role": "executor",
                            "instruction": "hang forever",
                            "dod": {"criteria": [], "checks": []}
                        },
                        {
                            "title": "stuck-by-user",
                            "role": "executor",
                            "instruction": "hang forever for StopAgent",
                            "dod": {"criteria": [], "checks": []}
                        }
                    ]
                }),
                1 => {
                    let steered_id = extract_spawned_id_by_title(&req, "steered-child").unwrap();
                    json!({
                        "step": "agent_send",
                        "recipient": steered_id,
                        "content": "USE_STEERED_VALUE=v42",
                        "intent": "steer running child in real time"
                    })
                }
                2 => {
                    // Wait until stuck-by-parent is actually hung inside its model call before cancelling it.
                    self.stuck_parent_entered.notified().await;
                    let stuck_id = extract_spawned_id_by_title(&req, "stuck-by-parent").unwrap();
                    self.sent_and_cancelled.notify_one();
                    json!({
                        "step": "agent_cancel",
                        "agent_id": stuck_id,
                        "intent": "hard-stop stuck child"
                    })
                }
                _ => {
                    if has_unsettled_children(&req) {
                        json!({"step": "idle", "reason": "waiting for remaining children"})
                    } else {
                        json!({"step": "done", "summary": "steering and cancellations handled"})
                    }
                }
            };
            Ok(ok_response(step))
        }
    }

    struct MultiChildWorker {
        steered_ready: Notify,
        steered_release: Notify,
        stuck_parent_entered: Arc<Notify>,
        stuck_user_entered: Notify,
        steered_calls: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for MultiChildWorker {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let joined: String = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if joined.contains("hang forever for StopAgent") {
                self.stuck_user_entered.notify_one();
                std::future::pending::<()>().await;
                unreachable!()
            }
            if joined.contains("hang forever") {
                self.stuck_parent_entered.notify_one();
                std::future::pending::<()>().await;
                unreachable!()
            }
            // steered-child
            match self.steered_calls.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    self.steered_ready.notify_one();
                    self.steered_release.notified().await;
                    Ok(ok_response(json!({
                        "step": "report",
                        "current_action": "checking parent directives",
                        "completed": [],
                        "self_assessment": "working"
                    })))
                }
                1 => {
                    let value = if joined.contains("USE_STEERED_VALUE=v42") {
                        "steered-v42"
                    } else {
                        "unsteered-wrong"
                    };
                    Ok(ok_response(json!({
                        "step": "edit",
                        "file": "steered.txt",
                        "contents": value,
                        "intent": "apply steered directive"
                    })))
                }
                _ => Ok(ok_response(json!({"step": "done", "summary": "steered done"}))),
            }
        }
    }

    let stuck_parent_entered = Arc::new(Notify::new());
    let root = Arc::new(SteeringAndCancelRoot {
        step: AtomicUsize::new(0),
        sent_and_cancelled: Notify::new(),
        stuck_parent_entered: stuck_parent_entered.clone(),
    });
    let worker = Arc::new(MultiChildWorker {
        steered_ready: Notify::new(),
        steered_release: Notify::new(),
        stuck_parent_entered,
        stuck_user_entered: Notify::new(),
        steered_calls: AtomicUsize::new(0),
    });
    let (runner, store) = make_orchestrator(
        work.path(),
        &db.path().join("test.db"),
        root.clone(),
        worker.clone(),
        worker.clone(),
    )
    .await;
    let control = runner.control_handle();
    let task = runner.prepare("Steer and hard-stop children".into()).await.unwrap();
    let run = tokio::spawn(async move { runner.run_prepared(task).await });

    tokio::time::timeout(Duration::from_secs(5), async {
        worker.steered_ready.notified().await;
        worker.stuck_user_entered.notified().await;
        root.sent_and_cancelled.notified().await;
    })
    .await
    .unwrap();

    let agents = store.agents(task).await.unwrap();
    let stuck_by_parent = agents
        .iter()
        .find(|a| a.title == "stuck-by-parent")
        .unwrap()
        .id;
    let stuck_by_user = agents
        .iter()
        .find(|a| a.title == "stuck-by-user")
        .unwrap()
        .id;
    let steered = agents
        .iter()
        .find(|a| a.title == "steered-child")
        .unwrap()
        .id;

    // Wait for parent's `agent_cancel` to hard-stop stuck-by-parent.
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agent(task, stuck_by_parent).await.unwrap().status != AgentStatus::Cancelled {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("agent_cancel must hard-stop hung child");

    // Now invoke external StopAgent (`TaskControlHandle::cancel_agent`) on stuck-by-user.
    assert!(control.cancel_agent(stuck_by_user));
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agent(task, stuck_by_user).await.unwrap().status != AgentStatus::Cancelled {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("StopAgent control handle must hard-stop hung child");

    // Unaffected sibling `steered-child` is still running and now applies the real-time directive!
    assert_eq!(
        store.agent(task, steered).await.unwrap().status,
        AgentStatus::Running
    );
    worker.steered_release.notify_one();

    let report = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("steered.txt")).unwrap(),
        "steered-v42"
    );
}

// ============================================================================
// Scenario 5: Git Worktree Atomic 3-Way Merge, Conflict Isolation & `agent_merge`
// 5a: Child runs `git status` inside its detached worktree; parent & child edit
//     different files AND non-overlapping lines of `shared.txt` -> lossless auto-merge.
// 5b: Real line-level conflict -> parent workspace zero pollution, child worktree
//     retained on disk, `EventKind::ChildMerged { merged: false, conflict_files }`,
//     resolved via `agent_merge(discard)`.
// 5c: `auto_merge: false` retains worktree until explicit `agent_merge(merge)`.
// ============================================================================
#[tokio::test]
async fn git_worktree_three_way_merge_auto_merges_isolates_conflicts_and_supports_agent_merge() {
    let repo = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    init_git_repo(repo.path());

    struct MergeParent {
        step: AtomicUsize,
        parent_edits_done: Notify,
        conflict_parent_done: Notify,
        saw_conflict_event: AtomicBool,
    }
    #[async_trait]
    impl LlmClient for MergeParent {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let joined: String = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let step = match n {
                // Phase 5a: spawn clean auto-merge child while parent concurrently edits parent_only.txt + bottom of shared.txt
                0 => json!({
                    "step": "delegate",
                    "intent": "spawn clean git worktree child",
                    "auto_merge": true,
                    "tasks": [{
                        "title": "clean-git-child",
                        "role": "executor",
                        "instruction": "CLEAN_MERGE_CHILD",
                        "dod": {"criteria": ["child_only.txt and shared.txt top"], "checks": []}
                    }]
                }),
                1 => json!({
                    "step": "edit",
                    "file": "parent_only.txt",
                    "contents": "parent only content",
                    "intent": "concurrent parent edit on disjoint file"
                }),
                2 => json!({
                    "step": "replace",
                    "file": "shared.txt",
                    "old": "line9\nline10\n",
                    "new": "line9-parent\nline10-parent\n",
                    "intent": "concurrent parent edit on bottom lines of shared.txt"
                }),
                3 => {
                    self.parent_edits_done.notify_one();
                    if has_unsettled_children(&req) {
                        json!({"step": "idle", "reason": "await clean-git-child auto-merge"})
                    } else {
                        json!({"step": "agent_status", "intent": "check merged child"})
                    }
                }
                // Phase 5b: spawn conflicting child while parent edits conflict.txt line 1
                4 => json!({
                    "step": "delegate",
                    "intent": "spawn conflicting child",
                    "auto_merge": true,
                    "tasks": [{
                        "title": "conflict-child",
                        "role": "executor",
                        "instruction": "CONFLICT_CHILD",
                        "dod": {"criteria": [], "checks": []}
                    }]
                }),
                5 => json!({
                    "step": "replace",
                    "file": "conflict.txt",
                    "old": "original-line-1",
                    "new": "from-parent",
                    "intent": "edit conflict.txt in parent"
                }),
                6 => {
                    self.conflict_parent_done.notify_one();
                    if has_unsettled_children(&req) {
                        json!({"step": "idle", "reason": "await conflict-child"})
                    } else {
                        json!({"step": "agent_status", "intent": "inspect conflict status"})
                    }
                }
                7 => {
                    if joined.contains("Auto-merge CONFLICTED") {
                        self.saw_conflict_event.store(true, Ordering::SeqCst);
                    }
                    let cid = extract_spawned_id_by_title(&req, "conflict-child").unwrap();
                    json!({
                        "step": "agent_merge",
                        "agent_id": cid,
                        "action": "discard",
                        "intent": "discard conflicted child worktree"
                    })
                }
                // Phase 5c: auto_merge=false -> explicit agent_merge(merge)
                8 => json!({
                    "step": "delegate",
                    "intent": "spawn deferred merge child",
                    "auto_merge": false,
                    "tasks": [{
                        "title": "deferred-child",
                        "role": "executor",
                        "instruction": "DEFERRED_MERGE_CHILD",
                        "dod": {"criteria": ["deferred.txt"], "checks": []}
                    }]
                }),
                9 if has_unsettled_children(&req) => {
                    json!({"step": "idle", "reason": "await deferred-child"})
                }
                _ => {
                    if has_unsettled_children(&req) {
                        json!({"step": "idle", "reason": "wait"})
                    } else if !joined.contains("\"changed_files\":[\"deferred.txt\"]") {
                        let did = extract_spawned_id_by_title(&req, "deferred-child").unwrap();
                        json!({
                            "step": "agent_merge",
                            "agent_id": did,
                            "action": "merge",
                            "intent": "explicitly merge deferred child"
                        })
                    } else {
                        json!({
                            "step": "done",
                            "summary": "all git worktree merge phases verified",
                            "commit_message": "test: merge child worktree edits"
                        })
                    }
                }
            };
            Ok(ok_response(step))
        }
    }

    struct MergeWorker {
        clean_entered: Notify,
        clean_release: Notify,
        conflict_entered: Notify,
        conflict_release: Notify,
        clean_git_status_ok: AtomicBool,
        clean_step: AtomicUsize,
        conflict_step: AtomicUsize,
        deferred_step: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for MergeWorker {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let joined: String = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if joined.contains("CLEAN_MERGE_CHILD") {
                match self.clean_step.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        self.clean_entered.notify_one();
                        self.clean_release.notified().await;
                        Ok(ok_response(json!({
                            "step": "edit",
                            "file": "child_only.txt",
                            "contents": "child only content",
                            "intent": "write child_only.txt"
                        })))
                    }
                    1 => Ok(ok_response(json!({
                        "step": "replace",
                        "file": "shared.txt",
                        "old": "line1\nline2\n",
                        "new": "line1-child\nline2-child\n",
                        "intent": "edit top lines of shared.txt"
                    }))),
                    2 => Ok(ok_response(json!({
                        "step": "run",
                        "command": "git status --short",
                        "intent": "verify git works inside detached child worktree"
                    }))),
                    _ => {
                        if joined.contains("exit=0") && joined.contains("shared.txt") {
                            self.clean_git_status_ok.store(true, Ordering::SeqCst);
                        }
                        Ok(ok_response(json!({"step": "done", "summary": "clean child done"})))
                    }
                }
            } else if joined.contains("CONFLICT_CHILD") {
                match self.conflict_step.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        self.conflict_entered.notify_one();
                        self.conflict_release.notified().await;
                        Ok(ok_response(json!({
                            "step": "replace",
                            "file": "conflict.txt",
                            "old": "original-line-1",
                            "new": "from-child",
                            "intent": "edit same line 1 of conflict.txt"
                        })))
                    }
                    _ => Ok(ok_response(json!({"step": "done", "summary": "conflict child done"}))),
                }
            } else {
                // DEFERRED_MERGE_CHILD
                match self.deferred_step.fetch_add(1, Ordering::SeqCst) {
                    0 => Ok(ok_response(json!({
                        "step": "edit",
                        "file": "deferred.txt",
                        "contents": "explicitly merged",
                        "intent": "write deferred.txt"
                    }))),
                    _ => Ok(ok_response(json!({"step": "done", "summary": "deferred child done"}))),
                }
            }
        }
    }

    let parent = Arc::new(MergeParent {
        step: AtomicUsize::new(0),
        parent_edits_done: Notify::new(),
        conflict_parent_done: Notify::new(),
        saw_conflict_event: AtomicBool::new(false),
    });
    let worker = Arc::new(MergeWorker {
        clean_entered: Notify::new(),
        clean_release: Notify::new(),
        conflict_entered: Notify::new(),
        conflict_release: Notify::new(),
        clean_git_status_ok: AtomicBool::new(false),
        clean_step: AtomicUsize::new(0),
        conflict_step: AtomicUsize::new(0),
        deferred_step: AtomicUsize::new(0),
    });
    let (runner, store) = make_orchestrator(
        repo.path(),
        &db.path().join("test.db"),
        parent.clone(),
        worker.clone(),
        worker.clone(),
    )
    .await;

    let task = runner
        .prepare("Git worktree 3-way merge matrix".into())
        .await
        .unwrap();
    let run = tokio::spawn(async move { runner.run_prepared(task).await });

    // Phase 5a: ensure parent edits BEFORE child completes!
    tokio::time::timeout(Duration::from_secs(5), async {
        worker.clean_entered.notified().await;
        parent.parent_edits_done.notified().await;
    })
    .await
    .unwrap();
    worker.clean_release.notify_one();

    // Phase 5b: ensure parent edits conflict.txt BEFORE conflict-child completes!
    tokio::time::timeout(Duration::from_secs(5), async {
        worker.conflict_entered.notified().await;
        parent.conflict_parent_done.notified().await;
    })
    .await
    .unwrap();
    worker.conflict_release.notify_one();

    let report = tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    // Verify Phase 5a: child ran git status inside worktree, and BOTH halves of shared.txt merged losslessly!
    assert!(
        worker.clean_git_status_ok.load(Ordering::SeqCst),
        "git status inside detached child worktree must succeed"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("child_only.txt")).unwrap(),
        "child only content"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("parent_only.txt")).unwrap(),
        "parent only content"
    );
    let shared = std::fs::read_to_string(repo.path().join("shared.txt")).unwrap();
    assert!(shared.contains("line1-child\nline2-child\n"), "shared={shared}");
    assert!(shared.contains("line9-parent\nline10-parent\n"), "shared={shared}");
    assert!(!shared.contains("<<<<<<<"), "no conflict markers allowed");

    // Verify Phase 5b: zero parent pollution on real conflict + ChildMerged(merged=false) emitted!
    assert!(parent.saw_conflict_event.load(Ordering::SeqCst));
    let conflict_contents = std::fs::read_to_string(repo.path().join("conflict.txt")).unwrap();
    assert_eq!(conflict_contents, "from-parent\nline-2\n");
    assert!(!conflict_contents.contains("<<<<<<<"));

    // Verify Phase 5c: explicit agent_merge(merge) landed deferred.txt!
    assert_eq!(
        std::fs::read_to_string(repo.path().join("deferred.txt")).unwrap(),
        "explicitly merged"
    );

    // Verify EventKind::ChildMerged observability events!
    let events = store.events_after(task, EventSeq::ZERO).await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::ChildMerged { merged: true, conflict_files, .. } if conflict_files.is_empty()
    )));
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::ChildMerged { merged: false, conflict_files, .. }
            if conflict_files.iter().any(|f| f == "conflict.txt")
    )));
}

// ============================================================================
// Scenario 6: Natural Idle, Non-blocking Premature `done` Error, and
// Independent `owned_tasks` Never Block `done`.
// ============================================================================
#[tokio::test]
async fn premature_done_returns_non_blocking_error_while_owned_tasks_never_block_done() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();

    struct PrematureDoneRoot {
        step: AtomicUsize,
        saw_active_children_error: AtomicBool,
    }
    #[async_trait]
    impl LlmClient for PrematureDoneRoot {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let joined: String = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let step = match n {
                0 => json!({
                    "step": "delegate",
                    "intent": "spawn child",
                    "tasks": [{
                        "title": "active-subtask",
                        "role": "executor",
                        "instruction": "wait then finish",
                        "dod": {"criteria": [], "checks": []}
                    }]
                }),
                // Intentionally call done prematurely while active-subtask is running!
                1 => json!({"step": "done", "summary": "PREMATURE_SUMMARY"}),
                2 => {
                    if joined.contains("Cannot finish with done/deliver")
                        && joined.contains("active-subtask")
                    {
                        self.saw_active_children_error.store(true, Ordering::SeqCst);
                    }
                    if has_unsettled_children(&req) {
                        json!({"step": "idle", "reason": "enter natural Idle after premature done error"})
                    } else {
                        json!({"step": "done", "summary": "FINAL_SUMMARY"})
                    }
                }
                _ => {
                    if has_unsettled_children(&req) {
                        json!({"step": "idle", "reason": "wait"})
                    } else {
                        json!({"step": "done", "summary": "FINAL_SUMMARY"})
                    }
                }
            };
            Ok(ok_response(step))
        }
    }

    struct GatedChild {
        entered: Notify,
        release: Notify,
        step: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for GatedChild {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            if self.step.fetch_add(1, Ordering::SeqCst) == 0 {
                self.entered.notify_one();
                self.release.notified().await;
            }
            Ok(ok_response(json!({"step": "done", "summary": "child ok"})))
        }
    }

    let root = Arc::new(PrematureDoneRoot {
        step: AtomicUsize::new(0),
        saw_active_children_error: AtomicBool::new(false),
    });
    let child = Arc::new(GatedChild {
        entered: Notify::new(),
        release: Notify::new(),
        step: AtomicUsize::new(0),
    });
    let (runner, store) = make_orchestrator(
        work.path(),
        &db.path().join("test.db"),
        root.clone(),
        child.clone(),
        child.clone(),
    )
    .await;

    let task = runner.prepare("Test premature done and owned tasks".into()).await.unwrap();
    let root_id = store.agents(task).await.unwrap()[0].id;

    let run = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), child.entered.notified())
        .await
        .unwrap();
    // Root must receive the premature-done error and transition to Idle WITHOUT blocking on done!
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agent(task, root_id).await.unwrap().status != AgentStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("root must transition cleanly to Idle after non-blocking premature done error");

    // Create a still-running independent background owned_task to prove it NEVER blocks root's done!
    // Temporarily mark root running or insert while active: queue_owned_task accepts active roles.
    let mut root_node = store.agent(task, root_id).await.unwrap();
    root_node.status = AgentStatus::Running;
    store.put_agent(&root_node).await.unwrap();
    let owned_id = store
        .queue_owned_task(
            TaskId::new(),
            TaskOwner {
                task_id: task,
                agent_id: root_id,
            },
            "Background owned task".into(),
            work.path().to_str().unwrap(),
            false,
        )
        .await
        .unwrap();
    store
        .set_task_status(owned_id, TaskStatus::Running)
        .await
        .unwrap();

    assert!(root.saw_active_children_error.load(Ordering::SeqCst));
    assert!(
        !store
            .chat_messages(task)
            .await
            .unwrap()
            .iter()
            .any(|m| m.content.contains("PREMATURE_SUMMARY")),
        "premature done must never be published"
    );

    child.release.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    // Root completes with Succeeded even though `owned_id` is still TaskStatus::Running!
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(
        store.get_task(owned_id).await.unwrap().0.status,
        TaskStatus::Running
    );
}

// ============================================================================
// Scenario 7a: Continue / Retry Context Continuity
// Resuming an interrupted task preserves original task_id, workspace, and
// passes prior conversation/tool history and corrections in the real LlmRequest.
// ============================================================================
#[tokio::test]
async fn resume_task_graph_preserves_task_id_workspace_and_real_model_context() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let db_path = db.path().join("test.db");

    struct InterruptingModel {
        step: AtomicUsize,
        entered_second: Notify,
    }
    #[async_trait]
    impl LlmClient for InterruptingModel {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            match self.step.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(ok_response(json!({
                    "step": "edit",
                    "file": "continuity.txt",
                    "contents": "PRIOR_TOOL_EVIDENCE_77",
                    "intent": "write prerequisite before interruption"
                }))),
                _ => {
                    self.entered_second.notify_one();
                    std::future::pending::<()>().await;
                    unreachable!()
                }
            }
        }
    }

    let before = Arc::new(InterruptingModel {
        step: AtomicUsize::new(0),
        entered_second: Notify::new(),
    });
    let (runner, store) = make_orchestrator(
        work.path(),
        &db_path,
        before.clone(),
        before.clone(),
        before.clone(),
    )
    .await;
    let task_id = runner
        .prepare("Original goal with continuity".into())
        .await
        .unwrap();
    let root_id = store.agents(task_id).await.unwrap()[0].id;
    let control = runner.control_handle();
    let run = tokio::spawn(async move { runner.run_prepared(task_id).await });
    tokio::time::timeout(Duration::from_secs(5), before.entered_second.notified())
        .await
        .unwrap();
    store
        .send_user_message(
            task_id,
            uuid::Uuid::new_v4(),
            "STANDING_CORRECTION_99: keep continuity.txt".into(),
            vec![root_id],
            false,
            None,
        )
        .await
        .unwrap();
    control.cancel_task();
    let aborted = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(aborted.status, TaskStatus::Aborted);
    drop(store);

    // Resume on a brand-new Orchestrator via unified `resume_task_graph`!
    struct ResumedCapture {
        requests: Mutex<Vec<LlmRequest>>,
    }
    #[async_trait]
    impl LlmClient for ResumedCapture {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            self.requests.lock().unwrap().push(req);
            Ok(ok_response(json!({
                "step": "done",
                "summary": "continued seamlessly"
            })))
        }
    }

    let after = Arc::new(ResumedCapture {
        requests: Mutex::new(Vec::new()),
    });
    let (runner, store) = make_orchestrator(
        work.path(),
        &db_path,
        after.clone(),
        after.clone(),
        after.clone(),
    )
    .await;
    assert!(store
        .resume_submitted_task(TaskId::new(), "continue", task_id)
        .await
        .unwrap());
    let resumed = runner.resume_task_graph(task_id).await.unwrap();
    assert_eq!(resumed.task_id, task_id);
    assert_eq!(resumed.status, TaskStatus::Succeeded);
    assert_eq!(store.list_tasks().await.unwrap().len(), 1);
    assert_eq!(
        store.get_task(task_id).await.unwrap().1,
        work.path().to_str().unwrap()
    );

    let reqs = after.requests.lock().unwrap();
    assert!(!reqs.is_empty());
    let combined: String = reqs[0]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        combined.contains("continuity.txt"),
        "resumed LlmRequest must contain prior tool history: {combined}"
    );
    assert!(
        combined.contains("STANDING_CORRECTION_99"),
        "resumed LlmRequest must contain prior user correction: {combined}"
    );
}

// ============================================================================
// Scenario 7b: Graceful `DrainForUpdate` Preserves Active Child Worktree and
// Automatically Resumes Both Child and Parent After Restart.
// ============================================================================
#[tokio::test]
async fn drain_for_update_preserves_child_worktree_and_hot_resumes_on_restart() {
    let repo = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let db_path = db.path().join("test.db");
    init_git_repo(repo.path());

    let (update_tx, update_rx) = tokio::sync::watch::channel(false);

    struct DrainRoot {
        step: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for DrainRoot {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let step = match n {
                0 => json!({
                    "step": "delegate",
                    "intent": "spawn child before update drain",
                    "auto_merge": true,
                    "tasks": [{
                        "title": "in-flight-child",
                        "role": "executor",
                        "instruction": "write in_flight.txt and verify",
                        "dod": {"criteria": ["in_flight.txt"], "checks": [SUCCESS_CMD]}
                    }]
                }),
                _ => {
                    if has_unsettled_children(&req) {
                        json!({"step": "idle", "reason": "await in-flight child"})
                    } else {
                        json!({"step": "done", "summary": "completed after hot resume"})
                    }
                }
            };
            Ok(ok_response(step))
        }
    }

    struct DrainChild {
        edited: Notify,
        step: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for DrainChild {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            match self.step.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(ok_response(json!({
                    "step": "edit",
                    "file": "in_flight.txt",
                    "contents": "survived graceful update",
                    "intent": "write in_flight.txt before update"
                }))),
                _ => {
                    // Signal that edit is persisted in the child worktree, then wait so DrainForUpdate triggers cleanly!
                    self.edited.notify_one();
                    std::future::pending::<()>().await;
                    unreachable!()
                }
            }
        }
    }

    let root1 = Arc::new(DrainRoot {
        step: AtomicUsize::new(0),
    });
    let child1 = Arc::new(DrainChild {
        edited: Notify::new(),
        step: AtomicUsize::new(0),
    });
    let (runner1, store1) = make_orchestrator(
        repo.path(),
        &db_path,
        root1,
        child1.clone(),
        child1.clone(),
    )
    .await;
    let runner1 = runner1.with_update_signal(update_rx);
    let task_id = runner1
        .prepare("Graceful update hot-resume with active child worktree".into())
        .await
        .unwrap();
    let root_id = store1.agents(task_id).await.unwrap()[0].id;

    let run1 = tokio::spawn(async move { runner1.run_prepared(task_id).await });

    // Wait until child has written `in_flight.txt` inside its Git worktree AND root is Idle!
    tokio::time::timeout(Duration::from_secs(5), child1.edited.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store1.agent(task_id, root_id).await.unwrap().status != AgentStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Trigger graceful update drain!
    update_tx.send_replace(true);
    let drained = tokio::time::timeout(Duration::from_secs(10), run1)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(drained.status, TaskStatus::Pending);
    assert!(
        !repo.path().join("in_flight.txt").exists(),
        "child worktree must remain isolated until child completes after restart"
    );

    // Verify child worktree is still on disk with `in_flight.txt` intact!
    let child_node = store1
        .agents(task_id)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.title == "in-flight-child")
        .unwrap();
    assert!(
        matches!(child_node.status, AgentStatus::Running | AgentStatus::Idle),
        "child must stay active for hot resume, got {:?}",
        child_node.status
    );
    drop(store1);

    // Simulate replacement server startup with a brand-new Orchestrator + Store!
    struct PostRestartRoot;
    #[async_trait]
    impl LlmClient for PostRestartRoot {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let joined: String = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let step = if joined.contains("[Child completed]") {
                json!({
                    "step": "done",
                    "summary": "hot-resumed child merged cleanly",
                    "commit_message": "test: merge resumed child edits"
                })
            } else {
                json!({"step": "idle", "reason": "await hot-resumed child"})
            };
            Ok(ok_response(step))
        }
    }

    struct PostRestartChild {
        step: AtomicUsize,
        saw_preserved_file: AtomicBool,
    }
    #[async_trait]
    impl LlmClient for PostRestartChild {
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            let joined: String = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            match self.step.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(ok_response(json!({
                    "step": "read",
                    "file": "in_flight.txt",
                    "intent": "verify worktree file survived update restart"
                }))),
                1 => {
                    if joined.contains("survived graceful update") {
                        self.saw_preserved_file.store(true, Ordering::SeqCst);
                    }
                    Ok(ok_response(json!({
                        "step": "run",
                        "command": SUCCESS_CMD,
                        "required": true,
                        "intent": "verify after restart"
                    })))
                }
                _ => Ok(ok_response(json!({
                    "step": "done",
                    "summary": "child finished after hot resume"
                }))),
            }
        }
    }

    let root2 = Arc::new(PostRestartRoot);
    let child2 = Arc::new(PostRestartChild {
        step: AtomicUsize::new(0),
        saw_preserved_file: AtomicBool::new(false),
    });
    let (runner2, store2) = make_orchestrator(
        repo.path(),
        &db_path,
        root2,
        child2.clone(),
        child2.clone(),
    )
    .await;
    assert_eq!(store2.reconcile_orphaned_tasks().await.unwrap(), 0);
    store2
        .set_task_status(task_id, TaskStatus::Running)
        .await
        .unwrap();

    let resumed = tokio::time::timeout(Duration::from_secs(10), runner2.resume_task_graph(task_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.status, TaskStatus::Succeeded);
    assert!(
        child2.saw_preserved_file.load(Ordering::SeqCst),
        "re-attached child must see its preserved worktree file after restart"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("in_flight.txt")).unwrap(),
        "survived graceful update"
    );
}
