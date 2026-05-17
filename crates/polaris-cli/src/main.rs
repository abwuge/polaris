use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use polaris_core::{Budget, DefinitionOfDone, TaskId};
use polaris_runtime::llm::genai_client::GenaiClient;
use polaris_runtime::llm::{LlmClient, ModelId};
use polaris_runtime::sandbox::{SandboxConfig, SandboxKind};
use polaris_runtime::telemetry::RuleConfig;
use polaris_runtime::{Orchestrator, OrchestratorConfig, Store};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "polaris", version, about = "Goal-guarded multi-agent runtime")]
struct Cli {
    /// Polaris home directory (state, logs). Defaults to ./.polaris
    #[arg(long, global = true)]
    home: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a coding task end-to-end.
    Run(RunArgs),
    /// List recent tasks and their final status.
    Status,
    /// Stream events for a task to stdout.
    Watch(WatchArgs),
    /// Record user feedback on a task ("bad" or "good") with an optional note.
    Feedback(FeedbackArgs),
}

#[derive(Args)]
struct RunArgs {
    /// One-line goal text.
    goal: String,

    /// Workspace directory (defaults to current directory).
    #[arg(long)]
    workspace: Option<PathBuf>,

    /// Acceptance criterion. Repeat for multiple.
    #[arg(long = "criterion")]
    criteria: Vec<String>,

    /// Hard DoD check command — must exit 0. Repeat for multiple.
    #[arg(long = "check")]
    checks: Vec<String>,

    /// Run inside Docker with this image instead of on the host directly.
    #[arg(long)]
    docker_image: Option<String>,

    /// Model id for the Executor role.
    #[arg(long, default_value = "claude-sonnet-4-6")]
    executor_model: String,

    /// Model id for the Supervisor role.
    #[arg(long, default_value = "claude-haiku-4-5")]
    supervisor_model: String,

    /// Model id for the QA role.
    #[arg(long, default_value = "claude-haiku-4-5")]
    qa_model: String,

    /// Run a Supervisor evaluation every N executor steps.
    #[arg(long, default_value_t = 5)]
    supervise_every: u64,

    /// Take a checkpoint every N executor steps.
    #[arg(long, default_value_t = 5)]
    checkpoint_every: u64,

    /// Hard cap on executor steps for this task.
    #[arg(long, default_value_t = 60)]
    max_steps: u64,

    /// Hard cap on tokens for this task.
    #[arg(long, default_value_t = 1_000_000)]
    max_tokens: u64,

    /// Wall-clock timeout in seconds.
    #[arg(long, default_value_t = 60 * 60)]
    max_seconds: u64,
}

#[derive(Args)]
struct WatchArgs {
    /// Task id (UUID). May be a prefix.
    task_id: String,
}

#[derive(Args)]
struct FeedbackArgs {
    task_id: String,
    /// Either "good" or "bad".
    kind: String,
    #[arg(long)]
    note: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_target(false)
        .init();

    let cli = Cli::parse();
    let home = cli
        .home
        .clone()
        .unwrap_or_else(|| PathBuf::from(".polaris"));
    std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;

    match cli.command {
        Command::Run(args) => cmd_run(home, args).await,
        Command::Status => cmd_status(home).await,
        Command::Watch(args) => cmd_watch(home, args).await,
        Command::Feedback(args) => cmd_feedback(home, args).await,
    }
}

async fn cmd_run(home: PathBuf, args: RunArgs) -> Result<()> {
    let store = Arc::new(Store::open(home.join("polaris.db")).await?);
    let llm: Arc<dyn LlmClient> = Arc::new(GenaiClient::new());

    let workspace = args
        .workspace
        .unwrap_or_else(|| std::env::current_dir().expect("cwd"));
    let workspace = workspace
        .canonicalize()
        .with_context(|| format!("canonicalising {}", workspace.display()))?;

    let sandbox_kind = match args.docker_image {
        Some(image) => SandboxKind::Docker {
            image,
            network_allowlist: vec![],
            memory_mb: 4096,
            cpus: 2.0,
        },
        None => SandboxKind::Local,
    };

    let prompts_dir = locate_prompts()?;
    let supervisor_prompt = prompts_dir.join("supervisor.md");

    let cfg = OrchestratorConfig {
        workspace: workspace.clone(),
        budget: Budget {
            max_tokens: args.max_tokens,
            max_wall_clock_secs: args.max_seconds,
            max_steps: args.max_steps,
            degrade_at_pct: 80,
        },
        rule_config: RuleConfig::default(),
        supervisor_every_n_steps: args.supervise_every,
        checkpoint_every_n_steps: args.checkpoint_every,
        supervisor_prompt,
        supervisor_model: ModelId::new(args.supervisor_model),
        executor_model: ModelId::new(args.executor_model),
        qa_model: ModelId::new(args.qa_model),
        sandbox: SandboxConfig {
            workspace: workspace.clone(),
            kind: sandbox_kind,
        },
    };

    let orchestrator = Orchestrator::new(store.clone(), llm, cfg);
    let dod = DefinitionOfDone {
        criteria: args.criteria,
        checks: args.checks,
    };

    println!("polaris: launching task in {}", workspace.display());
    let report = orchestrator.run(args.goal, dod).await?;

    println!("\n=== Task {} ===", report.task_id);
    println!("status   : {:?}", report.status);
    println!("branch   : {}", report.branch);
    println!("steps    : {}", report.steps);
    if let Some(sha) = &report.final_sha {
        println!("final sha: {sha}");
    }
    if let Some(qa) = &report.qa {
        println!(
            "qa       : {} — {}",
            if qa.passed { "PASS" } else { "FAIL" },
            qa.reason
        );
        for f in &qa.failed_checks {
            println!("           failed check: `{}` (exit {})", f.command, f.exit_code);
        }
    }
    Ok(())
}

async fn cmd_status(home: PathBuf) -> Result<()> {
    let store = Store::open(home.join("polaris.db")).await?;
    let tasks = store.list_tasks().await?;
    if tasks.is_empty() {
        println!("(no tasks yet)");
        return Ok(());
    }
    for (t, ws) in tasks {
        println!(
            "{}  {:9}  branch={}  workspace={}",
            t.id,
            format!("{:?}", t.status).to_lowercase(),
            t.branch,
            ws
        );
    }
    Ok(())
}

async fn cmd_watch(home: PathBuf, args: WatchArgs) -> Result<()> {
    let store = Store::open(home.join("polaris.db")).await?;
    let task_id = resolve_task_id(&store, &args.task_id).await?;
    let events = store.recent_events(task_id, 1000).await?;
    for e in events {
        let json = serde_json::to_string(&e).unwrap_or_default();
        println!("{json}");
    }
    Ok(())
}

async fn cmd_feedback(home: PathBuf, args: FeedbackArgs) -> Result<()> {
    if !matches!(args.kind.as_str(), "good" | "bad") {
        anyhow::bail!("kind must be 'good' or 'bad'");
    }
    let store = Store::open(home.join("polaris.db")).await?;
    let task_id = resolve_task_id(&store, &args.task_id).await?;
    store
        .put_feedback(task_id, &args.kind, args.note.as_deref())
        .await?;
    println!("recorded {} feedback for {task_id}", args.kind);
    Ok(())
}

async fn resolve_task_id(store: &Store, prefix: &str) -> Result<TaskId> {
    let tasks = store.list_tasks().await?;
    let matches: Vec<_> = tasks
        .iter()
        .filter(|(t, _)| t.id.0.to_string().starts_with(prefix))
        .collect();
    match matches.len() {
        0 => anyhow::bail!("no task matches prefix {prefix}"),
        1 => Ok(matches[0].0.id),
        n => anyhow::bail!("{n} tasks match prefix {prefix}; be more specific"),
    }
}

fn locate_prompts() -> Result<PathBuf> {
    // Look in CWD then in the binary's parent ancestors for a `prompts` dir.
    if let Ok(p) = std::env::current_dir() {
        let candidate = p.join("prompts");
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    let exe = std::env::current_exe().context("locating polaris binary")?;
    let mut anc = exe.as_path();
    while let Some(parent) = anc.parent() {
        let cand = parent.join("prompts");
        if cand.is_dir() {
            return Ok(cand);
        }
        anc = parent;
    }
    anyhow::bail!("could not locate prompts/ directory; run from repo root or set $POLARIS_PROMPTS");
}
