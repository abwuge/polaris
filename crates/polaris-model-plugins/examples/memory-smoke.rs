//! Optional real-model smoke test. Reuses configured credentials, consumes API tokens,
//! and keeps all evidence/memory/edits in a temporary database and workspace.
use polaris_core::*;
use polaris_model_plugins::genai_client::GenaiClient;
use polaris_runtime::{
    llm::{LlmClient, LlmRequest, Message, ModelId, Role},
    memory::MemoryService,
    Store,
};
use std::{path::PathBuf, sync::Arc};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let result = smoke().await;
    if result.is_err() {
        // Never print provider errors: they can include request/credential details.
        anyhow::bail!("real memory smoke failed; only isolated test data was modified");
    }
    Ok(())
}
async fn smoke() -> anyhow::Result<()> {
    let home = std::env::var("POLARIS_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| dirs::home_dir().unwrap().join(".polaris"));
    let configured = Store::open(home.join("polaris.db")).await?;
    let mut settings = configured.load_app_settings().await?;
    let providers = configured.list_providers().await?;
    let role = settings.quality_gate.clone();
    let provider = providers
        .iter()
        .find(|p| p.id == role.profile_id)
        .or_else(|| providers.first())
        .ok_or_else(|| anyhow::anyhow!("model unconfigured"))?;
    let model = ModelId::new(if role.model_override.is_empty() {
        &provider.default_model
    } else {
        &role.model_override
    });
    let client: Arc<dyn LlmClient> = Arc::new(GenaiClient::from_profile(provider)?);
    let temp = tempfile::tempdir()?;
    let store = Arc::new(Store::open(temp.path().join("smoke.db")).await?);
    for p in providers {
        store.put_provider(&p).await?;
    }
    settings.memory.enabled = true;
    settings.memory.maintenance_paused = false;
    settings.memory.embedding.backend = "disabled".into();
    settings.memory.reflection_max_tokens = Some(2000);
    settings.memory.reflection_daily_tokens = Some(24000);
    store.save_app_settings(&settings).await?;
    let service = MemoryService::new(store.clone(), temp.path().into());
    let task = create_task(&store, temp.path().to_str().unwrap(), TaskStatus::Succeeded).await?;
    store.memory_evidence(task, "user_statement", "用户明确约定：在这个 Rust 工作区，验收必须运行 cargo test --workspace。此偏好持续适用，后续任务请直接遵守，避免只检查单个 crate。").await?;
    store.memory_enqueue(task).await?;
    service.process_next_job(None).await?;
    let snapshot = service.snapshot(None, None).await?;
    anyhow::ensure!(
        snapshot.jobs.iter().all(|j| j.status == "completed"),
        "reflection incomplete"
    );
    let learned = snapshot
        .records
        .iter()
        .find(|r| r.content.contains("cargo test --workspace"))
        .ok_or_else(|| anyhow::anyhow!("no learned preference"))?
        .clone();
    let next = create_task(&store, temp.path().to_str().unwrap(), TaskStatus::Running).await?;
    let wrapped = service.client(client, next, AgentRole::Executor);
    let request = || {
        LlmRequest { context_items: vec![], prompt_cache_key: None, model: model.clone(), system: Some("Recommend the acceptance command using the current project preference. Return only that command. Do not execute tools.".into()), messages: vec![Message {role: Role::User, content: "这个 Rust 工作区应使用哪条测试命令验收？".into()}], temperature: Some(0.0), max_tokens: Some(1024) }
    };
    let before = wrapped.complete(request()).await?;
    anyhow::ensure!(
        before.text.contains("cargo test --workspace"),
        "learned preference not used"
    );
    let mut correction = learned.clone();
    correction.content = "用户明确纠正：本工作区现在只验收 polaris-core，必须使用 cargo test -p polaris-core。原来的 cargo test --workspace 已失效。".into();
    correction.status = "active".into();
    correction.confidence = 1.0;
    correction.inference = false;
    store
        .memory_commit(
            correction,
            learned.version,
            "user",
            "真实模型临时测试：用户纠错",
        )
        .await?;
    let after = wrapped.complete(request()).await?;
    anyhow::ensure!(
        after.text.contains("cargo test -p polaris-core")
            && !after.text.contains("cargo test --workspace"),
        "correction did not change subsequent response"
    );
    println!("real_reflection=passed cross_task_recall=passed user_correction_response=passed");
    println!(
        "reflection_tokens={} business_tokens={}",
        snapshot.jobs.iter().map(|j| j.tokens_used).sum::<u32>(),
        before.usage.total() + after.usage.total()
    );
    Ok(())
}
async fn create_task(store: &Store, workspace: &str, status: TaskStatus) -> anyhow::Result<TaskId> {
    let goal = Goal {
        id: GoalId::new(),
        text: "Rust 工作区验收偏好测试".into(),
        dod: DefinitionOfDone {
            criteria: vec!["遵循最新验收约定".into()],
            checks: vec![],
        },
    };
    store.put_goal(&goal).await?;
    let id = TaskId::new();
    store
        .put_task(
            &TaskState {
                id,
                goal_id: goal.id,
                status,
                branch: "memory-smoke".into(),
            },
            workspace,
        )
        .await?;
    Ok(id)
}
