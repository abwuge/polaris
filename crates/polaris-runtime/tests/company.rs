use async_trait::async_trait;
use polaris_core::*;
use polaris_runtime::llm::*;
use polaris_runtime::orchestrator::RoleClient;
use polaris_runtime::{Orchestrator, OrchestratorConfig, RuleConfig, SandboxConfig, Store};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Barrier, Notify};

fn response(value: Value) -> LlmResponse {
    LlmResponse {
        text: value.to_string(),
        usage: TokenUsage {
            input_tokens: 7,
            output_tokens: 3,
            ..TokenUsage::default()
        },
    }
}
fn edit(file: &str, text: &str) -> Value {
    json!({"step":"edit","file":file,"contents":text,"intent":"apply assigned instructions"})
}
fn done() -> Value {
    json!({"step":"done","summary":"assigned changes made and checked"})
}
fn subtask(title: &str, role: &str, instruction: &str, check: &str) -> Value {
    json!({"title":title,"role":role,"instruction":instruction,"dod":{"criteria":[instruction],"checks":[check]}})
}
fn delegate(tasks: Vec<Value>) -> Value {
    json!({"step":"delegate","tasks":tasks,"intent":"delegate concrete bounded work"})
}
fn dod(checks: &[&str]) -> DefinitionOfDone {
    DefinitionOfDone {
        criteria: vec!["complete requested changes".into()],
        checks: checks.iter().map(|s| s.to_string()).collect(),
    }
}
struct Script {
    actions: Mutex<VecDeque<Value>>,
    calls: Mutex<Vec<LlmRequest>>,
    corrections: AtomicUsize,
}
impl Script {
    fn new(actions: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            actions: Mutex::new(actions.into()),
            calls: Mutex::new(vec![]),
            corrections: AtomicUsize::new(0),
        })
    }
}
#[async_trait]
impl LlmClient for Script {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let system = request.system.as_deref().unwrap_or_default().to_owned();
        self.calls.lock().unwrap().push(request);
        let value = if system.contains("speaking directly") {
            json!({"reply":"已接收，会按补充执行","handoffs":[]})
        } else if system.starts_with("You are the Assistant reviewing") {
            json!({"level":"allow","confidence":0.9,"rationale":"based on actual acceptance"})
        } else if system.starts_with("You are the Tech Lead") {
            self.corrections.fetch_add(1, Ordering::SeqCst);
            json!({"instruction":"Write done into result.txt and verify it."})
        } else {
            self.actions.lock().unwrap().pop_front().unwrap_or_else(|| {
                panic!(
                    "unexpected execution call: {}",
                    self.calls.lock().unwrap().last().unwrap().messages[0].content
                )
            })
        };
        Ok(response(value))
    }
}
struct Quality;
#[async_trait]
impl LlmClient for Quality {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if request
            .system
            .as_deref()
            .unwrap_or_default()
            .contains("acceptance review")
        {
            assert!(request.messages[0].content.contains("check_results"));
            Ok(response(
                json!({"passed":true,"reason":"real checks and diff verified"}),
            ))
        } else {
            Ok(response(
                json!({"deviation":"none","confidence":0.9,"rationale":"no deviation","evidence":[]}),
            ))
        }
    }
}
fn binding(client: Arc<dyn LlmClient>, model: &str) -> RoleClient {
    RoleClient {
        client,
        model: model.into(),
    }
}
async fn setup(
    work: &tempfile::TempDir,
    db: &tempfile::TempDir,
    root: Arc<dyn LlmClient>,
    worker: Arc<dyn LlmClient>,
    technical: Arc<dyn LlmClient>,
    quality: Arc<dyn LlmClient>,
    every: u64,
) -> (Orchestrator, Arc<Store>) {
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget {
                max_steps: Some(50),
                max_tokens: Some(10000),
                max_wall_clock_secs: Some(15),
            },
            context: ContextSettings::default(),
            rule_config: RuleConfig::default(),
            supervisor_every_n_steps: every,
            checkpoint_every_n_steps: 5,
            max_revisions: Some(2),
            executor: binding(worker, "gpt-6-luna"),
            assistant: binding(root, "gpt-6.1-sol"),
            tech_director: binding(technical, "gpt-6.1-sol"),
            quality_gate: binding(quality, "gpt-6.1-sol"),
            sandbox: SandboxConfig::local(work.path()),
        },
    );
    (runner, store)
}
#[tokio::test]
async fn read_only_question_skips_periodic_review_and_project_checks() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("Cargo.toml"), "[workspace]").unwrap();
    let root = Script::new(vec![
        json!({"step":"read","file":"Cargo.toml","intent":"inspect workspace"}),
        json!({"step":"done","summary":"This repository has a Cargo workspace."}),
    ]);
    let quality = Script::new(vec![]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        root.clone(),
        root.clone(),
        quality.clone(),
        1,
    )
    .await;
    let report = runner
        .run(
            "How is this repository organized?".into(),
            DefinitionOfDone {
                criteria: vec![],
                checks: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(report.qa.is_none());
    assert!(quality.calls.lock().unwrap().is_empty());
    assert!(store
        .list_decisions(report.task_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn simple_task_is_done_by_assistant_without_creating_workers() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![edit("result.txt", "done"), done()]);
    let unused = Script::new(vec![]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        unused.clone(),
        unused.clone(),
        Arc::new(Quality),
        100,
    )
    .await;
    let report = runner
        .run(
            "write done".into(),
            dod(&["test \"$(cat result.txt)\" = done"]),
        )
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(report.usage.tokens_used, 30);
    assert!(unused.calls.lock().unwrap().is_empty());
    let nodes = store.agents(report.task_id).await.unwrap();
    assert_eq!(
        nodes
            .iter()
            .filter(|n| n.role != AgentRole::QualityGate)
            .count(),
        1
    );
    assert!(nodes
        .iter()
        .all(|n| matches!(n.status, AgentStatus::Succeeded | AgentStatus::Cancelled)));
    let events = store
        .events_after(report.task_id, EventSeq::ZERO)
        .await
        .unwrap();
    assert!(events.windows(2).all(|w| w[1].seq.0 == w[0].seq.0 + 1));
    assert!(events.iter().all(|e| e.agent_id.is_some()));
}
struct ParallelWorkers {
    barrier: Barrier,
    calls: Mutex<Vec<LlmRequest>>,
}
#[async_trait]
impl LlmClient for ParallelWorkers {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.calls.lock().unwrap().push(request.clone());
        let text = request.messages[0].content.clone();
        if text.ends_with("## History\n") {
            self.barrier.wait().await;
            let file = if text.contains("write left.txt") {
                "left.txt"
            } else {
                "right.txt"
            };
            Ok(response(edit(file, "done")))
        } else {
            Ok(response(done()))
        }
    }
}
#[tokio::test]
async fn independent_workers_run_concurrently_in_isolated_branches_and_merge() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![
            subtask("left", "executor", "write left.txt", "test -f left.txt"),
            subtask("right", "executor", "write right.txt", "test -f right.txt"),
        ]),
        done(),
    ]);
    let workers = Arc::new(ParallelWorkers {
        barrier: Barrier::new(2),
        calls: Mutex::new(vec![]),
    });
    let (runner, store) = setup(
        &work,
        &db,
        root,
        workers.clone(),
        Script::new(vec![]),
        Arc::new(Quality),
        100,
    )
    .await;
    let result = tokio::time::timeout(
        Duration::from_secs(8),
        runner.run(
            "create left and right".into(),
            dod(&["test -f left.txt && test -f right.txt"]),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    let nodes = store.agents(result.task_id).await.unwrap();
    let leaves: Vec<_> = nodes
        .iter()
        .filter(|n| n.role == AgentRole::Executor)
        .collect();
    assert_eq!(leaves.len(), 2);
    assert_ne!(leaves[0].id, leaves[1].id);
    assert_ne!(leaves[0].branch, leaves[1].branch);
    assert!(leaves.iter().all(|n| n.status == AgentStatus::Succeeded));
    assert!(workers
        .calls
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.model.0 == "gpt-6-luna"));
    let repo = git2::Repository::open(work.path()).unwrap();
    assert_eq!(repo.worktrees().unwrap().len(), 0);
    assert!(repo
        .find_branch(&leaves[0].branch, git2::BranchType::Local)
        .is_ok());
}
#[tokio::test]
async fn technical_children_create_their_own_workers_and_return_to_parent() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![subtask(
            "subsystem",
            "tech_director",
            "implement subsystem",
            "test -f result.txt",
        )]),
        done(),
    ]);
    let technical = Script::new(vec![
        delegate(vec![subtask(
            "implementation",
            "executor",
            "write done",
            "test \"$(cat result.txt)\" = done",
        )]),
        done(),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Script::new(vec![edit("result.txt", "done"), done()]),
        technical,
        Arc::new(Quality),
        100,
    )
    .await;
    let result = runner
        .run(
            "implement subsystem".into(),
            dod(&["test \"$(cat result.txt)\" = done"]),
        )
        .await
        .unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    let nodes = store.agents(result.task_id).await.unwrap();
    let worker = nodes
        .iter()
        .find(|n| n.role == AgentRole::Executor)
        .unwrap();
    let parent = nodes
        .iter()
        .find(|n| Some(n.id) == worker.parent_id)
        .unwrap();
    assert_eq!(parent.role, AgentRole::TechDirector);
    assert_eq!(
        nodes
            .iter()
            .find(|n| Some(n.id) == parent.parent_id)
            .unwrap()
            .role,
        AgentRole::Assistant
    );
}
#[tokio::test]
async fn failed_hard_check_sends_evidence_directly_to_executor() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        edit("result.txt", "wrong"),
        done(),
        edit("result.txt", "done"),
        done(),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        Script::new(vec![]),
        Script::new(vec![]),
        Arc::new(Quality),
        100,
    )
    .await;
    let result = runner
        .run(
            "write done".into(),
            dod(&["test \"$(cat result.txt)\" = done"]),
        )
        .await
        .unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(root.corrections.load(Ordering::SeqCst), 0);
    assert_eq!(
        store.list_decisions(result.task_id).await.unwrap()[0].level,
        InterventionLevel::Correct
    );
    assert!(root
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.messages.iter().any(|m| m.content.contains("退出码 1"))));
}
#[tokio::test]
async fn identical_rejected_delivery_does_not_trigger_another_review() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![edit("result.txt", "draft"), done(), done()]);
    let quality = Script::new(vec![
        json!({"passed":false,"reason":"result.txt still contains a draft"}),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        root.clone(),
        root.clone(),
        quality.clone(),
        100,
    )
    .await;
    let report = runner
        .run("write the final result".into(), dod(&[]))
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Failed);
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
    assert_eq!(store.list_decisions(report.task_id).await.unwrap().len(), 1);
}

struct DelayedQuality {
    entered: Arc<Notify>,
    resume: Arc<Notify>,
    first: AtomicUsize,
    correct: bool,
}
#[async_trait]
impl LlmClient for DelayedQuality {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if !request
            .system
            .as_deref()
            .unwrap_or_default()
            .contains("acceptance review")
            && self.first.fetch_add(1, Ordering::SeqCst) == 0
        {
            self.entered.notify_one();
            self.resume.notified().await;
            Ok(response(
                json!({"deviation":if self.correct {"severe"} else {"none"},"confidence":0.95,"rationale":"review snapshot","evidence":["snapshot evidence"]}),
            ))
        } else {
            Quality.complete(request).await
        }
    }
}
struct SpeculativeRoot {
    actions: Script,
    quality_entered: Arc<Notify>,
    advanced: Arc<Notify>,
    quality_resume: Arc<Notify>,
    step: AtomicUsize,
    correct: bool,
}
#[async_trait]
impl LlmClient for SpeculativeRoot {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let system = request.system.as_deref().unwrap_or_default();
        if system.starts_with("You are the Assistant reviewing") && self.correct {
            return Ok(response(
                json!({"level":"correct","confidence":0.95,"rationale":"repair reviewed deviation"}),
            ));
        }
        if system.starts_with("You are a Polaris command-tree") {
            let step = self.step.fetch_add(1, Ordering::SeqCst);
            if step == 1 {
                self.quality_entered.notified().await;
            }
            if step == 2 {
                self.advanced.notify_one();
                self.quality_resume.notify_one();
                std::future::pending::<()>().await;
            }
        }
        self.actions.complete(request).await
    }
}
#[tokio::test]
async fn quality_runs_without_blocking_work_and_correction_flushes_speculation() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let advanced = Arc::new(Notify::new());
    let root = Arc::new(SpeculativeRoot {
        actions: Script {
            actions: Mutex::new(
                vec![
                    edit("result.txt", "wrong"),
                    edit("speculative.txt", "discard me"),
                    edit("result.txt", "done"),
                    done(),
                ]
                .into(),
            ),
            calls: Mutex::new(vec![]),
            corrections: AtomicUsize::new(0),
        },
        quality_entered: entered.clone(),
        advanced: advanced.clone(),
        quality_resume: resume.clone(),
        step: AtomicUsize::new(0),
        correct: true,
    });
    let quality = Arc::new(DelayedQuality {
        entered,
        resume,
        first: AtomicUsize::new(0),
        correct: true,
    });
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Script::new(vec![]),
        Script::new(vec![]),
        quality,
        1,
    )
    .await;
    let result = tokio::time::timeout(
        Duration::from_secs(8),
        runner.run(
            "write done".into(),
            dod(&[
                "test \"$(cat result.txt)\" = done",
                "test ! -e speculative.txt",
            ]),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert!(!work.path().join("speculative.txt").exists());
    assert!(store
        .events_after(result.task_id, EventSeq::ZERO)
        .await
        .unwrap()
        .iter()
        .any(|e| matches!(e.kind, EventKind::InterventionApplied { .. })));
    tokio::time::timeout(Duration::from_millis(100), advanced.notified())
        .await
        .unwrap();
}
struct WaitingWorkers {
    entered: Arc<Barrier>,
}
#[async_trait]
impl LlmClient for WaitingWorkers {
    async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.entered.wait().await;
        std::future::pending().await
    }
}
#[tokio::test]
async fn cancelling_parent_cancels_active_descendants_and_cleans_worktrees() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let entered = Arc::new(Barrier::new(3));
    let root = Script::new(vec![delegate(vec![
        subtask("one", "executor", "one", "true"),
        subtask("two", "executor", "two", "true"),
    ])]);
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Arc::new(WaitingWorkers {
            entered: entered.clone(),
        }),
        Script::new(vec![]),
        Arc::new(Quality),
        100,
    )
    .await;
    let runner = Arc::new(runner);
    let cancel = runner.cancel_handle();
    let id = runner.prepare("task".into(), dod(&[])).await.unwrap();
    let background = tokio::spawn(async move { runner.run_prepared(id).await });
    tokio::time::timeout(Duration::from_secs(5), entered.wait())
        .await
        .unwrap();
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(3), background)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.status, TaskStatus::Aborted);
    assert!(store
        .agents(id)
        .await
        .unwrap()
        .iter()
        .all(|n| n.status == AgentStatus::Cancelled));
    assert_eq!(
        git2::Repository::open(work.path())
            .unwrap()
            .worktrees()
            .unwrap()
            .len(),
        0
    );
}
#[tokio::test]
async fn workers_cannot_create_children() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![subtask(
            "worker",
            "executor",
            "write done",
            "test -f result.txt",
        )]),
        edit("result.txt", "done"),
        done(),
    ]);
    let worker = Script::new(vec![delegate(vec![subtask(
        "forbidden",
        "executor",
        "work",
        "true",
    )])]);
    let (runner, store) = setup(
        &work,
        &db,
        root,
        worker,
        Script::new(vec![]),
        Arc::new(Quality),
        100,
    )
    .await;
    let report = runner
        .run("write done".into(), dod(&["test -f result.txt"]))
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let nodes = store.agents(report.task_id).await.unwrap();
    assert!(!nodes.iter().any(|n| n.title == "forbidden"));
    assert!(nodes
        .iter()
        .any(|n| n.title == "worker" && n.status == AgentStatus::Failed));
}
#[tokio::test]
async fn autonomous_memory_retains_real_checks_and_runs_after_task() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let (runner, store) = setup(
        &work,
        &db,
        Script::new(vec![edit("result.txt", "done"), done()]),
        Script::new(vec![]),
        Script::new(vec![]),
        Arc::new(Quality),
        100,
    )
    .await;
    let mut settings = AppSettings::default();
    settings.memory.embedding.backend = "disabled".into();
    store.save_app_settings(&settings).await.unwrap();
    let memory = polaris_runtime::memory::MemoryService::new(store.clone(), db.path().into());
    let result = runner
        .with_memory(memory.clone())
        .run("write done".into(), dod(&["test -f result.txt"]))
        .await
        .unwrap();
    let evidence = store.memory_task_evidence(result.task_id).await.unwrap();
    assert!(evidence.iter().any(|e| e.kind == "tool_observation"));
    assert!(evidence.iter().any(|e| e.kind == "acceptance_result"));
    let snapshot = memory.snapshot(None, None).await.unwrap();
    assert_eq!(snapshot.jobs.len(), 1);
}

struct AllowDuringCommand {
    marker: std::path::PathBuf,
}
#[async_trait]
impl LlmClient for AllowDuringCommand {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if !request
            .system
            .as_deref()
            .unwrap_or_default()
            .contains("acceptance review")
        {
            while !self.marker.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        Quality.complete(request).await
    }
}
#[tokio::test]
async fn a_clean_async_review_does_not_cancel_an_inflight_command() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        edit("result.txt", "done"),
        json!({"step":"run","command":"touch marker; sleep 0.2; printf done > kept.txt","intent":"finish useful work"}),
        done(),
    ]);
    let quality = Arc::new(AllowDuringCommand {
        marker: work.path().join("marker"),
    });
    let (runner, _) = setup(
        &work,
        &db,
        root,
        Script::new(vec![]),
        Script::new(vec![]),
        quality,
        1,
    )
    .await;
    let result = runner
        .run(
            "write result and kept".into(),
            dod(&["test \"$(cat kept.txt)\" = done"]),
        )
        .await
        .unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
}
struct LateAcceptance {
    entered: Arc<Notify>,
    resume: Arc<Notify>,
    calls: AtomicUsize,
}
#[async_trait]
impl LlmClient for LateAcceptance {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        Quality.complete(request).await
    }
}
#[tokio::test]
async fn user_guidance_arriving_during_acceptance_is_applied_before_delivery() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        edit("result.txt", "initial"),
        done(),
        edit("result.txt", "corrected"),
        done(),
    ]);
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let quality = Arc::new(LateAcceptance {
        entered: entered.clone(),
        resume: resume.clone(),
        calls: AtomicUsize::new(0),
    });
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        Script::new(vec![]),
        Script::new(vec![]),
        quality,
        100,
    )
    .await;
    let id = runner
        .prepare("write result".into(), dod(&["test -f result.txt"]))
        .await
        .unwrap();
    let assistant = store.agents(id).await.unwrap()[0].id;
    let background = tokio::spawn(async move { runner.run_prepared(id).await });
    entered.notified().await;
    store
        .send_user_message(
            id,
            uuid::Uuid::new_v4(),
            "Please write corrected".into(),
            vec![assistant],
            false,
            None,
        )
        .await
        .unwrap();
    resume.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(5), background)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("result.txt")).unwrap(),
        "corrected"
    );
    let calls = root.calls.lock().unwrap();
    let updates: Vec<_> = calls
        .iter()
        .filter(|r| {
            r.system
                .as_deref()
                .unwrap_or_default()
                .starts_with("You are a Polaris command-tree")
        })
        .collect();
    assert!(updates[2]
        .messages
        .iter()
        .any(|m| m.content.contains("Please write corrected")));
}
#[test]
fn conflicting_worker_results_remain_available_and_resolution_has_both_merge_parents() {
    use polaris_runtime::git::ChildWorkspace;
    use polaris_runtime::GitOps;
    let dir = tempfile::tempdir().unwrap();
    let git = GitOps::new(dir.path());
    git.init_or_open_branch("root").unwrap();
    std::fs::write(dir.path().join("shared.txt"), "base\n").unwrap();
    git.checkpoint("base").unwrap();
    let left = ChildWorkspace::create(dir.path(), "left".into()).unwrap();
    let right = ChildWorkspace::create(dir.path(), "right".into()).unwrap();
    std::fs::write(left.path().join("shared.txt"), "left\n").unwrap();
    GitOps::new(left.path()).checkpoint("left").unwrap();
    std::fs::write(right.path().join("shared.txt"), "right\n").unwrap();
    GitOps::new(right.path()).checkpoint("right").unwrap();
    left.merge_into(dir.path()).unwrap();
    assert!(right.merge_into(dir.path()).unwrap().contains("冲突"));
    assert!(git.has_conflicts().unwrap());
    std::fs::write(dir.path().join("shared.txt"), "combined\n").unwrap();
    git.checkpoint("resolved").unwrap();
    let repo = git2::Repository::open(dir.path()).unwrap();
    let head = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(head.parent_count(), 2);
    assert_eq!(repo.state(), git2::RepositoryState::Clean);
}
