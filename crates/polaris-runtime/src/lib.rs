//! Polaris runtime.

pub mod adaptive;
mod artifacts;
pub mod autonomous;
pub mod calibration;
mod command;
pub mod executor;
pub mod llm;
pub(crate) mod acquisition;
pub mod memory;
pub mod orchestrator;
pub(crate) mod profile;
pub mod util;
pub mod qa;
pub mod roles;
pub mod settings;
pub mod store;
pub mod telemetry;
pub mod tools;
mod workspace;
mod text_page;

pub use executor::{Executor, ExecutorStep};
pub use tools::ToolRegistry;
pub use orchestrator::{
    CancelHandle, Orchestrator, OrchestratorConfig, ProgressSnapshot, RoleClient, RoleClients,
    RunReport,
};
pub use qa::QualityGate;
pub use verification::{CheckResult, FailedCheck, VerificationOutcome};
pub use settings::{AppSettings, ProviderProfile, RoleSettings};
pub use store::Store;
pub use telemetry::Telemetry;
mod context;
mod secrets;
pub use secrets::{redact_json_fields, redact_with_secrets};

pub mod chat;
mod conversations;
pub use conversations::TaskDispatch;
mod search_fts;
pub use search_fts::{
    ConversationSearchMatchKind, UiConversationSearch, UiConversationSearchHit,
    UiConversationSearchPage,
};
mod project_peers;
mod state_awareness;

mod todo;

pub mod verification;
pub mod worktree;
