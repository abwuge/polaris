//! Polaris runtime.

pub mod adaptive;
mod artifacts;
pub mod autonomous;
pub mod calibration;
mod command;
pub mod critique;
pub mod executor;
pub mod llm;
pub(crate) mod acquisition;
pub mod memory;
pub mod orchestrator;
pub(crate) mod profile;
pub mod util;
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
    ActorEvent, EventPriority, Orchestrator, OrchestratorConfig, ProgressSnapshot, RoleClient,
    RoleClients, RunReport, TaskControlHandle,
};
pub use verification::{CheckResult, FailedCheck, VerificationOutcome, WriteReceipt};
pub use settings::{AppSettings, ProviderProfile, RoleSettings};
pub use store::Store;
pub use telemetry::Telemetry;
mod context;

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
