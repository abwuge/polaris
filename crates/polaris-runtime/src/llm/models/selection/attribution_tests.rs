//! Regressions for candidate ordering and historical usage attribution.
use super::*;
use crate::llm::{models::ModelProvider, LlmClient, LlmError, LlmResponse};
use polaris_core::{
    AgentId, AgentNode, AgentRole, AgentStatus, Event, EventKind, EventSeq, Goal, ModelOption,
    RoleStatus, TaskState, TaskStatus,
};
use std::sync::Arc;

fn option(id: &str) -> ModelOption {
    ModelOption {
        limits: None,
        id: id.into(),
        name: id.into(),
        capabilities: None,
        cost_hint: None,
        default_reasoning_effort: None,
        reasoning_efforts: None,
    }
}

fn profile(id: &str, default_model: &str) -> ProviderProfile {
    ProviderProfile {
        id: id.into(),
        name: id.into(),
        protocol: "order".into(),
        model_catalog_url: None,
        endpoint: String::new(),
        default_model: default_model.into(),
    }
}

/// The primary lists a model without a catalog entry before a documented one.
struct Inventory;

#[async_trait::async_trait]
impl ModelProvider for Inventory {
    fn protocols(&self) -> Vec<&str> {
        vec!["order"]
    }
    async fn client(&self, _: &ProviderProfile) -> Result<Arc<dyn LlmClient>> {
        Ok(Arc::new(OrderPlanner))
    }
    async fn models(&self, profile: &ProviderProfile) -> Result<Vec<ModelOption>> {
        Ok(match profile.id.as_str() {
            "primary" => vec![option("future-model-x"), option("gpt-6-luna")],
            _ => vec![option("gpt-6-luna")],
        })
    }
}

struct OrderPlanner;

#[async_trait::async_trait]
impl LlmClient for OrderPlanner {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let input: serde_json::Value = serde_json::from_str(&request.messages[0].content).unwrap();
        let candidates = input["candidates"].as_object().unwrap();
        let at = |index: usize| &candidates[&index.to_string()];
        let find = |connection: &str, model: &str| {
            (0..candidates.len())
                .find(|index| at(*index)["connection_id"] == connection && at(*index)["model"] == model)
                .unwrap_or_else(|| panic!("missing candidate {connection}/{model}"))
        };
        // The task's main model, then every explicitly configured connection default.
        assert_eq!((at(0)["connection_id"].as_str(), at(0)["model"].as_str()), (Some("primary"), Some("main")));
        assert_eq!((at(1)["connection_id"].as_str(), at(1)["model"].as_str()), (Some("second"), Some("second-default")));
        // A catalog entry neither promotes the older documented model nor
        // hides the unknown newer model; discovered order is kept.
        let future = find("primary", "future-model-x");
        let documented = find("primary", "gpt-6-luna");
        assert!(future < documented, "catalog entry must not reorder discovered models");
        assert!(at(future)["notes"].is_null());
        assert!(at(documented)["notes"]["capabilities"].is_string());
        assert!(at(documented)["notes"]["cost_hint"].is_string());
        // Same model name on another connection remains a separate candidate.
        let other = find("second", "gpt-6-luna");
        assert_ne!(other, documented);
        Ok(LlmResponse {
            tool_calls: vec![],
            replay: None,
            text: serde_json::json!({ "executor": future, "quality_gate": other }).to_string(),
            usage: TokenUsage { input_tokens: 3, output_tokens: 1, ..TokenUsage::default() },
        })
    }
}

#[tokio::test]
async fn explicit_defaults_lead_and_catalog_notes_do_not_reorder_or_gate_candidates() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path().join("test.db")).await.unwrap());
    let primary = profile("primary", "main");
    let second = profile("second", "second-default");
    store.put_provider(&primary).await.unwrap();
    store.put_provider(&second).await.unwrap();
    store.set_primary_model(&primary.id, "main").await.unwrap();
    let settings = store.load_app_settings().await.unwrap();
    let models = Models::new(store.clone(), vec![Arc::new(Inventory)]);
    let assistant = models.role(&RoleSettings::default(), &primary).await.unwrap();
    let goal = Goal { id: polaris_core::GoalId::new(), text: "ordinary work".into() };
    let selection = models
        .choose(&settings, &primary, &assistant, &goal, None, &["executor", "quality_gate"])
        .await
        .unwrap();
    assert_eq!(selection.usage.total(), 4);
    assert_eq!(selection.plan.executor.profile_id, "primary");
    assert_eq!(selection.plan.executor.model_override, "future-model-x");
    assert_eq!(selection.plan.quality_gate.profile_id, "second");
    assert_eq!(selection.plan.quality_gate.model_override, "gpt-6-luna");
    // Roles that were not requested keep the configured main model.
    assert_eq!(selection.plan.tech_director.model_override, "main");
}

fn role(profile: &str, model: &str) -> RoleSettings {
    RoleSettings { profile_id: profile.into(), model_override: model.into(), reasoning_effort: None }
}

async fn finished_task(store: &Store, goal: &Goal, plan: &ModelPlan) -> TaskId {
    let task = TaskId::new();
    store
        .put_task(&TaskState { id: task, goal_id: goal.id, status: TaskStatus::Succeeded }, "work")
        .await
        .unwrap();
    store.set_memory_task_enabled(task, true).await.unwrap();
    store.save_task_model_plan(task, plan).await.unwrap();
    task
}

async fn node(store: &Store, task: TaskId, role: AgentRole, binding: Option<RoleSettings>) -> AgentId {
    let id = AgentId::new();
    store
        .put_agent(&AgentNode {
            id,
            task_id: task,
            parent_id: None,
            role,
            model_binding: binding,
            title: "role".into(),
            instruction: String::new(),
            verification: None,
            status: AgentStatus::Succeeded,
            wait_reason: None,
            wait_target: None,
            result: String::new(),
        })
        .await
        .unwrap();
    id
}

async fn metered(store: &Store, task: TaskId, seq: u64, agent: Option<AgentId>, role: AgentRole, model: &str, input: u32) {
    store
        .append_event(&Event {
            seq: EventSeq(seq),
            task_id: task,
            agent_id: agent,
            timestamp: chrono::Utc::now(),
            kind: EventKind::RoleActivity {
                role,
                status: RoleStatus::Completed,
                model: model.into(),
                model_binding: None,
                summary: String::new(),
                input_tokens: input,
                output_tokens: 1,
                cached_input_tokens: None,
            },
            executor_intent: None,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn history_is_credited_only_to_the_connection_that_actually_ran() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path().join("test.db")).await.unwrap();
    let goal = Goal { id: polaris_core::GoalId::new(), text: "history".into() };
    store.put_goal(&goal).await.unwrap();
    let plan = ModelPlan {
        executor: role("plan", "shared-model"),
        tech_director: role("plan", "director-model"),
        reflection: role("plan", "reflect-model"),
        ..ModelPlan::default()
    };
    let task = finished_task(&store, &goal, &plan).await;

    // Ordinary branch: an unbound role ran on the plan's binding.
    let ordinary = node(&store, task, AgentRole::Executor, None).await;
    metered(&store, task, 1, Some(ordinary), AgentRole::Executor, "shared-model", 10).await;
    // Explicit delegation of the same model name to another connection.
    let delegated = node(&store, task, AgentRole::Executor, Some(role("other", "shared-model"))).await;
    metered(&store, task, 2, Some(delegated), AgentRole::Executor, "shared-model", 20).await;
    // Economy worker or explicit model on another connection.
    let economy = node(&store, task, AgentRole::Executor, Some(role("other", "economy-model"))).await;
    metered(&store, task, 3, Some(economy), AgentRole::Executor, "economy-model", 30).await;
    // Rebound node: usage from before the rebinding cannot be placed.
    let rebound = node(&store, task, AgentRole::Executor, Some(role("other", "new-model"))).await;
    metered(&store, task, 4, Some(rebound), AgentRole::Executor, "old-model", 40).await;
    // Usage without a node whose model differs from the plan cannot be placed.
    metered(&store, task, 5, None, AgentRole::Executor, "unplanned-model", 50).await;
    // A binding with no connection falls back to the plan, guarded by model.
    let partial = node(&store, task, AgentRole::TechDirector, Some(role("", "director-model"))).await;
    metered(&store, task, 6, Some(partial), AgentRole::TechDirector, "director-model", 60).await;

    // Reflection: only confirmed requests on the planned model are credited
    // to the planned connection; a fallback model on an unknown connection is not.
    sqlx::query(
        "INSERT INTO memory_jobs(id,task_id,status,attempts,message,tokens_used,next_run)
         VALUES('job-1',?,'completed',1,'',0,0)",
    )
    .bind(task.to_string())
    .execute(&store.pool)
    .await
    .unwrap();
    for (input, output, model, outcome) in [
        (Some(100), Some(10), "reflect-model", "completed"),
        (None, None, "reflect-model", "timeout"),
        (Some(200), Some(20), "fallback-model", "completed"),
    ] {
        sqlx::query(
            "INSERT INTO memory_reflection_requests(job_id,reserved_tokens,input_tokens,output_tokens,model,duration_ms,outcome)
             VALUES('job-1',5000,?,?,?,1000,?)",
        )
        .bind(input)
        .bind(output)
        .bind(model)
        .bind(outcome)
        .execute(&store.pool)
        .await
        .unwrap();
    }

    let outcomes = store.model_outcomes("work").await.unwrap();
    let mut seen: Vec<_> = outcomes
        .iter()
        .map(|o| (o.role.as_str(), o.connection_id.as_str(), o.model.as_str(), o.input_tokens))
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            ("executor", "other", "economy-model", 30),
            ("executor", "other", "shared-model", 20),
            ("executor", "plan", "shared-model", 10),
            ("reflection", "plan", "reflect-model", 100),
            ("tech_director", "plan", "director-model", 60),
        ]
    );
    let reflection = outcomes.iter().find(|o| o.role == "reflection").unwrap();
    assert_eq!(reflection.output_tokens, 10);
    assert_eq!(reflection.timeout_runs, Some(1));
    assert_eq!(reflection.successful_runs, 1);
}

#[tokio::test]
async fn switching_connections_with_the_same_model_keeps_usage_at_the_time_of_the_run() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path().join("test.db")).await.unwrap();
    let goal = Goal { id: polaris_core::GoalId::new(), text: "two connections".into() };
    store.put_goal(&goal).await.unwrap();
    let plan = ModelPlan { executor: role("last", "shared"), ..ModelPlan::default() };
    let task = finished_task(&store, &goal, &plan).await;
    let executor = node(&store, task, AgentRole::Executor, None).await;
    for (seq, connection, tokens) in [(1, "first", 10), (3, "last", 20)] {
        let mut current = store.agent(task, executor).await.unwrap();
        current.model_binding = Some(role(connection, "shared"));
        store.put_agent(&current).await.unwrap();
        store.append_event(&Event {
            seq: EventSeq(seq), task_id: task, agent_id: Some(executor), timestamp: chrono::Utc::now(),
            kind: EventKind::AgentChanged { node: current }, executor_intent: None,
        }).await.unwrap();
        metered(&store, task, seq + 1, Some(executor), AgentRole::Executor, "shared", tokens).await;
    }
    // A metered call can end before the saved node is updated (e.g. QA).
    store.append_event(&Event {
        seq: EventSeq(5), task_id: task, agent_id: Some(executor), timestamp: chrono::Utc::now(),
        kind: EventKind::RoleActivity {
            role: AgentRole::Executor, status: RoleStatus::Completed, model: "shared".into(),
            model_binding: Some(role("first", "shared")), summary: String::new(),
            input_tokens: 1, output_tokens: 1, cached_input_tokens: None,
        }, executor_intent: None,
    }).await.unwrap();
    let history = store.model_outcomes("work").await.unwrap();
    let counts: Vec<_> = history.iter().map(|o| (o.connection_id.as_str(), o.input_tokens)).collect();
    assert_eq!(counts, [("first", 11), ("last", 20)]);
}

#[tokio::test]
async fn history_scan_is_bounded_to_recent_tasks() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path().join("test.db")).await.unwrap();
    let goal = Goal { id: polaris_core::GoalId::new(), text: "window".into() };
    store.put_goal(&goal).await.unwrap();
    let plan = ModelPlan { executor: role("plan", "ancient-model"), ..ModelPlan::default() };
    let ancient = finished_task(&store, &goal, &plan).await;
    metered(&store, ancient, 1, None, AgentRole::Executor, "ancient-model", 5).await;
    sqlx::query("UPDATE tasks SET updated_at='2000-01-01T00:00:00Z' WHERE id=?")
        .bind(ancient.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
    assert_eq!(store.model_outcomes("work").await.unwrap().len(), 1);
    let recent = ModelPlan { executor: role("plan", "recent-model"), ..ModelPlan::default() };
    for _ in 0..OUTCOME_TASK_WINDOW {
        finished_task(&store, &goal, &recent).await;
    }
    assert!(store.model_outcomes("work").await.unwrap().is_empty());
}

#[tokio::test]
async fn model_outcomes_report_behavior_failure_rates_when_telemetry_present() {
    use crate::calibration::{BehaviorEventInput, BehaviorEventKind};
    use polaris_core::{ExecutionTransport, PromptProfile};

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path().join("test.db")).await.unwrap();
    let goal = Goal { id: polaris_core::GoalId::new(), text: "telemetry".into() };
    store.put_goal(&goal).await.unwrap();
    let plan = ModelPlan { executor: role("conn-a", "model-x"), ..ModelPlan::default() };
    let task = finished_task(&store, &goal, &plan).await;
    metered(&store, task, 1, None, AgentRole::Executor, "model-x", 50).await;

    for (kind, detail) in [
        (BehaviorEventKind::Turn, None),
        (BehaviorEventKind::Turn, None),
        (BehaviorEventKind::Turn, None),
        (BehaviorEventKind::Turn, None),
        (BehaviorEventKind::FormatRepair, Some("parse_error")),
        (BehaviorEventKind::Repetition, Some("repetition")),
        (BehaviorEventKind::ReplaceOk, None),
        (BehaviorEventKind::ReplaceConflict, Some("no_match")),
        (BehaviorEventKind::QaPass, None),
        (BehaviorEventKind::QaRework, None),
    ] {
        store
            .record_behavior_event(BehaviorEventInput {
                task_id: task,
                workspace: "work".into(),
                agent_id: None,
                role: AgentRole::Executor,
                connection_id: "conn-a".into(),
                model: "model-x".into(),
                transport: ExecutionTransport::Functions,
                profile: PromptProfile::Generic,
                kind,
                detail: detail.map(str::to_owned),
            })
            .await;
    }

    let outcomes = store.model_outcomes("work").await.unwrap();
    assert_eq!(outcomes.len(), 1);
    let o = &outcomes[0];
    assert_eq!(o.format_failure_rate, Some(0.25));
    assert_eq!(o.repetition_rate, Some(0.25));
    assert_eq!(o.replace_conflict_rate, Some(0.5));
    assert_eq!(o.qa_rework_rate, Some(0.5));
}
