//! Run a small real-model task in a temporary workspace and database.
use async_trait::async_trait;
use polaris_core::{
    AgentRole, Budget, DefinitionOfDone, EventKind, EventSeq, RoleStatus, TaskStatus,
};
use polaris_runtime::llm::{
    genai_client::GenaiClient, LlmClient, LlmError, LlmRequest, LlmResponse, ModelId, TokenUsage,
};
use polaris_runtime::orchestrator::RoleClient;
use polaris_runtime::{Orchestrator, OrchestratorConfig, RuleConfig, SandboxConfig, Store};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

// Deliberately propose completion once before doing the work to exercise revision.
struct PrematureCompletion {
    first: AtomicBool,
    client: Arc<dyn LlmClient>,
}
#[async_trait]
impl LlmClient for PrematureCompletion {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if self.first.swap(false, Ordering::SeqCst) {
            return Ok(LlmResponse {
                text: serde_json::json!({"step":"done", "summary":"The file is ready."})
                    .to_string(),
                usage: TokenUsage::default(),
            });
        }
        self.client.complete(request).await
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let home = std::env::var("POLARIS_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::PathBuf::from(std::env::var("HOME").expect("HOME is required"))
                .join(".polaris")
        });
    let mut api_key = String::new();
    if std::env::args().any(|arg| arg == "--key-stdin") {
        std::io::stdin().read_to_string(&mut api_key)?;
    }
    let configured = Store::open(home.join("polaris.db")).await?;
    let settings = configured.load_app_settings().await?;
    let make_role = |role: &polaris_core::RoleSettings,
                     profile: &polaris_core::ProviderProfile|
     -> anyhow::Result<RoleClient> {
        Ok(RoleClient {
            client: Arc::new(if api_key.trim().is_empty() {
                GenaiClient::from_profile(profile)?
            } else {
                GenaiClient::from_profile_with_key(profile, api_key.trim().to_owned())?
            }),
            model: ModelId::new(if role.model_override.is_empty() {
                &profile.default_model
            } else {
                &role.model_override
            }),
        })
    };
    let exec = configured
        .get_provider(&settings.executor.profile_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("configure company models first"))?;
    let quality = configured
        .get_provider(&settings.quality_gate.profile_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("quality provider missing"))?;
    let keeper = configured
        .get_provider(&settings.goal_keeper.profile_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("project provider missing"))?;
    let director = configured
        .get_provider(&settings.tech_director.profile_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("technical provider missing"))?;
    let work = tempfile::tempdir()?;
    let db = tempfile::tempdir()?;
    std::fs::write(work.path().join("result.txt"), "wrong\n")?;
    let store = Arc::new(Store::open(db.path().join("smoke.db")).await?);
    let mut executor = make_role(&settings.executor, &exec)?;
    executor.client = Arc::new(PrematureCompletion {
        first: AtomicBool::new(true),
        client: executor.client,
    });
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget {
                max_steps: Some(8),
                max_tokens: Some(24000),
                max_wall_clock_secs: Some(240),
            },
            context: polaris_core::ContextSettings::default(),
            rule_config: RuleConfig::default(),
            supervisor_every_n_steps: 1,
            checkpoint_every_n_steps: 2,
            max_revisions: Some(2),
            executor,
            quality_gate: make_role(&settings.quality_gate, &quality)?,
            goal_keeper: make_role(&settings.goal_keeper, &keeper)?,
            tech_director: make_role(&settings.tech_director, &director)?,
            sandbox: SandboxConfig::local(work.path()),
        },
    );
    let id = runner
        .prepare(
            "将 result.txt 的内容改成单独一行 done，并验证文件内容。".into(),
            DefinitionOfDone {
                criteria: vec!["result.txt 的唯一一行是 done".into()],
                checks: vec!["test \"$(cat result.txt)\" = done".into()],
            },
        )
        .await?;
    let report = match runner.run_prepared(id).await {
        Ok(report) => report,
        Err(_) => {
            // Print only recorded role labels; provider failures may include request details.
            for event in store.events_after(id, EventSeq::ZERO).await? {
                if let EventKind::RoleActivity {
                    role,
                    status,
                    model,
                    summary,
                    ..
                } = event.kind
                {
                    println!("{role:?} {status:?} {model}: {summary}");
                }
            }
            anyhow::bail!("company smoke failed; see role status above");
        }
    };
    let events = store.events_after(id, EventSeq::ZERO).await?;
    for role in [
        AgentRole::Executor,
        AgentRole::QualityGate,
        AgentRole::GoalKeeper,
        AgentRole::TechDirector,
    ] {
        let count = events.iter().filter(|e| matches!(e.kind, EventKind::RoleActivity { role: r, status: RoleStatus::Completed, .. } if r == role)).count();
        println!("{role:?}: {count} completed call(s)");
        anyhow::ensure!(count > 0, "role did not run: {role:?}");
    }
    println!(
        "Status: {:?}; steps: {}; tokens: {}",
        report.status, report.steps, report.usage.tokens_used
    );
    anyhow::ensure!(
        report.status == TaskStatus::Succeeded,
        "task did not pass acceptance"
    );
    anyhow::ensure!(
        std::fs::read_to_string(work.path().join("result.txt"))?.trim() == "done",
        "file contents incorrect"
    );
    Ok(())
}
