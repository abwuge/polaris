use super::*;
use crate::llm::{
    allowance::TaskAllowance, models::ModelProvider, LlmError, LlmRequest, LlmResponse,
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    Choices,
    Malformed,
    Incomplete,
    Unmetered,
    SingleCandidate,
}

#[derive(Clone)]
struct Planner {
    reply: Reply,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl ModelProvider for Planner {
    fn protocols(&self) -> Vec<&str> {
        vec!["fixture"]
    }

    async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
        Ok(Arc::new(self.clone()))
    }
}

#[async_trait::async_trait]
impl LlmClient for Planner {
    async fn complete(&self, request: LlmRequest) -> std::result::Result<LlmResponse, LlmError> {
        assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
        assert_eq!(request.model.id, "main");
        assert_eq!(request.model.effort.as_str(), "high");
        let usage = TokenUsage {
            input_tokens: 24,
            output_tokens: 5,
            cached_input_tokens: Some(8),
            ..Default::default()
        };
        let text = match self.reply {
            Reply::Choices => r#"{"executor":1,"quality_gate":1}"#,
            Reply::Malformed => "invalid",
            Reply::Incomplete => return Err(LlmError::Incomplete { usage: Some(usage) }),
            Reply::Unmetered => return Err(LlmError::Incomplete { usage: None }),
            Reply::SingleCandidate => panic!("no planner call needed"),
        };
        Ok(LlmResponse {
            text: text.into(),
            tool_calls: vec![],
            replay: None,
            usage,
        })
    }
}

async fn check_selection(reply: Reply) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path().join("test.db")).await.unwrap());
    let primary = ProviderProfile {
        id: "planner".into(),
        name: "Planner".into(),
        protocol: "fixture".into(),
        endpoint: String::new(),
        default_model: "main".into(),
        model_catalog_url: None,
    };
    store.put_provider(&primary).await.unwrap();
    let planner = Arc::new(Planner {
        reply,
        calls: Arc::default(),
    });
    let models = Arc::new(Models::new(store.clone(), vec![planner.clone()]));
    let assistant = RoleClient {
        client: planner.clone(),
        model: ModelId::new("main").with_effort(ReasoningEffort::new("high").unwrap()),
    };
    const LIMIT: u64 = 100_000;
    let budget = Budget {
        max_tokens: (reply != Reply::Malformed).then_some(LIMIT),
        ..Default::default()
    };
    let settings = AppSettings {
        task_budget: budget,
        ..Default::default()
    };
    let mut plan = ModelPlan::new(&settings, &primary);
    if reply != Reply::SingleCandidate {
        // The root has since switched connections and effort, keeping the same
        // model ID. Its current binding must neither override nor be overwritten
        // by the independent selection request.
        let other = ProviderProfile {
            id: "switched".into(),
            ..primary.clone()
        };
        store.put_provider(&other).await.unwrap();
        plan.assistant.profile_id = other.id;
        plan.assistant.reasoning_effort = Some(ReasoningEffort::new("low").unwrap());
    }
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: tmp.path().into(),
            budget,
            context: ContextSettings::default(),
            files: FileSettings::default(),
            preview_formats: Vec::new(),
            max_revisions: None,
            roles: RoleClients::dynamic(assistant, models, settings, primary, |_| {}),
        },
    );
    let task = runner
        .prepare("Select optional roles".into())
        .await
        .unwrap();
    store.save_task_model_plan(task, &plan).await.unwrap();
    let mut root = store.agents(task).await.unwrap().pop().unwrap();
    root.model_binding = Some(plan.assistant.clone());
    store.put_agent(&root).await.unwrap();
    let delegated_in_flight = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    let allowance = if let Some(limit) = budget.max_tokens {
        Some(
            TaskAllowance::persisted(limit, store.clone(), task, delegated_in_flight.clone())
                .await
                .unwrap()
                .0,
        )
    } else {
        None
    };
    let run = RunContext {
        all_roles: false,
        runner,
        task,
        active_worktree: None,
        tree_started: None,
        initial_billed: 0,
        root: root.id,
        goal: store
            .get_goal(store.get_task(task).await.unwrap().0.goal_id)
            .await
            .unwrap(),
        root_followup: None,
        root_need: None,
        round: store.begin_task_round(task, None).await.unwrap(),
        previous_status: None,
        review_saved_work: false,
        started: Instant::now(),
        allowance,
        usage: Mutex::default(),
        events: Mutex::new(Telemetry::new(task, EventSeq::ZERO)),
        event_start: EventSeq::ZERO,
        chat_start: 0,
        chat_lock: Mutex::default(),
        delegated_in_flight,
        qa_node: Mutex::default(),
        reviewer: OnceCell::new(),
        role_clients: Mutex::default(),
        automatic_plan: OnceCell::new(),
        delegation_models: OnceCell::new(),
        last_verification: Mutex::default(),
    };
    let (worker, review) = tokio::join!(
        run.binding(AgentRole::Executor),
        run.binding(AgentRole::QualityGate)
    );
    worker.unwrap();
    review.unwrap();
    let saved = store.task_model_plan(task).await.unwrap().unwrap();
    let expected = if reply == Reply::Choices {
        "switched"
    } else {
        "planner"
    };
    assert_eq!(saved.executor.profile_id, expected);
    assert_eq!(saved.quality_gate.profile_id, expected);
    assert_eq!(saved.assistant, plan.assistant);
    assert_eq!(
        store.agents(task).await.unwrap()[0].model_binding,
        root.model_binding
    );
    assert_eq!(
        planner.calls.load(Ordering::SeqCst),
        usize::from(reply != Reply::SingleCandidate)
    );

    let metered = !matches!(reply, Reply::Unmetered | Reply::SingleCandidate);
    let billed = if metered { 29 } else { 0 };
    let (steps, tokens, _, _) = store.get_progress(task).await.unwrap().unwrap();
    assert_eq!((steps, tokens), (0, billed));
    let events = store.events_after(task, EventSeq::ZERO).await.unwrap();
    assert_eq!(events.len(), usize::from(metered));
    if metered {
        let event = &events[0];
        assert_eq!(event.agent_id, Some(root.id));
        let EventKind::RoleActivity {
            role,
            model,
            model_binding: Some(binding),
            summary,
            status,
            ..
        } = &event.kind
        else {
            panic!("missing bound selection receipt");
        };
        assert_eq!(*role, AgentRole::Assistant);
        assert_eq!(model, "main");
        assert_eq!(binding.profile_id, "planner");
        assert_eq!(binding.model_override, *model);
        assert_eq!(binding.reasoning_effort.as_ref().unwrap().as_str(), "high");
        assert!(summary.contains("选模"));
        assert_eq!(
            *status,
            if reply == Reply::Choices {
                RoleStatus::Completed
            } else {
                RoleStatus::Failed
            }
        );
        let usage = store.recorded_usage(task, event.seq).await.unwrap();
        assert_eq!(
            (
                usage.metered_events,
                usage.input_tokens,
                usage.output_tokens,
                usage.cached_input_tokens
            ),
            (1, 24, 5, 8)
        );
    }
    if let Some(account) = &run.allowance {
        if metered {
            assert_eq!(account.available(None), LIMIT - billed);
        }
    }
    let (reopened, paid) = TaskAllowance::persisted(LIMIT, store, task, Default::default())
        .await
        .unwrap();
    assert_eq!(paid, billed);
    if reply == Reply::Unmetered {
        assert!(reopened.available(None) < LIMIT);
    } else {
        assert_eq!(reopened.available(None), LIMIT - billed);
    }
}

#[tokio::test]
async fn concurrent_roles_share_one_metered_selection_even_after_a_root_switch() {
    check_selection(Reply::Choices).await;
}

#[tokio::test]
async fn defaulted_selections_retain_reported_costs() {
    check_selection(Reply::Incomplete).await;
    check_selection(Reply::Malformed).await;
}

#[tokio::test]
async fn missing_usage_and_skipped_selections_emit_no_receipts() {
    check_selection(Reply::Unmetered).await;
    check_selection(Reply::SingleCandidate).await;
}
