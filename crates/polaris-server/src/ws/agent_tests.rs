use super::*;
use crate::model_plugin::AccountPlugin;
use polaris_core::{ProviderProfile, ReasoningEffort};
use polaris_plugin_sdk::plugin_io::Worker;
use polaris_runtime::{llm::models::Models, memory::MemoryService};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc};
use uuid::Uuid;

async fn setup(dir: &Path) -> AppState {
    let store = Arc::new(Store::open(dir.join("test.db")).await.unwrap());
    let worker = dir.join("worker");
    fs::write(
        &worker,
        include_bytes!("../../tests/fixtures/agent-worker.py"),
    )
    .unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
    let plugin = Arc::new(AccountPlugin {
        worker: Worker::start(&worker, dir, dir, Default::default()).unwrap(),
        has_account: true,
        agent: Some((
            crate::model_plugin::AgentPrivacy::new(dir, "device-sentinel"),
            polaris_plugin_sdk::agent::AgentCapabilities {
                native_resume: true,
                native_fork: true,
                account_management: true,
                local_memory_isolated: true,
                mcp_tool_mode: polaris_plugin_sdk::agent::McpToolMode::Flat,
                ..Default::default()
            },
        )),
        protocols: ["local".into()],
        cost_description: String::new(),
    });
    let models = Arc::new(Models::new(store.clone(), vec![plugin]));
    store
        .put_provider(&ProviderProfile {
            id: "local".into(),
            name: "Local".into(),
            protocol: "local".into(),
            model_catalog_url: None,
            endpoint: String::new(),
            default_model: "selected".into(),
        })
        .await
        .unwrap();
    AppState {
        models: models.clone(),
        memory: MemoryService::new(store.clone(), dir.into()).with_models(models),
        tools: polaris_runtime::ToolRegistry::new(),
        store,
        plugins: None,
        login: Default::default(),
        pool: Default::default(),
        git_commits: Default::default(),
        global_tx: tokio::sync::broadcast::channel(16).0,
        token: "token".into(),
        server_id: Uuid::new_v4(),
        server_version: "test".into(),
    }
}

async fn submit(state: &AppState, dir: &Path, effort: &str) -> anyhow::Result<TaskId> {
    start_task(
        state,
        (TaskId::new(), "task"),
        "review sample".into(),
        dir.into(),
        false,
        false,
        InitialImages::Pasted(&[]),
        Some(TaskReasoning {
            all_roles: None,
            provider_id: "local".into(),
            model: "selected".into(),
            effort: ReasoningEffort::new(effort).unwrap(),
        }),
    )
    .await
}

#[tokio::test]
async fn reject_unavailable_effort_and_finite_allowance_before_agent_admission() {
    let dir = tempfile::tempdir().unwrap();
    let state = setup(dir.path()).await;
    let error = submit(&state, dir.path(), "missing").await.unwrap_err();
    assert!(error.to_string().contains("思考强度"));
    let mut settings = state.store.load_app_settings().await.unwrap();
    settings.task_budget.max_tokens = Some(1234);
    state.store.save_app_settings(&settings).await.unwrap();
    let error = submit(&state, dir.path(), "extra").await.unwrap_err();
    assert!(error.to_string().contains("token"));
    assert!(state.store.list_tasks().await.unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(dir.path().join("calls")).unwrap(),
        "models\n"
    );
}

#[tokio::test]
async fn task_pin_overrides_role_settings_and_survives_followup_without_global_changes() {
    let dir = tempfile::tempdir().unwrap();
    let state = setup(dir.path()).await;
    let mut settings = state.store.load_app_settings().await.unwrap();
    let different = RoleSettings {
        profile_id: "another-connection".into(),
        model_override: "another-model".into(),
        reasoning_effort: Some(ReasoningEffort::new("mid").unwrap()),
    };
    settings.executor = different.clone();
    settings.tech_director = different.clone();
    settings.quality_gate = different.clone();
    settings.memory.reflection = different.clone();
    settings.memory.enabled = true;
    state.store.save_app_settings(&settings).await.unwrap();
    let mut selected = ModelPlan {
        assistant: RoleSettings {
            profile_id: "local".into(),
            model_override: "selected".into(),
            reasoning_effort: None,
        },
        reasoning_effort: ReasoningEffort::new("extra").unwrap(),
        all_roles: Some(true),
        ..Default::default()
    };
    for resume in [false, false, true] {
        let (_, plan) = task_runner(&state, dir.path().into(), true, Some(&selected), resume)
            .await
            .unwrap();
        assert_eq!(plan.all_roles, Some(true));
        for role in [
            &plan.executor,
            &plan.tech_director,
            &plan.quality_gate,
            &plan.reflection,
        ] {
            assert_eq!(role.profile_id, "local");
            assert_eq!(role.model_override, "selected");
            assert_eq!(role.reasoning_effort.as_ref().unwrap().as_str(), "extra");
        }
        selected = plan;
    }
    assert_eq!(
        state.store.load_app_settings().await.unwrap().executor,
        different
    );
    let (_, opted_out) = task_runner(&state, dir.path().into(), false, Some(&selected), false)
        .await
        .unwrap();
    let id = state
        .store
        .queue_task("private".into(), dir.path().to_str().unwrap(), false)
        .await
        .unwrap();
    state
        .store
        .save_task_model_plan(id, &opted_out)
        .await
        .unwrap();
    assert!(!state.store.memory_task_enabled(id).await.unwrap());
    state.store.set_memory_task_enabled(id, true).await.unwrap();
    let reflection = state.models.reflection(id, &settings.memory).await.unwrap();
    assert!(reflection.client.agent().is_some());
    assert_eq!(reflection.model.id, "selected");
    assert_eq!(reflection.model.effort.as_str(), "extra");
}

#[tokio::test]
async fn stop_revokes_an_outstanding_agent_poll_and_preserves_the_task_for_resume() {
    let dir = tempfile::tempdir().unwrap();
    let state = setup(dir.path()).await;
    let calls = dir.path().join("calls");
    fs::write(dir.path().join("hold"), "").unwrap();
    let id = submit(&state, dir.path(), "extra").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !fs::read_to_string(&calls)
            .unwrap_or_default()
            .contains("agent_poll")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop_task_tree(&state, id).await.unwrap();
        while state.store.get_task(id).await.unwrap().0.status != TaskStatus::Aborted
            || !fs::read_to_string(&calls)
                .unwrap_or_default()
                .contains("agent_close")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stop should not wait for the agent's RPC timeout");
    let log = fs::read_to_string(calls).unwrap();
    assert_eq!(log.matches("agent_close").count(), 1);
    assert!(!log.contains("agent_input"));
    assert!(state
        .store
        .chat_messages(id)
        .await
        .unwrap()
        .iter()
        .all(|m| m.tool.is_none()));
    let plan = state.store.task_model_plan(id).await.unwrap().unwrap();
    assert_eq!(plan.assistant.profile_id, "local");
    assert_eq!(plan.assistant.model_override, "selected");
    assert_eq!(plan.reasoning_effort.as_str(), "extra");
}

#[tokio::test]
async fn worker_routes_a_real_tool_returns_the_receipt_and_closes_the_assignment() {
    let dir = tempfile::tempdir().unwrap();
    let state = setup(dir.path()).await;
    polaris_plugin_sdk::credentials::write_credential(
        &dir.path().join("credentials"),
        "local",
        "credential-sentinel",
    )
    .unwrap();
    fs::write(
        dir.path().join("sample"),
        "evidence-234 device-sentinel credential-sentinel",
    )
    .unwrap();
    let id = submit(&state, dir.path(), "extra").await.unwrap();
    let calls = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let calls = fs::read_to_string(dir.path().join("calls")).unwrap_or_default();
            if calls.ends_with("agent_close\n")
                && state.store.get_task(id).await.unwrap().0.status != TaskStatus::Running
            {
                break calls;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("agent did not finish");
    assert_eq!(
        state.store.get_task(id).await.unwrap().0.status,
        TaskStatus::Succeeded
    );
    let root = state.store.agents(id).await.unwrap().remove(0);
    assert_eq!(root.result, "confirmed receipt");
    let history = state.store.chat_messages(id).await.unwrap();
    assert!(history
        .iter()
        .any(|m| m.tool.is_some() && m.content.contains("evidence-234")));
    let events = state
        .store
        .events_after(id, polaris_core::EventSeq::ZERO)
        .await
        .unwrap();
    assert!(events.iter().any(
        |e| matches!(&e.kind, polaris_core::EventKind::RoleActivity {
        input_tokens: 123, output_tokens: 7, model, .. } if model == "selected")
    ));
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.starts_with("agent_"))
            .collect::<Vec<_>>(),
        [
            "agent_start",
            "agent_poll",
            "agent_input",
            "agent_poll",
            "agent_close"
        ]
    );
}
