use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use polaris_core::{AgentRole, Budget, DefinitionOfDone, EventKind, RoleStatus, TaskStatus};
use polaris_runtime::llm::{LlmClient, LlmError, LlmRequest, LlmResponse, ModelId, TokenUsage};
use polaris_runtime::orchestrator::RoleClient;
use polaris_runtime::{Orchestrator, OrchestratorConfig, RuleConfig, SandboxConfig, Store};
use serde_json::json;

struct Scripted {
    replies: Mutex<VecDeque<String>>,
    requests: Mutex<Vec<LlmRequest>>,
}
impl Scripted {
    fn new(replies: Vec<serde_json::Value>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().map(|r| r.to_string()).collect()),
            requests: Mutex::new(vec![]),
        })
    }
    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}
#[async_trait]
impl LlmClient for Scripted {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(request);
        let text = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected role call");
        Ok(LlmResponse {
            text,
            usage: TokenUsage {
                input_tokens: 7,
                output_tokens: 3,
            },
        })
    }
}

fn role(client: Arc<Scripted>, model: &str) -> RoleClient {
    RoleClient {
        client,
        model: ModelId::new(model),
    }
}
fn edit(text: &str) -> serde_json::Value {
    json!({"step":"edit","file":"result.txt","contents":text,"intent":"write requested result"})
}
fn done() -> serde_json::Value {
    json!({"step":"done","summary":"result.txt contains done"})
}
fn review(level: &str) -> serde_json::Value {
    json!({"deviation":level,"confidence":0.9,"rationale":"reviewed result.txt","evidence":["result.txt contents"]})
}
fn decision(level: &str) -> serde_json::Value {
    json!({"level":level,"confidence":0.9,"rationale":"based on quality evidence"})
}
fn correction() -> serde_json::Value {
    json!({"instruction":"Write done to result.txt and verify the acceptance check."})
}
fn acceptance() -> serde_json::Value {
    json!({"passed":true,"reason":"actual diff contains done and command passed"})
}
fn dod() -> DefinitionOfDone {
    DefinitionOfDone {
        criteria: vec!["result.txt must contain done".into()],
        checks: vec!["test \"$(cat result.txt)\" = done".into()],
    }
}

#[allow(clippy::too_many_arguments)]
async fn setup(
    work: &tempfile::TempDir,
    db: &tempfile::TempDir,
    exec: Arc<Scripted>,
    quality: Arc<Scripted>,
    keeper: Arc<Scripted>,
    director: Arc<Scripted>,
    every: u64,
    revisions: u64,
) -> (Orchestrator, Arc<Store>) {
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let cfg = OrchestratorConfig {
        workspace: work.path().to_owned(),
        budget: Budget {
            max_steps: Some(10),
            max_tokens: Some(10000),
            max_wall_clock_secs: Some(30),
        },
        context: polaris_core::ContextSettings::default(),
        rule_config: RuleConfig::default(),
        supervisor_every_n_steps: every,
        checkpoint_every_n_steps: 5,
        max_revisions: Some(revisions),
        executor: role(exec, "gpt-6.1-sol"),
        quality_gate: role(quality, "gpt-6-luna"),
        goal_keeper: role(keeper, "gpt-6.1-sol"),
        tech_director: role(director, "gpt-6.1-sol"),
        sandbox: SandboxConfig::local(work.path()),
    };
    (Orchestrator::new(store.clone(), cfg), store)
}

#[tokio::test]
async fn isolated_roles_review_correct_and_accept_actual_code() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let exec = Scripted::new(vec![edit("wrong"), edit("done"), done()]);
    let quality = Scripted::new(vec![review("moderate"), review("none"), acceptance()]);
    let keeper = Scripted::new(vec![decision("correct"), decision("allow")]);
    let director = Scripted::new(vec![correction()]);
    let (runner, store) = setup(
        &work,
        &db,
        exec.clone(),
        quality.clone(),
        keeper.clone(),
        director.clone(),
        1,
        2,
    )
    .await;
    let report = runner
        .run("Write done into result.txt".into(), dod())
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("result.txt")).unwrap(),
        "done"
    );
    assert_eq!(
        (
            exec.count(),
            quality.count(),
            keeper.count(),
            director.count()
        ),
        (3, 3, 2, 1)
    );
    assert_eq!(report.usage.tokens_used, 90);
    let requests = quality.requests.lock().unwrap().clone();
    assert!(requests[0].messages[0].content.contains("+wrong"));
    assert!(requests[2].messages[0].content.contains("+done"));
    assert!(requests[2].messages[0].content.contains("check_results"));
    drop(requests);
    assert!(!keeper.requests.lock().unwrap()[0].messages[0]
        .content
        .contains("workspace_evidence"));
    assert!(exec.requests.lock().unwrap()[1].messages[0]
        .content
        .contains("Write done to result.txt"));
    let events = store
        .events_after(report.task_id, polaris_core::EventSeq::ZERO)
        .await
        .unwrap();
    for role in [
        AgentRole::Executor,
        AgentRole::QualityGate,
        AgentRole::GoalKeeper,
        AgentRole::TechDirector,
    ] {
        assert!(events.iter().any(|e| matches!(e.kind, EventKind::RoleActivity { role: r, status: RoleStatus::Completed, .. } if r == role)));
    }
    assert!(events.windows(2).all(|w| w[1].seq.0 == w[0].seq.0 + 1));
    assert!(store.list_decisions(report.task_id).await.unwrap()[0]
        .instruction
        .is_some());
}

#[tokio::test]
async fn failed_checks_force_revision_even_when_project_lead_says_allow() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let exec = Scripted::new(vec![edit("wrong"), done(), edit("done"), done()]);
    let quality = Scripted::new(vec![acceptance()]);
    let keeper = Scripted::new(vec![decision("allow"), decision("allow")]);
    let director = Scripted::new(vec![correction()]);
    let (runner, store) = setup(
        &work,
        &db,
        exec.clone(),
        quality.clone(),
        keeper,
        director.clone(),
        100,
        2,
    )
    .await;
    let report = runner
        .run("Write done into result.txt".into(), dod())
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(report.steps, 4);
    assert_eq!(quality.count(), 1);
    assert_eq!(director.count(), 1);
    assert_eq!(report.usage.tokens_used, 80);
    let decisions = store.list_decisions(report.task_id).await.unwrap();
    assert_eq!(decisions[0].level, polaris_core::InterventionLevel::Correct);
}

#[tokio::test]
async fn revision_limit_returns_failed_without_more_execution() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let exec = Scripted::new(vec![done()]);
    let quality = Scripted::new(vec![]);
    let keeper = Scripted::new(vec![decision("correct")]);
    let director = Scripted::new(vec![]);
    let (runner, _) = setup(&work, &db, exec, quality, keeper, director.clone(), 100, 0).await;
    let report = runner
        .run("Write done into result.txt".into(), dod())
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Failed);
    assert_eq!(report.steps, 1);
    assert_eq!(director.count(), 0);
    assert!(!report.qa.unwrap().passed);
}

#[tokio::test]
async fn invalid_review_marks_task_failed_and_accounts_for_tokens() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let (runner, store) = setup(
        &work,
        &db,
        Scripted::new(vec![edit("wrong")]),
        Scripted::new(vec![json!({"invalid":true})]),
        Scripted::new(vec![]),
        Scripted::new(vec![]),
        1,
        2,
    )
    .await;
    let id = runner
        .prepare("Write done into result.txt".into(), dod())
        .await
        .unwrap();
    assert!(runner.run_prepared(id).await.is_err());
    assert_eq!(
        store.get_task(id).await.unwrap().0.status,
        TaskStatus::Failed
    );
    assert_eq!(store.get_progress(id).await.unwrap().unwrap().1, 20);
    let events = store
        .events_after(id, polaris_core::EventSeq::ZERO)
        .await
        .unwrap();
    assert!(matches!(
        events.last().unwrap().kind,
        EventKind::RoleActivity {
            role: AgentRole::QualityGate,
            status: RoleStatus::Failed,
            ..
        }
    ));
}

#[tokio::test]
async fn task_identity_is_committed_before_any_model_call() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let exec = Scripted::new(vec![]);
    let (runner, store) = setup(
        &work,
        &db,
        exec.clone(),
        Scripted::new(vec![]),
        Scripted::new(vec![]),
        Scripted::new(vec![]),
        1,
        2,
    )
    .await;
    let a = runner.prepare("A".into(), dod()).await.unwrap();
    let b = runner.prepare("B".into(), dod()).await.unwrap();
    assert_ne!(a, b);
    assert_ne!(
        store.get_task(a).await.unwrap().0.goal_id,
        store.get_task(b).await.unwrap().0.goal_id
    );
    assert_eq!(exec.count(), 0);
    runner.cancel_handle().cancel();
    assert_eq!(
        runner.run_prepared(a).await.unwrap().status,
        TaskStatus::Aborted
    );
}

struct WaitingClient {
    entered: Arc<tokio::sync::Notify>,
}
#[async_trait]
impl LlmClient for WaitingClient {
    async fn complete(&self, _request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.entered.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn cancellation_interrupts_an_active_model_call() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let entered = Arc::new(tokio::sync::Notify::new());
    let runner = Arc::new(Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().to_owned(),
            budget: Budget::default(),
            context: polaris_core::ContextSettings::default(),
            rule_config: RuleConfig::default(),
            supervisor_every_n_steps: 1,
            checkpoint_every_n_steps: 5,
            max_revisions: Some(2),
            executor: RoleClient {
                client: Arc::new(WaitingClient {
                    entered: entered.clone(),
                }),
                model: ModelId::new("gpt-6.1-sol"),
            },
            quality_gate: role(Scripted::new(vec![]), "gpt-6-luna"),
            goal_keeper: role(Scripted::new(vec![]), "gpt-6.1-sol"),
            tech_director: role(Scripted::new(vec![]), "gpt-6.1-sol"),
            sandbox: SandboxConfig::local(work.path()),
        },
    ));
    let id = runner
        .prepare("Write done into result.txt".into(), dod())
        .await
        .unwrap();
    let background = {
        let runner = runner.clone();
        tokio::spawn(async move { runner.run_prepared(id).await })
    };
    entered.notified().await;
    runner.cancel_handle().cancel();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), background)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(
        store.get_task(id).await.unwrap().0.status,
        TaskStatus::Aborted
    );
    let events = store
        .events_after(id, polaris_core::EventSeq::ZERO)
        .await
        .unwrap();
    assert!(matches!(
        events.last().unwrap().kind,
        EventKind::RoleActivity {
            status: RoleStatus::Failed,
            ..
        }
    ));
}

#[tokio::test]
async fn role_budget_exhaustion_stops_before_another_model_call() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let exec = Scripted::new(vec![edit("wrong")]);
    let quality = Scripted::new(vec![]);
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().to_owned(),
            budget: Budget {
                max_tokens: Some(10),
                ..Budget::default()
            },
            context: polaris_core::ContextSettings::default(),
            rule_config: RuleConfig::default(),
            supervisor_every_n_steps: 1,
            checkpoint_every_n_steps: 5,
            max_revisions: Some(2),
            executor: role(exec, "gpt-6.1-sol"),
            quality_gate: role(quality.clone(), "gpt-6-luna"),
            goal_keeper: role(Scripted::new(vec![]), "gpt-6.1-sol"),
            tech_director: role(Scripted::new(vec![]), "gpt-6.1-sol"),
            sandbox: SandboxConfig::local(work.path()),
        },
    );
    let id = runner
        .prepare("Write done into result.txt".into(), dod())
        .await
        .unwrap();
    assert!(runner.run_prepared(id).await.is_err());
    assert_eq!(
        store.get_task(id).await.unwrap().0.status,
        TaskStatus::Halted
    );
    assert_eq!(quality.count(), 0);
    assert_eq!(store.get_progress(id).await.unwrap().unwrap().1, 10);
}

#[tokio::test]
async fn memory_captures_actual_observations_acceptance_and_queues_after_completion() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let exec = Scripted::new(vec![edit("done"), done()]);
    let quality = Scripted::new(vec![review("none"), acceptance()]);
    let keeper = Scripted::new(vec![decision("allow")]);
    let director = Scripted::new(vec![]);
    let (runner, store) = setup(&work, &db, exec, quality, keeper, director, 1, 2).await;
    let mut settings = polaris_core::AppSettings::default();
    settings.memory.embedding.backend = "disabled".into();
    store.save_app_settings(&settings).await.unwrap();
    let memory = polaris_runtime::memory::MemoryService::new(store.clone(), db.path().into());
    let runner = runner.with_memory(memory.clone());
    let report = runner
        .run("Write done into result.txt".into(), dod())
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let evidence = store.memory_task_evidence(report.task_id).await.unwrap();
    assert!(evidence
        .iter()
        .any(|e| e.kind == "tool_observation" && e.content.contains("wrote")));
    assert!(evidence
        .iter()
        .any(|e| e.kind == "acceptance_result" && e.content.contains("exit_code")));
    assert!(evidence.iter().any(|e| e.kind == "agent_statement"));
    let snapshot = memory.snapshot(None, None).await.unwrap();
    assert_eq!(snapshot.jobs.len(), 1);
    assert_eq!(snapshot.jobs[0].status, "pending");
    assert!(!snapshot.usages.is_empty());
}
