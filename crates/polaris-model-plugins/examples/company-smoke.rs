//! Exercise real configured models using temporary workspaces and databases.
use async_trait::async_trait;
use polaris_core::*;
use polaris_runtime::llm::{
    models::Models, LlmClient, LlmError, LlmRequest, LlmResponse, TokenUsage,
};
use polaris_runtime::{Orchestrator, OrchestratorConfig, RuleConfig, SandboxConfig, Store};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

struct FirstAction {
    first: AtomicBool,
    action: serde_json::Value,
    inner: Arc<dyn LlmClient>,
}
#[async_trait]
impl LlmClient for FirstAction {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        if request
            .system
            .as_deref()
            .unwrap_or_default()
            .starts_with("You are a Polaris command-tree")
            && self.first.swap(false, Ordering::SeqCst)
        {
            return Ok(LlmResponse {
                text: self.action.to_string(),
                usage: TokenUsage::default(),
            });
        }
        self.inner.complete(request).await
    }
    async fn compact(
        &self,
        request: LlmRequest,
    ) -> Result<polaris_runtime::llm::CompactResponse, LlmError> {
        self.inner.compact(request).await
    }
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let home = std::env::var("POLARIS_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| dirs::home_dir().unwrap().join(".polaris"));
    let configured = Arc::new(Store::open(home.join("polaris.db")).await?);
    let settings = configured.load_app_settings().await?;
    let models = Models::new(configured, polaris_model_plugins::providers(home));
    let primary = models.primary(&settings).await?;
    let mut assistant = models.role(&Default::default(), &primary).await?;
    let executor = models.role(&settings.executor, &primary).await?;
    let quality_gate = models.role(&settings.quality_gate, &primary).await?;
    let tech_director = models.role(&settings.tech_director, &primary).await?;
    let delegated = std::env::args().any(|a| a == "--delegate");
    let premature = std::env::args().any(|a| a == "--premature");
    let work = tempfile::tempdir()?;
    let db = tempfile::tempdir()?;
    let store = Arc::new(Store::open(db.path().join("smoke.db")).await?);
    let files = if delegated {
        vec!["left.txt", "right.txt"]
    } else {
        vec!["result.txt"]
    };
    for file in &files {
        std::fs::write(work.path().join(file), "wrong\n")?;
    }
    if delegated || premature {
        let action = if delegated {
            serde_json::json!({"step":"delegate","intent":"exercise isolated inexpensive workers","tasks":files.iter().map(|file|serde_json::json!({
                "title":file,"role":"executor","instruction":format!("将 {file} 改为单独一行 done。只修改这个文件；先读取，再写入，并用 shell 检查内容。"),
                "dod":{"criteria":[format!("{file} 的内容是 done")],"checks":[format!("test \"$(cat {file})\" = done")]}
            })).collect::<Vec<_>>()})
        } else {
            serde_json::json!({"step":"done","summary":"premature completion to test independent acceptance"})
        };
        assistant.client = Arc::new(FirstAction {
            first: AtomicBool::new(true),
            action,
            inner: assistant.client,
        });
    }
    let runner = Orchestrator::new(
        store.clone(),
        OrchestratorConfig {
            workspace: work.path().into(),
            budget: Budget {
                max_steps: Some(30),
                max_tokens: Some(160000),
                max_wall_clock_secs: Some(300),
            },
            context: settings.context,
            rule_config: RuleConfig::default(),
            supervisor_every_n_steps: if delegated { 2 } else { 100 },
            checkpoint_every_n_steps: 3,
            max_revisions: Some(3),
            assistant,
            executor,
            quality_gate,
            tech_director,
            sandbox: SandboxConfig::local(work.path()),
        },
    );
    let start = std::time::Instant::now();
    let id=runner.prepare(format!("将 {} 的内容改成单独一行 done，并检查实际内容。简单修改可直接完成；若已有子任务，确认它们合并后再交付。",files.join(" 和 ")),DefinitionOfDone {
        criteria:files.iter().map(|file|format!("{file} 的唯一一行是 done")).collect(),
        checks:files.iter().map(|file|format!("test \"$(cat {file})\" = done")).collect(),
    }).await?;
    let result = runner.run_prepared(id).await;
    for node in store.agents(id).await? {
        println!("{} {:?}: {:?}", node.title, node.role, node.status);
    }
    let report = result.map_err(|_| anyhow::anyhow!("real-model task failed"))?;
    println!(
        "Status: {:?}; steps: {}; tokens: {}; elapsed: {:.1}s",
        report.status,
        report.steps,
        report.usage.tokens_used,
        start.elapsed().as_secs_f32()
    );
    if report.status != TaskStatus::Succeeded {
        for event in store
            .events_after(id, EventSeq::ZERO)
            .await?
            .into_iter()
            .rev()
            .take(16)
            .rev()
        {
            if let EventKind::RoleActivity {
                role,
                status,
                summary,
                ..
            } = event.kind
            {
                println!(
                    "{role:?} {status:?}: {}",
                    polaris_runtime::memory::scrub(&summary)
                        .chars()
                        .take(1000)
                        .collect::<String>()
                );
            }
        }
    }
    anyhow::ensure!(report.status == TaskStatus::Succeeded, "acceptance failed");
    for file in files {
        anyhow::ensure!(
            std::fs::read_to_string(work.path().join(file))?.trim() == "done",
            "incorrect result"
        );
    }
    if delegated {
        let workers = store
            .agents(id)
            .await?
            .into_iter()
            .filter(|n| n.role == AgentRole::Executor)
            .count();
        anyhow::ensure!(workers == 2, "expected two distinct workers");
    }
    for event in store.events_after(id, EventSeq::ZERO).await? {
        if let EventKind::RoleActivity {
            role,
            model,
            status: RoleStatus::Completed,
            ..
        } = event.kind
        {
            println!("{role:?}: {model}");
        }
    }
    Ok(())
}
