//! Polaris runtime.

mod command;
pub mod executor;
pub mod llm;
pub mod memory;
pub mod orchestrator;
pub mod util;
pub mod qa;
pub mod roles;
pub mod settings;
pub mod store;
pub mod telemetry;
mod workspace;

pub use executor::{Executor, ExecutorStep};
pub use orchestrator::{
    CancelHandle, ExecutionSessions, Orchestrator, OrchestratorConfig, ProgressSnapshot, RunReport,
};
pub use qa::{QaOutcome, QualityGate};
pub use settings::{AppSettings, ProviderProfile, RoleSettings};
pub use store::Store;
pub use telemetry::Telemetry;
mod context;
mod secrets;

pub mod chat;
mod conversations;
mod project_peers;

mod todo;
