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
fn idle() -> Value {
    json!({"step":"idle","reason":"waiting for active delegated children"})
}
fn await_children() -> Value {
    json!({"__await_children": true})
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
fn has_unsettled_spawned_children(request: &LlmRequest) -> bool {
    let Some((spawn_idx, spawn_msg)) = request
        .messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| m.content.contains("\"spawned\":["))
    else {
        return false;
    };
    let mut spawned_ids = Vec::new();
    let mut cursor = spawn_msg.content.as_str();
    let needle = "\"agent_id\":\"";
    while let Some(pos) = cursor.find(needle) {
        let rest = &cursor[pos + needle.len()..];
        if let Some(end) = rest.find('"') {
            spawned_ids.push(&rest[..end]);
            cursor = &rest[end + 1..];
        } else {
            break;
        }
    }
    if spawned_ids.is_empty() {
        return false;
    }
    let after = &request.messages[spawn_idx + 1..];
    spawned_ids.into_iter().any(|id| {
        !after.iter().any(|m| {
            (m.content.contains("[Child completed]")
                || m.content.contains("[Child failed]")
                || m.content.contains("[Child cancelled]"))
                && m.content.contains(id)
        })
    })
}

#[async_trait]
impl LlmClient for Script {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let system = request.system.as_deref().unwrap_or_default().to_owned();
        let unsettled = has_unsettled_spawned_children(&request);
        self.calls.lock().unwrap().push(request);
        let value = if system.starts_with("You are the Assistant reviewing") {
            json!({"level":"allow","confidence":0.9,"rationale":"based on actual acceptance"})
        } else if system.starts_with("You are the Tech Lead") {
            self.corrections.fetch_add(1, Ordering::SeqCst);
            json!({"instruction":"Write done into result.txt and verify it."})
        } else {
            let mut actions = self.actions.lock().unwrap();
            if actions
                .front()
                .is_some_and(|v| v.get("__await_children").and_then(Value::as_bool) == Some(true))
            {
                if unsettled {
                    idle()
                } else {
                    actions.pop_front();
                    actions.pop_front().unwrap_or_else(|| {
                        panic!(
                            "unexpected execution call: {}",
                            self.calls.lock().unwrap().last().unwrap().messages.iter().map(|m|m.content.as_str()).collect::<Vec<_>>().join("\n")
                        )
                    })
                }
            } else {
                actions.pop_front().unwrap_or_else(|| {
                    panic!(
                        "unexpected execution call: {}",
                        self.calls.lock().unwrap().last().unwrap().messages.iter().map(|m|m.content.as_str()).collect::<Vec<_>>().join("\n")
                    )
                })
            }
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
    assert_eq!(followup.usage.tokens_used, 10);
    let lifetime = store.recorded_usage(task, store.last_event_seq(task).await.unwrap()).await.unwrap();
    assert_eq!(lifetime.metered_events, 2);
    assert_eq!(lifetime.input_tokens, 14);
    assert_eq!(lifetime.output_tokens, 6);
    assert_eq!(lifetime.input_tokens_without_cache_breakdown, 14);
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
    worker: Arc<dyn LlmClient>, technical: Arc<dyn LlmClient>, _quality: Arc<dyn LlmClient>,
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
            roles: RoleClients::static_roles(
                binding(root, "gpt-6.1-sol"),
                binding(worker, "gpt-6-luna"),
                binding(technical, "gpt-6.1-sol"),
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
    let root = Script::new(vec![json!({"step":"list_models","intent":"resolve named models"}), delegate(tasks), await_children(), done()]);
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
        executor: RoleSettings {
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
    assert!(primary_workers.calls.lock().unwrap().iter().all(|call| call.model.effort == plan.reasoning_effort));
    assert_eq!(secondary_workers.calls.lock().unwrap()[0].model.effort.as_str(), "vendor-ultra");
    let saved = store.task_model_plan(task).await.unwrap().unwrap();
    assert_eq!(saved.executor.reasoning_effort.as_ref(), Some(&plan.reasoning_effort));
    assert_eq!(saved.executor.model_override, plan.executor.model_override);

    let calls = root.calls.lock().unwrap();
    let system = calls[1].messages.iter().map(|m|m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(!calls[0].system.as_deref().unwrap().contains("provider/new-model-42"));
    for value in ["gpt-6-luna", "provider/new-model-42", "Terra", "gpt-6.1-sol"] {
        assert!(system.contains(value));
    }
    assert!(!system.contains("unlisted-model"));
    assert!(calls[2].messages.iter().any(|message| {
        message.content.contains("unlisted-model") && message.content.contains("not listed")
    }));
}

#[tokio::test]
async fn planner_discovers_dynamic_metadata_and_mixes_explicit_child_models() {
    struct DynamicMetadataProvider {
        planner: Arc<Script>,
        fast_worker: Arc<Script>,
        default_worker: Arc<Script>,
    }
    struct DynamicMetadataClient {
        planner: Arc<Script>,
        fast_worker: Arc<Script>,
        default_worker: Arc<Script>,
    }
    #[async_trait]
    impl models::ModelProvider for DynamicMetadataProvider {
        fn protocols(&self) -> Vec<&str> {
            vec!["dynamic-delegation"]
        }
        fn cost_description(&self, _: &ProviderProfile) -> String {
            "dynamic billing terms".into()
        }
        async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
            Ok(Arc::new(DynamicMetadataClient {
                planner: self.planner.clone(),
                fast_worker: self.fast_worker.clone(),
                default_worker: self.default_worker.clone(),
            }))
        }
        async fn models(&self, _: &ProviderProfile) -> anyhow::Result<Vec<ModelOption>> {
            Ok(vec![
                serde_json::from_value(json!({
                    "id": "planner-tier",
                    "name": "Planner Tier",
                    "capabilities": "complex decomposition",
                    "cost_hint": "higher cost",
                    "limits": {"context": 200000, "input": 180000, "output": 16384},
                    "reasoning_efforts": ["tier_0", "tier_1", "tier_2"],
                    "default_reasoning_effort": "tier_2"
                }))?,
                serde_json::from_value(json!({
                    "id": "fast-tier",
                    "name": "Fast Tier",
                    "capabilities": "bounded edits",
                    "cost_hint": "lower cost",
                    "limits": {"context": 128000, "input": 100000, "output": 8192},
                    "reasoning_efforts": ["tier_0", "tier_1"],
                    "default_reasoning_effort": "tier_0"
                }))?,
            ])
        }
    }
    #[async_trait]
    impl LlmClient for DynamicMetadataClient {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let system = request.system.as_deref().unwrap_or_default();
            if system.contains("independent acceptance review") {
                Quality.complete(request).await
            } else if system.starts_with("The root") {
                self.planner.complete(request).await
            } else if request.messages.iter().any(|m| m.content.contains("write a.txt")) {
                self.fast_worker.complete(request).await
            } else if request.messages.iter().any(|m| m.content.contains("write b.txt")) {
                self.default_worker.complete(request).await
            } else if request.messages.iter().any(|m| m.content.contains("\"automatic_roles\"")) {
                Ok(response(json!({"executor": 0, "tech_director": 0})))
            } else {
                panic!("unexpected worker request: {:?}", request.messages);
            }
        }
    }

    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("polaris.db")).await.unwrap());
    let profile = ProviderProfile {
        id: "conn-dyn".into(),
        name: "Dynamic Connection".into(),
        protocol: "dynamic-delegation".into(),
        model_catalog_url: None,
        endpoint: String::new(),
        default_model: "planner-tier".into(),
    };
    store.put_provider(&profile).await.unwrap();

    let planner = Script::new(vec![
        json!({"step": "list_models", "intent": "inspect delegation options"}),
        delegate(vec![
            json!({
                "title": "fast-worker",
                "role": "executor",
                "model": "fast-tier",
                "reasoning_effort": "tier_1",
                "instruction": "write a.txt",
                "dod": {"criteria": ["a.txt written"], "checks": [check_file("a.txt")]}
            }),
            json!({
                "title": "default-worker",
                "role": "executor",
                "instruction": "write b.txt",
                "dod": {"criteria": ["b.txt written"], "checks": [check_file("b.txt")]}
            }),
        ]),
        await_children(),
        done(),
    ]);
    let fast_worker = Script::new(vec![
        edit("a.txt", "done"),
        verify(&check_file("a.txt")),
        done(),
    ]);
    let default_worker = Script::new(vec![
        edit("b.txt", "done"),
        verify(&check_file("b.txt")),
        done(),
    ]);
    let settings = AppSettings::default();
    let mut plan = models::ModelPlan::new(&settings, &profile);
    plan.reasoning_effort = polaris_core::ReasoningEffort::new("tier_2").unwrap();
    let provider = Arc::new(DynamicMetadataProvider {
        planner: planner.clone(),
        fast_worker: fast_worker.clone(),
        default_worker: default_worker.clone(),
    });
    let models = Arc::new(models::Models::new(store.clone(), vec![provider.clone()]));
    let assistant = RoleClient {
        client: models::ModelProvider::client(provider.as_ref(), &profile)
            .await
            .unwrap(),
        model: ModelId::new("planner-tier").with_effort(plan.reasoning_effort.clone()),
    };
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget {
                max_steps: Some(40),
                max_tokens: None,
                max_wall_clock_secs: Some(15),
            },
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            roles: RoleClients::dynamic(assistant, models, settings, profile, |_| {}),
        },
    );
    let task = prepare_checked_fixture(
        &runner,
        &store,
        "Run mixed explicit and default children".into(),
        Verification::default(),
    )
    .await
    .unwrap();
    store.save_task_model_plan(task, &plan).await.unwrap();
    assert_eq!(
        runner.run_prepared(task).await.unwrap().status,
        TaskStatus::Succeeded
    );

    {
        let planner_calls = planner.calls.lock().unwrap();
        assert!(!planner_calls[0].system.as_deref().unwrap().contains("economy worker"));
        let list_reply = planner_calls[1]
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for expected in [
            "dynamic billing terms",
            "fast-tier",
            "Fast Tier",
            "bounded edits",
            "lower cost",
            "default_reasoning_effort",
        ] {
            assert!(list_reply.contains(expected), "list_models missing {expected}");
        }
    }

    let nodes = store.agents(task).await.unwrap();
    let fast_node = nodes.iter().find(|n| n.title == "fast-worker").unwrap();
    let fast_binding = fast_node.model_binding.as_ref().unwrap();
    assert_eq!(fast_binding.model_override, "fast-tier");
    assert_eq!(fast_binding.reasoning_effort.as_ref().unwrap().as_str(), "tier_1");
}

#[tokio::test]
async fn delegated_roles_receive_the_assignment_once_and_see_project_coordination() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let instruction = "Verify the fixture in your own copy";
    let child = json!({"title":"Verify fixture","role":"executor","instruction":instruction,
        "dod":{"criteria":["fixture verified"],"checks":[SUCCESS_COMMAND]}});
    let root = Script::new(vec![delegate(vec![child]), await_children(), done()]);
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
    assert!(chat.iter().any(|m| m.kind == ChatKind::Message && m.content == instruction));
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
        delegate(vec![child]), await_children(), done(),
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
    assert!(result.verification.is_none());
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
    let root = Script::new(vec![batch, await_children(), verify(integration_check), done()]);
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
    let root = Script::new(vec![verify(limit), batch, await_children(), verify(limit), done()]);
    let workers = Arc::new(ParallelWorkers {
        barrier: Barrier::new(2), check: Some(limit), calls: Mutex::new(vec![]),
    });
    let (runner, store) = setup(&work,&db,root.clone(),workers,Script::new(vec![]),Arc::new(Quality)).await;
    let result = run_checked_fixture(&runner,&store,"Reserve one slot across two branches".into(),dod(&[])).await.unwrap();
    assert_eq!(result.status,TaskStatus::Succeeded);
    let outcome = result.verification.unwrap();
    assert!(!outcome.passed);
    let checks = outcome.check_results;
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
    }
    let calls = root.calls.lock().unwrap();
    assert!(calls.last().unwrap().messages.iter().any(|m| m.content.contains("分支副本检查已通过")));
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
        await_children(),
        verify(check_result), done(),
    ]);
    let technical = Script::new(vec![
        delegate(vec![subtask(
            "implementation",
            "executor",
            "write done",
            check_result,
        )]),
        await_children(),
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
        idle(),
        await_children(),
        done(),
    ]);
    let worker = Arc::new(RepairingWorker {
        script: Script::new(vec![
            json!({"step":"report","current_action":"starting","completed":[],"self_assessment":"working"}),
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
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agent(task, assistant).await.unwrap().status != AgentStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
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
    {
        let mut actions = root.actions.lock().unwrap();
        actions.push_front(json!({
            "step": "reply",
            "summary": "The child check is blocked on the missing result. I passed on your correction."
        }));
        actions.push_front(json!({
            "step": "agent_send",
            "recipient": child.to_string(),
            "content": guidance,
            "intent": "forward user correction to running child"
        }));
    }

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
    assert_eq!(
        messages
            .iter()
            .find(|entry| entry.id == message.id)
            .unwrap()
            .deliveries[0]
            .status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        messages
            .iter()
            .filter(|entry| { entry.kind == ChatKind::Reply && entry.reply_to == Some(message.id) })
            .count(),
        1
    );
    let calls = root.calls.lock().unwrap();
    assert!(calls.len() >= 4);
    assert!(calls
        .iter()
        .all(|call| call.prompt_cache_key == calls[0].prompt_cache_key));
    assert!(calls[2]
        .messages
        .iter()
        .any(|m| m.content.contains(&message.content)));
    assert!(worker
        .script
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|call| call.messages.iter().any(|item| item.content.contains(guidance))));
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
    let root = Script::new(vec![
        delegate(vec![
            subtask("one", "executor", "one", SUCCESS_COMMAND),
            subtask("two", "executor", "two", SUCCESS_COMMAND),
        ]),
        await_children(),
    ]);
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
    let cancel = runner.control_handle();
    let id = prepare_checked_fixture(&runner, &store, "task".into(), dod(&[])).await.unwrap();
    let background = tokio::spawn(async move { runner.run_prepared(id).await });
    tokio::time::timeout(Duration::from_secs(5), entered.wait())
        .await
        .unwrap();
    cancel.cancel_task();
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
            idle(),
            await_children(),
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
        let cancel = runner.control_handle();
        let run = tokio::spawn(async move { runner.run_prepared(task).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            worker.entered.notified().await;
            sibling.entered.notified().await;
        }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while store.agent(task, assistant).await.unwrap().status != AgentStatus::Idle {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let child = store.agents(task).await.unwrap().into_iter()
            .find(|node| node.title == "stopped").unwrap().id;
        assert!(!cancel.cancel_agent(assistant));
        if through_chat {
            {
                let mut actions = root.actions.lock().unwrap();
                actions.push_front(json!({
                    "step": "reply",
                    "summary": "Stopping the requested worker."
                }));
                actions.push_front(json!({
                    "step": "agent_cancel",
                    "agent_id": child.to_string(),
                    "intent": "stop the requested worker"
                }));
            }
            store.send_user_message(task, uuid::Uuid::new_v4(), "Stop the first worker.".into(),
                vec![assistant], false, None).await.unwrap();
        } else {
            assert!(cancel.cancel_agent(child));
            assert!(!cancel.cancel_agent(child));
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
                    .any(|message| message.kind == ChatKind::Reply
                        && message.content.contains("Stopping the requested worker."))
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
        await_children(),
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
    assert!(result.verification.unwrap().passed);
    let snapshot = memory.snapshot(None, None).await.unwrap();
    assert_eq!(snapshot.jobs.len(), 1);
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
async fn recording_nonblocking_todo_keeps_running_and_records_deterministic_check_outcome() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let todo = serde_json::json!({
        "step": "conversation", "action": "record_todo",
        "id": uuid::Uuid::new_v4(), "title": "Optional follow-up",
        "description": "Handle after delivery", "message_id": null,
        "intent": "Record a non-blocking improvement"
    });
    let root = Script::new(vec![todo, edit("result.txt", "done"), verify(&check_file("required.txt")), done()]);
    let (runner, store) = setup(&work, &db, root, Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    let report = run_checked_fixture(&runner, &store, "write done".into(), dod(&[&check_file("required.txt")])).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let outcome = report.verification.unwrap();
    assert!(!outcome.passed);
    assert_eq!(outcome.failed_checks.len(), 1);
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
        idle(),
        await_children(),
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
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agent(task, assistant).await.unwrap().status != AgentStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    {
        let mut actions = root.actions.lock().unwrap();
        actions.push_front(json!({"step":"reply","summary":"Updated and read back."}));
        actions.push_front(json!({"step":"conversation","action":"update_todo","id":id,
            "title":"After","description":"Verified","closed":false,"intent":"update requested todo"}));
    }
    let message = store.send_user_message(task, uuid::Uuid::new_v4(), "Update the todo now".into(), vec![assistant], false, None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if store.chat_messages(task).await.unwrap().iter().any(|m| m.kind == ChatKind::Reply && m.reply_to == Some(message.id)) { break; }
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
    fn report(action: &str) -> Value {
        json!({"step":"report", "current_action":action, "completed":[],
            "self_assessment":"Waiting for the delegated artifact before verifying it"})
    }
    fn directive_from_context(request: &LlmRequest, prefix: &str) -> String {
        request
            .messages
            .iter()
            .rev()
            .find_map(|message| {
                message.content.lines().find_map(|line| {
                    line.strip_prefix(prefix).map(str::to_owned)
                })
            })
            .unwrap_or_else(|| {
                panic!("missing parent directive in mailbox context: {prefix}")
            })
    }

    struct RefiningController(Arc<Script>);
    #[async_trait]
    impl LlmClient for RefiningController {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let mut answer = self.0.complete(request.clone()).await?;
            let mut action: Value = serde_json::from_str(&answer.text).unwrap();
            if action.get("step").and_then(Value::as_str) == Some("agent_send")
                && action.get("content").and_then(Value::as_str) == Some("derive from directive")
            {
                let release = directive_from_context(&request, ROOT_PREFIX);
                action["content"] = json!(format!("{LEAF_PREFIX}{release}; {STATUS}"));
                answer.text = action.to_string();
            }
            Ok(answer)
        }
    }

    struct FollowingLeaf(RepairingWorker);
    #[async_trait]
    impl LlmClient for FollowingLeaf {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            let call_idx = self.0.script.calls.lock().unwrap().len();
            if call_idx == 1 {
                self.0.entered.notify_one();
                self.0.resume.notified().await;
            } else if call_idx == 2 {
                let content = directive_from_context(&request, LEAF_PREFIX);
                self.0
                    .script
                    .actions
                    .lock()
                    .unwrap()
                    .push_front(edit("leaf.txt", &content));
            }
            self.0.script.complete(request).await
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
        idle(),
        await_children(),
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
        idle(),
        await_children(),
        read("leaf.txt", "Technical owner reads the integrated artifact"),
        verify("Technical owner checks the integrated bytes"),
        done(),
    ]);
    let leaf = Arc::new(FollowingLeaf(RepairingWorker {
        script: Script::new(vec![
            report("Waiting for the corrected release"),
            report("Applying parent directive"),
            verify("Leaf verifies leaf.txt"),
            done(),
        ]),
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
    tokio::time::timeout(timeout, async {
        loop {
            let r = store.agent(task, root_id).await.unwrap().status;
            let t = store.agent(task, technical_id).await.unwrap().status;
            if r == AgentStatus::Idle && t == AgentStatus::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let read_intent = "Read the user-requested input while the leaf is blocked";
    let write_intent = "Update existing input while the leaf is blocked";
    {
        let mut queue = root.actions.lock().unwrap();
        let root_steps = vec![
            json!({"step":"replace", "file":"policy.txt", "old":"stale", "new":RELEASE, "intent":write_intent}),
            read("policy.txt", read_intent),
            report("Release policy verified; awaiting subsystem"),
            json!({"step":"agent_send", "recipient":technical_id.to_string(), "content":format!("{ROOT_PREFIX}{RELEASE}"), "intent":"send release directive to technical owner"}),
            json!({"step":"reply", "summary":"Release policy verified; awaiting subsystem"}),
        ];
        for action in root_steps.into_iter().rev() {
            queue.push_front(action);
        }
    }
    {
        let mut queue = technical.actions.lock().unwrap();
        let tech_steps = vec![
            json!({"step":"replace", "file":"format.txt", "old":"stale", "new":STATUS, "intent":write_intent}),
            read("format.txt", read_intent),
            report("Format verified; awaiting corrected leaf"),
            json!({"step":"agent_send", "recipient":leaf_id.to_string(), "content":"derive from directive", "intent":"send derived directive to leaf"}),
            idle(),
        ];
        for action in tech_steps.into_iter().rev() {
            queue.push_front(action);
        }
    }

    let request = store.send_user_message(
        task,
        uuid::Uuid::new_v4(),
        "Update policy.txt to release-42 and read it back now. Pass the correction to the technical owner, who must update and verify format.txt and direct the leaf.".into(),
        vec![root_id],
        false,
        None,
    ).await.unwrap();

    // Wait until BOTH root and technical have executed their parallel updates and sent directives while leaf is still blocked.
    tokio::time::timeout(timeout, async {
        loop {
            let messages = store.chat_messages(task).await.unwrap();
            let root_sent = messages.iter().any(|m| m.sender == ChatSender::Role(root_id) && m.content == format!("{ROOT_PREFIX}{RELEASE}"));
            let tech_sent = messages.iter().any(|m| m.sender == ChatSender::Role(technical_id) && m.content == format!("{LEAF_PREFIX}{EXPECTED}"));
            if root_sent && tech_sent {
                break;
            }
            assert!(!run.is_finished(), "task ended before both controllers sent directives");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();

    assert_eq!(store.agent(task, leaf_id).await.unwrap().status, AgentStatus::Running);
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
    assert_eq!(
        std::fs::read_to_string(work.path().join("policy.txt")).unwrap(),
        RELEASE
    );
    let messages = store.chat_messages(task).await.unwrap();
    assert!(messages
        .iter()
        .find(|msg| msg.id == request.id)
        .unwrap()
        .deliveries
        .iter()
        .any(|delivery| delivery.role == root_id && delivery.status == DeliveryStatus::Delivered));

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
        previous = completed;
    }
}

#[tokio::test]
async fn explaining_failed_task_does_not_mark_original_goal_as_delivered() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        json!({"step":"blocked","reason":"Need credentials before creating required.txt"}),
        json!({"step":"reply","summary":"The required file is missing; the original task is still incomplete."}),
        edit("required.txt", "done"),
        done(),
    ]);
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), Arc::new(Quality)).await;
    let task = prepare_checked_fixture(&runner, &store, "Create required.txt".into(), dod(&[&check_file("required.txt")])).await.unwrap();
    assert_eq!(runner.run_prepared(task).await.unwrap().status, TaskStatus::Halted);
    let halted_root = store.agents(task).await.unwrap().into_iter().find(|n| n.parent_id.is_none() && n.role == AgentRole::Assistant).unwrap();
    let question = store.send_user_message(task, uuid::Uuid::new_v4(), "Why did the task stop?".into(), vec![], false, None).await.unwrap();
    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    let answer = runner.run_followup(task, TaskStatus::Halted).await.unwrap();
    assert_eq!(answer.status, TaskStatus::Halted);
    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Halted);
    let current_root = store.agent(task, halted_root.id).await.unwrap();
    assert_eq!(current_root.status, halted_root.status);
    assert_eq!(current_root.result, halted_root.result);
    let messages = store.chat_messages(task).await.unwrap();
    assert!(messages.iter().any(|m| m.kind == ChatKind::Reply && m.reply_to == Some(question.id) && m.content.contains("still incomplete")));
    assert!(!messages.iter().any(|m| m.kind == ChatKind::Delivery));
    assert!(!work.path().join("required.txt").exists());

    store.send_user_message(task, uuid::Uuid::new_v4(), "Now complete the original task.".into(), vec![], false, None).await.unwrap();
    store.set_task_status(task, TaskStatus::Running).await.unwrap();
    assert_eq!(runner.run_followup(task, TaskStatus::Halted).await.unwrap().status, TaskStatus::Succeeded);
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
        await_children(),
        done(),
    ]);
    let worker = Script::new(vec![edit("result.txt", "done"), done()]);
    let (runner, store) = setup(&work, &db, root.clone(), worker, Script::new(vec![]), Arc::new(Quality)).await;
    let report = runner.run("Write result.txt".into()).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    assert_eq!(store.agents(report.task_id).await.unwrap().iter().filter(|n| n.role == AgentRole::Executor).count(), 1);
    assert_eq!(std::fs::read_to_string(work.path().join("result.txt")).unwrap(), "done");
    assert!(root.calls.lock().unwrap().len() >= 4);
}

#[tokio::test]
async fn finished_child_can_be_reassigned_with_same_identity_and_previous_work() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![subtask("first pass", "executor", "write first.txt", &check_file("first.txt"))]),
        await_children(),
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
    root.actions.lock().unwrap().extend([delegate(vec![next]), await_children(), done()]);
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

#[tokio::test]
async fn terminal_child_failure_wakes_parent_while_unaffected_sibling_runs() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let root = Script::new(vec![
        delegate(vec![
            subtask("failed child", "executor", "write repaired.txt", &check_file("repaired.txt")),
            subtask("independent sibling", "technical", "write sibling.txt", &check_file("sibling.txt")),
        ]),
        idle(),
        edit("repaired.txt", "repaired by parent"),
        await_children(),
        done(),
    ]);
    let failed = Arc::new(RepairingWorker {
        script: Script::new(vec![
            json!({"step":"report","current_action":"checking","completed":[],"self_assessment":"working"}),
            json!({"step":"blocked","reason":"缺少可核实的结果"}),
        ]),
        entered: Notify::new(),
        resume: Notify::new(),
    });
    let sibling = Arc::new(RepairingWorker {
        script: Script::new(vec![edit("sibling.txt", "independent work"), done()]),
        entered: Notify::new(),
        resume: Notify::new(),
    });
    let (runner, store) = setup(&work, &db, root.clone(), failed.clone(), sibling.clone(), Arc::new(Quality)).await;
    let task = runner.prepare("Write both required files".into()).await.unwrap();
    let assistant = store.agents(task).await.unwrap()[0].id;
    let run = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        failed.entered.notified().await;
        sibling.entered.notified().await;
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agent(task, assistant).await.unwrap().status != AgentStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // Release only the failing child while root is Idle and sibling remains running.
    failed.resume.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !work.path().join("repaired.txt").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("parent must wake on ChildFailed and repair in parallel before sibling finishes");
    assert!(!run.is_finished());
    assert_eq!(std::fs::read_to_string(work.path().join("repaired.txt")).unwrap(), "repaired by parent");
    assert!(!work.path().join("sibling.txt").exists());
    sibling.resume.notify_one();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap().status, TaskStatus::Succeeded);
    assert_eq!(std::fs::read_to_string(work.path().join("sibling.txt")).unwrap(), "independent work");
    {
        let calls = root.calls.lock().unwrap();
        assert!(calls.iter().any(|c| c.messages.iter().any(|m| {
            m.content.contains("[Child failed]")
                && m.content.contains("failed child")
                && m.content.contains("缺少可核实的结果")
        })));
    }
    assert_eq!(sibling.script.calls.lock().unwrap().len(), 2);
    let transcript = store.chat_messages(task).await.unwrap();
    assert!(transcript.iter().all(|m| m.sender != ChatSender::User));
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
            idle(),
            json!({"step":"reply","summary":"PREVIOUS_STATUS_ANSWER"}),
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
        tokio::time::timeout(Duration::from_secs(5), async {
            while store.agent(task, assistant).await.unwrap().status != AgentStatus::Idle {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let pool = sqlx::SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new().filename(db.path().join("test.db")),
        ).await.unwrap();
        let interrupt = if linked {
            "CREATE TRIGGER interrupted BEFORE INSERT ON events
             WHEN NEW.kind_type='role_activity' AND json_extract(NEW.kind_json,'$.summary')='已回复并进入空闲等待'
             BEGIN SELECT RAISE(ABORT, 'interrupt waiting reply'); END"
        } else {
            "CREATE TRIGGER interrupted BEFORE INSERT ON chat_messages
             WHEN NEW.kind='reply' AND NEW.reply_to IS NOT NULL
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
        // Never duplicate the status answer across either side of the atomic reply commit.
        assert_eq!(messages.iter().filter(|m| m.content.contains("_STATUS_ANSWER")).count(), 1);
        if linked {
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m.kind == ChatKind::Delivery && m.content == answer)
                    .count(),
                1,
            );
            let calls = after.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            let input = &calls[0].messages;
            assert!(input.iter().any(|m| m.content.contains("Where is the trace?")));
            assert!(input.iter().any(|m| m.content.contains("PREVIOUS_STATUS_ANSWER")));
        } else {
            // Uncommitted reply turn is replayed durably without re-billing the model or losing the answer.
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m.kind == ChatKind::Delivery && m.content == "PREVIOUS_STATUS_ANSWER")
                    .count(),
                1,
            );
        }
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
    let running = tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5), worker.entered.notified()).await.unwrap();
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
    for expected in ["shell command", command, "start the waiting shell operation", "No completed result was saved", "Check its actual outcome"] {
        assert!(recovery.content.contains(expected), "missing {expected}: {}", recovery.content);
    }
    assert!(calls[0].messages.iter().any(|message| message.content.contains("wrote")
        && message.content.contains("waiting-prepared.txt")));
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
        verification: None, status: AgentStatus::Cancelled,result: String::new(),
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
    let assignment = delegate(vec![subtask("slow child", "executor", "write output.txt", &check_file("output.txt"))]);
    let root = Script::new(vec![
        assignment,
        idle(),
        json!({"step":"done","summary":"UNREVIEWED_WATCHDOG_RESULT"}),
        idle(),
        await_children(),
        done(),
    ]);
    let worker = Arc::new(RepairingWorker {
        script: Script::new(vec![edit("output.txt","done"),done()]),
        entered: Notify::new(), resume: Notify::new(),
    });
    let (runner,store)=setup(&work,&db,root.clone(),worker.clone(),Script::new(vec![]),Script::new(vec![])).await;
    let task=runner.prepare("Write output.txt".into()).await.unwrap();
    let assistant = store.agents(task).await.unwrap()[0].id;
    let run=tokio::spawn(async move { runner.run_prepared(task).await });
    tokio::time::timeout(Duration::from_secs(5),worker.entered.notified()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.agent(task, assistant).await.unwrap().status != AgentStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    // Advance only the watchdog clock, not the real execution budget.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(110)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(5), async {
        while root.calls.lock().unwrap().len() < 4 || store.agent(task, assistant).await.unwrap().status != AgentStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(root.calls.lock().unwrap().len(), 4);
    assert!(!run.is_finished());
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(120)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(root.calls.lock().unwrap().len(), 4, "same quiet period must not repeat");
    worker.resume.notify_one();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap().status,TaskStatus::Succeeded);
    assert!(!store.chat_messages(task).await.unwrap().iter()
        .any(|m| m.content.contains("UNREVIEWED_WATCHDOG_RESULT")));
    let calls=root.calls.lock().unwrap();
    assert!(calls.len() >= 5);
    assert!(calls[2].messages.iter().any(|m| m.content.contains("[Child quiet notice]") && m.content.contains("slow child")));
}

#[tokio::test]
async fn successful_checks_are_invalidated_after_a_real_edit() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git").args(["init","-q"]).current_dir(work.path()).status().unwrap().success());
    let command=if cfg!(windows) {"echo x>>.git\\check-counter"} else {"printf x >> .git/check-counter"};
    let root=Script::new(vec![edit("result.txt","draft"),verify(command),
        edit("result.txt","done"),verify(&check_file("result.txt")),done()]);
    let (runner,store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),Script::new(vec![])).await;
    let result=run_checked_fixture(&runner,&store,"Write the final result".into(),dod(&[command])).await.unwrap();
    assert_eq!(result.status,TaskStatus::Succeeded);
    let marker=std::fs::read_to_string(work.path().join(".git/check-counter")).unwrap();
    assert_eq!(marker.matches('x').count(),1,"stale check must not be replayed");
    let outcome = result.verification.unwrap();
    assert!(outcome.passed);
    assert_eq!(outcome.check_results.len(), 1);
    assert_eq!(outcome.check_results[0].command, check_file("result.txt"));
}

#[tokio::test]
async fn stopping_parent_preserves_unmerged_worker_changes_and_recovery_path() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let root=Script::new(vec![delegate(vec![subtask("partial work","executor","write partial.txt",SUCCESS_COMMAND)]), await_children()]);
    let worker=Arc::new(RepairingWorker {
        script:Script::new(vec![edit("partial.txt","valuable unmerged work"),done()]),
        entered:Notify::new(),resume:Notify::new(),
    });
    let (runner,store)=setup(&work,&db,root,worker.clone(),Script::new(vec![]),Arc::new(Quality)).await;
    let task=runner.prepare("Write partial work".into()).await.unwrap();
    let cancel=runner.control_handle();
    let run=tokio::spawn(async move {runner.run_prepared(task).await});
    tokio::time::timeout(Duration::from_secs(5),worker.entered.notified()).await.unwrap();
    cancel.cancel_task();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap().status,TaskStatus::Aborted);
    let child=store.agents(task).await.unwrap().into_iter().find(|n|n.role==AgentRole::Executor).unwrap();
    assert_eq!(child.status,AgentStatus::Cancelled);
    let recovery=std::path::Path::new(child.result.split_once("工作副本：").unwrap().1.trim());
    assert_eq!(std::fs::read_to_string(recovery.join("partial.txt")).unwrap(),"valuable unmerged work");
    assert!(!work.path().join("partial.txt").exists());
    std::fs::remove_dir_all(recovery).unwrap();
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
                1 => {assert!(request.messages.iter().any(|m|m.content.contains("additional.txt")));Ok(response(edit("additional.txt","verified")))}
                2 => Ok(response(json!({"step":"read","file":"additional.txt","intent":"verify the requested contents"}))),
                3 => Ok(response(done())),
                _ => panic!("unexpected child execution call {n}"),
            }
        }
    }
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let root=Script::new(vec![delegate(vec![subtask("worker","executor","write original.txt",&check_file("original.txt"))]), await_children(), done()]);
    let child=Arc::new(Child{entered:Notify::new(),release:Notify::new(),calls:AtomicUsize::new(0),reply_calls:AtomicUsize::new(0)});
    let (runner,store)=setup(&work,&db,root,child.clone(),Script::new(vec![]),Script::new(vec![])).await;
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
    assert_eq!(child.calls.load(Ordering::SeqCst),4);
    assert_eq!(child.reply_calls.load(Ordering::SeqCst),0);
    assert_eq!(store.chat_messages(task).await.unwrap().iter().find(|m|m.id==msg.id).unwrap().deliveries[0].status,DeliveryStatus::Delivered);
}

#[tokio::test]
async fn failed_child_does_not_acknowledge_unexecuted_request_and_warns_parent_without_blocking() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let root=Script::new(vec![
        delegate(vec![subtask("worker","executor","write original.txt",&check_file("original.txt"))]),
        await_children(),
        done(),done(),
    ]);
    let child=Arc::new(RepairingWorker {
        script:Script::new(vec![edit("original.txt","original work"),json!({"step":"blocked","reason":"Cannot complete the requested additional operation."})]),
        entered:Notify::new(),resume:Notify::new(),
    });
    let (runner,store)=setup(&work,&db,root.clone(),child.clone(),Script::new(vec![]),Script::new(vec![])).await;
    let task=runner.prepare("Complete original and addressed work.".into()).await.unwrap();
    let run=tokio::spawn(async move{runner.run_prepared(task).await});
    tokio::time::timeout(Duration::from_secs(5),child.entered.notified()).await.unwrap();
    let worker=store.agents(task).await.unwrap().into_iter().find(|n|n.role==AgentRole::Executor).unwrap();
    let msg=store.send_user_message(task,uuid::Uuid::new_v4(),"Also write additional.txt".into(),vec![worker.id],false,None).await.unwrap();
    child.resume.notify_one();
    let report=tokio::time::timeout(Duration::from_secs(5),run).await.unwrap().unwrap().unwrap();
    // One-time non-blocking reminder on first done; second done delivers cleanly without locking the task.
    assert_eq!(report.status,TaskStatus::Succeeded);
    assert!(root.calls.lock().unwrap().len() >= 3);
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
async fn native_image_tool_delivers_actual_bytes_without_qa_blocking() {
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
    let (runner,store)=setup_with_allowance(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),Script::new(vec![]),None).await;
    let task=runner.prepare("Generate a product concept image".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    assert_eq!(root.0.load(Ordering::SeqCst),2);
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
async fn default_replace_accepts_measured_edits_without_qa_blocking() {
    let defaults = polaris_core::RuntimeTuning::default();
    assert_eq!(defaults.replace_kib, 64);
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
        let (runner, _) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), Script::new(vec![])).await;
        let task = runner.prepare("Update the specified block".into()).await.unwrap();
        let report = runner.run_prepared(task).await.unwrap();
        assert_eq!(report.status, TaskStatus::Succeeded);
        assert_eq!(std::fs::read_to_string(work.path().join(file)).unwrap(), new);
        assert_eq!(root.calls.lock().unwrap().len(), 2);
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
    assert_eq!(root.calls.lock().unwrap().len(), 2);
    assert_eq!(std::fs::read_to_string(work.path().join("README.md")).unwrap(), "fixed\n");
}

#[tokio::test]
async fn delivery_recovery_restores_the_original_check_without_repeating_command() {
    let work = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let command = if cfg!(windows) {
        "echo x>>count.txt && echo original-result"
    } else {
        "printf x >> count.txt && echo original-result"
    };
    let root = Script::new(vec![verify(command), done()]);
    let (runner, store) = setup(&work, &db, root.clone(), Script::new(vec![]), Script::new(vec![]), Script::new(vec![])).await;
    let task = runner.prepare("Record exactly one successful check".into()).await.unwrap();
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new().filename(db.path().join("test.db")),
    ).await.unwrap();
    sqlx::query("CREATE TRIGGER interrupt_commit BEFORE UPDATE OF status ON tasks
        WHEN NEW.status='succeeded' BEGIN SELECT RAISE(ABORT, 'interrupted commit'); END")
        .execute(&pool).await.unwrap();
    let error = runner.run_prepared(task).await.expect_err("delivery should be interrupted");
    assert!(error.to_string().contains("interrupted commit"), "{error}");
    sqlx::query("DROP TRIGGER interrupt_commit").execute(&pool).await.unwrap();
    assert!(store.resume_submitted_task(TaskId::new(), "finish checked delivery", task).await.unwrap());
    let report = runner.run_continued(task).await.unwrap();
    assert_eq!(report.status, TaskStatus::Succeeded);
    let verification = report.verification.unwrap();
    assert!(verification.passed);
    assert_eq!(verification.check_results.len(), 1);
    assert_eq!(verification.check_results[0].stdout.trim(), "original-result");
    assert_eq!(root.calls.lock().unwrap().len(), 2);
    assert_eq!(std::fs::read_to_string(work.path().join("count.txt")).unwrap().trim(), "x");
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
    let (runner,store)=setup(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),Script::new(vec![])).await;
    let task=runner.prepare("Write and verify result.txt".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    let check=report.verification.unwrap();
    assert!(check.passed);
    assert_eq!(check.check_results.len(),1);
    assert_eq!(check.check_results[0].command,command);
    assert_eq!(std::fs::read_to_string(work.path().join(".git/check-counter")).unwrap().trim(),"x");
    assert!(store.agents(task).await.unwrap().iter().all(|n|n.role!=AgentRole::QualityGate));
}

#[tokio::test]
async fn failed_required_check_preserves_deterministic_failure_in_outcome() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("result.txt"),"draft").unwrap();
    let root=Script::new(vec![
        json!({"step":"run","required":true,"command":if cfg!(windows) {"exit /b 1"} else {"exit 1"},"intent":"required check"}),
        json!({"step":"deliver","summary":"Deliver with failed check evidence","files":["result.txt"]}),
    ]);
    let (runner,store)=setup(&work,&db,root.clone(),Script::new(vec![]),Script::new(vec![]),Script::new(vec![])).await;
    let task=runner.prepare("Verify the final result".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    let outcome = report.verification.unwrap();
    assert!(!outcome.passed);
    assert_eq!(outcome.failed_checks[0].exit_code, 1);
    assert_eq!(outcome.check_results[0].exit_code, 1);
    assert!(store.agents(task).await.unwrap().iter().all(|n|n.role!=AgentRole::QualityGate));
    assert!(store.chat_messages(task).await.unwrap().iter().any(|m| m.kind==ChatKind::Delivery));
    assert_eq!(root.calls.lock().unwrap().len(),2);
}

#[tokio::test]
async fn later_mutation_invalidates_earlier_passed_check_receipt() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let check=check_result_content(work.path());
    let root=Script::new(vec![
        edit("result.txt","done"),
        json!({"step":"run","required":true,"command":check,"intent":"verify expected contents"}),
        edit("result.txt","wrong"),
        json!({"step":"reply","summary":"Finished editing"}),
    ]);
    let (runner,store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),Script::new(vec![])).await;
    let task=runner.prepare("Write and test result.txt".into()).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    assert!(report.verification.is_none(), "stale check before later edit must be evicted");
    assert_eq!(store.chat_messages(task).await.unwrap().iter().filter(|m|m.kind==ChatKind::Tool && m.content.contains(check)).count(), 1);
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
async fn a_later_required_check_evicts_earlier_stale_check_results() {
    let work=tempfile::tempdir().unwrap();
    let db=tempfile::tempdir().unwrap();
    let check=check_result_content(work.path());
    let mutator=if cfg!(windows) {"echo wrong>result.txt"} else {"printf wrong > result.txt"};
    let root=Script::new(vec![edit("result.txt","done"),verify(check),verify(mutator),done()]);
    let (runner,store)=setup(&work,&db,root,Script::new(vec![]),Script::new(vec![]),Script::new(vec![])).await;
    let task=prepare_checked_fixture(&runner,&store,"Write and verify result.txt".into(), Verification {
        criteria:vec![], checks:vec![check.into(),mutator.into()]
    }).await.unwrap();
    let report=runner.run_prepared(task).await.unwrap();
    assert_eq!(report.status,TaskStatus::Succeeded);
    let result=report.verification.unwrap();
    assert!(result.passed);
    assert_eq!(result.check_results.len(), 1);
    assert_eq!(result.check_results[0].command, mutator);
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
async fn ordinary_read_surfaces_memory_recall_without_aborting_planned_batch() {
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
                    assert!(marker.exists(), "memory recall must not abort the already planned batch");
                    assert!(wire.contains("TAIL_ONLY_MAP"), "read tail still executes");
                    assert!(!wire.contains("discarded"), "memory recall must not discard planned steps");
                    assert!(wire.contains("ledger/materialized/index.json"), "memory recall still surfaces as non-blocking context");
                    json!({"step":"reply","summary":"Completed batch and noted recalled memory."})
                },
                1 => {
                    assert!(marker.exists(), "a batch without a recall candidate should finish unchanged");
                    assert!(!wire.contains("discarded") && !wire.contains("ledger/materialized/index.json"));
                    json!({"step":"reply","summary":"Reran the original aggregation."})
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
        assert_eq!(primary.calls.load(Ordering::SeqCst), 2);
        assert!(work.path().join("recomputed").exists());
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
