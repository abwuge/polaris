//! Polaris runtime.

pub mod executor;
pub mod llm;
pub mod memory;
pub mod orchestrator;
pub mod qa;
pub mod roles;
pub mod sandbox;
pub mod settings;
pub mod store;
pub mod telemetry;
mod workspace;

pub use executor::{Executor, ExecutorStep};
pub use orchestrator::{
    CancelHandle, Orchestrator, OrchestratorConfig, ProgressSnapshot, RunReport,
};
pub use qa::{QaOutcome, QualityGate};
pub use sandbox::{Sandbox, SandboxConfig};
pub use settings::{AppSettings, ProviderProfile, RoleSettings};
pub use store::Store;
pub use telemetry::Telemetry;
mod context;

pub mod chat;
