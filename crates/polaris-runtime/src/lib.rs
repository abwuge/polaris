//! Polaris runtime.

pub mod executor;
pub mod git;
pub mod llm;
pub mod memory;
pub mod orchestrator;
pub mod qa;
pub mod roles;
pub mod sandbox;
pub mod settings;
pub mod store;
pub mod telemetry;

pub use executor::{Executor, ExecutorStep};
pub use git::GitOps;
pub use orchestrator::{
    CancelHandle, Orchestrator, OrchestratorConfig, ProgressSnapshot, RunReport,
};
pub use qa::{QaOutcome, QualityGate};
pub use roles::{DeviationAnalyzer, DeviationReport, GoalKeeper, TechDirector};
pub use sandbox::{Sandbox, SandboxConfig, SandboxKind};
pub use settings::{AppSettings, Protocol, ProviderProfile, RoleSettings, SandboxSettings};
pub use store::Store;
pub use telemetry::{RuleConfig, Telemetry};
mod context;

pub mod chat;
