use async_trait::async_trait;
use polaris_core::*;
use polaris_runtime::llm::*;
use polaris_runtime::orchestrator::RoleClient;
use polaris_runtime::{Orchestrator, OrchestratorConfig, RoleClients, Store};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

fn response(value: Value) -> LlmResponse {
    LlmResponse {
        tool_calls: vec![],
        replay: None,
        text: value.to_string(),
        usage: TokenUsage {
            input_tokens: 7,
            output_tokens: 3,
            ..TokenUsage::default()
        },
    }
}

struct Script {
    actions: Mutex<VecDeque<Value>>,
    calls: Mutex<Vec<LlmRequest>>,
}

impl Script {
    fn new(actions: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            actions: Mutex::new(actions.into()),
            calls: Mutex::new(vec![]),
        })
    }
}

#[async_trait]
impl LlmClient for Script {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.calls.lock().unwrap().push(request);
        let value = self
            .actions
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected extra LLM call"));
        Ok(response(value))
    }
}

struct AlwaysPassQa;

#[async_trait]
impl LlmClient for AlwaysPassQa {
    async fn complete(&self, _request: LlmRequest) -> Result<LlmResponse, LlmError> {
        Ok(response(json!({
            "passed": true,
            "reason": "verified"
        })))
    }
}

struct Metered(Arc<dyn LlmClient>);

#[async_trait]
impl LlmClient for Metered {
    async fn input_token_bound(&self, _: &LlmRequest) -> Option<u64> {
        Some(7)
    }
    fn output_token_ceiling(&self, _: &ModelId) -> Option<u32> {
        Some(3)
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.0.complete(req).await
    }
}

fn binding(client: Arc<dyn LlmClient>) -> RoleClient {
    RoleClient {
        client: Arc::new(Metered(client)),
        model: "gpt-6.1-sol".into(),
    }
}

async fn setup(
    workspace: &Path,
    db: &tempfile::TempDir,
    root: Arc<dyn LlmClient>,
) -> (Orchestrator, Arc<Store>) {
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let qa = Arc::new(AlwaysPassQa);
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: workspace.to_path_buf(),
            budget: Budget {
                max_steps: Some(30),
                max_tokens: Some(10_000),
                max_wall_clock_secs: Some(30),
            },
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            max_revisions: Some(2),
            roles: RoleClients::static_roles(
                binding(root.clone()),
                binding(root.clone()),
                binding(root),
                binding(qa),
            ),
        },
    );
    (runner, store)
}

fn git(path: &Path, args: &[&str]) {
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(path).args(args);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(key);
        }
    }
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Polaris Test"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["config", "commit.gpgSign", "false"]);
    std::fs::write(dir.join("README.md"), "version 1\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-m", "initial commit"]);
}

#[tokio::test]
async fn resumed_task_receives_state_delta_after_external_changes_and_preserves_cache_prefix() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    init_repo(work.path());

    let script = Script::new(vec![
        json!({"step": "read", "file": "README.md", "intent": "inspect readme"}),
        json!({"step": "blocked", "reason": "waiting for external update"}),
        json!({"step": "done", "summary": "handled updated workspace state"}),
    ]);
    let (runner, store) = setup(work.path(), &db, script.clone()).await;

    let task = runner.prepare("Review README and continue later".into()).await.unwrap();
    let first = runner.run_prepared(task).await.unwrap();
    assert_eq!(first.status, TaskStatus::Halted);

    let exec_ws = store
        .active_task_worktree(task)
        .await
        .unwrap()
        .map(|wt| wt.execution_workspace)
        .unwrap_or_else(|| work.path().to_path_buf());

    // Simulate external activity while task was paused:
    // 1) modify previously read README.md and commit it
    std::fs::write(exec_ws.join("README.md"), "version 2 modified externally\n").unwrap();
    git(&exec_ws, &["add", "README.md"]);
    git(&exec_ws, &["commit", "-m", "feat: external update"]);
    // 2) leave an untracked dirty file in the working tree
    std::fs::write(exec_ws.join("extra.txt"), "untracked note\n").unwrap();
    // 3) another peer task in the same workspace finishes during pause
    let peer_goal = Goal {
        id: Default::default(),
        text: "peer refactor".into(),
    };
    store.put_goal(&peer_goal).await.unwrap();
    let peer_id = TaskId::new();
    store
        .put_task(
            &TaskState {
                id: peer_id,
                goal_id: peer_goal.id,
                status: TaskStatus::Succeeded,
            },
            work.path().to_str().unwrap(),
        )
        .await
        .unwrap();
    store
        .append_event(&Event {
            task_id: peer_id,
            seq: EventSeq(1),
            timestamp: chrono::Utc::now(),
            agent_id: None,
            kind: EventKind::TaskTitleChanged {
                title: "Peer refactor".into(),
            },
            executor_intent: None,
        })
        .await
        .unwrap();

    // Resume via Continue
    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    let resumed = runner.run_continued(task).await.unwrap();
    assert_eq!(resumed.status, TaskStatus::Succeeded);

    let calls = script.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    // Append-only prompt-cache preservation: resumed call extends prior input verbatim.
    assert!(calls[2].response_input().starts_with(&calls[1].response_input()));
    assert_eq!(calls[2].prompt_cache_key, calls[1].prompt_cache_key);

    let delta_messages: String = calls[2].messages[calls[1].messages.len()..]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n---\n");

    assert!(
        delta_messages.contains("State delta since last stop"),
        "expected state delta on resume, got:\n{delta_messages}"
    );
    assert!(delta_messages.contains("reason: blocked"), "{delta_messages}");
    assert!(delta_messages.contains("+1 commit"), "{delta_messages}");
    assert!(delta_messages.contains("feat: external update"), "{delta_messages}");
    assert!(delta_messages.contains("extra.txt (??)"), "{delta_messages}");
    assert!(
        delta_messages.contains("Previously read/edited files changed externally"),
        "{delta_messages}"
    );
    assert!(delta_messages.contains("README.md (modified)"), "{delta_messages}");
    assert!(
        delta_messages.contains("[succeeded] \"Peer refactor\""),
        "{delta_messages}"
    );
}

#[tokio::test]
async fn quick_followup_without_changes_injects_no_state_delta() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    init_repo(work.path());

    let script = Script::new(vec![
        json!({"step": "done", "summary": "initial answer"}),
        json!({"step": "done", "summary": "followup answer"}),
    ]);
    let (runner, store) = setup(work.path(), &db, script.clone()).await;

    let task = runner.prepare("Quick question".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);

    store
        .send_user_message(
            task,
            uuid::Uuid::new_v4(),
            "One more quick question".into(),
            vec![],
            false,
            None,
        )
        .await
        .unwrap();
    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    assert_eq!(
        runner.run_followup(task, TaskStatus::Succeeded).await.unwrap().status,
        TaskStatus::Succeeded
    );

    let calls = script.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].response_input().starts_with(&calls[0].response_input()));
    let followup_text: String = calls[1].messages[calls[0].messages.len()..]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !followup_text.contains("State delta since last stop"),
        "short unchanged followup must not inject state delta noise:\n{followup_text}"
    );
}
