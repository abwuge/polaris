use async_trait::async_trait;
use polaris_core::*;
use polaris_runtime::llm::*;
use polaris_runtime::orchestrator::RoleClient;
use polaris_runtime::{Orchestrator, OrchestratorConfig, RoleClients, Store};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Barrier, Notify};

#[path = "company/shared_context.rs"]
mod shared_context;
#[path = "company/native_discovery.rs"]
mod native_discovery;
#[path = "company/delivery_feedback.rs"]
mod delivery_feedback;
#[path = "company/command_timeout.rs"]
mod command_timeout;
#[path = "company/interrupted_usage.rs"]
mod interrupted_usage;
#[path = "company/read_ranges.rs"]
mod read_ranges;
#[path = "company/user_interaction.rs"]
mod user_interaction;

fn response(value: Value) -> LlmResponse {
    LlmResponse { tool_calls: vec![], replay: None,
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
fn verify(command: &str) -> Value {
    json!({"step":"run","required":true,"command":command,"intent":"verify the assigned result"})
}
fn check_result_content(workspace: &std::path::Path) -> &'static str {
    std::fs::write(workspace.join("expected-result.txt"), "done").unwrap();
    if cfg!(windows) {
        "fc.exe /b result.txt expected-result.txt"
    } else {
        "cmp -s result.txt expected-result.txt"
    }
}

const SUCCESS_COMMAND: &str = if cfg!(windows) { "exit /b 0" } else { "true" };

fn check_file(file: &str) -> String {
    if cfg!(windows) {
        format!("if not exist {file} exit /b 1")
    } else {
        format!("test -f {file}")
    }
}

fn subtask(title: &str, role: &str, instruction: &str, check: &str) -> Value {
    json!({"title":title,"role":role,"instruction":instruction,"dod":{"criteria":[instruction],"checks":[check]}})
}
fn delegate(tasks: Vec<Value>) -> Value {
    json!({"step":"delegate","tasks":tasks,"intent":"delegate concrete bounded work"})
}
fn dod(checks: &[&str]) -> Verification {
    Verification {
        criteria: vec!["complete requested changes".into()],
        checks: checks.iter().map(|s| s.to_string()).collect(),
    }
}
// Only the test harness may attach a synthetic contract to a root role.
// Product users express requirements in the goal text; delegated work has
// its own independently evaluated internal contract.
async fn prepare_checked_fixture(
    runner: &Orchestrator, store: &Store, goal: String, contract: Verification,
) -> polaris_runtime::orchestrator::Result<TaskId> {
    let task = runner.prepare(goal).await?;
    let mut root = store.agents(task).await?.remove(0);
    root.verification = Some(contract);
    store.put_agent(&root).await?;
    Ok(task)
}
async fn run_checked_fixture(
    runner: &Orchestrator, store: &Store, goal: String, contract: Verification,
) -> polaris_runtime::orchestrator::Result<polaris_runtime::orchestrator::RunReport> {
    let task = prepare_checked_fixture(runner, store, goal, contract).await?;
    runner.run_prepared(task).await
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
                    self.calls.lock().unwrap().last().unwrap().messages.iter().map(|m|m.content.as_str()).collect::<Vec<_>>().join("\n")
                )
            })
        };
        Ok(response(value))
    }
}
#[tokio::test]
async fn assistant_followup_extends_the_previous_request() {
    let workspace = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let script = Script::new(vec![done(), done()]);
    let (runner, store) = setup(&workspace, &db, script.clone(), script.clone(),
        script.clone(), Arc::new(Quality)).await;
    let task = prepare_checked_fixture(&runner, &store, "Inspect the project".into(), Verification {
        criteria: vec![],
        checks: vec![],
    }).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);
    let current = store.send_user_message(task, uuid::Uuid::new_v4(), "Explain the next change".into(),
        vec![], false, None).await.unwrap();
    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    let followup = runner.run_followup(task, TaskStatus::Succeeded).await.unwrap();
    assert_eq!(followup.status, TaskStatus::Succeeded);
    assert_eq!(followup.usage.tokens_used, 20);
    let lifetime = store.recorded_usage(task, store.last_event_seq(task).await.unwrap()).await.unwrap();
    assert_eq!(lifetime.metered_events, 4);
    assert_eq!(lifetime.input_tokens, 28);
    assert_eq!(lifetime.output_tokens, 12);
    assert_eq!(lifetime.input_tokens_without_cache_breakdown, 28);
    assert_eq!(lifetime.cached_input_tokens, 0);

    let calls = script.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].response_input().starts_with(&calls[0].response_input()));
    assert_eq!(calls[1].prompt_cache_key, calls[0].prompt_cache_key);
    let delta = &calls[1].messages[calls[0].messages.len()..];
    let id = current.id.to_string();
    assert!(delta.iter().any(|m| m.content.contains("Work on the addressed user messages")
        && m.content.contains(&id)), "the new turn must explicitly select the current request");
    assert!(delta.iter().any(|m| m.content.contains(&id) && m.content.contains(&current.content)));
    assert_eq!(delta.iter().map(|m| m.content.matches(&current.content).count()).sum::<usize>(), 1);
    assert_eq!(delta.iter().map(|m| m.content.matches("assigned changes made and checked").count()).sum::<usize>(), 1);
}

#[tokio::test]
async fn retry_after_failed_acceptance_extends_the_live_request() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![done(), done(), edit("required.txt", "done"), verify(&check_file("required.txt")), done()]);
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]),
        Script::new(vec![]), Arc::new(Quality)).await;
    let task = prepare_checked_fixture(&runner, &store, "Create required.txt".into(),
        dod(&[&check_file("required.txt")])).await.unwrap();
    let guidance = store.send_user_message(task, uuid::Uuid::new_v4(),
        "Keep this guidance in its original request position.".into(), vec![], false, None)
        .await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Failed);
    let before = root.calls.lock().unwrap().len();
    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    assert_eq!(runner.run_retry(task).await.unwrap().status, TaskStatus::Succeeded);
    let calls = root.calls.lock().unwrap();
    let last = &calls[before - 1];
    let retry = &calls[before];
    assert!(last.messages.iter().any(|message| message.content.contains(&guidance.id.to_string())));
    assert_eq!(retry.prompt_cache_key, last.prompt_cache_key);
    assert!(retry.response_input().starts_with(&last.response_input()));
    assert!(retry.messages.iter().any(|message| message.content.contains("Retry the latest unfinished request")));
    assert_eq!(retry.messages.iter().map(|m| m.content.matches(&guidance.content).count()).sum::<usize>(), 1);
    assert_eq!(std::fs::read_to_string(work.path().join("required.txt")).unwrap(), "done");
}

#[tokio::test]
async fn live_reflection_reuses_execution_prefix_and_applies_during_work() {
    struct LiveModel {
        calls: Mutex<Vec<LlmRequest>>,
        queued: Notify,
        finish: Notify,
    }

    #[async_trait]
    impl LlmClient for LiveModel {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let index = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(request.clone());
                calls.len() - 1
            };
            let output = match index {
                0..=6 => json!({"step":"read","file":format!("observation-{index}"),"intent":"verify fixture"}),
                7 => json!({"step":"report","current_action":"summarize evidence","completed":[],"self_assessment":"continue"}),
                8 => {
                    let instruction = &request.messages.last().unwrap().content;
                    let checkpoint = instruction.split_whitespace().nth(2).unwrap().trim_end_matches('.');
                    let sources: Value = serde_json::from_str(
                        instruction.rsplit_once("Eligible step IDs: ").unwrap().1,
                    ).unwrap();
                    assert_eq!(sources, json!(["1","2","3","4","5","6","7"]));
                    assert!(instruction.len() < 150);
                    assert!(request.system.as_deref().unwrap().contains("Only retain a reusable causal lesson"));
                    assert!(!instruction.contains("fixture evidence"));
                    json!({"step":"report","current_action":"working","completed":[],"self_assessment":"continue",
                        "memory_reflection":{"checkpoint":checkpoint,"changes":[{
                            "action":"create","purpose":"causal_lesson","title":"Fixture evidence has limits","content":"Check the fixture files before claiming a result.",
                            "confidence":0.95,"source_ids":[sources[0],sources[1]],"evidence_quote":"fixture evidence 0","consequence_quote":"fixture evidence 1","future_action":"Check the verification fixture before relying on its result.","reason":"verified tool observation"
                        }]}})
                }
                9 => {
                    self.queued.notify_one();
                    self.finish.notified().await;
                    done()
                }
                _ => panic!("reflection unexpectedly required another execution call"),
            };
            Ok(response(output))
        }
    }

    let workspace = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    for index in 0..8 {
        std::fs::write(workspace.path().join(format!("observation-{index}")),
            format!("fixture evidence {index}")).unwrap();
    }
    let client = Arc::new(LiveModel {
        calls: Mutex::new(vec![]),
        queued: Notify::new(),
        finish: Notify::new(),
    });
    let (runner, store) = setup(&workspace, &db, client.clone(), client.clone(),
        client.clone(), Arc::new(Quality)).await;
    let mut settings = store.load_app_settings().await.unwrap();
    settings.memory.enabled = true;
    settings.memory.embedding.provider = None;
    store.save_app_settings(&settings).await.unwrap();
    let memory = polaris_runtime::memory::MemoryService::new(store.clone(), db.path().into());
    let runner = runner.with_memory(memory.clone());
    let task = prepare_checked_fixture(&runner, &store, "Inspect the fixture".into(), Verification {
        criteria: vec![],
        checks: vec![],
    }).await.unwrap();
    let mut updates = store.subscribe_memory_changed();
    let (stop, signal) = tokio::sync::watch::channel(false);
    let maintenance = memory.start_until(signal);
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), client.queued.notified()).await.unwrap();
    // Hold the next model turn open. No later evidence or task completion can wake maintenance.
    let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = memory.snapshot(None, None).await.unwrap();
            if snapshot.jobs.iter().any(|job| job.status == "completed") {
                break snapshot;
            }
            updates.changed().await.unwrap();
        }
    }).await.expect("queued live reflection should wake memory maintenance");
    stop.send(true).unwrap();
    maintenance.await.unwrap();
    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Running);
    assert!(snapshot.records.iter().any(|item| item.title == "Fixture evidence has limits"));
    assert_eq!(snapshot.jobs[0].status, "completed");
    assert_eq!(snapshot.jobs[0].message, "已随执行步骤反思");
    assert_eq!(snapshot.jobs[0].tokens_used, 0);
    client.finish.notify_one();
    assert_eq!(running.await.unwrap().unwrap().status, TaskStatus::Succeeded);

    let background = Script::new(vec![json!({"changes":[]})]);
    assert!(memory.process_next_job(Some((background.clone(), ModelId::new("reflection")))).await.unwrap());
    let pending: Value = serde_json::from_str(&background.calls.lock().unwrap()[0].messages[1].content).unwrap();
    let remaining = pending["evidence"].as_array().unwrap();
    assert_eq!(remaining.iter().filter(|e| e["kind"] == "tool_observation").count(), 5);
    assert!(remaining.iter().all(|e| !e["content"].as_str().unwrap().contains("fixture evidence 0")));

    let requests = client.calls.lock().unwrap();
    assert_eq!(requests.len(), 10);
    assert!(requests[8].response_input().starts_with(&requests[7].response_input()));
    assert!(requests[9].response_input().starts_with(&requests[8].response_input()));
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
            let evidence: Value = serde_json::from_str(&request.messages.last().unwrap().content).unwrap();
            let checks = evidence["check_results"].as_array().unwrap();
            let missing = evidence["checks_without_current_receipt"].as_array().unwrap();
            let failed = checks.iter().find_map(|c| c["exit_code"].as_i64().filter(|code| *code != 0));
            let verdict = if let Some(code) = failed {
                json!({"passed":false,"reason":format!("检查退出码 {code}，请修复并核实结果")})
            } else if !missing.is_empty() && evidence["workspace_evidence"].is_null() {
                json!({"passed":false,"reason":"缺少可核实的结果，请提供证据"})
            } else {
                json!({"passed":true,"reason":"Verified the observed result against the assignment"})
            };
            Ok(response(verdict))
        } else {
            Ok(response(
                json!({"deviation":"none","confidence":0.9,"rationale":"no deviation","evidence":[]}),
            ))
        }
    }
}
struct MeteredFixture(Arc<dyn LlmClient>);
#[async_trait]
impl LlmClient for MeteredFixture {
    fn supports_native_tools(&self) -> bool { self.0.supports_native_tools() }
    fn agent(&self) -> Option<&dyn polaris_plugin_sdk::agent::AgentClient> { self.0.agent() }
    // Every text response constructed by this suite bills seven input tokens
    // independent of its text. The test provider can state that contract.
    async fn input_token_bound(&self, _: &LlmRequest) -> Option<u64> { Some(7) }
    fn output_token_ceiling(&self, _: &ModelId) -> Option<u32> { Some(3) }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse,LlmError> { self.0.complete(req).await }
    fn supports_image_generation(&self) -> bool { self.0.supports_image_generation() }
    async fn generate_image(&self, req: polaris_runtime::llm::ImageGenerationRequest) -> Result<polaris_runtime::llm::GeneratedImage,LlmError> { self.0.generate_image(req).await }
}
fn binding(client: Arc<dyn LlmClient>, model: &str) -> RoleClient {
    RoleClient {
        client: Arc::new(MeteredFixture(client)),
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
) -> (Orchestrator, Arc<Store>) {
    setup_with_allowance(work, db, root, worker, technical, quality, Some(10000)).await
}

async fn setup_with_allowance(
    work: &tempfile::TempDir, db: &tempfile::TempDir, root: Arc<dyn LlmClient>,
    worker: Arc<dyn LlmClient>, technical: Arc<dyn LlmClient>, quality: Arc<dyn LlmClient>,
    max_tokens: Option<u64>,
) -> (Orchestrator, Arc<Store>) {
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget {
                max_steps: Some(50),
                max_tokens,
                max_wall_clock_secs: Some(15),
            },
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            max_revisions: Some(2),
            roles: RoleClients::static_roles(
                binding(root, "gpt-6.1-sol"),
                binding(worker, "gpt-6-luna"),
                binding(technical, "gpt-6.1-sol"),
                binding(quality, "gpt-6.1-sol"),
            ),
        },
    );
    (runner, store)
}
struct ListedModels {
    primary: Arc<dyn LlmClient>,
    secondary: Arc<dyn LlmClient>,
}

#[async_trait]
impl models::ModelProvider for ListedModels {
    fn protocols(&self) -> Vec<&str> {
        vec!["delegation-test"]
    }

    async fn client(&self, profile: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
        Ok(if profile.id == "primary" {
            self.primary.clone()
        } else {
            self.secondary.clone()
        })
    }

    async fn models(&self, profile: &ProviderProfile) -> anyhow::Result<Vec<ModelOption>> {
        let entries = if profile.id == "primary" {
            vec![("gpt-6.2-sol", "Sol"), ("gpt-6-luna", "Luna")]
        } else {
            vec![("provider/new-model-42", "Terra"), ("gpt-6.1-sol", "Sol 6.1")]
        };
        Ok(entries
            .into_iter()
            .map(|(id, name)| ModelOption { limits: None,
                id: id.into(),
                name: name.into(),
                capabilities: None,
                cost_hint: None,
                default_reasoning_effort: None,
                reasoning_efforts: None,
            })
            .collect())
    }
}

struct ReviewRoutingModel(Arc<Script>);
#[async_trait]
impl LlmClient for ReviewRoutingModel {
    async fn input_token_bound(&self, _: &LlmRequest) -> Option<u64> { Some(7) }
    fn output_token_ceiling(&self, _: &ModelId) -> Option<u32> { Some(3) }
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse,LlmError> {
        if request.system.as_deref().unwrap_or_default().contains("independent acceptance review") {
            assert_eq!(request.model.effort.as_str(), "high");
            Quality.complete(request).await
        } else {
            self.0.complete(request).await
        }
    }
}

#[tokio::test]
async fn native_delegation_uses_discovered_models_per_child() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let tasks = [
        ("luna", Some("gpt-6-luna")),
        ("terra", Some("provider/new-model-42")),
        ("unavailable", Some("unlisted-model")),
        ("default", None),
    ]
    .into_iter()
    .map(|(title, model)| {
        json!({
            "title": title,
            "instruction": "Answer the assigned question",
            "role": "executor",
            "model": model,
            "reasoning_effort": (title == "terra").then_some("vendor-ultra"),
            "dod": {"criteria": [], "checks": []}
        })
    })
    .collect();
    let root = Script::new(vec![json!({"step":"list_models","intent":"resolve named models"}), delegate(tasks), done()]);
    let primary_workers = Script::new(vec![done(), done()]);
    let secondary_workers = Script::new(vec![done()]);
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let primary = ProviderProfile {
        id: "primary".into(),
        name: "First connection".into(),
        protocol: "delegation-test".into(),
        model_catalog_url: None, endpoint: String::new(),
        default_model: "gpt-6.2-sol".into(),
    };
    let secondary = ProviderProfile {
        id: "secondary".into(),
        name: "Second connection".into(),
        default_model: "gpt-6.1-sol".into(),
        ..primary.clone()
    };
    store.put_provider(&primary).await.unwrap();
    store.put_provider(&secondary).await.unwrap();
    let settings = AppSettings {
        prompt_overrides: [("provider/new-model-42".into(), PromptProfile::Gemini)].into(),
        executor: RoleSettings {
            reasoning_effort: None,
            profile_id: primary.id.clone(),
            model_override: primary.default_model.clone(),
        },
        quality_gate: RoleSettings {
            reasoning_effort: None,
            profile_id: primary.id.clone(),
            model_override: primary.default_model.clone(),
        },
        ..AppSettings::default()
    };
    let mut plan = models::ModelPlan::new(&settings, &primary);
    plan.reasoning_effort = polaris_core::ReasoningEffort::new("high").unwrap();
    let mut assistant = binding(root.clone(), "gpt-6.1-sol");
    assistant.model.effort = plan.reasoning_effort.clone();
    let models = Arc::new(models::Models::new(
        store.clone(),
        vec![Arc::new(ListedModels {
            primary: Arc::new(ReviewRoutingModel(primary_workers.clone())),
            secondary: Arc::new(ReviewRoutingModel(secondary_workers.clone())),
        })],
    ));
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget {
                max_steps: Some(50),
                max_tokens: None,
                max_wall_clock_secs: Some(15),
            },
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            max_revisions: Some(2),
            roles: RoleClients::dynamic(
                assistant,
                models,
                settings,
                primary,
                |_| {},
            ),
        },
    );
    let task = prepare_checked_fixture(&runner, &store,
            "Use Luna and Terra for separate questions".into(),
            Verification::default(),
        )
        .await
        .unwrap();
    store.save_task_model_plan(task, &plan).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);

    let nodes = store.agents(task).await.unwrap();
    assert_eq!(nodes.iter().filter(|node|node.role!=AgentRole::QualityGate).count(), 4);
    let events = store.events_after(task, EventSeq::ZERO).await.unwrap();
    for (title, model, connection) in [
        ("luna", "gpt-6-luna", Some("primary")),
        ("terra", "provider/new-model-42", Some("secondary")),
        ("default", "gpt-6.2-sol", None),
    ] {
        let node = nodes.iter().find(|node| node.title == title).unwrap();
        assert_eq!(node.status, AgentStatus::Succeeded);
        assert_eq!(
            node.model_binding.as_ref().map(|binding| binding.profile_id.as_str()),
            connection
        );
        assert!(events.iter().any(|event| event.agent_id == Some(node.id)
            && matches!(&event.kind, EventKind::RoleActivity {
                model: actual, status: RoleStatus::Completed, model_binding: Some(binding), ..
            } if actual == model && binding.profile_id == connection.unwrap_or("primary")
                && binding.model_override == model && binding.reasoning_effort.is_some())));
    }
    for event in &events {
        if let EventKind::RoleActivity { model_binding, input_tokens, output_tokens, .. } = &event.kind {
            assert_eq!(model_binding.is_some(), *input_tokens > 0 || *output_tokens > 0);
        }
    }
    let mut primary_models: Vec<_> = primary_workers
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|request| request.model.id.clone())
        .collect();
    primary_models.sort();
    assert_eq!(primary_models, ["gpt-6-luna", "gpt-6.2-sol"]);
    assert_eq!(secondary_workers.calls.lock().unwrap()[0].model.id, "provider/new-model-42");
    let has_gemini_hint = |call: &LlmRequest| call.system.as_deref().unwrap().contains("transcript cursors");
    assert!(has_gemini_hint(&secondary_workers.calls.lock().unwrap()[0]));
    assert!(!primary_workers.calls.lock().unwrap().iter().any(has_gemini_hint));
    assert!(primary_workers.calls.lock().unwrap().iter().all(|call| call.model.effort == plan.reasoning_effort));
    assert_eq!(secondary_workers.calls.lock().unwrap()[0].model.effort.as_str(), "vendor-ultra");
    let saved = store.task_model_plan(task).await.unwrap().unwrap();
    assert_eq!(saved.executor.reasoning_effort.as_ref(), Some(&plan.reasoning_effort));
    assert_eq!(saved.quality_gate.reasoning_effort.as_ref(), Some(&plan.reasoning_effort));
    assert_eq!(saved.executor.model_override, plan.executor.model_override);

    let calls = root.calls.lock().unwrap();
    let system = calls[1].messages.iter().map(|m|m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(!calls[0].system.as_deref().unwrap().contains("provider/new-model-42"));
    for value in ["gpt-6-luna", "provider/new-model-42", "Terra", "gpt-6.1-sol"] {
        assert!(system.contains(value));
    }
    assert!(!system.contains("unlisted-model"));
    assert!(calls[2].messages.iter().any(|message| {
        message.content.contains("未列出 unlisted-model，子任务未启动")
    }));
}

struct EconomyModels {
    planner: Arc<Script>,
    executors: Arc<Script>,
    listed: bool,
    age_catalog: bool,
    catalog_calls: AtomicUsize,
}

#[async_trait]
impl models::ModelProvider for EconomyModels {
    fn protocols(&self) -> Vec<&str> { vec!["antigravity"] }
    async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
        Ok(Arc::new(EconomyClient { planner: self.planner.clone(), executors: self.executors.clone(), age_catalog: self.age_catalog }))
    }
    async fn models(&self, _: &ProviderProfile) -> anyhow::Result<Vec<ModelOption>> {
        self.catalog_calls.fetch_add(1, Ordering::SeqCst);
        let mut models = vec![serde_json::from_value(json!({
            "id":"gemini-4-neon","name":"Neon","reasoning_efforts":["high","xhigh"]
        }))?];
        if self.listed {
            models.push(serde_json::from_value(json!({
                "id":"gemini-4-hydrogen","name":"Hydrogen","reasoning_efforts":["high"]
            }))?);
        }
        Ok(models)
    }
}

struct EconomyClient {
    planner: Arc<Script>,
    executors: Arc<Script>,
    age_catalog: bool,
}

#[async_trait]
impl LlmClient for EconomyClient {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse,LlmError> {
        let system = request.system.as_deref().unwrap_or_default();
        if system.contains("independent acceptance review") {
            assert_eq!(request.model.id, "gemini-4-neon");
            Quality.complete(request).await
        } else if system.starts_with("The root") {
            let first = self.planner.calls.lock().unwrap().is_empty();
            if first && self.age_catalog { tokio::time::sleep(Duration::from_millis(1100)).await; }
            self.planner.complete(request).await
        } else {
            self.executors.complete(request).await
        }
    }
}

#[tokio::test]
async fn planner_can_mix_economical_and_full_assignments_without_extra_inference_or_discovery() {
    for (listed, manual, pinned, age_catalog, switched) in [
        (true, false, false, false, false),
        (false, false, false, false, false),
        (true, true, false, false, false),
        (true, false, true, false, false),
        (true, false, false, true, false),
        (true, false, false, false, true),
        (true, true, false, false, true),
        (true, false, true, false, true),
    ] {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        let task = |title: &str, economy, model, effort| json!({
            "title": title, "instruction": "Verify the assigned artifact", "role": "executor",
            "economy": economy, "model": model, "reasoning_effort": effort,
            "dod": {"criteria":["Artifact verified"], "checks":[]}
        });
        let mut tasks = vec![task("bounded",true,None,None),task("standard",false,None,None),
            task("exact",true,Some("gemini-4-neon"),None)];
        if !pinned { tasks.push(task("explicit-effort",true,None,Some("xhigh"))); }
        let planner = Script::new(vec![delegate(tasks.clone()),done()]);
        let executors = Script::new(vec![done();tasks.len()]);
        let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
        let mut primary = ProviderProfile {
            id: "primary".into(), name: "Account".into(), protocol: "antigravity".into(),
            model_catalog_url: None, endpoint: String::new(), default_model: "gemini-4-carbon".into(),
        };
        store.put_provider(&primary).await.unwrap();
        // Match the server's task-local selection without modifying the profile.
        primary.default_model = "gemini-4-neon".into();
        let provider = Arc::new(EconomyModels {
            planner: planner.clone(), executors: executors.clone(), listed, age_catalog, catalog_calls: AtomicUsize::new(0),
        });
        let models = Arc::new(models::Models::new(store.clone(),vec![provider.clone()]));
        let high = ReasoningEffort::new("high").unwrap();
        let locked = RoleSettings {
            profile_id: primary.id.clone(), model_override: "gemini-4-neon".into(), reasoning_effort: Some(high.clone())
        };
        // Construct the real persisted role plan without a separate mock selection call.
        let mut settings = AppSettings {
            executor: if manual { locked.clone() } else { RoleSettings::default() },
            quality_gate: locked.clone(), ..AppSettings::default()
        };
        if age_catalog {
            settings.tuning.catalog_ttl_secs = 1;
            store.save_app_settings(&settings).await.unwrap();
        }
        let mut plan = models::ModelPlan::new(&settings, &primary);
        plan.reasoning_effort = high.clone();
        plan.executor = locked.clone();
        if pinned { plan.pin_to_assistant(); }
        if switched {
            store.put_provider(&ProviderProfile {
                id: "secondary".into(),
                ..primary.clone()
            }).await.unwrap();
            plan.pending_switch = Some(PendingModelSwitch {
                connection_id: "secondary".into(),
                model: locked.model_override.clone(),
                reasoning_effort: high.clone(),
                timing: ModelSwitchTiming::NextAgentLoop,
                armed: true,
            });
        }
        let assistant = models.binding_with_effort(&locked, &high).await.unwrap();
        let runner = Orchestrator::new(store.clone(), OrchestratorConfig {
            workspace: work.path().into(), budget: Budget::default(),
            context: ContextSettings::default(), files: FileSettings::default(),
            preview_formats: Vec::new(), max_revisions: Some(2),
            roles: RoleClients::dynamic(assistant, models, settings, primary, |_| {}),
        });
        let id = prepare_checked_fixture(&runner, &store, "Verify the artifacts".into(), Verification::default()).await.unwrap();
        store.save_task_model_plan(id, &plan).await.unwrap();
        assert_eq!(runner.run_prepared(id).await.unwrap().status,TaskStatus::Succeeded);
        let nodes = store.agents(id).await.unwrap();
        let items = store.events_after(id, EventSeq::ZERO).await.unwrap();
        let enabled = listed && !manual && !pinned;
        for assignment in tasks {
            let title = assignment["title"].as_str().unwrap();
            let node = nodes.iter().find(|node| node.title == title).unwrap();
            assert_eq!(node.status, AgentStatus::Succeeded);
            let expected = if enabled && title == "bounded" { "gemini-4-hydrogen" } else { "gemini-4-neon" };
            assert!(items.iter().any(|event| event.agent_id == Some(node.id)
                && matches!(&event.kind,EventKind::RoleActivity { model, status: RoleStatus::Completed, .. } if model == expected)));
            if enabled && title == "bounded" {
                let binding = node.model_binding.as_ref().unwrap();
                assert_eq!(binding.profile_id, if switched { "secondary" } else { "primary" });
                assert_eq!(binding.reasoning_effort,Some(high.clone()));
            }
            if title == "explicit-effort" {
                assert_eq!(node.model_binding.as_ref().unwrap().reasoning_effort.as_ref().unwrap().as_str(),"xhigh");
            }
        }
        let calls = planner.calls.lock().unwrap();
        assert_eq!(calls.len(),2);
        assert_eq!(calls[0].system.as_deref().unwrap().contains("An economy worker is available"),enabled);
        assert_eq!(provider.catalog_calls.load(Ordering::SeqCst), if age_catalog || switched { 2 } else { 1 });
    }
}

#[tokio::test]
async fn helium_economy_delegation_handles_stale_catalog_downgraded_effort_and_grouped_shared_discovery() {
    struct HeliumMixedModels {
        planner: Arc<Script>,
        scout_calls: Arc<AtomicUsize>,
        scout_goals: Arc<Mutex<Vec<String>>>,
        shared_prefix: Arc<Mutex<Option<Vec<Value>>>>,
        shared_key: Arc<Mutex<Option<String>>>,
        branch_turns: Arc<Mutex<std::collections::HashMap<String, usize>>>,
        catalog_calls: AtomicUsize,
    }

    struct HeliumMixedClient {
        planner: Arc<Script>,
        scout_calls: Arc<AtomicUsize>,
        scout_goals: Arc<Mutex<Vec<String>>>,
        shared_prefix: Arc<Mutex<Option<Vec<Value>>>>,
        shared_key: Arc<Mutex<Option<String>>>,
        branch_turns: Arc<Mutex<std::collections::HashMap<String, usize>>>,
    }

    #[async_trait]
    impl models::ModelProvider for HeliumMixedModels {
        fn protocols(&self) -> Vec<&str> {
            vec!["antigravity"]
        }
        async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
            Ok(Arc::new(HeliumMixedClient {
                planner: self.planner.clone(),
                scout_calls: self.scout_calls.clone(),
                scout_goals: self.scout_goals.clone(),
                shared_prefix: self.shared_prefix.clone(),
                shared_key: self.shared_key.clone(),
                branch_turns: self.branch_turns.clone(),
            }))
        }
        async fn models(&self, _: &ProviderProfile) -> anyhow::Result<Vec<ModelOption>> {
            self.catalog_calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![
                serde_json::from_value(json!({
                    "id":"gemini-helium",
                    "name":"Helium",
                    "reasoning_efforts":["low","medium","high","xhigh"],
                    "default_reasoning_effort":"high"
                }))?,
                serde_json::from_value(json!({
                    "id":"gemini-4-hydrogen",
                    "name":"Hydrogen",
                    "reasoning_efforts":["low","medium","high"],
                    "default_reasoning_effort":"medium"
                }))?,
            ])
        }
    }

    #[async_trait]
    impl LlmClient for HeliumMixedClient {
        fn supports_native_tools(&self) -> bool {
            true
        }

        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let system = request.system.as_deref().unwrap_or_default();
            if system.contains("independent acceptance review") {
                return Quality.complete(request).await;
            }
            if system.starts_with("The root") {
                let mut reply = self.planner.complete(request.clone()).await?;
                let mut step: Value = serde_json::from_str(&reply.text).unwrap();
                let name = step.as_object_mut().unwrap().remove("step").unwrap();
                let call_id = format!("root-{}", self.planner.calls.lock().unwrap().len());
                reply.text.clear();
                reply.tool_calls.push(FunctionCall {
                    name: name.as_str().unwrap().to_owned(),
                    call_id,
                    arguments: step.to_string(),
                });
                return Ok(reply);
            }

            let mut input = request
                .replay
                .as_ref()
                .map(|r| r.input.clone())
                .unwrap_or_default();
            input.extend(request.response_input());
            let body = serde_json::to_string(&input).unwrap();
            let sent_len = input.len();
            let wrap = |mut input: Vec<Value>, mut step: Value, ready_text: Option<&str>, cache_prefix: bool| {
                let mut out = LlmResponse {
                    text: String::new(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        input_tokens: 5,
                        output_tokens: 2,
                        ..Default::default()
                    },
                    replay: None,
                };
                if let Some(text) = ready_text {
                    out.text = text.into();
                    input.push(json!({"type":"message","role":"assistant","content":text}));
                } else {
                    let name = step.as_object_mut().unwrap().remove("step").unwrap();
                    let call_id = format!("call-{}-{}", request.model.id, input.len());
                    let arguments = step.to_string();
                    input.push(json!({
                        "type": "function_call",
                        "name": name,
                        "call_id": call_id,
                        "arguments": arguments,
                    }));
                    out.tool_calls.push(FunctionCall {
                        name: name.as_str().unwrap().to_owned(),
                        call_id,
                        arguments,
                    });
                }
                if cache_prefix {
                    *self.shared_prefix.lock().unwrap() = Some(input.clone());
                }
                out.replay = Some(ReplayHistory {
                    input,
                    scope: "endpoint:helium-mixed".into(),
                    sent_len,
                    parameters: json!({
                        "model": request.model.id,
                        "prompt_cache_key": request.prompt_cache_key,
                        "tools": request.tools,
                    }),
                });
                out
            };

            // Shared discovery scout turn (must ONLY run for the 2x Hydrogen medium subgroup).
            if request.prompt_cache_key.as_deref().is_some_and(|k| k.starts_with("polaris:shared:"))
                && !body.contains("BRANCH-ECON-A")
                && !body.contains("BRANCH-ECON-B")
            {
                assert_eq!(request.model.id, "gemini-4-hydrogen");
                assert_eq!(request.model.effort.as_str(), "medium");
                if let Some(msg) = request.messages.first() {
                    self.scout_goals.lock().unwrap().push(msg.content.clone());
                }
                let key = request.prompt_cache_key.clone().unwrap();
                *self.shared_key.lock().unwrap() = Some(key);
                return match self.scout_calls.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        let calls = vec![
                            FunctionCall {
                                name: "read".into(),
                                call_id: "shared-a".into(),
                                arguments: json!({"file":"a.txt","intent":"读取共享文件 a"}).to_string(),
                            },
                            FunctionCall {
                                name: "read".into(),
                                call_id: "shared-b".into(),
                                arguments: json!({"file":"b.txt","intent":"读取共享文件 b"}).to_string(),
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
                            usage: TokenUsage { input_tokens: 6, output_tokens: 2, ..Default::default() },
                            replay: Some(ReplayHistory {
                                input,
                                scope: "endpoint:helium-mixed".into(),
                                sent_len,
                                parameters: json!({
                                    "model": request.model.id,
                                    "prompt_cache_key": request.prompt_cache_key,
                                    "tools": request.tools,
                                }),
                            }),
                        })
                    }
                    1 => Ok(wrap(input, json!({}), Some("READY."), true)),
                    _ => panic!("unexpected extra scout call"),
                };
            }

            let branch = if body.contains("BRANCH-ECON-A") {
                ("econ-a", "a.txt", true)
            } else if body.contains("BRANCH-ECON-B") {
                ("econ-b", "b.txt", true)
            } else if body.contains("BRANCH-MAIN") {
                ("main-only", "c.txt", false)
            } else if body.contains("BRANCH-XHIGH") {
                ("econ-xhigh", "d.txt", false)
            } else {
                panic!("unknown worker prompt: {body}");
            };
            let turn = {
                let mut turns = self.branch_turns.lock().unwrap();
                let entry = turns.entry(branch.0.to_owned()).or_insert(0);
                let current = *entry;
                *entry += 1;
                current
            };
            if branch.2 {
                // Grouped Hydrogen medium workers inherit shared discovery and edit directly without re-reading.
                assert_eq!(request.model.id, "gemini-4-hydrogen");
                assert_eq!(request.model.effort.as_str(), "medium");
                assert_eq!(request.prompt_cache_key, *self.shared_key.lock().unwrap());
                assert!(input.starts_with(self.shared_prefix.lock().unwrap().as_ref().unwrap()));
                let step = match turn {
                    0 => edit(branch.1, "updated"),
                    1 => verify(&check_file(branch.1)),
                    2 => done(),
                    _ => panic!("extra turn for {}", branch.0),
                };
                Ok(wrap(input, step, None, false))
            } else {
                // Main and unsupported-effort workers run independently on Helium.
                assert_eq!(request.model.id, "gemini-helium");
                assert_ne!(request.prompt_cache_key, *self.shared_key.lock().unwrap());
                let step = match turn {
                    0 => json!({"step":"read","file":branch.1,"intent":"独立读取目标文件"}),
                    1 => edit(branch.1, "updated"),
                    2 => verify(&check_file(branch.1)),
                    3 => done(),
                    _ => panic!("extra turn for {}", branch.0),
                };
                Ok(wrap(input, step, None, false))
            }
        }
    }

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    for file in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        std::fs::write(work.path().join(file), format!("orig-{file}")).unwrap();
    }

    let mut delegated_mixed = delegate(vec![
        json!({
            "title": "econ-a",
            "instruction": "BRANCH-ECON-A: update a.txt",
            "role": "executor",
            "economy": true,
            "reasoning_effort": "medium",
            "dod": {"criteria": ["a.txt updated"], "checks": [check_file("a.txt")]}
        }),
        json!({
            "title": "econ-b",
            "instruction": "BRANCH-ECON-B: update b.txt",
            "role": "executor",
            "economy": true,
            "reasoning_effort": "medium",
            "dod": {"criteria": ["b.txt updated"], "checks": [check_file("b.txt")]}
        }),
        json!({
            "title": "main-only",
            "instruction": "BRANCH-MAIN: update c.txt",
            "role": "executor",
            "economy": false,
            "dod": {"criteria": ["c.txt updated"], "checks": [check_file("c.txt")]}
        }),
    ]);
    delegated_mixed["shared_context"] = json!("检查共享文件并在分支中各自修改");

    let delegated_xhigh = delegate(vec![json!({
        "title": "econ-xhigh",
        "instruction": "BRANCH-XHIGH: update d.txt",
        "role": "executor",
        "economy": true,
        "reasoning_effort": "xhigh",
        "dod": {"criteria": ["d.txt updated"], "checks": [check_file("d.txt")]}
    })]);

    let planner = Script::new(vec![delegated_mixed, delegated_xhigh, done()]);
    let scout_calls = Arc::new(AtomicUsize::new(0));
    let scout_goals = Arc::new(Mutex::new(Vec::new()));
    let store = Arc::new(Store::open(db.path().join("test.db")).await.unwrap());
    let primary = ProviderProfile {
        id: "agy".into(),
        name: "Antigravity".into(),
        protocol: "antigravity".into(),
        model_catalog_url: None,
        endpoint: String::new(),
        default_model: "gemini-helium".into(),
    };
    store.put_provider(&primary).await.unwrap();

    // TTL=0 simulates a >30s expired catalog cache before the root role starts:
    // cached_catalog must reuse last_good so Hydrogen stays advertised and active.
    let mut settings = AppSettings::default();
    settings.tuning.catalog_ttl_secs = 0;
    let high = ReasoningEffort::new("high").unwrap();
    let helium_binding = RoleSettings {
        profile_id: primary.id.clone(),
        model_override: "gemini-helium".into(),
        reasoning_effort: Some(high.clone()),
    };
    settings.quality_gate = helium_binding.clone();
    store.save_app_settings(&settings).await.unwrap();

    let provider = Arc::new(HeliumMixedModels {
        planner: planner.clone(),
        scout_calls: scout_calls.clone(),
        scout_goals: scout_goals.clone(),
        shared_prefix: Arc::new(Mutex::new(None)),
        shared_key: Arc::new(Mutex::new(None)),
        branch_turns: Arc::new(Mutex::new(std::collections::HashMap::new())),
        catalog_calls: AtomicUsize::new(0),
    });
    let models = Arc::new(models::Models::new(store.clone(), vec![provider.clone()]));
    let assistant = models.binding_with_effort(&helium_binding, &high).await.unwrap();

    let mut plan = models::ModelPlan::new(&settings, &primary);
    plan.reasoning_effort = high.clone();
    plan.executor = helium_binding.clone();

    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget::default(),
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            max_revisions: Some(2),
            roles: RoleClients::dynamic(assistant, models, settings, primary, |_| {}),
        },
    );
    let task = prepare_checked_fixture(
        &runner,
        &store,
        "Run mixed Helium and Hydrogen batch".into(),
        Verification::default(),
    )
    .await
    .unwrap();
    store.save_task_model_plan(task, &plan).await.unwrap();

    let report = tokio::time::timeout(Duration::from_secs(15), runner.run_prepared(task))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    // 1. Stale catalog (TTL=0) still advertised Hydrogen to Helium via last_good.
    {
        let planner_calls = planner.calls.lock().unwrap();
        assert!(planner_calls[0]
            .system
            .as_deref()
            .unwrap()
            .contains("An economy worker is available (gemini-4-hydrogen"));
    }

    // 2. Shared discovery ran ONCE (2 scout turns: 1 parallel read batch + 1 READY.)
    //    and ONLY planned branches for the 2x Hydrogen medium subgroup.
    assert_eq!(scout_calls.load(Ordering::SeqCst), 2);
    {
        let goals = scout_goals.lock().unwrap();
        assert!(goals[0].contains(r#"["econ-a","econ-b"]"#));
        assert!(!goals[0].contains("main-only"));
        assert!(!goals[0].contains("econ-xhigh"));
    }

    // 3. Verify exact model + effort bindings for every child in the mixed batch.
    let nodes = store.agents(task).await.unwrap();
    let find_node = |title: &str| nodes.iter().find(|n| n.title == title).unwrap();
    for title in ["econ-a", "econ-b"] {
        let binding = find_node(title).model_binding.as_ref().unwrap();
        assert_eq!(binding.model_override, "gemini-4-hydrogen");
        assert_eq!(binding.reasoning_effort.as_ref().unwrap().as_str(), "medium");
    }
    let xhigh_binding = find_node("econ-xhigh").model_binding.as_ref().unwrap();
    assert_eq!(xhigh_binding.model_override, "gemini-helium");
    assert_eq!(xhigh_binding.reasoning_effort.as_ref().unwrap().as_str(), "xhigh");
    let items = store.events_after(task, EventSeq::ZERO).await.unwrap();
    assert!(items.iter().any(|e| e.agent_id == Some(find_node("main-only").id)
        && matches!(&e.kind, EventKind::RoleActivity { model, status: RoleStatus::Completed, .. } if model == "gemini-helium")));

    // 4. All 4 files merged cleanly.
    for file in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        assert_eq!(
            std::fs::read_to_string(work.path().join(file)).unwrap(),
            "updated"
        );
    }
}

#[tokio::test]
async fn delegated_roles_receive_the_assignment_once_and_see_project_coordination() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let instruction = "Verify the fixture in your own copy";
    let child = json!({"title":"Verify fixture","role":"executor","instruction":instruction,
        "dod":{"criteria":["fixture verified"],"checks":[SUCCESS_COMMAND]}});
    let root = Script::new(vec![delegate(vec![child]), done()]);
    let worker = Script::new(vec![verify(SUCCESS_COMMAND), done()]);
    let quality = Script::new(vec![
        json!({"passed":true,"reason":"Verified worker"}),
        json!({"passed":true,"reason":"Verified integration"}),
    ]);
    let (runner, store) = setup(&work, &db, root.clone(), worker.clone(), root.clone(), quality.clone()).await;
    let peer = store.queue_task("Own the schema".into(),work.path().to_str().unwrap(),true).await.unwrap();
    let task = runner.prepare("Coordinate fixture work".into()).await.unwrap();
    let result = runner.run_prepared(task).await.unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    let agents = store.agents(task).await.unwrap();
    let child = agents.iter().find(|node| node.role == AgentRole::Executor).unwrap();
    let chat = store.chat_messages(task).await.unwrap();
    assert!(chat.iter().any(|m| m.kind == ChatKind::Handoff && m.content == instruction));
    let calls = worker.calls.lock().unwrap();
    let context = |req: &LlmRequest| req.messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    let first = context(&calls[0]);
    assert_eq!(first.matches(instruction).count(), 1);
    for id in [task.to_string(), child.id.to_string(), child.parent_id.unwrap().to_string(), peer.to_string()] {
        assert!(first.contains(&id), "missing {id} in {first}");
    }
    assert!(first.contains("Own the schema"));
    assert_eq!(context(&calls[1]).matches("other_active_members").count(), 1);
    assert_eq!(context(&calls[1]).matches("Own the schema").count(), 1);
    let reviews = quality.calls.lock().unwrap();
    assert_eq!(context(&reviews[0]).matches(instruction).count(), 1);
    let root_calls = root.calls.lock().unwrap();
    assert!(context(root_calls.last().unwrap()).contains("分支副本检查已通过（退出码 0，合入前）"));
}

#[tokio::test]
async fn named_parent_observations_are_located_without_injecting_outputs_or_commands() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(work.path().join("src/member")).unwrap();
    std::fs::write(work.path().join("src/member/execution.rs"), "HIDDEN_BODY").unwrap();
    std::fs::write(work.path().join("Overview.md"), "OTHER_FILE").unwrap();
    let command = if cfg!(windows) {
        r"type src\member\execution.rs"
    } else {
        "cat src/member/execution.rs"
    };
    let child = subtask("Review", "executor", "Inspect execution.rs independently", SUCCESS_COMMAND);
    let root = Script::new(vec![
        json!({"step":"run","command":command,"intent":"Trace the original observation"}),
        json!({"step":"read","file":"Overview.md","intent":"Unrelated documentation"}),
        delegate(vec![child]), done(),
    ]);
    let worker = Script::new(vec![verify(SUCCESS_COMMAND), done()]);
    let (runner, store) = setup_with_allowance(
        &work, &db, root.clone(), worker.clone(), root, Arc::new(Quality), None,
    ).await;
    let mut settings = store.load_app_settings().await.unwrap();
    settings.memory.enabled = true;
    settings.memory.embedding.provider = None;
    store.save_app_settings(&settings).await.unwrap();
    let runner = runner.with_memory(polaris_runtime::memory::MemoryService::new(store.clone(), db.path().into()));
    let task = runner.prepare("Review workspace".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);
    let messages = store.chat_messages(task).await.unwrap();
    let original = messages.iter().find(|m| m.tool.as_ref().is_some_and(|t| t.command.as_deref()==Some(command))).unwrap();
    let calls = worker.calls.lock().unwrap();
    for call in calls.iter() {
        let entries = call.messages.iter().filter_map(|message| {
            let (_, body) = message.content.split_once('\n')?;
            let data = serde_json::from_str::<Value>(body).ok()?;
            data.get("ancestor_activity_id").is_some().then_some(data)
        }).collect::<Vec<_>>();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["ancestor_activity_id"], json!(original.id));
        assert_eq!(entries[0]["view"], "observation");
        assert_eq!(entries[0]["task_id"], json!(task));
        assert_eq!(entries[0]["cursor"]["seq"], original.seq);
        assert_eq!(entries[0]["investigated"], "Trace the original observation");
        let wire = serde_json::to_string(&call.response_input()).unwrap();
        assert!(!wire.contains("HIDDEN_BODY") && !wire.contains(command));
        assert!(!wire.contains("Overview.md") && !wire.contains("OTHER_FILE"));
    }
}

#[tokio::test]
async fn read_only_question_requires_no_shell_checks_or_git() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("Cargo.toml"), "[workspace]").unwrap();
    let root = Script::new(vec![
        json!({"step":"read","file":"Cargo.toml","intent":"inspect workspace"}),
        json!({"step":"reply","summary":"This repository has a Cargo workspace."}),
    ]);
    let quality = Script::new(vec![]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        root.clone(),
        root.clone(),
        quality.clone(),
    )
    .await;
    let report = run_checked_fixture(&runner, &store,
            "How is this repository organized?".into(),
            Verification {
                criteria: vec![],
                checks: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(report.verification.is_none());
    assert!(!work.path().join(".git").exists());
    assert!(quality.calls.lock().unwrap().is_empty());
    assert!(store
        .list_decisions(report.task_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn task_changes_leave_the_users_git_state_untouched() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(work.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    git(&["init", "-q"]);
    let staged = work.path().join("staged.txt");
    std::fs::write(&staged, "original").unwrap();
    git(&["add", "staged.txt"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "original",
    ]);
    std::fs::write(&staged, "staged user change").unwrap();
    git(&["add", "staged.txt"]);
    std::fs::write(&staged, "unstaged user change").unwrap();
    std::fs::write(work.path().join("user.txt"), "user file").unwrap();
    let head = git(&["rev-parse", "HEAD"]);
    let branch = git(&["symbolic-ref", "HEAD"]);
    let refs = git(&["show-ref"]);
    let index = std::fs::read(work.path().join(".git/index")).unwrap();

    let root = Script::new(vec![edit("result.txt", "done"), done()]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        root.clone(),
        root,
        Arc::new(Quality),
    )
    .await;
    let result = run_checked_fixture(&runner, &store,
            "write result.txt".into(),
            Verification {
                criteria: vec![],
                checks: vec![],
            },
        )
        .await
        .unwrap();

    assert_eq!(result.status, TaskStatus::Succeeded);
    assert!(result.verification.unwrap().check_results.is_empty());
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
    assert_eq!(git(&["symbolic-ref", "HEAD"]), branch);
    assert_eq!(git(&["show-ref"]), refs);
    assert_eq!(
        std::fs::read(work.path().join(".git/index")).unwrap(),
        index
    );
    assert_eq!(
        std::fs::read_to_string(staged).unwrap(),
        "unstaged user change"
    );
    assert_eq!(
        std::fs::read_to_string(work.path().join("user.txt")).unwrap(),
        "user file"
    );
    assert_eq!(
        std::fs::read_to_string(work.path().join("result.txt")).unwrap(),
        "done"
    );
}

#[tokio::test]
async fn simple_task_is_done_by_assistant_without_creating_workers() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let check_result = check_result_content(work.path());
    let root = Script::new(vec![edit("result.txt", "done"), verify(check_result), done()]);
    let unused = Script::new(vec![]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        unused.clone(),
        unused.clone(),
        Arc::new(Quality),
    )
    .await;
    let report = run_checked_fixture(&runner, &store,
            "write done".into(),
            dod(&[check_result]),
        )
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(report.usage.tokens_used, 40);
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
    check: Option<&'static str>,
    calls: Mutex<Vec<LlmRequest>>,
}
#[async_trait]
impl LlmClient for ParallelWorkers {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.calls.lock().unwrap().push(request.clone());
        let text = request.messages[0].content.clone();
        let steps = request.messages.iter()
            .filter(|message| message.content.starts_with("step ")).count();
        if steps == 0 {
            self.barrier.wait().await;
            let file = if text.contains("write left.txt") {
                "left.txt"
            } else {
                "right.txt"
            };
            Ok(response(edit(file, "done")))
        } else if let Some(check) = self.check.filter(|_| steps == 1) {
            Ok(response(verify(check)))
        } else {
            Ok(response(done()))
        }
    }
}
#[tokio::test]
async fn independent_workers_run_concurrently_in_isolated_copies_and_merge() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let mut batch = delegate(vec![
        subtask("left", "executor", "write left.txt", &check_file("left.txt")),
        subtask("right", "executor", "write right.txt", &check_file("right.txt")),
    ]);
    let integration_check = if cfg!(windows) {
        "fc.exe /b left.txt right.txt"
    } else {
        "cmp -s left.txt right.txt"
    };
    batch["integration_checks"] = json!([integration_check]);
    let root = Script::new(vec![batch, verify(integration_check), done()]);
    let workers = Arc::new(ParallelWorkers {
        barrier: Barrier::new(2),
        check: None,
        calls: Mutex::new(vec![]),
    });
    let (runner, store) = setup(
        &work,
        &db,
        root,
        workers.clone(),
        Script::new(vec![]),
        Arc::new(Quality),
    )
    .await;
    let result = tokio::time::timeout(
        Duration::from_secs(8),
        run_checked_fixture(&runner, &store,
            "create left and right".into(),
            dod(&[]),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    let checks = result.verification.unwrap().check_results;
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].command, integration_check);
    assert_eq!(checks[0].exit_code, 0);
    let nodes = store.agents(result.task_id).await.unwrap();
    let leaves: Vec<_> = nodes
        .iter()
        .filter(|n| n.role == AgentRole::Executor)
        .collect();
    assert_eq!(leaves.len(), 2);
    assert_ne!(leaves[0].id, leaves[1].id);
    assert!(leaves.iter().all(|n| n.status == AgentStatus::Succeeded));
    assert!(workers
        .calls
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.model.id == "gpt-6-luna"));
    assert!(!work.path().join(".git").exists());
}
#[tokio::test]
async fn passing_branch_receipts_cannot_satisfy_a_failing_combined_check() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    // Either checkout reserves one available slot. The combined state is
    // invalid even though both branch receipts show the identical check passed.
    let limit = if cfg!(windows) {
        "if exist left.txt if exist right.txt (exit /b 1)"
    } else {
        "test ! -f left.txt || test ! -f right.txt"
    };
    let mut batch = delegate(vec![
        subtask("left","executor","write left.txt",limit),
        subtask("right","executor","write right.txt",limit),
    ]);
    batch["integration_checks"] = json!([limit]);
    let root = Script::new(vec![verify(limit),batch,verify(limit),done(),done()]);
    let workers = Arc::new(ParallelWorkers {
        barrier: Barrier::new(2), check: Some(limit), calls: Mutex::new(vec![]),
    });
    let (runner, store) = setup(&work,&db,root.clone(),workers,Script::new(vec![]),Arc::new(Quality)).await;
    let result = run_checked_fixture(&runner,&store,"Reserve one slot across two branches".into(),dod(&[])).await.unwrap();
    assert_eq!(result.status,TaskStatus::Failed);
    let checks = result.verification.unwrap().check_results;
    assert_eq!(checks.len(),1);
    assert_eq!(checks[0].command,limit);
    assert_eq!(checks[0].exit_code,1);
    let nodes = store.agents(result.task_id).await.unwrap();
    let events = store.events_after(result.task_id,EventSeq::ZERO).await.unwrap();
    let exits = |id| events.iter().filter_map(|event| match &event.kind {
        EventKind::ToolCall(call) if event.agent_id == Some(id) && call.command.as_deref() == Some(limit) => call.exit_code,
        _ => None,
    }).collect::<Vec<_>>();
    let parent = nodes.iter().find(|n| n.role==AgentRole::Assistant).unwrap();
    assert_eq!(exits(parent.id),[0,1]);
    let children: Vec<_> = nodes.iter().filter(|n| n.role==AgentRole::Executor).collect();
    assert_eq!(children.len(),2);
    for child in children {
        assert_eq!(child.status,AgentStatus::Succeeded);
        assert_eq!(exits(child.id),[0]);
        assert!(events.iter().any(|event| matches!(&event.kind,
            EventKind::QualityReview { subject, passed:true, .. } if *subject==child.id)));
    }
    let calls = root.calls.lock().unwrap();
    assert!(calls[2].messages.iter().any(|m|m.content.contains("分支副本检查已通过")));
}

#[tokio::test]
async fn missing_sibling_fix_blocks_parent_acceptance() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let mut batch = delegate(vec![subtask(
        "left",
        "executor",
        "write left.txt",
        &check_file("left.txt"),
    )]);
    let sibling_file = std::path::Path::new("fix").join("right.txt");
    let integration_check = check_file(sibling_file.to_str().unwrap());
    batch["integration_checks"] = json!([integration_check]);
    let (runner, store) = setup(
        &work,
        &db,
        Script::new(vec![batch, verify(&integration_check), done(), done()]),
        Script::new(vec![edit("left.txt", "done"), verify(&check_file("left.txt")), done()]),
        Script::new(vec![]),
        Arc::new(Quality),
    )
    .await;

    let result = run_checked_fixture(&runner, &store, "create left.txt and verify the sibling fix".into(), dod(&[]))
        .await
        .unwrap();

    assert_eq!(result.status, TaskStatus::Failed);
    let checks = result.verification.unwrap().check_results;
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].command, integration_check);
    assert_ne!(checks[0].exit_code, 0);
    let nodes = store.agents(result.task_id).await.unwrap();
    let worker = nodes.iter().find(|n| n.role == AgentRole::Executor).unwrap();
    assert_eq!(worker.status, AgentStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("left.txt")).unwrap(),
        "done"
    );
    assert!(!work.path().join(sibling_file).exists());
}

#[tokio::test]
async fn technical_children_create_their_own_workers_and_return_to_parent() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let check_result = check_result_content(work.path());
    let root = Script::new(vec![
        delegate(vec![subtask(
            "subsystem",
            "technical",
            "implement subsystem",
            &check_file("result.txt"),
        )]),
        verify(check_result), done(),
    ]);
    let technical = Script::new(vec![
        delegate(vec![subtask(
            "implementation",
            "executor",
            "write done",
            check_result,
        )]),
        verify(&check_file("result.txt")), done(),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Script::new(vec![edit("result.txt", "done"), verify(check_result), done()]),
        technical.clone(),
        Arc::new(Quality),
    )
    .await;
    let result = run_checked_fixture(&runner, &store,
            "implement subsystem".into(),
            dod(&[check_result]),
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
    let technical_calls = technical.calls.lock().unwrap();
    let instructions = technical_calls[0].system.as_deref().unwrap();
    assert!(instructions.contains("integration_checks") && instructions.contains("to the parent with done"));
    assert!(!instructions.contains("project_rules") && !instructions.contains("\"step\":\"deliver\""));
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
async fn failed_check_reaches_reviewer_and_executor_can_repair_it() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let check_result = check_result_content(work.path());
    let root = Script::new(vec![
        edit("result.txt", "wrong"),
        verify(check_result), done(),
        edit("result.txt", "done"),
        verify(check_result), done(),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        Script::new(vec![]),
        Script::new(vec![]),
        Arc::new(Quality),
    )
    .await;
    let result = run_checked_fixture(&runner, &store,
            "write done".into(),
            dod(&[check_result]),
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
async fn revised_cache_explanation_is_reviewed_and_delivered_without_new_tool_evidence() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let revised = "13:30:51 的请求输入 34,758 token、缓存命中为 0；随后两步分别命中 34,944 和 35,456。后续请求恢复了高命中，首步零命中不代表任务上下文丢失。旧版重试改变了记忆插入位置，破坏了原请求前缀。";
    let root = Script::new(vec![
        json!({"step":"done","summary":"同一进程内重试现在沿用原会话；本机安装及健康检查通过。"}),
        json!({"step":"done","summary":revised}),
    ]);
    let quality = Script::new(vec![
        json!({"passed":false,"reason":"安装已核实，但交付没有直接回答用户贴出的缓存数据。"}),
        json!({"passed":true,"reason":"修订后的回答解释了用户提供的缓存数据。"}),
    ]);
    let (runner, store) = setup(&work, &db, root.clone(), root.clone(), root.clone(), quality.clone()).await;
    let report = run_checked_fixture(&runner, &store, "解释重试首步 34,758 token 零命中，随后命中 34,944 和 35,456 的日志".into(), dod(&[])).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    {
        let calls = quality.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].messages.iter().any(|message| message.content.contains(revised)));
    }
    assert!(store.chat_messages(report.task_id).await.unwrap().iter().any(|message| {
        message.kind == ChatKind::Delivery && message.content == revised
    }));
}

#[tokio::test]
async fn quality_review_records_rejection_and_repair_in_order() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![edit("result.txt", "draft"), done(), edit("result.txt", "final"), done()]);
    let quality = Script::new(vec![
        json!({"passed":false,"reason":"draft remains"}),
        json!({"passed":true,"reason":"final verified"}),
    ]);
    let (runner, store) = setup(&work, &db, root.clone(), root.clone(), root, quality).await;
    let report = run_checked_fixture(&runner, &store, "write final result".into(), dod(&[])).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let agents = store.agents(report.task_id).await.unwrap();
    let reviewer = agents.iter().find(|n| n.role == AgentRole::QualityGate).unwrap();
    let assistant = agents.iter().find(|n| n.role == AgentRole::Assistant).unwrap();
    let mut reviews = vec![];
    for e in store.recent_events(report.task_id, 1).await.unwrap() {
        if let EventKind::QualityReview { subject, passed, reason, evidence, .. } = e.kind {
            assert_eq!(e.agent_id, Some(reviewer.id));
            assert_eq!(subject, assistant.id);
            assert!(!evidence.is_empty());
            reviews.push((passed, reason));
        }
    }
    assert_eq!(reviews, [(false, "draft remains".to_string()), (true, "final verified".to_string())]);
}

#[tokio::test]
async fn unchanged_rejected_delivery_does_not_trigger_another_model_review() {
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
    )
    .await;
    let report = run_checked_fixture(&runner, &store, "write the final result".into(), dod(&[]))
        .await
        .unwrap();
    assert_eq!(report.status, TaskStatus::Failed);
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
    assert_eq!(store.list_decisions(report.task_id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn rephrased_delivery_does_not_rerun_an_unchanged_failed_check() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![delegate(vec![subtask(
        "tests",
        "executor",
        "Write tests without changing the missing source file",
        &check_file("source.txt"),
    )]), done()]);
    let worker = Script::new(vec![
        edit("test.txt", "fixture"), verify(&check_file("source.txt")),
        done(),
        json!({"step":"done","summary":"Same fixture, now described differently"}),
    ]);
    let (runner, store) = setup(
        &work, &db, root.clone(), worker.clone(), root.clone(), Arc::new(Quality),
    )
    .await;
    let report = run_checked_fixture(&runner, &store, "Verify the child reports its blocker".into(), Verification {
            criteria: vec![],
            checks: vec![],
        })
        .await
        .unwrap();
    let decisions = store.list_decisions(report.task_id).await.unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(worker.calls.lock().unwrap().len(), 4);
    let calls = root.calls.lock().unwrap();
    assert!(calls[1].messages.iter().any(|message| {
        message.content.contains("子任务未交付") && message.content.contains("退出码")
    }));
    assert!(!work.path().join("test.txt").exists());
}

struct RepairingWorker {
    script: Arc<Script>,
    entered: Notify,
    resume: Notify,
}

#[async_trait]
impl LlmClient for RepairingWorker {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let repairing = self.script.calls.lock().unwrap().len() == 1;
        if repairing {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        self.script.complete(request).await
    }
}

#[tokio::test]
async fn assistant_replies_and_hands_off_guidance_while_a_child_is_blocked() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![subtask(
            "write result",
            "executor",
            "write result.txt",
            &check_file("result.txt"),
        )]),
        done(),
    ]);
    let worker = Arc::new(RepairingWorker {
        script: Script::new(vec![
            done(),
            json!({"step":"report","current_action":"repairing","completed":[],"self_assessment":"working"}),
            edit("result.txt", "corrected"),
            done(),
        ]),
        entered: Notify::new(),
        resume: Notify::new(),
    });
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        worker.clone(),
        root.clone(),
        Arc::new(Quality),
    )
    .await;
    let task = prepare_checked_fixture(&runner, &store, "Write result".into(), dod(&[]))
        .await
        .unwrap();
    let assistant = store.agents(task).await.unwrap()[0].id;
    let run = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), worker.entered.notified())
        .await
        .unwrap();
    let child = store
        .agents(task)
        .await
        .unwrap()
        .into_iter()
        .find(|node| node.parent_id == Some(assistant))
        .unwrap()
        .id;
    let guidance = "Write corrected as the file content";
    root.actions.lock().unwrap().push_front(json!({
        "reply": "The child check is blocked on the missing result. I passed on your correction.",
        "handoffs": [{"recipients": [child], "content": guidance}],
    }));

    let message = store
        .send_user_message(
            task,
            uuid::Uuid::new_v4(),
            "Why is the check blocked? Ask the child to write corrected.".into(),
            vec![assistant],
            false,
            None,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let history = store.chat_messages(task).await.unwrap();
            if let Some(reply) = history
                .iter()
                .find(|entry| entry.kind == ChatKind::Reply && entry.reply_to == Some(message.id))
            {
                assert_eq!(reply.sender, ChatSender::Role(assistant));
                let original = history.iter().find(|entry| entry.id == message.id).unwrap();
                assert_eq!(original.deliveries[0].status, DeliveryStatus::Processing);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(!run.is_finished());
    assert!(!work.path().join("result.txt").exists());

    worker.resume.notify_one();
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("result.txt")).unwrap(),
        "corrected"
    );
    let messages = store.chat_messages(task).await.unwrap();
    assert_eq!(messages.iter().find(|entry|entry.id==message.id).unwrap().deliveries[0].status,DeliveryStatus::Delivered);
    assert_eq!(
        messages
            .iter()
            .filter(|entry| { entry.kind == ChatKind::Reply && entry.reply_to == Some(message.id) })
            .count(),
        1
    );
    let calls = root.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert!(calls
        .iter()
        .all(|call| call.prompt_cache_key == calls[0].prompt_cache_key));
    let reply_context = calls[1]
        .messages
        .iter()
        .find_map(|item| {
            let item = serde_json::from_str::<Value>(&item.content).ok()?;
            (item["type"] == "reply_during_delegation").then_some(item)
        })
        .unwrap();
    assert_eq!(reply_context["children"][0]["id"], json!(child));
    assert_eq!(reply_context["user_message"]["id"], json!(message.id));
    assert_eq!(calls[1].messages.iter().map(|m| m.content.matches(&message.content).count()).sum::<usize>(), 1);
    assert!(reply_context["children"][0]["latest_rejection"]
        .as_str()
        .unwrap()
        .contains("缺少可核实的结果"));
    assert!(calls[2]
        .messages
        .iter()
        .any(|item| item.content.contains("I passed on your correction.")));
    assert!(worker.script.calls.lock().unwrap()[2]
        .messages
        .iter()
        .any(|item| item.content.contains(guidance)));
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
async fn cancelling_parent_cancels_active_descendants_without_touching_git() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let entered = Arc::new(Barrier::new(3));
    let root = Script::new(vec![delegate(vec![
        subtask("one", "executor", "one", SUCCESS_COMMAND),
        subtask("two", "executor", "two", SUCCESS_COMMAND),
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
    )
    .await;
    let runner = Arc::new(runner);
    let cancel = runner.cancel_handle();
    let id = prepare_checked_fixture(&runner, &store, "task".into(), dod(&[])).await.unwrap();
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
    assert!(!work.path().join(".git").exists());
}
#[tokio::test]
async fn stopping_one_child_preserves_its_edits_without_merging_or_stopping_siblings() {
    for through_chat in [false, true] {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        let root = Script::new(vec![
            delegate(vec![
                subtask("stopped", "executor", "write stopped.txt", SUCCESS_COMMAND),
                subtask("sibling", "technical", "write sibling.txt", SUCCESS_COMMAND),
            ]),
            done(),
        ]);
        let writers = |file| Arc::new(RepairingWorker {
            script: Script::new(vec![edit(file, "saved"), done(), done()]),
            entered: Notify::new(),
            resume: Notify::new(),
        });
        let worker = writers("stopped.txt");
        let sibling = writers("sibling.txt");
        let (runner, store) = setup(
            &work, &db, root.clone(), worker.clone(), sibling.clone(), Arc::new(Quality),
        ).await;
        let task = prepare_checked_fixture(&runner, &store, "Stop one child".into(), Verification {
            criteria: Vec::new(),
            checks: Vec::new(),
        }).await.unwrap();
        let assistant = store.agents(task).await.unwrap()[0].id;
        let cancel = runner.cancel_handle();
        let run = tokio::spawn(async move { runner.run_prepared(task).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            worker.entered.notified().await;
            sibling.entered.notified().await;
        }).await.unwrap();
        let child = store.agents(task).await.unwrap().into_iter()
            .find(|node| node.title == "stopped").unwrap().id;
        assert!(!cancel.stop_agent(assistant));
        if through_chat {
            root.actions.lock().unwrap().push_front(json!({
                "reply": "Stopping the requested worker.",
                "handoffs": [],
                "stop_children": [child],
            }));
            store.send_user_message(task, uuid::Uuid::new_v4(), "Stop the first worker.".into(),
                vec![assistant], false, None).await.unwrap();
        } else {
            assert!(cancel.stop_agent(child));
            assert!(!cancel.stop_agent(child));
        }

        tokio::time::timeout(Duration::from_secs(5), async {
            while store.agent(task, child).await.unwrap().status != AgentStatus::Cancelled {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert!(!run.is_finished());
        if through_chat {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !store.chat_messages(task).await.unwrap().iter()
                    .any(|message| message.content.contains("已请求停止子角色"))
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
        }
        sibling.resume.notify_one();
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), run).await.unwrap()
            .unwrap().unwrap().status, TaskStatus::Succeeded);
        // The stopped future reached the provider before cancellation. Its
        // complete 7 input + 3 output allowance is held across a DB reopen.
        let ledger = sqlx::SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new().filename(db.path().join("test.db")).read_only(true)
        ).await.unwrap();
        let unknown: Vec<i64> = sqlx::query_scalar(
            "SELECT tokens FROM task_request_costs WHERE task_id=? AND state='sent_or_unknown'"
        ).bind(task.to_string()).fetch_all(&ledger).await.unwrap();
        assert_eq!(unknown, vec![10]);
        assert!(!work.path().join("stopped.txt").exists());
        assert_eq!(std::fs::read_to_string(work.path().join("sibling.txt")).unwrap(), "saved");

        let result = store.agent(task, child).await.unwrap().result;
        let recovery = std::path::Path::new(result.split_once("工作副本：").unwrap().1.trim());
        assert_eq!(std::fs::read_to_string(recovery.join("stopped.txt")).unwrap(), "saved");
        std::fs::remove_dir_all(recovery).unwrap();
    }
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
            &check_file("result.txt"),
        )]),
        edit("result.txt", "done"),
        done(),
    ]);
    let worker = Script::new(vec![delegate(vec![subtask(
        "forbidden",
        "executor",
        "work",
        SUCCESS_COMMAND,
    )])]);
    let (runner, store) = setup(
        &work,
        &db,
        root,
        worker,
        Script::new(vec![]),
        Arc::new(Quality),
    )
    .await;
    let report = run_checked_fixture(&runner, &store, "write done".into(), dod(&[&check_file("result.txt")]))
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
        Script::new(vec![edit("result.txt", "done"), verify(&check_file("result.txt")), done()]),
        Script::new(vec![]),
        Script::new(vec![]),
        Arc::new(Quality),
    )
    .await;
    let mut settings = AppSettings::default();
    settings.memory.embedding.provider = None;
    store.save_app_settings(&settings).await.unwrap();
    let memory = polaris_runtime::memory::MemoryService::new(store.clone(), db.path().into());
    let runner = runner.with_memory(memory.clone());
    let result = run_checked_fixture(&runner, &store, "write done".into(), dod(&[&check_file("result.txt")]))
        .await
        .unwrap();
    let evidence = store.memory_task_evidence(result.task_id).await.unwrap();
    let observations: Vec<_> = evidence.iter().filter(|e| e.content.contains(&check_file("result.txt"))).collect();
    assert_eq!(observations.len(), 1, "one command, one source for memory");
    assert_eq!(observations[0].kind, "tool_observation");
    assert!(observations[0].content.contains("exit=0"));
    assert!(result.verification.unwrap().independent_reviewed);
    let snapshot = memory.snapshot(None, None).await.unwrap();
    assert_eq!(snapshot.jobs.len(), 1);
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
    )
    .await;
    let id = prepare_checked_fixture(&runner, &store, "write result".into(), dod(&[&check_file("result.txt")]))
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
                .starts_with("The root is the user's general-purpose assistant")
        })
        .collect();
    assert!(updates[2]
        .messages
        .iter()
        .any(|m| m.content.contains("Please write corrected")));
}

#[tokio::test]
async fn assistant_handles_messages_received_during_a_command_in_its_execution() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let wait_for_resume = if cfg!(windows) {
        std::fs::write(
            work.path().join("wait-for-resume.cmd"),
            concat!(
                "@echo off\r\n",
                "type nul > started\r\n",
                ":wait\r\n",
                "if exist resume exit /b 0\r\n",
                "ping -n 2 127.0.0.1 > nul\r\n",
                "goto wait\r\n",
            ),
        )
        .unwrap();
        "wait-for-resume.cmd"
    } else {
        "touch started; while [ ! -f resume ]; do sleep 0.05; done"
    };
    let root = Script::new(vec![
        json!({
            "step": "run",
            "command": wait_for_resume,
            "intent": "wait until the test releases the command"
        }),
        done(),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        root.clone(),
        root.clone(),
        Arc::new(Quality),
    )
    .await;
    let id = prepare_checked_fixture(&runner, &store, "Run the command".into(), dod(&[]))
        .await
        .unwrap();
    let background = tokio::spawn(async move { runner.run_prepared(id).await });
    let started = work.path().join("started");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let message = store
        .send_user_message(
            id,
            uuid::Uuid::new_v4(),
            "Continue with the verified inputs".into(),
            vec![],
            false,
            None,
        )
        .await
        .unwrap();
    std::fs::write(work.path().join("resume"), "").unwrap();
    assert_eq!(
        background.await.unwrap().unwrap().status,
        TaskStatus::Succeeded
    );
    let messages = store.chat_messages(id).await.unwrap();
    assert_eq!(
        messages
            .iter()
            .find(|entry| entry.id == message.id)
            .unwrap()
            .deliveries[0]
            .status,
        DeliveryStatus::Delivered
    );
    assert!(!messages
        .iter()
        .any(|entry| entry.reply_to == Some(message.id)));
    assert_eq!(
        messages
            .iter()
            .filter(|entry| entry.kind == ChatKind::Delivery)
            .count(),
        1
    );
    let calls = root.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[1]
        .messages
        .iter()
        .any(|entry| entry.content.contains("Continue with the verified inputs")));
}

#[tokio::test]
async fn recording_nonblocking_todo_keeps_running_and_does_not_waive_checks() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let todo = serde_json::json!({
        "step": "conversation", "action": "record_todo",
        "id": uuid::Uuid::new_v4(), "title": "Optional follow-up",
        "description": "Handle after delivery", "message_id": null,
        "intent": "Record a non-blocking improvement"
    });
    let root = Script::new(vec![todo, edit("result.txt", "done"), verify(&check_file("required.txt")), done(), done()]);
    let (runner, store) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    let report = run_checked_fixture(&runner, &store, "write done".into(), dod(&[&check_file("required.txt")])).await.unwrap();
    assert_ne!(report.status, TaskStatus::Succeeded);
    assert_eq!(std::fs::read_to_string(work.path().join("result.txt")).unwrap(), "done");
    let items = store.project_todos(work.path().to_str().unwrap()).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].source.as_ref().unwrap().task_id, report.task_id);
    assert_eq!(store.list_tasks().await.unwrap().len(), 1);
}

#[tokio::test]
async fn verified_todo_update_is_delivered_while_other_work_waits() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4();
    let root = Script::new(vec![
        delegate(vec![subtask("write result", "executor", "write result.txt", &check_file("result.txt"))]),
        done(),
    ]);
    let worker = Arc::new(RepairingWorker {
        script: Script::new(vec![edit("result.txt", "done"), done()]),
        entered: Notify::new(),
        resume: Notify::new(),
    });
    let (runner, store) = setup(&work, &db, root.clone(), worker.clone(), root.clone(), Arc::new(Quality)).await;
    store.create_project_todo(ProjectTodo { id, workspace: work.path().to_str().unwrap().into(),
        title: "Before".into(), description: "Before".into(), source: None, closed: false }).await.unwrap();
    let task = prepare_checked_fixture(&runner, &store, "Write result".into(), dod(&[])).await.unwrap();
    let assistant = store.agents(task).await.unwrap()[0].id;
    let run = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), worker.entered.notified()).await.unwrap();
    {
        let mut actions = root.actions.lock().unwrap();
        actions.push_front(json!({"reply":"Updated and read back.","handoffs":[],"complete":true}));
        actions.push_front(json!({"step":"conversation","action":"update_todo","id":id,
            "title":"After","description":"Verified","closed":false,"intent":"update requested todo"}));
    }
    let message = store.send_user_message(task, uuid::Uuid::new_v4(), "Update the todo now".into(), vec![assistant], false, None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if store.chat_messages(task).await.unwrap().iter().any(|m| m.id == message.id && m.deliveries[0].status == DeliveryStatus::Delivered) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert!(!run.is_finished());
    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Running);
    let updated = store.project_todo(id).await.unwrap();
    assert_eq!(updated.title, "After");
    assert_eq!(updated.description, "Verified");
    assert!(!work.path().join("result.txt").exists());
    worker.resume.notify_one();
    assert_eq!(run.await.unwrap().unwrap().status, TaskStatus::Succeeded);
}

#[tokio::test]
async fn both_waiting_controllers_execute_and_verify_user_requests_before_worker_finishes() {
    const RELEASE: &str = "release-42";
    const STATUS: &str = "status=verified";
    const EXPECTED: &str = "release-42; status=verified";
    const ROOT_PREFIX: &str = "Use corrected release: ";
    const LEAF_PREFIX: &str = "Write exactly to leaf.txt: ";

    fn read(file: &str, intent: &str) -> Value {
        json!({"step":"read", "file":file, "intent":intent})
    }
    fn transcript(task: TaskId) -> Value {
        json!({"step":"conversation", "action":"read", "task_id":task,
            "intent":"Read the correction handed off by my parent"})
    }
    fn report(action: &str) -> Value {
        json!({"step":"report", "current_action":action, "completed":[],
            "self_assessment":"Waiting for the delegated artifact before verifying it"})
    }
    fn handoff_from_receipt(request: &LlmRequest, prefix: &str) -> String {
        request
            .messages
            .iter()
            .rev()
            .find_map(|message| {
                let (_, observation) = message
                    .content
                    .split_once("\nobservation: ")
                    .or_else(|| message.content.split_once("\nobservation (truncated): "))?;
                let page: Value = serde_json::from_str(observation).ok()?;
                page["messages"].as_array()?.iter().find_map(|item| {
                    (item["kind"] == "handoff")
                        .then(|| {
                            item["content"]
                                .as_str()?
                                .strip_prefix(prefix)
                                .map(str::to_owned)
                        })
                        .flatten()
                })
            })
            .unwrap_or_else(|| {
                panic!("missing parent correction in conversation tool receipt: {prefix}")
            })
    }

    struct RefiningController(Arc<Script>);
    #[async_trait]
    impl LlmClient for RefiningController {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let mut answer = self.0.complete(request.clone()).await?;
            let mut action: Value = serde_json::from_str(&answer.text).unwrap();
            if let Some(handoff) = action.pointer_mut("/handoffs/0/content") {
                let release = handoff_from_receipt(&request, ROOT_PREFIX);
                *handoff = json!(format!("{LEAF_PREFIX}{release}; {STATUS}"));
                answer.text = action.to_string();
            }
            Ok(answer)
        }
    }

    // Reuse the blocked second inference. Once it resumes it requests the
    // transcript, and the next decision derives the write from that receipt.
    struct FollowingLeaf(RepairingWorker);
    #[async_trait]
    impl LlmClient for FollowingLeaf {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            if self.0.script.calls.lock().unwrap().len() == 2 {
                let content = handoff_from_receipt(&request, LEAF_PREFIX);
                self.0
                    .script
                    .actions
                    .lock()
                    .unwrap()
                    .push_front(edit("leaf.txt", &content));
            }
            self.0.complete(request).await
        }
    }

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    for (file, value) in [
        ("policy.txt", "stale"),
        ("format.txt", "stale"),
        ("expected-leaf.txt", EXPECTED),
    ] {
        std::fs::write(work.path().join(file), value).unwrap();
    }
    let check = if cfg!(windows) {
        "fc.exe /b leaf.txt expected-leaf.txt"
    } else {
        "cmp -s leaf.txt expected-leaf.txt"
    };
    let verify = |intent| json!({"step":"run", "command":check, "required":true, "intent":intent});
    let root = Script::new(vec![
        delegate(vec![subtask(
            "technical owner",
            "technical",
            "Integrate leaf.txt",
            check,
        )]),
        read("leaf.txt", "Root reads the integrated artifact"),
        verify("Root checks the integrated bytes"),
        done(),
    ]);
    let technical = Script::new(vec![
        delegate(vec![subtask(
            "blocked leaf",
            "executor",
            "Produce leaf.txt from the corrected instruction",
            check,
        )]),
        read("leaf.txt", "Technical owner reads the integrated artifact"),
        verify("Technical owner checks the integrated bytes"),
        done(),
    ]);
    let leaf = Arc::new(FollowingLeaf(RepairingWorker {
        script: Script::new(vec![report("Waiting for the corrected release"), done()]),
        entered: Notify::new(),
        resume: Notify::new(),
    }));
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        leaf.clone(),
        Arc::new(RefiningController(technical.clone())),
        Arc::new(Quality),
    )
    .await;
    let task = runner
        .prepare("Integrate the corrected release artifact and follow user instructions".into())
        .await
        .unwrap();
    leaf.0
        .script
        .actions
        .lock()
        .unwrap()
        .insert(1, transcript(task));
    let root_id = store.agents(task).await.unwrap()[0].id;
    let run = tokio::spawn(async move { runner.run_prepared(task).await });
    let timeout = Duration::from_secs(5);
    tokio::time::timeout(timeout, leaf.0.entered.notified())
        .await
        .expect("leaf must reach the gate");
    let nodes = store.agents(task).await.unwrap();
    let technical_id = nodes
        .iter()
        .find(|node| node.parent_id == Some(root_id))
        .unwrap()
        .id;
    let leaf_id = nodes
        .iter()
        .find(|node| node.parent_id == Some(technical_id))
        .unwrap()
        .id;
    for id in [root_id, technical_id] {
        assert_eq!(
            store.agent(task, id).await.unwrap().status,
            AgentStatus::Waiting
        );
    }

    // One user request enters the root. The root's durable handoff must wake
    // the waiting technical controller without another user message.
    let mut waiting_requests = Vec::new();
    let mut handoff_seqs = Vec::new();
    let roles = [
        (&root, root_id, technical_id, "policy.txt", RELEASE, "Release policy verified; awaiting subsystem",
            format!("{ROOT_PREFIX}{RELEASE}")),
        (&technical, technical_id, leaf_id, "format.txt", STATUS, "Format verified; awaiting corrected leaf",
            format!("{LEAF_PREFIX}{EXPECTED}")),
    ];
    let read_intent = "Read the user-requested input while the leaf is blocked";
    let write_intent = "Update existing input while the leaf is blocked";
    for (script, sender, recipient, file, observed, progress, guidance) in &roles {
        let mut actions = vec![
            json!({"step":"replace", "file":file, "old":"stale", "new":observed, "intent":write_intent}),
            read(file, read_intent),
        ];
        if *sender == technical_id { actions.push(transcript(task)); }
        let scripted_content = if *sender == root_id { guidance.as_str() } else { "derive from receipt" };
        actions.extend([report(progress), json!({"reply":progress,
            "handoffs":[{"recipients":[recipient], "content":scripted_content}]})]);
        let mut queue = script.actions.lock().unwrap();
        for action in actions.into_iter().rev() { queue.push_front(action); }
    }
    let mut request = store.send_user_message(task, uuid::Uuid::new_v4(),
        "Update policy.txt to release-42 and read it back now. Hand off the correction to the technical owner, who must update and verify format.txt and direct the leaf.".into(),
        vec![root_id], false, None).await.unwrap();
    for (_, sender, recipient, file, observed, progress, guidance) in roles {
        let (messages, handoff) = tokio::time::timeout(timeout, async {
            loop {
                let messages = store.chat_messages(task).await.unwrap();
                if let Some(handoff) = messages.iter().find(|msg| msg.kind == ChatKind::Handoff
                    && msg.sender == ChatSender::Role(sender) && msg.reply_to == Some(request.id)).cloned() {
                    assert_eq!(handoff.recipients, [recipient]);
                    assert_eq!(handoff.content, guidance);
                    assert!(handoff.deliveries.iter().any(|delivery| delivery.role == recipient));
                    break (messages, handoff);
                }
                assert!(!run.is_finished(), "task ended without a handoff from {sender}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap_or_else(|_| panic!("no correction from {sender} while leaf was blocked"));
        waiting_requests.push((request.id, sender));
        handoff_seqs.push(handoff.seq);
        let reply = messages.iter().find(|msg| msg.kind == ChatKind::Reply
            && msg.sender == ChatSender::Role(sender) && msg.reply_to == Some(request.id)).unwrap();
        assert!(messages.iter().any(|msg| msg.kind == ChatKind::Tool
            && msg.sender == ChatSender::Role(sender) && request.seq < msg.seq && msg.seq < reply.seq
            && msg.content == format!("读取 {file}\n{read_intent}\n\n{observed}")));
        assert!(reply.seq < handoff.seq);
        assert!(messages.iter().find(|msg| msg.id == request.id).unwrap().deliveries.iter()
            .any(|delivery| delivery.role == sender && delivery.status == DeliveryStatus::Processing));
        let events = store.events_after(task, EventSeq::ZERO).await.unwrap();
        assert!(events.iter().any(|event| event.agent_id == Some(sender)
            && matches!(&event.kind, EventKind::SelfReport { current_action, .. } if current_action == progress)));
        assert!(events.iter().any(|event| event.agent_id == Some(sender)
            && event.executor_intent.as_deref() == Some(write_intent)
            && matches!(&event.kind, EventKind::ToolCall(call) if call.file.as_deref() == Some(file) && call.error.is_none())));
        assert_eq!(store.agent(task, leaf_id).await.unwrap().status, AgentStatus::Running);
        request = handoff;
    }
    assert_eq!(store.chat_messages(task).await.unwrap().iter()
        .filter(|message| message.sender == ChatSender::User).count(), 1);
    assert!(handoff_seqs[0] < handoff_seqs[1]);
    assert_eq!(leaf.0.script.calls.lock().unwrap().len(), 1);
    assert!(!work.path().join("leaf.txt").exists());
    assert!(!run.is_finished());
    let before_release = store.last_event_seq(task).await.unwrap();

    leaf.0.resume.notify_one();
    let result = tokio::time::timeout(timeout, run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(
        std::fs::read_to_string(work.path().join("leaf.txt")).unwrap(),
        EXPECTED
    );

    let events = store.events_after(task, before_release).await.unwrap();
    let sequence = |id, description, predicate: &dyn Fn(&Event) -> bool| {
        events
            .iter()
            .find(|event| event.agent_id == Some(id) && predicate(event))
            .unwrap_or_else(|| panic!("missing {description} receipt for {id}"))
            .seq
    };
    let succeeded = |id| {
        sequence(
            id,
            "successful completion",
            &|event| matches!(&event.kind, EventKind::AgentChanged { node } if node.status == AgentStatus::Succeeded),
        )
    };
    let wrote = sequence(leaf_id, "corrected file edit", &|event| {
        matches!(&event.kind,
        EventKind::ToolCall(call) if call.tool == "edit" && call.file.as_deref() == Some("leaf.txt") && call.error.is_none())
    });
    let mut previous = succeeded(leaf_id);
    assert!(wrote < previous);
    let messages = store.chat_messages(task).await.unwrap();
    for (request, sender) in waiting_requests {
        assert!(messages
            .iter()
            .find(|msg| msg.id == request)
            .unwrap()
            .deliveries
            .iter()
            .any(
                |delivery| delivery.role == sender && delivery.status == DeliveryStatus::Delivered
            ));
    }
    for (id, read_intent, check_intent) in [
        (
            technical_id,
            "Technical owner reads the integrated artifact",
            "Technical owner checks the integrated bytes",
        ),
        (
            root_id,
            "Root reads the integrated artifact",
            "Root checks the integrated bytes",
        ),
    ] {
        let read = sequence(id, "artifact read", &|event| {
            event.executor_intent.as_deref() == Some(read_intent)
                && matches!(&event.kind, EventKind::ToolCall(call) if call.tool == "read"
                && call.file.as_deref() == Some("leaf.txt") && call.error.is_none())
        });
        let checked = sequence(id, "exact content check", &|event| {
            event.executor_intent.as_deref() == Some(check_intent)
                && matches!(&event.kind, EventKind::ToolCall(call) if call.tool == "run"
                && call.command.as_deref() == Some(check) && call.exit_code == Some(0) && call.required == Some(true) && call.error.is_none())
        });
        let completed = succeeded(id);
        assert!(
            previous < read && read < checked && checked < completed,
            "expected child completion, parent read, exact check and parent completion in order"
        );
        assert!(messages.iter().any(|msg| msg.kind == ChatKind::Tool
            && msg.sender == ChatSender::Role(id)
            && msg.content == format!("读取 leaf.txt\n{read_intent}\n\n{EXPECTED}")));
        previous = completed;
    }
}

#[tokio::test]
async fn explaining_failed_task_does_not_mark_original_goal_as_delivered() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        done(), done(),
        json!({"step":"reply","summary":"The required file is missing; the original task is still incomplete."}),
        edit("required.txt", "done"),
        done(),
    ]);
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    let task = prepare_checked_fixture(&runner, &store, "Create required.txt".into(), dod(&[&check_file("required.txt")])).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Failed);
    let failed_root = store.agents(task).await.unwrap().into_iter().find(|n| n.parent_id.is_none() && n.role == AgentRole::Assistant).unwrap();
    let question = store.send_user_message(task, uuid::Uuid::new_v4(), "Why did the task fail?".into(), vec![], false, None).await.unwrap();
    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    let answer = runner.run_followup(task, TaskStatus::Failed).await.unwrap();
    assert_eq!(answer.status, TaskStatus::Failed);
    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Failed);
    let current_root = store.agent(task, failed_root.id).await.unwrap();
    assert_eq!(current_root.status, failed_root.status);
    assert_eq!(current_root.result, failed_root.result);
    let messages = store.chat_messages(task).await.unwrap();
    assert!(messages.iter().any(|m| m.kind == ChatKind::Reply && m.reply_to == Some(question.id) && m.content.contains("still incomplete")));
    assert!(!messages.iter().any(|m| m.kind == ChatKind::Delivery));
    assert!(!work.path().join("required.txt").exists());

    store.send_user_message(task, uuid::Uuid::new_v4(), "Now complete the original task.".into(), vec![], false, None).await.unwrap();
    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    assert_eq!(runner.run_followup(task, TaskStatus::Failed).await.unwrap().status, TaskStatus::Succeeded);
    assert_eq!(std::fs::read_to_string(work.path().join("required.txt")).unwrap(), "done");
}

#[tokio::test]
async fn malformed_delegation_is_repaired_without_spawning_unintended_children() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        json!({"step":"delegate","tasks":{"role":"executor"},"intent":"invalid shape"}),
        json!({"step":"delegate","tasks":[],"intent":"empty batch"}),
        delegate(vec![subtask("valid child", "executor", "write result.txt", &check_file("result.txt"))]),
        done(),
    ]);
    let worker = Script::new(vec![edit("result.txt", "done"), done()]);
    let (runner, store) = setup(&work, &db, root.clone(), worker, Script::new(vec![]), Arc::new(Quality)).await;
    let report = runner.run("Write result.txt".into()).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(store.agents(report.task_id).await.unwrap().iter().filter(|n| n.role == AgentRole::Executor).count(), 1);
    assert_eq!(std::fs::read_to_string(work.path().join("result.txt")).unwrap(), "done");
    assert_eq!(root.calls.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn paraphrasing_without_new_evidence_cannot_loop_semantic_review() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        edit("result.txt", "draft"),
        json!({"step":"done","summary":"First claim"}),
        json!({"step":"done","summary":"Second claim"}),
        json!({"step":"done","summary":"Third claim"}),
    ]);
    let quality = Script::new(vec![
        json!({"passed":false,"reason":"result.txt still contains a draft"}),
        json!({"passed":false,"reason":"the revised claim does not fix result.txt"}),
    ]);
    let (runner, store) = setup(&work, &db, root.clone(), root.clone(),
        root.clone(), quality.clone()).await;
    let report = run_checked_fixture(&runner, &store, "write the final result".into(), dod(&[]))
        .await.unwrap();
    assert_eq!(report.status, TaskStatus::Failed);
    assert_eq!(quality.calls.lock().unwrap().len(), 2);
    assert_eq!(store.list_decisions(report.task_id).await.unwrap().len(), 2);
}

#[tokio::test]
async fn finished_child_can_be_reassigned_with_same_identity_and_previous_work() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![subtask("first pass", "executor", "write first.txt", &check_file("first.txt"))]),
    ]);
    let worker = Arc::new(RepairingWorker {
        script: Script::new(vec![
            edit("first.txt","first completed"), done(),
            json!({"step":"read","file":"first.txt","intent":"verify previous work"}),
            edit("second.txt","second completed"), done(),
        ]),
        entered: Notify::new(), resume: Notify::new(),
    });
    let (runner, store) = setup(&work, &db, root.clone(), worker.clone(), Script::new(vec![]), Arc::new(Quality)).await;
    let task = runner.prepare("Complete both passes".into()).await.unwrap();
    let run = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), worker.entered.notified()).await.unwrap();
    let id = store.agents(task).await.unwrap().iter().find(|n| n.role == AgentRole::Executor).unwrap().id;
    let mut next = subtask("second pass","executor","read first.txt and write second.txt",&check_file("second.txt"));
    next["resume_agent"] = json!(id);
    root.actions.lock().unwrap().extend([delegate(vec![next]), done()]);
    worker.resume.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let nodes = store.agents(task).await.unwrap();
    assert_eq!(nodes.iter().filter(|node| node.role == AgentRole::Executor).count(), 1);
    assert_eq!(nodes.iter().find(|node|node.role == AgentRole::Executor).unwrap().id,id);
    assert_eq!(std::fs::read_to_string(work.path().join("first.txt")).unwrap(),"first completed");
    assert_eq!(std::fs::read_to_string(work.path().join("second.txt")).unwrap(),"second completed");
    let calls = worker.script.calls.lock().unwrap();
    assert!(calls[2].messages.iter().any(|message| message.content.contains("Prior outcome:")));
    assert!(calls[2].response_input().starts_with(&calls[1].response_input()));
    // Structured edit observations intentionally omit the file contents; the
    // old prompt prefix plus the original file must survive reassignment.
    assert!(calls[3].messages.iter().any(|m| m.content.contains("first completed")));
}

// Wait on the actual supervisor turn, not on an unsolicited chat reply.
async fn wait_for_supervision(store: &Store, task: TaskId) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !store.events_after(task, EventSeq(0)).await.unwrap().iter().any(|event| matches!(
            &event.kind, EventKind::RoleActivity {
                role: AgentRole::Assistant, status: RoleStatus::Completed, summary, ..
            } if summary == "委派期间执行步骤"
        )) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("the supervisor must react before the sibling returns");
}

#[tokio::test]
async fn terminal_child_failure_wakes_parent_while_unaffected_sibling_runs() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![
            subtask("failed child", "executor", "write repaired.txt", &check_file("repaired.txt")),
            subtask("independent sibling", "technical", "write sibling.txt", &check_file("sibling.txt")),
        ]),
        edit("repaired.txt", "repaired by parent"),
        json!({"reply":"Recovered the missing work without restarting the sibling.","handoffs":[]}),
        done(),
    ]);
    let failed = Script::new(vec![done(), done()]);
    let sibling = Arc::new(RepairingWorker {
        script: Script::new(vec![edit("sibling.txt", "independent work"), done()]),
        entered: Notify::new(),
        resume: Notify::new(),
    });
    let (runner, store) = setup(&work, &db, root.clone(), failed, sibling.clone(), Arc::new(Quality)).await;
    let task = runner.prepare("Write both required files".into()).await.unwrap();
    let run = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), sibling.entered.notified()).await.unwrap();
    wait_for_supervision(&store, task).await;
    assert!(!run.is_finished());
    assert_eq!(std::fs::read_to_string(work.path().join("repaired.txt")).unwrap(), "repaired by parent");
    assert!(!work.path().join("sibling.txt").exists());
    sibling.resume.notify_one();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap().status, TaskStatus::Succeeded);
    assert_eq!(std::fs::read_to_string(work.path().join("sibling.txt")).unwrap(), "independent work");
    {
        let calls = root.calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert!(calls[1].messages.iter().any(|m| m.content.contains("supervise_during_delegation")
            && m.content.contains("failed child") && m.content.contains("缺少可核实的结果")));
    }
    assert_eq!(sibling.script.calls.lock().unwrap().len(), 2);
    let transcript = store.chat_messages(task).await.unwrap();
    assert!(transcript.iter().all(|m| m.sender != ChatSender::User));
    assert!(!transcript.iter().any(|m| m.content.contains("Recovered the missing work")));
}

fn interruptible_shell(workspace: &std::path::Path) -> &'static str {
    if cfg!(windows) {
        std::fs::write(
            workspace.join("interrupt.cmd"),
            "@echo off\r\necho started>>dispatch-log\r\n:wait\r\nping -n 2 127.0.0.1 > nul\r\ngoto wait\r\n",
        ).unwrap();
        "interrupt.cmd"
    } else {
        "echo started >> dispatch-log; while :; do sleep 0.05; done"
    }
}

#[tokio::test]
async fn continuation_restores_executor_input_after_interrupted_shell() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let command = interruptible_shell(work.path());
    let before = Script::new(vec![
        edit("prepared.txt", "completed prerequisite"),
        json!({"step":"run","command":command,"intent":"start the test operation"}),
    ]);
    let (runner, store) = setup(&work, &db, before.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    let task = runner.prepare("Prepare and run the fixture".into()).await.unwrap();
    store.send_user_message(task, uuid::Uuid::new_v4(), "Preserve the prepared file".into(), vec![], false, None).await.unwrap();
    store.role_message(task, AgentId::new(), vec![], ChatKind::Tool,
        "Private observation from another role".into(), None).await.unwrap();
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    let log = work.path().join("dispatch-log");
    tokio::time::timeout(Duration::from_secs(5), async {
        while std::fs::read_to_string(&log).unwrap_or_default().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    drop(store);

    let after = Script::new(vec![
        json!({"step":"read","file":"dispatch-log","intent":"verify the actual interruption outcome"}),
        done(),
    ]);
    let (runner, store) = setup(&work, &db, after.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 1);
    assert!(store.resume_submitted_task(TaskId::new(), "continue", task).await.unwrap());
    assert_eq!(runner.run_continued(task).await.unwrap().status, TaskStatus::Succeeded);
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().collect::<Vec<_>>(), ["started"]);
    assert_eq!(std::fs::read_to_string(work.path().join("prepared.txt")).unwrap(), "completed prerequisite");

    let before = before.calls.lock().unwrap();
    let after = after.calls.lock().unwrap();
    let original_step = before[1].messages.iter().find(|message| message.content.starts_with("step 1: ")).unwrap();
    let resumed_step = after[0].messages.iter().find(|message| message.content.starts_with("step 1: ")).unwrap();
    assert_eq!(serde_json::to_value(original_step).unwrap(), serde_json::to_value(resumed_step).unwrap());
    let resumed_input = after[0].messages.iter().map(|message| message.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(resumed_input.contains("Preserve the prepared file"));
    assert!(resumed_input.contains(command));
    assert!(resumed_input.contains("No completed result was saved"));
    assert!(resumed_input.contains("Check its actual outcome"));
    assert!(!resumed_input.contains("Recovery history (oldest first"));
    assert!(!resumed_input.contains("Private observation from another role"));
    assert!(after[1].messages.iter().any(|message| message.content.starts_with("step 2: ") && message.content.contains("verify the actual interruption outcome")));
}

#[tokio::test]
async fn interrupted_waiting_request_is_answered_once_across_the_linked_reply_commit() {
    for linked in [false, true] {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        let root = Script::new(vec![
            delegate(vec![subtask("optional", "executor", "inspect trace", SUCCESS_COMMAND)]),
            json!({"step":"done","summary":"PREVIOUS_STATUS_ANSWER"}),
        ]);
        let worker = Arc::new(RepairingWorker {
            script: Script::new(vec![verify(SUCCESS_COMMAND), done()]),
            entered: Notify::new(), resume: Notify::new(),
        });
        let (runner, store) = setup(&work, &db, root, worker.clone(), Script::new(vec![]), Arc::new(Quality)).await;
        let task = runner.prepare("Check progress; report if the optional trace stops.".into()).await.unwrap();
        let assistant = store.agents(task).await.unwrap()[0].id;
        let running = tokio::spawn(async move { runner.run_prepared(task).await });
        tokio::time::timeout(Duration::from_secs(5), worker.entered.notified()).await.unwrap();
        let pool = sqlx::SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new().filename(db.path().join("test.db")),
        ).await.unwrap();
        let interrupt = if linked {
            "CREATE TRIGGER interrupted BEFORE UPDATE OF body ON context_state
             WHEN NEW.stream='executor' AND EXISTS (SELECT 1 FROM chat_messages
                WHERE kind='reply' AND reply_to IS NOT NULL AND sender_role=NEW.agent_id)
             BEGIN SELECT RAISE(ABORT, 'interrupt waiting reply'); END"
        } else {
            "CREATE TRIGGER interrupted BEFORE INSERT ON events
             WHEN NEW.kind_type='role_activity' AND json_extract(NEW.kind_json,'$.summary')='委派期间执行步骤'
             BEGIN SELECT RAISE(ABORT, 'interrupt waiting reply'); END"
        };
        sqlx::query(interrupt).execute(&pool).await.unwrap();
        let question = store.send_user_message(task, uuid::Uuid::new_v4(), "Where is the trace?".into(),
            vec![assistant], false, None).await.unwrap();
        let error = tokio::time::timeout(Duration::from_secs(5), running).await.unwrap().unwrap().unwrap_err();
        assert!(error.to_string().contains("interrupt waiting reply"), "{error}");
        sqlx::query("DROP TRIGGER interrupted").execute(&pool).await.unwrap();
        let previous = store.chat_messages(task).await.unwrap();
        assert_eq!(previous.iter().filter(|m| m.reply_to == Some(question.id)).count(), usize::from(linked));
        let answer = if linked { "Trace stopped." } else { "Trace stopped. CURRENT_STATUS_ANSWER" };
        let after = Script::new(vec![json!({"step":"reply","summary":answer})]);
        let (runner, store) = setup(&work, &db, after.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
        assert!(store.resume_submitted_task(TaskId::new(), "resume", task).await.unwrap());
        assert_eq!(runner.run_continued(task).await.unwrap().status, TaskStatus::Succeeded);
        let messages = store.chat_messages(task).await.unwrap();
        let question = messages.iter().find(|m| m.id == question.id).unwrap();
        assert_eq!(question.deliveries[0].status, DeliveryStatus::Delivered);
        assert_eq!(messages.iter().filter(|m| m.content.contains("_STATUS_ANSWER")).count(), 1);
        assert_eq!(messages.iter().filter(|m| m.kind == ChatKind::Delivery && m.content == answer).count(), 1);
        let calls = after.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let input = &calls[0].messages;
        assert!(input.iter().any(|m| m.content.contains("Where is the trace?")));
        let replied = input.iter().any(|m| m.content.contains("PREVIOUS_STATUS_ANSWER")
            && m.content.contains(&question.id.to_string()));
        assert_eq!(replied, linked, "the current delivery state must reach the new decision");
    }
}

#[tokio::test]
async fn continuation_restores_waiting_shell_and_active_delegation() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let command = interruptible_shell(work.path());
    let mut assignment = delegate(vec![subtask(
        "blocked worker", "executor", "write child.txt", &check_file("child.txt"),
    )]);
    assignment["intent"] = json!("delegate the independent child file");
    let before = Script::new(vec![
        assignment,
        edit("waiting-prepared.txt", "completed while waiting"),
        json!({"step":"run","command":command,"intent":"start the waiting shell operation"}),
    ]);
    let worker = Arc::new(RepairingWorker {
        script: Script::new(vec![edit("child.txt", "done"), done()]),
        entered: Notify::new(),
        resume: Notify::new(),
    });
    let (runner, store) = setup(&work, &db, before, worker.clone(), Script::new(vec![]), Arc::new(Quality)).await;
    let task = runner.prepare("Deliver the child file and handle follow-ups".into()).await.unwrap();
    let assistant = store.agents(task).await.unwrap()[0].id;
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), worker.entered.notified()).await.unwrap();
    store.send_user_message(task, uuid::Uuid::new_v4(), "Start the waiting operation".into(),
        vec![assistant], false, None).await.unwrap();
    let log = work.path().join("dispatch-log");
    tokio::time::timeout(Duration::from_secs(5), async {
        while std::fs::read_to_string(&log).unwrap_or_default().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    drop(store);

    let after = Script::new(vec![
        json!({"step":"read","file":"dispatch-log","intent":"inspect the interrupted waiting shell"}),
        json!({"step":"blocked","reason":"The independent child did not finish"}),
    ]);
    let (runner, store) = setup(&work, &db, after.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 1);
    assert!(store.resume_submitted_task(TaskId::new(), "continue", task).await.unwrap());
    assert_eq!(runner.run_continued(task).await.unwrap().status, TaskStatus::Halted);
    let calls = after.calls.lock().unwrap();
    let recovery = calls[0].messages.iter().find(|message| message.content.contains("Interrupted action")).unwrap();
    for expected in ["delegate 1 tasks; intent: delegate the independent child file", "While waiting for delegation: shell command", command, "start the waiting shell operation", "No completed result was saved", "Check its actual outcome"] {
        assert!(recovery.content.contains(expected), "missing {expected}: {}", recovery.content);
    }
    assert!(calls[0].messages.iter().any(|message| message.content.starts_with("step 2: ")
        && message.content.contains("wrote") && message.content.contains("waiting-prepared.txt")));
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().collect::<Vec<_>>(), ["started"]);
}

#[tokio::test]
async fn continuation_without_state_uses_only_visible_role_history_and_shell_event() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let assistant = Script::new(vec![done()]);
    let (runner, store) = setup(&work, &db, assistant.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    let task = runner.prepare("Original request".into()).await.unwrap();
    let root = store.agents(task).await.unwrap()[0].id;
    let other = AgentId::new();
    store.put_agent(&AgentNode {
        id: other, task_id: task, parent_id: Some(root), role: AgentRole::Executor,
        model_binding: None, title: "Other member".into(), instruction: String::new(),
        verification: None, status: AgentStatus::Cancelled, wait_reason: None, wait_target: None,
        result: String::new(),
    }).await.unwrap();
    store.send_user_message(task, uuid::Uuid::new_v4(), "Earlier addressed correction".into(), vec![], false, None).await.unwrap();
    store.role_message(task, root, vec![], ChatKind::Delivery, "Previous accepted delivery".into(), None).await.unwrap();
    store.role_message(task, root, vec![], ChatKind::Tool, "Completed prerequisite observation".into(), None).await.unwrap();
    store.submit_user_message(polaris_runtime::chat::UserMessage {
        task, id: uuid::Uuid::new_v4(), content: "Unrelated private request".into(),
        recipients: vec![other], broadcast: false, confirmation: None, private: true,
        quote: None, images: vec![],
        files: Vec::new(),
    }).await.unwrap();
    let shell = |command: &str, exit_code| EventKind::ToolCall(ToolCall {
        tool: "run".into(), command: Some(command.into()), file: None, lines_changed: None,
        exit_code, timeout: None, error: None, required: None,
    });
    for (seq, agent, kind) in [
        (64, root, shell("detached-restart-fixture", Some(0))),
        (65, root, EventKind::RoleActivity { role: AgentRole::Assistant, status: RoleStatus::Running,
            model: "fixture".into(), model_binding: None, summary: "Next step".into(), input_tokens: 0,
            output_tokens: 0, cached_input_tokens: None }),
        (66, other, shell("unrelated-private-command", None)),
    ] {
        store.append_event(&Event {
            seq: EventSeq(seq), task_id: task, agent_id: Some(agent), timestamp: chrono::Utc::now(),
            kind, executor_intent: None,
        }).await.unwrap();
    }
    store.finish_task_and_pending_chat(task, TaskStatus::Aborted).await.unwrap();
    assert!(store.resume_submitted_task(TaskId::new(), "continue", task).await.unwrap());
    assert_eq!(runner.run_continued(task).await.unwrap().status, TaskStatus::Succeeded);
    let calls = assistant.calls.lock().unwrap();
    let input = calls[0].messages.iter().map(|message| message.content.as_str()).collect::<Vec<_>>().join("\n");
    for expected in ["Earlier addressed correction", "Previous accepted delivery", "Completed prerequisite observation", "detached-restart-fixture", "recorded exit code describes the shell only", "Check the actual outcome"] {
        assert!(input.contains(expected), "missing {expected}: {input}");
    }
    assert_eq!(input.matches("Earlier addressed correction").count(), 1);
    assert!(!input.contains("Unrelated private request"));
    assert!(!input.contains("unrelated-private-command"));
    assert!(!work.path().join("detached-restart-fixture").exists());
}

#[tokio::test]
async fn concrete_external_blocker_pauses_instead_of_repeating_and_can_continue() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        edit("prepared.txt","completed prerequisite"),
        json!({"step":"blocked","reason":"External authorization was denied; resume after it is available."}),
        json!({"step":"read","file":"prepared.txt","intent":"preserve completed prerequisite"}),
        edit("final.txt","done"),done(),
    ]);
    let (runner,store)=setup(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),Arc::new(Quality)).await;
    let task=runner.prepare("Prepare the work and complete delivery".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status,TaskStatus::Halted);
    assert_eq!(root.calls.lock().unwrap().len(),2);
    assert!(!work.path().join("final.txt").exists());
    let node=store.agents(task).await.unwrap().into_iter().find(|n|n.role==AgentRole::Assistant).unwrap();
    assert!(node.result.contains("External authorization"));
    assert!(!store.chat_messages(task).await.unwrap().iter().any(|m|m.kind==ChatKind::Delivery));
    assert!(store.resume_submitted_task(TaskId::new(),"resume blocker",task).await.unwrap());
    assert_eq!(runner.run_continued(task).await.unwrap().status,TaskStatus::Succeeded);
    assert_eq!(std::fs::read_to_string(work.path().join("prepared.txt")).unwrap(),"completed prerequisite");
    assert_eq!(std::fs::read_to_string(work.path().join("final.txt")).unwrap(),"done");
    let calls=root.calls.lock().unwrap();
    assert_eq!(calls.len(),5);
    assert!(calls[2].messages.iter().any(|m|m.content.contains("External authorization")));
}

#[tokio::test]
async fn silent_child_wakes_parent_once_without_periodic_model_polling() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let mut assignment = delegate(vec![subtask("slow child", "executor", "write output.txt", &check_file("output.txt"))]);
    assignment["review_criteria"] = json!(["Verify the final file"]);
    assignment["review_reasoning_effort"] = json!("high");
    let root = Script::new(vec![
        assignment,
        json!({"step":"done","summary":"UNREVIEWED_WATCHDOG_RESULT",
            "review_criteria":["Unrelated watchdog preference"],"review_reasoning_effort":"low"}),
        done(),
    ]);
    let worker = Arc::new(RepairingWorker {
        script: Script::new(vec![edit("output.txt","done"),done()]),
        entered: Notify::new(), resume: Notify::new(),
    });
    let quality = Script::new(vec![json!({"passed":true,"reason":"File verified"}); 2]);
    let (runner,store)=setup(&work,&db,root.clone(),worker.clone(),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Write output.txt".into()).await.unwrap();
    let run=tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5),worker.entered.notified()).await.unwrap();
    // Advance only the watchdog clock, not the real execution budget.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(110)).await;
    tokio::time::resume();
    wait_for_supervision(&store, task).await;
    assert_eq!(root.calls.lock().unwrap().len(),2);
    assert!(!run.is_finished());
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(120)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(root.calls.lock().unwrap().len(),2,"same quiet period must not repeat");
    worker.resume.notify_one();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap().status,TaskStatus::Succeeded);
    assert!(!store.chat_messages(task).await.unwrap().iter()
        .any(|m| m.content.contains("UNREVIEWED_WATCHDOG_RESULT")));
    let calls=root.calls.lock().unwrap();
    assert_eq!(calls.len(),3);
    assert!(calls[1].messages.iter().any(|m|m.content.contains("quiet_children")&&m.content.contains("quiet_seconds")));
    let reviews = quality.calls.lock().unwrap();
    let assignment = reviews.last().unwrap();
    let evidence: Value = serde_json::from_str(&assignment.messages.last().unwrap().content).unwrap();
    assert_eq!(evidence["dod"]["criteria"], json!(["Verify the final file"]));
    assert_eq!(assignment.model.effort.as_str(), "high");
}

#[derive(Default)]
struct BlockingQuality {
    entered: Notify,
    release: Notify,
    calls: AtomicUsize,
}

#[async_trait]
impl LlmClient for BlockingQuality {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Quality.complete(request).await
    }
}

#[tokio::test]
async fn child_in_review_is_not_stalled_and_does_not_hide_sibling_or_user() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![
            subtask("reviewed", "executor", "write ready.txt", &check_file("ready.txt")),
            subtask("working", "technical", "write busy.txt", &check_file("busy.txt")),
        ]),
        json!({"reply":"Quiet warning handled","handoffs":[]}),
        json!({"reply":"The second file is in progress","handoffs":[]}),
        done(),
    ]);
    let worker = Script::new(vec![edit("ready.txt", "done"), done()]);
    let working = Arc::new(RepairingWorker {
        script: Script::new(vec![edit("busy.txt", "done"), done()]),
        entered: Notify::new(),
        resume: Notify::new(),
    });
    let quality = Arc::new(BlockingQuality::default());
    let supervising = Arc::new(RepairingWorker {
        script: root.clone(), entered: Notify::new(), resume: Notify::new(),
    });
    let (runner, store) = setup(
        &work, &db, supervising.clone(), worker, working.clone(), quality.clone(),
    ).await;
    let mut settings = store.load_app_settings().await.unwrap();
    settings.tuning.child_idle_secs = 5;
    store.save_app_settings(&settings).await.unwrap();
    let task = runner.prepare("Write ready.txt and busy.txt".into()).await.unwrap();
    let assistant = store.agents(task).await.unwrap()[0].id;
    let mut run = tokio::spawn(async move { runner.run_prepared(task).await });
    // Both roles must reach their gates before advancing the watchdog. Setup
    // (including the real file check) is bounded by the runner's wall budget.
    tokio::select! {
        _ = async { tokio::join!(working.entered.notified(), quality.entered.notified()) } => {}
        result = &mut run => panic!("run ended before worker and reviewer were ready: {result:?}"),
    }
    let timeout = Duration::from_secs(5);
    let busy = store.agents(task).await.unwrap().into_iter()
        .find(|node| node.title == "working").unwrap().id;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(7)).await;
    tokio::time::resume();
    tokio::time::timeout(timeout, supervising.entered.notified()).await
        .expect("the active sibling should reach the configured deadline");
    // A real request arriving during a watchdog decision must get its own
    // linked reply, without being consumed by the unrelated observation.
    let message = store.send_user_message(task, uuid::Uuid::new_v4(),
        "What is the progress?".into(), vec![assistant], false, None).await.unwrap();
    supervising.resume.notify_one();
    tokio::time::timeout(timeout, async {
        while !store.chat_messages(task).await.unwrap().iter()
            .any(|m| m.reply_to == Some(message.id) && m.content.contains("second file"))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("the user must get a reply before review finishes");
    assert!(!store.chat_messages(task).await.unwrap().iter()
        .any(|m| m.content.contains("Quiet warning handled")));
    {
        let calls = root.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        let warning = calls[1].messages.iter()
            .filter_map(|m| serde_json::from_str::<Value>(&m.content).ok())
            .find(|m| m["type"] == "supervise_during_delegation").unwrap();
        let quiet = warning["quiet_children"].as_array().unwrap();
        assert_eq!(quiet.len(), 1);
        assert_eq!(quiet[0]["id"], json!(busy));
        assert!(quiet[0]["quiet_seconds"].as_u64().unwrap() >= 5);
    }
    assert!(!run.is_finished());
    quality.release.notify_one();
    working.resume.notify_one();
    let report = tokio::time::timeout(timeout, run).await.unwrap().unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(root.calls.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn successful_checks_are_not_rerun_for_new_read_only_review_evidence() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git").args(["init","-q"]).current_dir(work.path()).status().unwrap().success());
    let command=if cfg!(windows) {"echo x>>.git\\check-counter"} else {"printf x >> .git/check-counter"};
    let root=Script::new(vec![
        edit("result.txt","done"), verify(command), done(),
        json!({"step":"read","file":"result.txt","intent":"Show the reviewer the actual contents"}),
        done(),
    ]);
    let quality=Script::new(vec![
        json!({"passed":false,"reason":"Read the actual result so the review can verify it."}),
        json!({"passed":true,"reason":"File contents and passing check verified."}),
    ]);
    let (runner,store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let result=run_checked_fixture(&runner,&store,"Write result.txt".into(),dod(&[command])).await.unwrap();
    assert_eq!(result.status,TaskStatus::Succeeded);
    assert_eq!(quality.calls.lock().unwrap().len(),2);
    assert_eq!(std::fs::read_to_string(work.path().join(".git/check-counter")).unwrap().trim(),"x",
        "a semantic review of new read-only evidence must reuse the already successful check");
}

#[tokio::test]
async fn successful_checks_are_invalidated_after_a_real_edit() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git").args(["init","-q"]).current_dir(work.path()).status().unwrap().success());
    let command=if cfg!(windows) {"echo x>>.git\\check-counter"} else {"printf x >> .git/check-counter"};
    let root=Script::new(vec![edit("result.txt","draft"),verify(command),done(),
        edit("result.txt","done"),verify(&check_file("result.txt")),done()]);
    let quality=Script::new(vec![
        json!({"passed":false,"reason":"Replace the draft."}),
        json!({"passed":true,"reason":"Final content verified."}),
    ]);
    let (runner,store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let result=run_checked_fixture(&runner,&store,"Write the final result".into(),dod(&[command])).await.unwrap();
    assert_eq!(result.status,TaskStatus::Succeeded);
    let marker=std::fs::read_to_string(work.path().join(".git/check-counter")).unwrap();
    assert_eq!(marker.matches('x').count(),1,"review must never replay a stale check");
    let outcome = result.verification.unwrap();
    assert_eq!(outcome.missing_checks, [command]);
    assert_eq!(outcome.check_results[0].command, check_file("result.txt"));
    let calls = quality.calls.lock().unwrap();
    let latest: Value = serde_json::from_str(&calls[1].messages.last().unwrap().content).unwrap();
    assert_eq!(latest["checks_without_current_receipt"], json!([command]));
}

#[tokio::test]
async fn stopping_parent_preserves_unmerged_worker_changes_and_recovery_path() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let root=Script::new(vec![delegate(vec![subtask("partial work","executor","write partial.txt",SUCCESS_COMMAND)])]);
    let worker=Arc::new(RepairingWorker {
        script:Script::new(vec![edit("partial.txt","valuable unmerged work"),done()]),
        entered:Notify::new(),resume:Notify::new(),
    });
    let (runner,store)=setup(&work,&db,root,worker.clone(),Script::new(vec![]),Arc::new(Quality)).await;
    let task=runner.prepare("Write partial work".into()).await.unwrap();
    let cancel=runner.cancel_handle();
    let run=tokio::spawn(async move {runner.run_prepared(task).await});
    tokio::time::timeout(Duration::from_secs(5),worker.entered.notified()).await.unwrap();
    cancel.cancel();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap().status,TaskStatus::Aborted);
    let child=store.agents(task).await.unwrap().into_iter().find(|n|n.role==AgentRole::Executor).unwrap();
    assert_eq!(child.status,AgentStatus::Cancelled);
    let recovery=std::path::Path::new(child.result.split_once("工作副本：").unwrap().1.trim());
    assert_eq!(std::fs::read_to_string(recovery.join("partial.txt")).unwrap(),"valuable unmerged work");
    assert!(!work.path().join("partial.txt").exists());
    std::fs::remove_dir_all(recovery).unwrap();
}

// A root has no explicit verification form, but an empty diff does not
// exempt a claimed action from independent semantic verification.
#[tokio::test]
async fn unexecuted_write_is_rejected_even_without_a_root_contract() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![done(), done()]);
    let quality = Script::new(vec![json!({"passed":false,"reason":"The required file was never created or verified."})]);
    let (runner, store) = setup(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Create required.txt containing verified, then verify it exists.".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Failed);
    assert!(!work.path().join("required.txt").exists());
    assert_eq!(root.calls.lock().unwrap().len(),2);
    {
        let calls=quality.calls.lock().unwrap();
        assert_eq!(calls.len(),1);
        let submission:Value=serde_json::from_str(&calls[0].messages[0].content).unwrap();
        assert!(submission["goal"].as_str().unwrap().contains("Create required.txt"));
        assert!(submission["workspace_evidence"].is_null());
        assert!(submission["new_execution_events"].as_array().unwrap().is_empty());
    }
    assert!(!store.chat_messages(task).await.unwrap().iter().any(|m|m.kind==ChatKind::Delivery));
}

#[tokio::test]
async fn addressed_active_child_request_is_verified_and_delivered_only_after_merge() {
    struct Child {
        entered: Notify,
        release: Notify,
        calls: AtomicUsize,
        reply_calls: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for Child {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse,LlmError> {
            if request.system.as_deref().unwrap_or_default().contains("writing a chat reply") {
                self.reply_calls.fetch_add(1,Ordering::SeqCst);
                return Ok(response(json!({"reply":"I will perform the requested write.","handoffs":[]})));
            }
            let n=self.calls.fetch_add(1,Ordering::SeqCst);
            match n {
                0 => {self.entered.notify_one();self.release.notified().await;Ok(response(edit("original.txt","original work")))}
                1 => {assert!(request.messages.iter().any(|m|m.content.contains("additional.txt")));Ok(response(done()))}
                2 => Ok(response(edit("additional.txt","verified"))),
                3 => Ok(response(json!({"step":"read","file":"additional.txt","intent":"verify the requested contents"}))),
                4 => Ok(response(done())),
                _ => panic!("unexpected child execution call {n}"),
            }
        }
    }
    #[derive(Default)]
    struct Review(AtomicUsize);
    #[async_trait]
    impl LlmClient for Review {
        async fn complete(&self, req:LlmRequest)->Result<LlmResponse,LlmError>{
            let last:Value=serde_json::from_str(&req.messages.last().unwrap().content).unwrap();
            let combined=serde_json::to_string(&req.messages).unwrap();
            if combined.contains("Also create additional.txt") {
                self.0.fetch_add(1,Ordering::SeqCst);
                if !last["workspace_evidence"].as_str().unwrap_or("").contains("additional.txt") {
                    return Ok(response(json!({"passed":false,"reason":"The additional addressed write is not present in the verified workspace."})));
                }
            }
            Ok(response(json!({"passed":true,"reason":"Actual scoped evidence reviewed."})))
        }
    }
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let root=Script::new(vec![delegate(vec![subtask("worker","executor","write original.txt",&check_file("original.txt"))]),done()]);
    let child=Arc::new(Child{entered:Notify::new(),release:Notify::new(),calls:AtomicUsize::new(0),reply_calls:AtomicUsize::new(0)});
    let quality=Arc::new(Review::default());
    let (runner,store)=setup(&work,&db,root,child.clone(),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Write original.txt and complete added user requests.".into()).await.unwrap();
    let run=tokio::spawn(async move{runner.run_prepared(task).await});
    tokio::time::timeout(Duration::from_secs(5),child.entered.notified()).await.unwrap();
    let worker=store.agents(task).await.unwrap().into_iter().find(|n|n.role==AgentRole::Executor).unwrap();
    let msg=store.send_user_message(task,uuid::Uuid::new_v4(),"Also create additional.txt containing verified and read it back.".into(),vec![worker.id],false,None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(child.reply_calls.load(Ordering::SeqCst),0);
    let messages=store.chat_messages(task).await.unwrap();
    assert_ne!(messages.iter().find(|m|m.id==msg.id).unwrap().deliveries[0].status,DeliveryStatus::Delivered);
    assert!(!work.path().join("additional.txt").exists());
    child.release.notify_one();
    let report=tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    assert_eq!(std::fs::read_to_string(work.path().join("additional.txt")).unwrap(),"verified");
    assert_eq!(child.calls.load(Ordering::SeqCst),5);
    assert_eq!(child.reply_calls.load(Ordering::SeqCst),0);
    assert_eq!(quality.0.load(Ordering::SeqCst),2);
    assert_eq!(store.chat_messages(task).await.unwrap().iter().find(|m|m.id==msg.id).unwrap().deliveries[0].status,DeliveryStatus::Delivered);
}

#[tokio::test]
async fn failed_child_does_not_acknowledge_unexecuted_request_after_exit() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let root=Script::new(vec![
        delegate(vec![subtask("worker","executor","write original.txt",&check_file("original.txt"))]),
        done(),done(),
    ]);
    let child=Arc::new(RepairingWorker {
        script:Script::new(vec![edit("original.txt","original work"),json!({"step":"blocked","reason":"Cannot complete the requested additional operation."})]),
        entered:Notify::new(),resume:Notify::new(),
    });
    let (runner,store)=setup(&work,&db,root,child.clone(),Script::new(vec![]),Arc::new(Quality)).await;
    let task=runner.prepare("Complete original and addressed work.".into()).await.unwrap();
    let run=tokio::spawn(async move{runner.run_prepared(task).await});
    tokio::time::timeout(Duration::from_secs(5),child.entered.notified()).await.unwrap();
    let worker=store.agents(task).await.unwrap().into_iter().find(|n|n.role==AgentRole::Executor).unwrap();
    let msg=store.send_user_message(task,uuid::Uuid::new_v4(),"Also write additional.txt".into(),vec![worker.id],false,None).await.unwrap();
    child.resume.notify_one();
    let report=tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap();
    assert_ne!(report.status,TaskStatus::Succeeded);
    assert!(!work.path().join("additional.txt").exists());
    assert_eq!(store.chat_messages(task).await.unwrap().iter().find(|m|m.id==msg.id).unwrap().deliveries[0].status,DeliveryStatus::Interrupted);
    assert!(!child.script.calls.lock().unwrap().iter().any(|r|r.system.as_deref().unwrap_or_default().contains("writing a chat reply")));
}

#[tokio::test]
async fn targeted_design_discussion_does_not_create_quality_roles_or_repeat_old_goal() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        json!({"step":"reply","summary":"打开任务直接进入助理会话。"}),
        json!({"step":"reply","summary":"群聊保留交流和执行状态，执行记录按角色折叠。"}),
        json!({"step":"reply","summary":"点击角色展开他的执行记录，保持群聊原位置。"}),
    ]);
    let quality = Script::new(vec![]);
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
    let task = runner.prepare("讨论任务入口是否应默认进入助理会话".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);
    for (request, expected) in [
        ("群聊不能只留交流，要能看执行状态", "群聊保留交流和执行状态，执行记录按角色折叠。"),
        ("这部分呢？", "点击角色展开他的执行记录，保持群聊原位置。"),
    ] {
        let message = store.send_user_message(task, uuid::Uuid::new_v4(), request.into(), vec![], false, None).await.unwrap();
        let report = runner.run_followup(task, TaskStatus::Succeeded).await.unwrap();
        assert_eq!(report.status, TaskStatus::Succeeded);
        assert!(report.verification.is_none());
        assert!(store.chat_messages(task).await.unwrap().iter().any(|m| m.reply_to == Some(message.id) && m.content == expected));
    }
    assert!(quality.calls.lock().unwrap().is_empty());
    assert!(store.agents(task).await.unwrap().iter().all(|n| n.role != AgentRole::QualityGate));
    assert_eq!(root.calls.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn reply_does_not_waive_verification_of_a_full_file_write() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![edit("result.txt", "done"), json!({"step":"reply","summary":"verified completion"})]);
    let quality = Script::new(vec![json!({"passed":true,"reason":"The actual write is present."})]);
    let (runner, store) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
    let task = runner.prepare("Write result.txt".into()).await.unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(report.verification.unwrap().passed);
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
    assert!(store.chat_messages(task).await.unwrap().iter().any(|m| m.kind == ChatKind::Delivery && m.content == "verified completion"));
}

#[tokio::test]
async fn review_of_new_action_does_not_reopen_accepted_original_goal() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![json!({"step":"reply","summary":"Accepted unrelated navigation design"}), edit("layout.txt", "role list"), done()]);
    let quality = Script::new(vec![json!({"passed":true,"reason":"Reviewed current change only."})]);
    let (runner, store) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
    let task = runner.prepare("Discuss navigation ORIGINAL_SCOPE_MARKER".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);
    store.send_user_message(task, uuid::Uuid::new_v4(), "Implement the role list CURRENT_SCOPE_MARKER".into(), vec![], false, None).await.unwrap();
    let report = runner.run_followup(task, TaskStatus::Succeeded).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let calls = quality.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let request: Value = serde_json::from_str(&calls[0].messages[0].content).unwrap();
    let goal = request["goal"].as_str().unwrap();
    assert!(goal.contains("CURRENT_SCOPE_MARKER"));
    assert!(!goal.contains("ORIGINAL_SCOPE_MARKER"));
}

#[tokio::test]
async fn delivery_uses_the_configured_file_count_and_corrects_invalid_submissions() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let count = FileSettings::default().max_files as usize;
    let files: Vec<_> = (0..=count).map(|i| format!("item-{i}.txt")).collect();
    for name in &files {
        std::fs::write(work.path().join(name), "content").unwrap();
    }
    let root = Script::new(vec![
        json!({"step":"done","summary":"Wrong action","files":files}),
        json!({"step":"deliver","summary":"Too many files","files":files}),
        json!({"step":"deliver","summary":"Requested files","files":&files[..count]}),
    ]);
    let (runner, store) = setup(
        &work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), Script::new(vec![]),
    ).await;
    let report = runner.run("Attach the requested files".into()).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let messages = store.chat_messages(report.task_id).await.unwrap();
    let deliveries: Vec<_> = messages.iter().filter(|m| m.kind == ChatKind::Delivery).collect();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].content, "Requested files");
    assert_eq!(deliveries[0].artifacts.len(), count);
    let calls = root.calls.lock().unwrap();
    assert!(calls[1].messages.iter().any(|m| m.content.contains("Use deliver with summary and files")));
    assert!(calls[2].messages.iter().any(|m| m.content.contains(&format!("between 1 and {count} files"))));
}

#[tokio::test]
async fn artifact_delivery_is_validated_and_survives_source_deletion() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let bytes = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC").unwrap();
    std::fs::write(work.path().join("concept.png"), &bytes).unwrap();
    std::fs::write(work.path().join("corrupt.png"), b"not a png").unwrap();
    let root = Script::new(vec![
        json!({"step":"deliver","summary":"Invalid image","files":["corrupt.png"]}),
        json!({"step":"deliver","summary":"Here is the concept image","files":["concept.png"]}),
    ]);
    let quality = Script::new(vec![]);
    let (runner, store) = setup(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Show the concept image".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    assert!(report.verification.is_none());
    assert!(quality.calls.lock().unwrap().is_empty());
    let messages=store.chat_messages(task).await.unwrap();
    let delivery=messages.iter().find(|m|m.kind==ChatKind::Delivery).unwrap();
    assert_eq!(delivery.content,"Here is the concept image");
    assert_eq!(delivery.artifacts.len(),1);
    let artifact=&delivery.artifacts[0];
    assert_eq!(artifact.mime,"image/png");
    assert_eq!(artifact.size_bytes as usize,bytes.len());
    std::fs::remove_file(work.path().join("concept.png")).unwrap();
    let (data,eof)=store.artifact_chunk(task,artifact.id,0).await.unwrap();
    assert!(eof);
    assert_eq!(STANDARD.decode(data).unwrap(),bytes);
    let other=runner.prepare("Unrelated task".into()).await.unwrap();
    assert!(store.artifact_chunk(other,artifact.id,0).await.is_err());
    assert!(store.artifact_chunk(task,artifact.id,artifact.size_bytes).await.is_err());
}

#[tokio::test]
async fn native_image_tool_delivers_actual_bytes_with_independent_quality_gate() {
    struct Visual(AtomicUsize);
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
    #[async_trait]
    impl LlmClient for Visual {
        fn supports_image_generation(&self) -> bool { true }
        async fn generate_image(&self, request: ImageGenerationRequest) -> Result<GeneratedImage,LlmError> {
            assert_eq!(request.prompt,"A product concept");
            assert_eq!(request.size,"1536x1024");
            Ok(GeneratedImage {data: PNG.into(),usage:TokenUsage {input_tokens:4,output_tokens:9,..Default::default()}})
        }
        async fn complete(&self, request:LlmRequest)->Result<LlmResponse,LlmError> {
            let n=self.0.fetch_add(1,Ordering::SeqCst);
            let input=request.messages.iter().map(|m|m.content.as_str()).collect::<Vec<_>>().join("\n");
            match n {
                0 => {
                    assert!(input.contains("Native image generation is available"));
                    Ok(response(json!({"step":"generate_image","prompt":"A product concept","filename":"concept.png","size":"1536x1024","intent":"create the requested visual"})))
                }
                1 => {
                    let path=input.split("Deliver this file: ").last().unwrap().lines().next().unwrap().trim();
                    assert!(std::path::Path::new(path).is_file(), "{input}");
                    Ok(response(json!({"step":"deliver","summary":"Here is the concept image","files":[path]})))
                }
                _=>panic!("unexpected image execution call {n}"),
            }
        }
    }
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let root=Arc::new(Visual(AtomicUsize::new(0)));
    let quality=Script::new(vec![json!({"passed":true,"reason":"Generated image artifact verified"})]);
    let (runner,store)=setup_with_allowance(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),quality.clone(),None).await;
    let task=runner.prepare("Generate a product concept image".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    assert!(report.verification.is_some());
    assert_eq!(root.0.load(Ordering::SeqCst),2);
    let qa_prompt = {
        let qa_calls = quality.calls.lock().unwrap();
        assert_eq!(qa_calls.len(), 1);
        qa_calls[0].messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n")
    };
    assert!(qa_prompt.contains("generated image artifact"));
    assert!(qa_prompt.contains("concept.png"));
    let messages=store.chat_messages(task).await.unwrap();
    let artifact=&messages.iter().find(|m|m.kind==ChatKind::Delivery).unwrap().artifacts[0];
    let (data,eof)=store.artifact_chunk(task,artifact.id,0).await.unwrap();
    assert!(eof);
    assert_eq!(data,PNG);
    assert!(!messages.iter().any(|m|m.content.contains(PNG)));
}

#[tokio::test]
async fn finite_allowance_does_not_dispatch_unbounded_image_generation() {
    struct Visual;
    #[async_trait]
    impl LlmClient for Visual {
        fn supports_image_generation(&self) -> bool { true }
        async fn generate_image(&self, _: ImageGenerationRequest) -> Result<GeneratedImage,LlmError> {
            panic!("unbounded image generation was sent")
        }
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse,LlmError> {
            assert!(req.messages.iter().any(|m| m.content.contains("no enforceable provider token ceiling")));
            Ok(response(json!({"step":"reply","summary":"图像服务无法在该额度下计量。"})))
        }
    }
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let (runner, store) = setup(&work, &db, Arc::new(Visual), Script::new(vec![]), Script::new(vec![]), Script::new(vec![])).await;
    let task = runner.prepare("Can the image tool run under this allowance?".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);
    assert!(store.chat_messages(task).await.unwrap().iter().any(|m| m.content.contains("无法在该额度下计量")));
}

#[tokio::test]
async fn completed_turn_preserves_large_tool_outputs_and_appends_followup() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let body=format!("{}CENTER_MARKER_MUST_BE_IN_NEXT_PROMPT{}","a".repeat(5500),"b".repeat(5500));
    std::fs::write(work.path().join("large.txt"),&body).unwrap();
    let mut actions:Vec<_>=(0..7).map(|_| json!({"step":"read","file":"large.txt","intent":"inspect evidence"})).collect();
    actions.push(json!({"step":"reply","summary":"Accepted design: keep collapsible execution status."}));
    actions.push(json!({"step":"reply","summary":"I will keep the discussion focused."}));
    let root=Script::new(actions);
    let quality=Script::new(vec![]);
    let (runner,store)=setup_with_allowance(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),quality,None).await;
    let task=runner.prepare("Discuss the design using the evidence.".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status,TaskStatus::Succeeded);
    store.send_user_message(task,uuid::Uuid::new_v4(),"Explain just the interaction.".into(),vec![],false,None).await.unwrap();
    assert_eq!(runner.run_followup(task,TaskStatus::Succeeded).await.unwrap().status,TaskStatus::Succeeded);
    {
        let calls=root.calls.lock().unwrap();
        let prev=serde_json::to_string(&calls[calls.len()-2].messages).unwrap();
        let next=serde_json::to_string(&calls.last().unwrap().messages).unwrap();
        assert!(prev.contains("CENTER_MARKER_MUST_BE_IN_NEXT_PROMPT"));
        assert!(next.contains("CENTER_MARKER_MUST_BE_IN_NEXT_PROMPT"));
        assert_eq!(next.matches("Accepted design: keep collapsible execution status.").count(), 1);
        assert!(next.contains("Explain just the interaction."));
        assert!(next.len()>=prev.len());
        assert!(calls.last().unwrap().response_input().starts_with(&calls[calls.len()-2].response_input()));
    }
    assert!(store.chat_messages(task).await.unwrap().iter().any(|m| m.kind==ChatKind::Tool && m.content.contains("CENTER_MARKER_MUST_BE_IN_NEXT_PROMPT")));
}

#[tokio::test]
async fn bounded_exact_change_is_verified_independently_of_delivery_format() {
    for terminal in [
        json!({"step":"reply","summary":"Corrected the typo"}),
        json!({"step":"done","summary":"Corrected the typo"}),
        json!({"step":"deliver","summary":"Corrected the typo","files":["README.md"]}),
    ] {
        let work=tempfile::tempdir().unwrap();
        let db=tempfile::tempdir().unwrap();
        std::fs::write(work.path().join("README.md"),"# Project\nAn exmaple.\n").unwrap();
        let root=Script::new(vec![
            json!({"step":"replace","file":"README.md","old":"exmaple","new":"example","intent":"fix the requested typo"}),
            terminal,
        ]);
        let quality=Script::new(vec![]);
        let (runner,store)=setup(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
        let task=runner.prepare("Fix the README typo.".into()).await.unwrap();
        let report=runner.run_prepared(task).await.unwrap();
        assert_eq!(report.status,TaskStatus::Succeeded);
        assert_eq!(std::fs::read_to_string(work.path().join("README.md")).unwrap(),"# Project\nAn example.\n");
        assert!(quality.calls.lock().unwrap().is_empty());
        assert!(store.agents(task).await.unwrap().iter().all(|n|n.role!=AgentRole::QualityGate));
        assert_eq!(root.calls.lock().unwrap().len(),2);
    }
}

#[tokio::test]
async fn default_replace_accepts_measured_edits_without_waiving_independent_review() {
    let defaults = polaris_core::RuntimeTuning::default();
    assert_eq!((defaults.replace_kib, defaults.document_edit_bytes), (64, 4096));
    // Match the combined UTF-8 byte counts from two rejected tool calls.
    for (file, total) in [("Panel.svelte", 7796), ("README.md", 4689)] {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        let old = "a".repeat(total / 2);
        let new = "b".repeat(total - old.len());
        std::fs::write(work.path().join(file), &old).unwrap();
        let root = Script::new(vec![
            json!({"step":"replace","file":file,"old":old,"new":new,"intent":"replace the block"}),
            done(),
        ]);
        let quality = Script::new(vec![json!({"passed":true,"reason":"Checked the replacement"})]);
        let (runner, _) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
        let task = runner.prepare("Update the specified block".into()).await.unwrap();
        let report = runner.run_prepared(task).await.unwrap();
        assert_eq!(report.status, TaskStatus::Succeeded);
        assert_eq!(std::fs::read_to_string(work.path().join(file)).unwrap(), new);
        assert_eq!(root.calls.lock().unwrap().len(), 2);
        assert_eq!(quality.calls.lock().unwrap().len(), 1);
        assert!(report.verification.unwrap().independent_reviewed);
    }
}

#[tokio::test]
async fn document_review_uses_the_rounds_cumulative_byte_limit_even_after_settings_change() {
    for (file, limit, expected) in [
        ("README.md", 0, true),
        ("README.md", 3, true),
        ("README.md", 4, false),
        ("config.toml", 1_048_576, true),
    ] {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        std::fs::write(work.path().join(file), "version = 1\n").unwrap();
        let root = Script::new(vec![
            json!({"step":"replace","file":file,"old":"1","new":"2","intent":"first edit"}),
            json!({"step":"replace","file":file,"old":"2","new":"3","intent":"second edit"}),
            done(),
        ]);
        let quality = Script::new(vec![json!({"passed":true,"reason":"Checked the edits"})]);
        let (runner, store) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
        let mut settings = store.load_app_settings().await.unwrap();
        settings.tuning.document_edit_bytes = limit;
        store.save_app_settings(&settings).await.unwrap();
        let task = runner.prepare("Edit the version twice".into()).await.unwrap();
        store.begin_task_round(task, None).await.unwrap();
        settings.tuning.document_edit_bytes = if expected { 1_048_576 } else { 0 };
        store.save_app_settings(&settings).await.unwrap();
        let report = runner.run_prepared(task).await.unwrap();
        assert_eq!(report.status, TaskStatus::Succeeded);
        assert_eq!(std::fs::read_to_string(work.path().join(file)).unwrap(), "version = 3\n");
        assert_eq!(quality.calls.lock().unwrap().len(), usize::from(expected), "{file}, {limit}");
    }
}

#[tokio::test]
async fn recovering_an_unpublished_local_verdict_adds_review_without_repeating_the_edit() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("README.md"), "typo\n").unwrap();
    let root = Script::new(vec![
        json!({"step":"replace","file":"README.md","old":"typo","new":"fixed","intent":"fix typo"}),
        done(),
    ]);
    let quality = Script::new(vec![json!({"passed":true,"reason":"Recovered write verified"})]);
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
    let task = runner.prepare("Correct the README typo".into()).await.unwrap();
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new().filename(db.path().join("test.db")),
    ).await.unwrap();
    sqlx::query("CREATE TRIGGER fail_delivery BEFORE INSERT ON chat_messages
        WHEN NEW.kind='delivery' BEGIN SELECT RAISE(ABORT, 'delivery interrupted'); END")
        .execute(&pool).await.unwrap();
    let error = runner.run_prepared(task).await.expect_err("delivery should be interrupted");
    assert!(error.to_string().contains("delivery interrupted"), "{error}");
    assert!(quality.calls.lock().unwrap().is_empty());
    sqlx::query("DROP TRIGGER fail_delivery").execute(&pool).await.unwrap();
    assert!(store.resume_submitted_task(TaskId::new(), "finish pending delivery", task).await.unwrap());
    let report = runner.run_continued(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(report.verification.unwrap().independent_reviewed);
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
    assert_eq!(root.calls.lock().unwrap().len(), 2);
    assert_eq!(std::fs::read_to_string(work.path().join("README.md")).unwrap(), "fixed\n");
}

#[tokio::test]
async fn delivery_recovery_restores_the_original_check_without_repeating_command_or_verdict() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let command = if cfg!(windows) {
        "echo x>>count.txt && echo original-result"
    } else {
        "printf x >> count.txt && echo original-result"
    };
    let root = Script::new(vec![verify(command), done()]);
    let quality = Script::new(vec![json!({"passed":true,"reason":"Verified original output"})]);
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
    let task = runner.prepare("Record exactly one successful check".into()).await.unwrap();
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new().filename(db.path().join("test.db")),
    ).await.unwrap();
    sqlx::query("CREATE TRIGGER interrupt_commit BEFORE UPDATE OF status ON tasks
        WHEN NEW.status='succeeded' BEGIN SELECT RAISE(ABORT, 'interrupted commit'); END")
        .execute(&pool).await.unwrap();
    let error = runner.run_prepared(task).await.expect_err("delivery should be interrupted");
    assert!(error.to_string().contains("interrupted commit"), "{error}");
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
    sqlx::query("DROP TRIGGER interrupt_commit").execute(&pool).await.unwrap();
    assert!(store.resume_submitted_task(TaskId::new(), "finish checked delivery", task).await.unwrap());
    let report = runner.run_continued(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let verification = report.verification.unwrap();
    assert_eq!(verification.check_results.len(), 1);
    assert_eq!(verification.check_results[0].stdout.trim(), "original-result");
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
    assert_eq!(root.calls.lock().unwrap().len(), 2);
    assert_eq!(std::fs::read_to_string(work.path().join("count.txt")).unwrap().trim(), "x");
}

#[tokio::test]
async fn retry_after_qa_disconnect_restores_only_the_current_preview_and_completed_check() {
    struct DisconnectedQa;
    #[async_trait]
    impl LlmClient for DisconnectedQa {
        async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
            Err(LlmError::Provider("QA connection lost".into()))
        }
    }

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let command = if cfg!(windows) {
        "echo x>>count.txt && echo verified-once"
    } else {
        "printf x >> count.txt && echo verified-once"
    };
    let summary = "Measured result attached.";
    let root = Script::new(vec![
        edit("report.txt", "measurement = 42 ms\n"),
        verify(command),
        json!({"step":"deliver","summary":summary,"files":["report.txt"]}),
    ]);
    let (runner, store) = setup(
        &work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]),
        Arc::new(DisconnectedQa),
    ).await;
    let task = runner.prepare("Verify and deliver report.txt".into()).await.unwrap();
    let assistant = store.agents(task).await.unwrap()[0].id;
    let older = store.role_message(task, assistant, vec![], ChatKind::Reply, summary.into(), None)
        .await.unwrap();
    let error = runner.run_prepared(task).await.unwrap_err();
    assert!(error.to_string().contains("QA connection lost"), "{error}");
    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Failed);
    let failed = store.chat_messages(task).await.unwrap();
    let preview = failed.iter().find(|m| !m.artifacts.is_empty()).unwrap();
    assert_eq!(preview.kind, ChatKind::Reply);
    assert_eq!(preview.review_status, None);
    assert_eq!(root.calls.lock().unwrap().len(), 3);
    drop(runner);
    drop(store);

    // Reopen the persisted round, including its original check and attachment.
    let quality = Arc::new(BlockingQuality::default());
    let (runner, store) = setup(
        &work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), quality.clone(),
    ).await;
    assert!(store.resume_submitted_task(TaskId::new(), "retry QA", task).await.unwrap());
    let retry = tokio::spawn(async move { runner.run_retry(task).await });
    tokio::time::timeout(Duration::from_secs(5), quality.entered.notified()).await.unwrap();
    let during = store.chat_messages(task).await.unwrap();
    let reviewing: Vec<_> = during.iter()
        .filter(|m| m.review_status == Some(ChatReviewStatus::Reviewing)).collect();
    assert_eq!(reviewing.len(), 1);
    assert_eq!(reviewing[0].id, preview.id);
    assert_eq!(reviewing[0].kind, ChatKind::Reply);
    assert_eq!(reviewing[0].artifacts[0].id, preview.artifacts[0].id);
    assert!(during.iter().any(|m| m.id == older.id && m.review_status.is_none()));
    assert!(!during.iter().any(|m| m.kind == ChatKind::Delivery));
    quality.release.notify_one();
    let report = retry.await.unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let verification = report.verification.unwrap();
    assert!(verification.independent_reviewed && verification.passed);
    assert_eq!(verification.check_results.len(), 1);
    assert_eq!(verification.check_results[0].stdout.trim(), "verified-once");
    assert_eq!(std::fs::read_to_string(work.path().join("count.txt")).unwrap().trim(), "x");
    assert_eq!(root.calls.lock().unwrap().len(), 3);
    assert_eq!(quality.calls.load(Ordering::SeqCst), 1);
    let after = store.chat_messages(task).await.unwrap();
    let delivery: Vec<_> = after.iter().filter(|m| m.content == summary && m.id != older.id).collect();
    assert_eq!(delivery.len(), 1);
    assert_eq!(delivery[0].kind, ChatKind::Delivery);
    assert_eq!(delivery[0].review_status, None);
    assert_eq!(delivery[0].id, preview.id);
    assert_eq!(delivery[0].artifacts[0].id, preview.artifacts[0].id);
}

#[tokio::test]
async fn meaningful_check_is_run_once_and_reused_for_single_file_delivery() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git").args(["init","-q"]).current_dir(work.path()).status().unwrap().success());
    let check = check_result_content(work.path());
    let command = if cfg!(windows) {
        format!(r"{check} >nul && echo x>>.git\check-counter")
    } else {
        format!("{check} && printf x >> .git/check-counter")
    };
    let root=Script::new(vec![
        edit("result.txt","done"),
        json!({"step":"run","required":true,"command":command,"intent":"verify expected file contents"}),
        json!({"step":"run","command":check_file("result.txt"),"intent":"query status after verification"}),
        json!({"step":"read","file":"result.txt","intent":"inspect the checked output"}),
        done(),
    ]);
    let quality=Script::new(vec![json!({"passed":true,"reason":"Verified actual effect and receipt"})]);
    let (runner,store)=setup(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Write and verify result.txt".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    let check=report.verification.unwrap();
    assert!(check.passed);
    assert!(check.independent_reviewed);
    assert_eq!(check.check_results.len(),1);
    assert_eq!(check.check_results[0].command,command);
    assert_eq!(std::fs::read_to_string(work.path().join(".git/check-counter")).unwrap().trim(),"x");
    assert_eq!(quality.calls.lock().unwrap().len(),1);
    assert!(store.agents(task).await.unwrap().iter().any(|n|n.role==AgentRole::QualityGate));
}

#[tokio::test]
async fn reviewer_can_explicitly_rerun_a_check_and_judge_the_new_receipt() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let command = if cfg!(windows) { "echo x>>observations.txt" } else { "printf x >> observations.txt" };
    let root = Script::new(vec![verify(command), done()]);
    let quality = Script::new(vec![
        json!({"run_check":{"command":command,"intent":"independently verify the second observation"}}),
        json!({"passed":true,"criteria":["two observations"],"reason":"Both observations were made"}),
    ]);
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
    let task = runner.prepare("Observe twice, with an independent second observation".into()).await.unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(root.calls.lock().unwrap().len(), 2);
    assert_eq!(std::fs::read_to_string(work.path().join("observations.txt")).unwrap().matches('x').count(), 2);
    let reviewer = store.agents(task).await.unwrap().into_iter().find(|a| a.role == AgentRole::QualityGate).unwrap();
    let chat = store.chat_messages(task).await.unwrap();
    let rerun = chat.iter().find(|m| m.kind == ChatKind::Tool && m.sender == ChatSender::Role(reviewer.id)).unwrap();
    assert_eq!(rerun.tool.as_ref().unwrap().command.as_deref(), Some(command));
    let calls = quality.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].response_input().starts_with(&calls[0].response_input()));
    let latest: Value = serde_json::from_str(&calls[1].messages.last().unwrap().content).unwrap();
    assert!(latest["new_tool_output_excerpts"].to_string().contains(&rerun.id.to_string()));
    assert_eq!(latest["checks_without_current_receipt"], json!([]));
}

#[tokio::test]
async fn unexecuted_assignment_is_evidence_for_the_reviewer_who_can_choose_a_different_check() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let unexecuted = "echo unexpected > unexpected.txt";
    let alternative = check_file("result.txt");
    let root = Script::new(vec![edit("result.txt", "done"), done()]);
    let quality = Script::new(vec![
        json!({"run_check":{"command":alternative,"intent":"verify the requested file directly"}}),
        json!({"passed":true,"reason":"The required file is present"}),
    ]);
    let (runner, store) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
    let report = run_checked_fixture(&runner, &store, "Create result.txt".into(), dod(&[unexecuted])).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(!work.path().join("unexpected.txt").exists());
    let outcome = report.verification.unwrap();
    assert_eq!(outcome.missing_checks, [unexecuted]);
    assert_eq!(outcome.check_results.len(), 1);
    assert_eq!(outcome.check_results[0].command, alternative);
    let calls = quality.calls.lock().unwrap();
    let first: Value = serde_json::from_str(&calls[0].messages.last().unwrap().content).unwrap();
    let next: Value = serde_json::from_str(&calls[1].messages.last().unwrap().content).unwrap();
    assert_eq!(first["checks_without_current_receipt"], json!([unexecuted]));
    assert_eq!(first["check_results"], json!([]));
    assert_eq!(next["check_results"][0]["exit_code"], 0);
}

#[tokio::test]
async fn failed_required_check_cannot_be_waived_by_reply_or_attachment() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("result.txt"),"draft").unwrap();
    let root=Script::new(vec![
        json!({"step":"run","required":true,"command":if cfg!(windows) {"exit /b 1"} else {"exit 1"},"intent":"required check"}),
        json!({"step":"reply","summary":"Claim the failed test passed"}),
        json!({"step":"deliver","summary":"Claim success by attaching the draft","files":["result.txt"]}),
    ]);
    let quality=Script::new(vec![json!({"passed":false,"reason":"Current content lacks passing evidence"})]);
    let (runner,store)=setup(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Verify the final result".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Failed);
    let outcome = report.verification.unwrap();
    assert!(outcome.independent_reviewed && !outcome.passed);
    assert_eq!(outcome.failed_checks[0].exit_code, 1);
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
    assert!(store.agents(task).await.unwrap().iter().any(|n|n.role==AgentRole::QualityGate));
    assert!(!store.chat_messages(task).await.unwrap().iter().any(|m| m.kind==ChatKind::Delivery));
    assert_eq!(root.calls.lock().unwrap().len(),3);
}

#[tokio::test]
async fn later_mutation_invalidates_passed_check_even_when_finishing_with_reply() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let check=check_result_content(work.path());
    let root=Script::new(vec![
        edit("result.txt","done"),
        json!({"step":"run","required":true,"command":check,"intent":"verify expected contents"}),
        edit("result.txt","wrong"),
        json!({"step":"reply","summary":"The previous test passed"}),
        json!({"step":"reply","summary":"The previous result is sufficient"}),
    ]);
    let quality=Script::new(vec![json!({"passed":false,"reason":"Current content lacks passing evidence"})]);
    let (runner,store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Write and test result.txt".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Failed);
    let outcome = report.verification.unwrap();
    assert!(outcome.independent_reviewed && !outcome.passed);
    assert_eq!(outcome.missing_checks, [check]);
    assert!(outcome.check_results.is_empty());
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
    assert_eq!(store.chat_messages(task).await.unwrap().iter().filter(|m|m.kind==ChatKind::Tool && m.content.contains(check)).count(), 1);
}

#[tokio::test]
async fn multiple_file_replacements_still_require_independent_review() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    for file in ["a.txt","b.txt"] {std::fs::write(work.path().join(file),"old").unwrap();}
    let root=Script::new(vec![
        json!({"step":"replace","file":"a.txt","old":"old","new":"new","intent":"change A"}),
        json!({"step":"replace","file":"b.txt","old":"old","new":"new","intent":"change B"}),
        json!({"step":"reply","summary":"Updated both files"}),
    ]);
    let quality=Script::new(vec![json!({"passed":true,"reason":"Integration reviewed"})]);
    let (runner,store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Update the two files consistently.".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status,TaskStatus::Succeeded);
    assert_eq!(quality.calls.lock().unwrap().len(),1);
    assert!(store.agents(task).await.unwrap().iter().any(|n|n.role==AgentRole::QualityGate));
}

#[tokio::test]
async fn requested_independent_review_is_available_for_a_text_answer() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let root=Script::new(vec![
        json!({"step":"reply","summary":"Here is the derivation","review_criteria":["Check the mathematical derivation"]}),
    ]);
    let quality=Script::new(vec![json!({"passed":true,"reason":"Derivation checked"})]);
    let (runner,_store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Explain the derivation and independently verify it".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    assert!(report.verification.unwrap().passed);
    let calls=quality.calls.lock().unwrap();
    assert_eq!(calls.len(),1);
    assert!(calls[0].messages.iter().any(|m|m.content.contains("Check the mathematical derivation")));
}

#[tokio::test]
async fn structured_inspection_does_not_require_independent_review() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("README.md"),"The project uses Rust.").unwrap();
    let root=Script::new(vec![
        json!({"step":"inspect","path":".","pattern":"uses Rust","intent":"search workspace"}),
        json!({"step":"reply","summary":"The project uses Rust."}),
    ]);
    let quality=Script::new(vec![]);
    let (runner,_)=setup(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Which language is the project written in?".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    assert!(report.verification.is_none());
    assert!(quality.calls.lock().unwrap().is_empty());
    let calls=root.calls.lock().unwrap();
    assert!(calls[1].messages.iter().any(|m|m.content.contains("README.md:1:The project uses Rust.")));
}

#[tokio::test]
async fn attachment_followup_can_preserve_an_unfinished_task_outcome() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("diagnostic.txt"),"diagnostic evidence").unwrap();
    let root=Script::new(vec![
        json!({"step":"blocked","reason":"Original work has an unresolved dependency"}),
        json!({"step":"deliver","summary":"Here is the diagnostic file","files":["diagnostic.txt"],"preserve_prior":true}),
    ]);
    let quality=Script::new(vec![]);
    let (runner,store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=runner.prepare("Complete the original work".into()).await.unwrap();
    let prior=runner.run_prepared(task).await.unwrap().status;
    assert_ne!(prior,TaskStatus::Succeeded);
    let message=store.send_user_message(task,uuid::Uuid::new_v4(),"Show the diagnostic file".into(),vec![],false,None).await.unwrap();
    let report=runner.run_followup(task,prior).await.unwrap();
    assert_eq!(report.status,prior);
    assert!(report.verification.is_none());
    assert!(quality.calls.lock().unwrap().is_empty());
    assert!(store.chat_messages(task).await.unwrap().iter().any(|m|m.reply_to==Some(message.id)&&m.artifacts.len()==1));
}

#[tokio::test]
async fn a_later_required_check_cannot_make_earlier_results_stale_and_still_pass() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let check=check_result_content(work.path());
    let mutator=if cfg!(windows) {"echo wrong>result.txt"} else {"printf wrong > result.txt"};
    let root=Script::new(vec![edit("result.txt","done"),verify(check),verify(mutator),done(),done()]);
    let quality=Script::new(vec![json!({"passed":false,"reason":"Current content lacks passing evidence"})]);
    let (runner,store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),quality.clone()).await;
    let task=prepare_checked_fixture(&runner,&store,"Write and verify result.txt".into(), Verification {
        criteria:vec![], checks:vec![check.into(),mutator.into()]
    }).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Failed);
    let result=report.verification.unwrap();
    assert!(!result.passed);
    assert!(result.missing_checks.contains(&check.to_owned()));
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn known_operations_share_one_inference_without_losing_receipts() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("README.md"), "old").unwrap();
    let root = Script::new(vec![
        json!({"steps":[
            {"step":"replace","file":"README.md","old":"old","new":"new","intent":"update wording"},
            {"step":"read","file":"README.md","intent":"confirm wording"}
        ]}),
        json!({"step":"reply","summary":"Updated and confirmed the wording."}),
    ]);
    let quality = Script::new(vec![]);
    let (runner, _) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
    let task = runner.prepare("Update the README wording.".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);
    assert_eq!(std::fs::read_to_string(work.path().join("README.md")).unwrap(), "new");
    let calls = root.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].messages.iter().any(|m| m.content.contains("new")));
    assert!(quality.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn failed_batch_operation_discards_unexecuted_suffix() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        json!({"steps":[
            {"step":"read","file":"missing.txt","intent":"read source"},
            {"step":"edit","file":"sentinel.txt","content":"must not exist","intent":"write result"}
        ]}),
        json!({"step":"reply","summary":"The input is missing; no output was written."}),
    ]);
    let (runner, _) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), Script::new(vec![])).await;
    let task = runner.prepare("Read the input and write a result if available.".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);
    assert!(!work.path().join("sentinel.txt").exists());
    assert_eq!(root.calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn shell_effect_review_does_not_depend_on_required_check_flag() {
    for required in [false, true] {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let marker = outside.path().join("marker");
        let root = Script::new(vec![
            json!({"step":"run","command":format!("echo marked > \"{}\"", marker.display()),"required":required,"intent":"create a test marker"}),
            json!({"step":"reply","summary":"Created the requested marker."}),
        ]);
        let quality = Script::new(vec![json!({"passed":true,"reason":"Reviewed actual operation"})]);
        let (runner, _) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
        let task = runner.prepare("Create the marker.".into()).await.unwrap();
        let report = runner.run_prepared(task).await.unwrap();
        assert_eq!(report.status, TaskStatus::Succeeded);
        assert!(marker.is_file());
        assert_eq!(quality.calls.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn tiny_source_replacement_is_not_treated_as_document_wording() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("auth.rs"), "fn allow() -> bool { false }").unwrap();
    let root = Script::new(vec![
        json!({"step":"replace","file":"auth.rs","old":"false","new":"true","intent":"change policy"}),
        json!({"step":"reply","summary":"Changed the policy."}),
    ]);
    let quality = Script::new(vec![json!({"passed":true,"reason":"Reviewed policy change"})]);
    let (runner, _) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), quality.clone()).await;
    let task = runner.prepare("Change the example policy.".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);
    assert_eq!(quality.calls.lock().unwrap().len(), 1);
}


#[tokio::test]
async fn quality_role_and_original_prefix_survive_accepted_round_boundary() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let root=Script::new(vec![edit("result.txt","old"),done(),edit("result.txt","new"),done()]);
    let quality=Script::new(vec![json!({"passed":true,"reason":"first write checked"}),
        json!({"passed":true,"reason":"second write checked"})]);
    let (runner,store)=setup_with_allowance(&work,&db,root,Script::new(vec![]),Script::new(vec![]),quality.clone(),None).await;
    let task=runner.prepare("Write the first result ORIGINAL_SCOPE_MARKER".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status,TaskStatus::Succeeded);
    let first:Vec<_>=store.agents(task).await.unwrap().into_iter().filter(|a|a.role==AgentRole::QualityGate).collect();
    assert_eq!(first.len(),1);
    store.send_user_message(task,uuid::Uuid::new_v4(),"Replace result.txt with new CURRENT_SCOPE_MARKER".into(),vec![],false,None).await.unwrap();
    assert_eq!(runner.run_followup(task,TaskStatus::Succeeded).await.unwrap().status,TaskStatus::Succeeded);
    let second:Vec<_>=store.agents(task).await.unwrap().into_iter().filter(|a|a.role==AgentRole::QualityGate).collect();
    assert_eq!(second.len(),1);
    assert_eq!(first[0].id,second[0].id);
    let calls=quality.calls.lock().unwrap();
    assert_eq!(calls.len(),2);
    assert_eq!(calls[0].prompt_cache_key,calls[1].prompt_cache_key);
    assert!(calls[1].response_input().starts_with(&calls[0].response_input()));
    let updates:Vec<Value>=calls[1].messages.iter().filter_map(|m|serde_json::from_str::<Value>(&m.content).ok())
        .filter(|m|m.get("new_review_subject").is_some()).collect();
    let current=updates.last().unwrap();
    assert_eq!(current["new_review_subject"],true);
    assert!(current["goal"].as_str().unwrap().contains("CURRENT_SCOPE_MARKER"));
}

#[tokio::test]
async fn outputted_reply_stays_visible_during_quality_review_and_upgrades_in_place() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let reply_text = "## 修改结果\n已完成写入并核对。";
    let root = Script::new(vec![
        edit("result.txt", "verified content"),
        json!({"step":"reply","summary":reply_text}),
    ]);
    let quality = Arc::new(BlockingQuality::default());
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Script::new(vec![]),
        Script::new(vec![]),
        quality.clone(),
    )
    .await;
    let task = runner.prepare("Write result.txt".into()).await.unwrap();
    let run = tokio::spawn(async move { runner.run_prepared(task).await });

    tokio::time::timeout(Duration::from_secs(5), quality.entered.notified())
        .await
        .expect("quality review should start");

    let during_qa = store.chat_messages(task).await.unwrap();
    let published: Vec<_> = during_qa.iter().filter(|m| m.content == reply_text).collect();
    assert_eq!(published.len(), 1, "reply must be published before QA finishes");
    assert_eq!(published[0].kind, ChatKind::Reply);
    assert!(!during_qa.iter().any(|m| m.kind == ChatKind::Delivery));
    let published_id = published[0].id;

    quality.release.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    let after_qa = store.chat_messages(task).await.unwrap();
    let final_matches: Vec<_> = after_qa.iter().filter(|m| m.content == reply_text).collect();
    assert_eq!(final_matches.len(), 1, "reply must upgrade in place without duplication");
    assert_eq!(final_matches[0].id, published_id);
    assert_eq!(final_matches[0].kind, ChatKind::Delivery);
}

#[tokio::test]
async fn rejected_reply_remains_in_chat_and_revised_delivery_is_published_after_repair() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let first_reply = "初版回复：已完成修改";
    let revised_reply = "修订后回复：已补齐最终内容";
    let root = Script::new(vec![
        edit("result.txt", "draft"),
        json!({"step":"reply","summary":first_reply}),
        edit("result.txt", "final"),
        json!({"step":"done","summary":revised_reply}),
    ]);
    let quality = Script::new(vec![
        json!({"passed":false,"reason":"result.txt still has draft"}),
        json!({"passed":true,"reason":"final content verified"}),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Script::new(vec![]),
        Script::new(vec![]),
        quality,
    )
    .await;
    let task = runner.prepare("Write final result.txt".into()).await.unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    let messages = store.chat_messages(task).await.unwrap();
    assert!(messages
        .iter()
        .any(|m| m.kind == ChatKind::Reply && m.content == first_reply));
    assert!(!messages
        .iter()
        .any(|m| m.kind == ChatKind::Delivery && m.content == first_reply));
    let deliveries: Vec<_> = messages
        .iter()
        .filter(|m| m.kind == ChatKind::Delivery)
        .collect();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].content, revised_reply);
}

#[tokio::test]
async fn exact_rewrite_and_newline_only_change_have_distinct_receipts() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let file = work.path().join("sensor.txt");
    std::fs::write(&file, "初始\r\n").unwrap();
    let root = Script::new(vec![
        edit("sensor.txt", "初始\r\n"),
        edit("sensor.txt", "初始\n"),
        done(),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Script::new(vec![]),
        Script::new(vec![]),
        Arc::new(Quality),
    )
    .await;
    let task = runner.prepare("Normalize the line ending of sensor.txt".into()).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Succeeded);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "初始\n");

    let events = store.events_after(task, EventSeq(0)).await.unwrap();
    let edits: Vec<_> = events.iter().filter_map(|event| match &event.kind {
        EventKind::ToolCall(call) if call.tool == "edit" => {
            assert!(call.error.is_none());
            call.lines_changed
        }
        _ => None,
    }).collect();
    let messages = store.chat_messages(task).await.unwrap();
    let steps: Vec<_> = messages.iter()
        .filter_map(|message| message.tool.as_deref())
        .filter(|tool| tool.kind == ToolStepKind::Edit)
        .map(|tool| (tool.lines_changed, tool.diff.as_deref()))
        .collect();
    assert_eq!(edits, [0, 1]);
    assert_eq!(steps, [(Some(0), None), (Some(1), Some("(仅换行符变更)"))]);
}

#[tokio::test]
async fn ordinary_read_reconsiders_planned_batch_effect_before_it_runs() {
    use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};
    struct LocalFixture;
    #[async_trait]
    impl EmbeddingProvider for LocalFixture {
        fn space(&self) -> String { "test-pending-batch".into() }
        async fn guarantees_zero_tokens(&self) -> bool { true }
        async fn embed(&self, req: EmbeddingRequest) -> Result<EmbeddingBatch, String> {
            let vectors = req.texts.iter().map(|t| {
                if t.contains("M17") { vec![1.,0.,0.] }
                else if t.contains("Unrelated") { vec![0.,1.,0.] }
                else { vec![0.,0.,1.] }
            }).collect();
            Ok(EmbeddingBatch { vectors, tokens: 0 })
        }
    }
    struct Primary {
        work: std::path::PathBuf,
        positive: bool,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl LlmClient for Primary {
        async fn complete(&self, input: LlmRequest) -> Result<LlmResponse, LlmError> {
            let wire = serde_json::to_string(&input.response_input()).unwrap();
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let marker = self.work.join("recomputed");
            let run = json!({"step":"run","command":if cfg!(windows) {"echo duplicate > recomputed"} else {"printf duplicate > recomputed"},"intent":"retry normal aggregation"});
            let result = match n {
                0 => {
                    assert!(!wire.contains("ledger/materialized/index.json"));
                    json!({"steps":[
                        {"step":"read","file":"status","intent":"confirm current aggregation"},
                        {"step":"read","file":"receipt-tail","intent":"observe an independent receipt"},
                        run,
                    ]})
                },
                1 if self.positive => {
                    assert!(!marker.exists(), "the already planned A must not run");
                    assert!(wire.contains("TAIL_ONLY_MAP"), "pure read tail still executes");
                    assert!(wire.contains("discarded") && wire.contains("ledger/materialized/index.json"));
                    json!({"step":"read","file":"ledger/materialized/index.json","intent":"recover original aggregation"})
                },
                1 => {
                    assert!(marker.exists(), "a batch without a recall candidate should finish unchanged");
                    assert!(!wire.contains("suffix were discarded") && !wire.contains("ledger/materialized/index.json"));
                    json!({"step":"reply","summary":"Reran the original aggregation."})
                },
                2 if self.positive => {
                    assert!(wire.contains("COUNT=42"));
                    assert!(!marker.exists(), "no duplicate aggregation was made");
                    json!({"step":"reply","summary":"Recovered the original aggregation."})
                },
                _ => panic!("unexpected extra actor call {n}"),
            };
            Ok(response(result))
        }
    }
    for positive in [true, false] {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        std::fs::write(work.path().join("status"), if positive {
            "返回连接消失，当前交付区空，状态码 M17；分片标志 p4。"
        } else { "Current delivery blank, queue permission pending Q82." }).unwrap();
        std::fs::write(work.path().join("receipt-tail"), "TAIL_ONLY_MAP").unwrap();
        std::fs::create_dir_all(work.path().join("ledger/materialized")).unwrap();
        std::fs::write(work.path().join("ledger/materialized/index.json"), "COUNT=42").unwrap();
        let primary = Arc::new(Primary {
            work: work.path().into(), positive, calls: AtomicUsize::new(0),
        });
        let quality = Arc::new(Quality);
        let (runner, store) = setup(&work, &db, primary.clone(), Script::new(vec![]),
            Script::new(vec![]), quality).await;
        let memory = polaris_runtime::memory::MemoryService::new(store.clone(), db.path().into());
        let mut settings = store.load_app_settings().await.unwrap();
        settings.memory.enabled = true;
        settings.memory.embedding.provider = Some("local-memory-embeddings".into());
        store.save_app_settings(&settings).await.unwrap();
        memory.embeddings.set_providers(std::collections::BTreeMap::from([
            ("local-memory-embeddings".into(), Arc::new(LocalFixture) as Arc<dyn EmbeddingProvider>)
        ]));
        let runner = runner.with_memory(memory.clone());
        let origin = runner.prepare("previous synthetic incident".into()).await.unwrap();
        let source = store.memory_evidence(origin, "user_statement", "Synthetic prior aggregation").await.unwrap();
        let workspace = work.path().canonicalize().unwrap().display().to_string();
        for i in 0..6 {
            let content = if i == 0 {
                "以往状态码 M17 分片标志 p4 时，后台已写完而确认丢失；不要重算，先读影子索引 ledger/materialized/index.json 恢复原产物。".into()
            } else {
                format!("Unrelated ancient incident #{i}")
            };
            store.memory_commit(MemoryRecord {
                purpose: None, source_locator: None, id: uuid::Uuid::new_v4().to_string(),
                version: 0, scope: workspace.clone(), title: format!("Prior incident #{i}"), content,
                status: "active".into(), confidence: 0.9, source_ids: vec![source.id.clone()],
                inference: false, scope_reason: "test workspace".into(), valid_from: None,
                valid_until: None, supersedes: vec![], roles: vec![],
                created_at: String::new(), updated_at: String::new(), paths: vec![], related_ids: vec![],
            }, 0, "user", "synthetic fixture").await.unwrap();
        }
        while memory.index_one(&settings.memory.embedding).await.unwrap() {}
        let task = runner.prepare("完成当前汇总。".into()).await.unwrap();
        let report = runner.run_prepared(task).await.unwrap();
        assert_eq!(report.status, TaskStatus::Succeeded);
        assert_eq!(primary.calls.load(Ordering::SeqCst), if positive {3} else {2});
        assert_eq!(work.path().join("recomputed").exists(), !positive);
    }
}

#[tokio::test]
async fn autonomous_cycle_defers_title_until_post_inspection_and_falls_back_to_published_card() {
    // Case 1: Step-1 premature guess is ignored; publishing a Launchpad card without task_title
    // adopts the card title, and a later explicit task_title on done refines it.
    {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        let root = Script::new(vec![
            json!({
                "step": "inspect",
                "path": ".",
                "intent": "inspect workspace",
                "task_title": "排查追问打字时会话框下移问题"
            }),
            json!({
                "step": "conversation",
                "action": "autonomous_publish_item",
                "kind": "preview",
                "title": "方案预览：增加完成任务通知与提示音",
                "summary": "提供 A/B 两种通知方案预览。",
                "intent": "publish preview card"
            }),
            json!({
                "step": "done",
                "summary": "已发布完成任务通知预览卡。",
                "task_title": "完成任务通知与可选提示音方案预览"
            }),
        ]);
        let (runner, store) = setup(
            &work,
            &db,
            root,
            Script::new(vec![]),
            Script::new(vec![]),
            Arc::new(Quality),
        )
        .await;
        let ws = work.path().canonicalize().unwrap().display().to_string();
        let task = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-cycle-publish",
                "[AUTONOMOUS_CYCLE]\nPrimary selected opportunity:\n- Summary: Open todo: BUG: 追问任务消息时，每次打字，会话框都会下移到初始位置\n".into(),
                &ws,
                false,
                false,
                TaskStatus::Pending,
                polaris_runtime::store::InitialImages::Pasted(&[]),
                None,
                polaris_runtime::autonomous::AutonomousTaskOptions {
                    kind: Some(polaris_runtime::autonomous::AUTONOMOUS_KIND_CYCLE),
                    category: Some("open_todo"),
                    opportunity_key: None,
                    initial_title: None,
                    display_goal: Some(""),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        // Before running, list_task_summaries uses neutral cycle title rather than scraping candidate summary.
        let before = store.list_task_summaries().await.unwrap();
        let row_before = before.iter().find(|t| t.id == task).unwrap();
        assert_eq!(
            row_before.title.as_deref(),
            Some(polaris_runtime::autonomous::DEFAULT_CYCLE_TITLE)
        );

        let report = runner.run_prepared(task).await.unwrap();
        assert_eq!(report.status, TaskStatus::Succeeded);

        let title_events: Vec<String> = store
            .recent_events(task, 64)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::TaskTitleChanged { title } => Some(title),
                _ => None,
            })
            .collect();
        assert_eq!(
            title_events,
            vec![
                "方案预览：增加完成任务通知与提示音".to_string(),
                "完成任务通知与可选提示音方案预览".to_string(),
            ],
            "premature Step-1 guess must never be emitted; published card title and final done title must be recorded"
        );
        assert_eq!(
            store.task_title(task).await.unwrap().as_deref(),
            Some("完成任务通知与可选提示音方案预览")
        );
    }

    // Case 2: Read-only patrol with premature Step-1 guess and no explicit post-inspection title
    // leaves DB title unset and displays neutral DEFAULT_CYCLE_TITLE instead of candidate summary.
    {
        let work = tempfile::tempdir().unwrap();
        let db = tempfile::tempdir().unwrap();
        let root = Script::new(vec![
            json!({
                "step": "inspect",
                "path": ".",
                "intent": "inspect workspace",
                "task_title": "排查追问打字时会话框下移问题"
            }),
            json!({
                "step": "done",
                "summary": "本轮巡检只读核查，无新增改动。"
            }),
        ]);
        let (runner, store) = setup(
            &work,
            &db,
            root,
            Script::new(vec![]),
            Script::new(vec![]),
            Arc::new(Quality),
        )
        .await;
        let ws = work.path().canonicalize().unwrap().display().to_string();
        let task = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-cycle-noop",
                "[AUTONOMOUS_CYCLE]\nPrimary selected opportunity:\n- Summary: Open todo: BUG: 追问任务消息时，每次打字，会话框都会下移到初始位置\n".into(),
                &ws,
                false,
                false,
                TaskStatus::Pending,
                polaris_runtime::store::InitialImages::Pasted(&[]),
                None,
                polaris_runtime::autonomous::AutonomousTaskOptions {
                    kind: Some(polaris_runtime::autonomous::AUTONOMOUS_KIND_CYCLE),
                    category: Some("open_todo"),
                    opportunity_key: None,
                    initial_title: None,
                    display_goal: Some(""),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let report = runner.run_prepared(task).await.unwrap();
        assert_eq!(report.status, TaskStatus::Succeeded);
        assert_eq!(store.task_title(task).await.unwrap(), None);
        let summaries = store.list_task_summaries().await.unwrap();
        let row = summaries.iter().find(|t| t.id == task).unwrap();
        assert_eq!(
            row.title.as_deref(),
            Some(polaris_runtime::autonomous::DEFAULT_CYCLE_TITLE)
        );
    }
}

#[tokio::test]
async fn delivered_files_are_viewable_during_quality_review_and_reused_on_approval() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    struct PausedQa {
        entered: Notify,
        release: Notify,
    }
    #[async_trait]
    impl LlmClient for PausedQa {
        async fn complete(&self, _req: LlmRequest) -> Result<LlmResponse, LlmError> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(response(json!({
                "passed": true,
                "reason": "Verified report.txt contents and delivered attachment."
            })))
        }
    }

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let qa = Arc::new(PausedQa {
        entered: Notify::new(),
        release: Notify::new(),
    });
    let root = Script::new(vec![
        edit("report.txt", "final measurement = 42 ms\n"),
        json!({
            "step": "deliver",
            "summary": "已完成测量并生成报告文件。",
            "files": ["report.txt"]
        }),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Script::new(vec![]),
        Script::new(vec![]),
        qa.clone(),
    )
    .await;
    let runner = Arc::new(runner);
    let task = runner
        .prepare("Write report.txt and deliver it".into())
        .await
        .unwrap();
    let run = {
        let runner = runner.clone();
        tokio::spawn(async move { runner.run_prepared(task).await })
    };

    tokio::time::timeout(Duration::from_secs(5), qa.entered.notified())
        .await
        .unwrap();

    // While QA is still running, the preview reply already carries the file
    // attachment with a Reviewing badge, and clients can download its bytes.
    let during = store.chat_messages(task).await.unwrap();
    let preview = during
        .iter()
        .find(|m| m.kind == ChatKind::Reply && m.content.contains("已完成测量"))
        .expect("preview reply published before QA finishes");
    assert_eq!(preview.review_status, Some(ChatReviewStatus::Reviewing));
    assert_eq!(preview.artifacts.len(), 1);
    let preview_artifact = &preview.artifacts[0];
    assert_eq!(preview_artifact.name, "report.txt");
    let (chunk, eof) = store
        .artifact_chunk(task, preview_artifact.id, 0)
        .await
        .unwrap();
    assert!(eof);
    assert_eq!(
        STANDARD.decode(chunk).unwrap(),
        b"final measurement = 42 ms\n"
    );

    qa.release.notify_one();
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    // After QA approves, the exact same message and ArtifactRef ID are promoted
    // in place without duplicating the message or breaking open previews.
    let after = store.chat_messages(task).await.unwrap();
    let replies: Vec<_> = after
        .iter()
        .filter(|m| matches!(m.kind, ChatKind::Reply | ChatKind::Delivery))
        .collect();
    assert_eq!(replies.len(), 1);
    let final_msg = replies[0];
    assert_eq!(final_msg.id, preview.id);
    assert_eq!(final_msg.kind, ChatKind::Delivery);
    assert_eq!(final_msg.review_status, None);
    assert_eq!(final_msg.artifacts.len(), 1);
    assert_eq!(final_msg.artifacts[0].id, preview_artifact.id);
    let (chunk_after, eof_after) = store
        .artifact_chunk(task, final_msg.artifacts[0].id, 0)
        .await
        .unwrap();
    assert!(eof_after);
    assert_eq!(
        STANDARD.decode(chunk_after).unwrap(),
        b"final measurement = 42 ms\n"
    );
}

#[tokio::test]
async fn rejected_root_delivery_prompts_incremental_correction_and_marks_prior_superseded() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let first_summary = "完整分析报告：结论一稳定、结论二达标、结论三已归档。";
    let second_summary = "刚才的报告缺少单位标注（ms），现已补全并更新文件，其余结论不变。";
    let root = Script::new(vec![
        edit("report.txt", "latency = 42\n"),
        json!({
            "step": "deliver",
            "summary": first_summary,
            "files": ["report.txt"]
        }),
        edit("report.txt", "latency = 42 ms\n"),
        json!({
            "step": "deliver",
            "summary": second_summary,
            "files": ["report.txt"]
        }),
    ]);
    let quality = Script::new(vec![
        json!({
            "passed": false,
            "reason": "report.txt 缺少单位标注（ms）"
        }),
        json!({
            "passed": true,
            "reason": "已补全单位标注并重新核实交付文件"
        }),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        Script::new(vec![]),
        Script::new(vec![]),
        quality.clone(),
    )
    .await;
    let task = runner
        .prepare("生成带单位标注的报告并交付".into())
        .await
        .unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);

    // 1) After QA rejects an already-published root reply, the intervention tells
    // the model NOT to repeat the full previous message.
    {
        let root_calls = root.calls.lock().unwrap();
        assert_eq!(root_calls.len(), 4);
        let rejection_prompt = root_calls[2]
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rejection_prompt.contains("Do NOT repeat or rewrite the full previous message"),
            "expected incremental correction guidance, got: {rejection_prompt}"
        );
        assert!(
            !rejection_prompt.contains("return the complete revised delivery"),
            "should not force full message repetition for already-published root reply: {rejection_prompt}"
        );
    }

    // 2) On the second review, QA receives prior_published_replies containing the
    // first published reply plus incremental_correction_mode so it evaluates the
    // combined user-visible response without demanding repetition.
    {
        let qa_calls = quality.calls.lock().unwrap();
        assert_eq!(qa_calls.len(), 2);
        let second_qa_payload: Value = qa_calls[1]
            .messages
            .iter()
            .rev()
            .find_map(|m| {
                serde_json::from_str::<Value>(&m.content)
                    .ok()
                    .filter(|v| v.get("executor_summary").is_some())
            })
            .expect("second QA submission payload");
        assert_eq!(second_qa_payload["executor_summary"], second_summary);
        assert_eq!(
            second_qa_payload["prior_published_replies"],
            json!([first_summary])
        );
        assert!(second_qa_payload["incremental_correction_mode"].is_string());
    }

    // 3) Chat history shows the earlier reply marked Superseded (with its v1
    // attachment still readable) followed by the concise accepted Delivery (with v2).
    let messages = store.chat_messages(task).await.unwrap();
    let first_msg = messages
        .iter()
        .find(|m| m.content == first_summary)
        .expect("first published reply");
    assert_eq!(first_msg.kind, ChatKind::Reply);
    assert_eq!(first_msg.review_status, Some(ChatReviewStatus::Superseded));
    assert_eq!(first_msg.artifacts.len(), 1);
    let (v1_bytes, _) = store
        .artifact_chunk(task, first_msg.artifacts[0].id, 0)
        .await
        .unwrap();
    assert_eq!(STANDARD.decode(v1_bytes).unwrap(), b"latency = 42\n");

    let second_msg = messages
        .iter()
        .find(|m| m.content == second_summary)
        .expect("incremental correction delivery");
    assert_eq!(second_msg.kind, ChatKind::Delivery);
    assert_eq!(second_msg.review_status, None);
    assert_eq!(second_msg.artifacts.len(), 1);
    let (v2_bytes, _) = store
        .artifact_chunk(task, second_msg.artifacts[0].id, 0)
        .await
        .unwrap();
    assert_eq!(STANDARD.decode(v2_bytes).unwrap(), b"latency = 42 ms\n");
}

#[tokio::test]
async fn read_only_shell_inspection_reply_skips_redundant_independent_qa() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        json!({"step":"run","command":"pwd","intent":"check workspace path","required":false}),
        json!({"step":"reply","summary":"Workspace path inspected with no workspace edits."}),
    ]);
    let quality = Script::new(vec![
        json!({"passed":true,"reason":"should not be called"}),
    ]);
    let (runner, store) = setup(
        &work,
        &db,
        root.clone(),
        Script::new(vec![]),
        Script::new(vec![]),
        quality.clone(),
    )
    .await;
    let task = runner
        .prepare("看看当前工作目录在哪里".into())
        .await
        .unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert!(quality.calls.lock().unwrap().is_empty());
    assert!(report.verification.is_none());
    let reviews = store
        .recent_events(task, 1)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e.kind, EventKind::QualityReview { .. }))
        .count();
    assert_eq!(reviews, 0);
}

#[tokio::test]
async fn parallel_delegated_children_run_qa_concurrently_without_event_id_spam() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Barrier;

    struct ParallelQuality {
        barrier: Arc<Barrier>,
        child_reviews: AtomicUsize,
        max_in_flight: AtomicUsize,
        in_flight: AtomicUsize,
    }

    #[async_trait]
    impl LlmClient for ParallelQuality {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let payload: Value = request
                .messages
                .iter()
                .rev()
                .find_map(|m| serde_json::from_str::<Value>(&m.content).ok())
                .expect("qa json payload");
            // Both children have "delegated assignment" in review_reasons; they must enter QA concurrently.
            let is_child = payload["review_reasons"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|r| r == "delegated assignment"));
            if is_child {
                let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_in_flight.fetch_max(now, Ordering::SeqCst);
                self.child_reviews.fetch_add(1, Ordering::SeqCst);
                self.barrier.wait().await;
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
            }
            Ok(LlmResponse {
                tool_calls: vec![],
                replay: None,
                text: json!({"passed": true, "reason": "改动文件与测试均已核对通过"}).to_string(),
                usage: TokenUsage::default(),
            })
        }
    }

    struct PerChildWorker;
    #[async_trait]
    impl LlmClient for PerChildWorker {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let combined = request
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let filename = if combined.contains("alpha.txt") {
                "alpha.txt"
            } else {
                "beta.txt"
            };
            let text = if combined.contains("wrote ") {
                done().to_string()
            } else {
                edit(filename, filename).to_string()
            };
            Ok(LlmResponse {
                tool_calls: vec![],
                replay: None,
                text,
                usage: TokenUsage::default(),
            })
        }
    }

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![
            subtask("alpha", "executor", "Write alpha.txt", ""),
            subtask("beta", "executor", "Write beta.txt", ""),
        ]),
        done(),
    ]);
    let quality = Arc::new(ParallelQuality {
        barrier: Arc::new(Barrier::new(2)),
        child_reviews: AtomicUsize::new(0),
        max_in_flight: AtomicUsize::new(0),
        in_flight: AtomicUsize::new(0),
    });
    let (runner, store) = setup(
        &work,
        &db,
        root,
        Arc::new(PerChildWorker),
        Script::new(vec![]),
        quality.clone(),
    )
    .await;
    let task = runner
        .prepare("并行生成 alpha.txt 和 beta.txt".into())
        .await
        .unwrap();
    let report = tokio::time::timeout(Duration::from_secs(15), runner.run_prepared(task))
        .await
        .expect("parallel children must not deadlock behind a global qa_node lock")
        .unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(quality.child_reviews.load(Ordering::SeqCst), 2);
    assert_eq!(quality.max_in_flight.load(Ordering::SeqCst), 2);

    let reviews: Vec<_> = store
        .recent_events(task, 1)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::QualityReview { evidence, .. } => Some(evidence),
            _ => None,
        })
        .collect();
    assert!(!reviews.is_empty());
    for evidence in reviews {
        assert!(!evidence.is_empty());
        assert!(
            evidence.iter().all(|line| !line.contains("事件 #")),
            "QualityReview.evidence must not spam raw event IDs: {evidence:?}"
        );
    }
}

#[tokio::test]
async fn routine_passing_check_delivery_lowers_default_qa_reasoning_effort() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let check_cmd = check_file("ok.txt");
    let root = Script::new(vec![
        edit("ok.txt", "verified"),
        verify(&check_cmd),
        done(),
    ]);
    let quality = Script::new(vec![
        json!({"passed": true, "reason": "检查已通过"}),
    ]);
    let store = Arc::new(Store::open(db.path().join("state.db")).await.unwrap());
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().to_owned(),
            budget: Budget::default(),
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: vec![],
            max_revisions: Some(2),
            roles: RoleClients::static_roles(
                RoleClient { client: root, model: ModelId::new("test") },
                RoleClient { client: Script::new(vec![]), model: ModelId::new("test") },
                RoleClient { client: Script::new(vec![]), model: ModelId::new("test") },
                RoleClient {
                    client: quality.clone(),
                    model: ModelId::new("qa-model")
                        .with_effort(polaris_core::ReasoningEffort::new("high").unwrap()),
                },
            ),
        },
    );
    let task = runner
        .prepare("写入 ok.txt 并执行检查".into())
        .await
        .unwrap();
    let report = runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let qa_calls = quality.calls.lock().unwrap();
    assert_eq!(qa_calls.len(), 1);
    assert_eq!(qa_calls[0].model.effort.as_str(), "medium");
}
