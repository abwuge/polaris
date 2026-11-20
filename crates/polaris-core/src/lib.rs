//! Polaris core types.
//!
//! Stable, no-LLM data structures shared by every crate.

pub mod budget;
pub mod checkpoint;
pub mod decision;
pub mod event;
pub mod goal;
pub mod memory;
pub mod settings;
pub use memory::*;
pub mod task;

pub use budget::{Budget, BudgetUsage};
pub use checkpoint::{Checkpoint, CheckpointId};
pub use decision::{Decision, DecisionId, DeviationLevel, InterventionLevel};
pub use event::{AgentRole, Event, EventKind, EventSeq, RoleStatus, ToolCall};
pub use goal::{DefinitionOfDone, Goal, GoalId};
pub use settings::{
    AppSettings, ContextSettings, ModelOption, Protocol, ProviderAccount, ProviderProfile,
    RoleSettings, SandboxSettings,
};
pub use task::{TaskId, TaskState, TaskStatus};

pub mod chat;
pub use chat::*;

pub mod agent;
pub use agent::*;
