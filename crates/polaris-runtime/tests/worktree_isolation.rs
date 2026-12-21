use async_trait::async_trait;
use polaris_core::*;
use polaris_runtime::llm::*;
use polaris_runtime::orchestrator::RoleClient;
use polaris_runtime::worktree::WorktreeStatus;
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

fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(dir).args(args);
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
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Polaris Test"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["config", "commit.gpgSign", "false"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(dir.join("shared.txt"), "base line\n").unwrap();
    git(dir, &["add", "shared.txt"]);
    git(dir, &["commit", "-m", "initial commit"]);
}

fn orchestrator_for(store: Arc<Store>, workspace: &Path, root: Arc<dyn LlmClient>) -> Orchestrator {
    Orchestrator::new(
        store,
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
            roles: RoleClients::static_roles(
                binding(root.clone()),
                binding(root.clone()),
                binding(root),
            ),
        },
    )
}

#[tokio::test]
async fn concurrent_orchestrator_task_runs_in_isolated_worktree_and_lands_as_linear_commit() {
    let ws = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    init_repo(ws.path());
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());

    // Simulate an active peer already occupying the main checkout.
    let peer_goal = Goal {
        id: GoalId::new(),
        text: "Peer task running in main checkout".into(),
    };
    store.put_goal(&peer_goal).await.unwrap();
    let peer_id = TaskId::new();
    store
        .put_task(
            &TaskState {
                id: peer_id,
                goal_id: peer_goal.id,
                status: TaskStatus::Running,
            },
            ws.path().to_str().unwrap(),
        )
        .await
        .unwrap();
    // Simulate unrelated local uncommitted edits in main checkout.
    std::fs::write(ws.path().join("peer-local-draft.txt"), "peer draft\n").unwrap();

    let script = Script::new(vec![
        json!({
            "step": "edit",
            "file": "feature_b.txt",
            "contents": "implemented in isolated worktree\n",
            "intent": "实现特性 B",
            "task_title": "feat: add feature B via worktree"
        }),
        json!({
            "step": "done",
            "summary": "已完成特性 B",
            "commit_message": "feat: add feature B via worktree"
        }),
    ]);
    let runner = orchestrator_for(store.clone(), ws.path(), script.clone());
    let report = runner.run("实现特性 B".into()).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    // The model must have received both the isolated worktree notice and same_workspace=false peer info.
    let first_call_text = script.calls.lock().unwrap()[0]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        first_call_text.contains("Isolated task worktree active:")
            && first_call_text.contains("Uncommitted project files and ignored dependencies are absent")
            && first_call_text.contains("relative tool paths"),
        "missing worktree notice in prompt: {first_call_text}"
    );
    assert!(
        first_call_text.contains("\"same_workspace\":false"),
        "peer snapshot should report same_workspace=false: {first_call_text}"
    );

    // Main checkout must now contain the landed file, preserve peer's unrelated draft,
    // and show a clean linear commit (NO merge commits).
    assert_eq!(
        std::fs::read_to_string(ws.path().join("feature_b.txt")).unwrap(),
        "implemented in isolated worktree\n"
    );
    assert_eq!(
        std::fs::read_to_string(ws.path().join("peer-local-draft.txt")).unwrap(),
        "peer draft\n"
    );
    assert!(
        git(ws.path(), &["rev-list", "--merges", "HEAD"]).is_empty(),
        "main branch must never receive merge commits"
    );
    let subjects: Vec<String> = git(ws.path(), &["log", "--format=%s"])
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        subjects,
        vec!["feat: add feature B via worktree", "initial commit"]
    );

    // Worktree metadata is recorded as Integrated and directory is cleaned up.
    let wt = store
        .task_worktree(report.task_id)
        .await
        .unwrap()
        .expect("worktree record should exist");
    assert_eq!(wt.status, WorktreeStatus::Integrated);
    assert_eq!(wt.integrated_commits.len(), 1);
    assert!(!wt.worktree_root.exists());
}

#[tokio::test]
async fn orchestrator_feeds_back_rebase_conflict_and_lands_linear_commit_after_resolution() {
    let ws = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    init_repo(ws.path());
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());

    // Active peer triggers worktree isolation.
    let peer_goal = Goal {
        id: GoalId::new(),
        text: "Peer editing main".into(),
    };
    store.put_goal(&peer_goal).await.unwrap();
    store
        .put_task(
            &TaskState {
                id: TaskId::new(),
                goal_id: peer_goal.id,
                status: TaskStatus::Running,
            },
            ws.path().to_str().unwrap(),
        )
        .await
        .unwrap();

    // Custom LLM client that advances main with a conflicting commit right before the first `done`,
    // then resolves the conflict after receiving Polaris's rebase conflict intervention.
    struct ConflictResolvingModel {
        repo: std::path::PathBuf,
        turn: Mutex<usize>,
        saw_conflict: Mutex<bool>,
    }

    #[async_trait]
    impl LlmClient for ConflictResolvingModel {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let mut turn = self.turn.lock().unwrap();
            let current = *turn;
            *turn += 1;
            drop(turn);

            match current {
                0 => Ok(response(json!({
                    "step": "edit",
                    "file": "shared.txt",
                    "contents": "task B change\n",
                    "intent": "修改 shared.txt",
                    "task_title": "feat: task B edit"
                }))),
                1 => {
                    // Advance main with a conflicting commit on shared.txt before Task B calls done.
                    std::fs::write(self.repo.join("shared.txt"), "peer A landed first\n").unwrap();
                    git(&self.repo, &["add", "shared.txt"]);
                    git(&self.repo, &["commit", "-m", "feat: peer A change"]);
                    Ok(response(json!({
                        "step": "done",
                        "summary": "初次提交完成",
                        "commit_message": "feat: task B edit"
                    })))
                }
                2 => {
                    let all_text = request
                        .messages
                        .iter()
                        .map(|m| m.content.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    assert!(
                        all_text.contains("rebase 冲突") && all_text.contains("shared.txt"),
                        "expected conflict feedback in model prompt: {all_text}"
                    );
                    *self.saw_conflict.lock().unwrap() = true;
                    let main_head = git(&self.repo, &["rev-parse", "HEAD"]);
                    Ok(response(json!({
                        "step": "run",
                        "command": format!("git reset --hard {main_head}"),
                        "intent": "同步最新主线提交以手动合并改动"
                    })))
                }
                3 => Ok(response(json!({
                    "step": "read",
                    "file": "shared.txt",
                    "intent": "重读同步后的 shared.txt 内容"
                }))),
                4 => Ok(response(json!({
                    "step": "edit",
                    "file": "shared.txt",
                    "contents": "peer A landed first\ntask B change\n",
                    "intent": "合并主线与当前任务改动"
                }))),
                5 => Ok(response(json!({
                    "step": "done",
                    "summary": "已解决冲突并完成合入",
                    "commit_message": "feat: task B edit"
                }))),
                other => panic!("unexpected turn {other}"),
            }
        }
    }

    let model = Arc::new(ConflictResolvingModel {
        repo: ws.path().to_path_buf(),
        turn: Mutex::new(0),
        saw_conflict: Mutex::new(false),
    });
    let runner = orchestrator_for(store.clone(), ws.path(), model.clone());
    let report = runner.run("修改 shared.txt".into()).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(*model.saw_conflict.lock().unwrap());

    assert_eq!(
        std::fs::read_to_string(ws.path().join("shared.txt")).unwrap(),
        "peer A landed first\ntask B change\n"
    );
    assert!(
        git(ws.path(), &["rev-list", "--merges", "HEAD"]).is_empty(),
        "main branch must remain strictly linear (no merge commits)"
    );
    let subjects: Vec<String> = git(ws.path(), &["log", "--format=%s"])
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        subjects,
        vec![
            "feat: task B edit",
            "feat: peer A change",
            "initial commit"
        ]
    );
}

#[tokio::test]
async fn faster_second_task_lands_first_without_waiting_for_slower_first_task() {
    let ws = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    init_repo(ws.path());
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());

    // Slow Task A starts FIRST on a clean repo, modifies files, and stays paused/in-flight.
    let slow_script = Script::new(vec![
        json!({
            "step": "edit",
            "file": "slow_feature.txt",
            "contents": "slow work\n",
            "intent": "修改慢任务文件",
            "task_title": "feat: slow task A"
        }),
        json!({
            "step": "blocked",
            "reason": "still working slowly"
        }),
        json!({
            "step": "done",
            "summary": "慢任务收尾完成",
            "commit_message": "feat: slow task A"
        }),
    ]);
    let slow_runner = orchestrator_for(store.clone(), ws.path(), slow_script);
    let slow_task = slow_runner.prepare("实现慢任务 A".into()).await.unwrap();
    let slow_first = slow_runner.run_prepared(slow_task).await.unwrap();
    assert_eq!(slow_first.status, TaskStatus::Halted);
    // Slow Task A MUST have been isolated into its own worktree, keeping main 100% clean.
    assert!(store.active_task_worktree(slow_task).await.unwrap().is_some());
    assert!(
        git(ws.path(), &["status", "--porcelain"]).is_empty(),
        "slow first task must not dirty the main checkout"
    );

    // Fast Task B starts SECOND, finishes FIRST, and immediately lands linearly onto main!
    let fast_script = Script::new(vec![
        json!({
            "step": "edit",
            "file": "shared.txt",
            "contents": "fast B landed first\n",
            "intent": "快速任务修改 shared.txt",
            "task_title": "feat: fast task B"
        }),
        json!({
            "step": "done",
            "summary": "快任务先收尾完成",
            "commit_message": "feat: fast task B"
        }),
    ]);
    let fast_runner = orchestrator_for(store.clone(), ws.path(), fast_script);
    let fast_report = fast_runner.run("实现快任务 B".into()).await.unwrap();
    assert_eq!(fast_report.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(ws.path().join("shared.txt")).unwrap(),
        "fast B landed first\n"
    );

    // Slow Task A finishes LATER and rebases linearly on top of Fast Task B with zero merge commits.
    store.set_task_status(slow_task, TaskStatus::Running).await.unwrap();
    let slow_second = slow_runner.run_continued(slow_task).await.unwrap();
    assert_eq!(slow_second.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(ws.path().join("slow_feature.txt")).unwrap(),
        "slow work\n"
    );
    assert!(git(ws.path(), &["rev-list", "--merges", "HEAD"]).is_empty());
    let subjects: Vec<String> = git(ws.path(), &["log", "--format=%s"])
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        subjects,
        vec!["feat: slow task A", "feat: fast task B", "initial commit"]
    );
}

#[tokio::test]
async fn unavailable_worktree_halts_before_inference_and_resumes_the_saved_edit() {
    let ws = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    init_repo(ws.path());
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let script = Script::new(vec![
        json!({
            "step": "edit",
            "file": "shared.txt",
            "contents": "work in progress\n",
            "intent": "edit shared.txt"
        }),
        json!({"step": "blocked", "reason": "waiting for verification"}),
        json!({"step": "done", "summary": "verified saved changes", "commit_message": "fix: update shared text"}),
    ]);
    let runner = orchestrator_for(store.clone(), ws.path(), script.clone());
    let first = runner.run("edit shared.txt".into()).await.unwrap();
    assert_eq!(first.status, TaskStatus::Halted);
    let task = first.task_id;
    let wt = store.active_task_worktree(task).await.unwrap().unwrap();
    let moved = db.path().join("moved");
    std::fs::rename(&wt.worktree_root, &moved).unwrap();

    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    let blocked = runner.run_continued(task).await.unwrap();
    assert_eq!(blocked.status, TaskStatus::Halted);
    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Halted);
    assert_eq!(blocked.steps, 0);
    assert_eq!(script.calls.lock().unwrap().len(), 2);
    assert!(store.agents(task).await.unwrap().iter().any(|node| {
        node.role == AgentRole::Assistant && node.result.contains("找不到任务工作区")
    }));
    assert_eq!(store.active_task_worktree(task).await.unwrap(), Some(wt.clone()));
    assert_eq!(git(ws.path(), &["show", "HEAD:shared.txt"]), "base line");
    assert!(git(ws.path(), &["status", "--porcelain"]).is_empty());

    std::fs::rename(&moved, &wt.worktree_root).unwrap();
    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    assert_eq!(runner.run_continued(task).await.unwrap().status, TaskStatus::Succeeded);
    assert_eq!(script.calls.lock().unwrap().len(), 3);
    assert_eq!(git(ws.path(), &["show", "HEAD:shared.txt"]), "work in progress");
    assert!(!wt.worktree_root.exists());
}

#[tokio::test]
async fn main_dirty_conflict_queues_event_driven_wakeup_without_peer_or_user_dependency() {
    let ws = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    init_repo(ws.path());
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());

    // Pre-existing overlapping dirty edit on main + active peer forces worktree isolation
    // and blocks the checkout when Task B tries to land.
    let peer_goal = Goal {
        id: GoalId::new(),
        text: "Legacy peer holding main".into(),
    };
    store.put_goal(&peer_goal).await.unwrap();
    store
        .put_task(
            &TaskState {
                id: TaskId::new(),
                goal_id: peer_goal.id,
                status: TaskStatus::Running,
            },
            ws.path().to_str().unwrap(),
        )
        .await
        .unwrap();
    std::fs::write(ws.path().join("shared.txt"), "dirty main edit\n").unwrap();

    let mut worktree_rx = store.subscribe_worktree_events();
    let script = Script::new(vec![
        json!({
            "step": "edit",
            "file": "shared.txt",
            "contents": "task B verified change\n",
            "intent": "修改 shared.txt",
            "task_title": "feat: task B queued integration"
        }),
        json!({
            "step": "done",
            "summary": "已完成 shared.txt 修复",
            "commit_message": "feat: task B queued integration"
        }),
    ]);
    let runner = orchestrator_for(store.clone(), ws.path(), script.clone());
    let report = runner.run("修复 shared.txt".into()).await.unwrap();

    // Task halts cleanly awaiting event-driven integration WITHOUT spending another
    // LLM turn asking peers or the user to intervene.
    assert_eq!(report.status, TaskStatus::Halted);
    assert_eq!(script.calls.lock().unwrap().len(), 2);
    assert!(store.has_pending_worktree_integration(report.task_id).await.unwrap());
    let ev = worktree_rx.recv().await.unwrap();
    assert!(matches!(
        ev,
        polaris_runtime::worktree::WorktreeEvent::IntegrationPending { task_id, .. }
            if task_id == report.task_id
    ));
    // Main dirty file is completely protected.
    assert_eq!(
        std::fs::read_to_string(ws.path().join("shared.txt")).unwrap(),
        "dirty main edit\n"
    );

    // Clear the overlapping dirty file and run headless event-driven integration.
    git(ws.path(), &["checkout", "--", "shared.txt"]);
    let (wt, pending) = store
        .pending_worktree_integration(report.task_id)
        .await
        .unwrap()
        .expect("pending integration must be persisted");
    let mut approval = pending.approval.clone();
    let outcome = polaris_runtime::worktree::integrate_reviewed_worktree(
        &store,
        &wt,
        &pending.subject,
        &mut approval,
    )
    .await;
    assert!(matches!(
        outcome,
        polaris_runtime::worktree::IntegrationOutcome::Integrated { .. }
    ));
    assert!(store
        .complete_pending_worktree_integration(report.task_id, &pending, &approval)
        .await
        .unwrap());
    polaris_runtime::worktree::finalize_integrated_worktree(&store, &wt, &outcome).await;

    assert_eq!(
        store.get_task(report.task_id).await.unwrap().0.status,
        TaskStatus::Succeeded
    );
    assert!(!store.has_pending_worktree_integration(report.task_id).await.unwrap());
    assert!(!wt.worktree_root.exists());
    assert_eq!(
        std::fs::read_to_string(ws.path().join("shared.txt")).unwrap(),
        "task B verified change\n"
    );
}

#[tokio::test]
async fn dirty_worktree_submission_without_commit_message_is_rejected_until_supplied() {
    let ws = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    init_repo(ws.path());
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());

    // Activate a peer task so this task runs in an isolated worktree.
    let peer_goal = Goal {
        id: GoalId::new(),
        text: "Peer task running in main checkout".into(),
    };
    store.put_goal(&peer_goal).await.unwrap();
    let peer_id = TaskId::new();
    store
        .put_task(
            &TaskState {
                id: peer_id,
                goal_id: peer_goal.id,
                status: TaskStatus::Running,
            },
            ws.path().to_str().unwrap(),
        )
        .await
        .unwrap();

    let script = Script::new(vec![
        json!({
            "step": "edit",
            "file": "feature_c.txt",
            "contents": "verified feature\n",
            "intent": "写入特性文件",
            "task_title": "升级工作树自动合并体验"
        }),
        // First done omits commit_message: Polaris must reject it rather than committing with the Chinese task_title.
        json!({
            "step": "done",
            "summary": "已完成修改"
        }),
        // Second done supplies commit_message: Polaris commits with that exact message.
        json!({
            "step": "done",
            "summary": "已完成修改",
            "commit_message": "feat: add feature file"
        }),
    ]);
    let runner = orchestrator_for(store.clone(), ws.path(), script.clone());
    let report = runner.run("实现特性 C".into()).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    let third_prompt = {
        let calls = script.calls.lock().unwrap();
        assert_eq!(calls.len(), 3, "missing commit_message must trigger one retry turn");
        calls[2]
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        third_prompt.contains("requires a non-empty commit_message"),
        "expected commit_message intervention in prompt: {third_prompt}"
    );

    let subjects: Vec<String> = git(ws.path(), &["log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(subjects, vec!["feat: add feature file", "initial commit"]);
    assert_eq!(
        store.task_title(report.task_id).await.unwrap().as_deref(),
        Some("升级工作树自动合并体验")
    );
}
