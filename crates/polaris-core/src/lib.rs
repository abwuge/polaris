//! Polaris core types.
//!
//! Stable, no-LLM data structures shared by every crate.

pub mod budget;
pub mod decision;
pub mod event;
pub mod goal;
pub mod memory;
pub mod settings;
pub mod tuning;
pub use tuning::{
    BehaviorProfileSnapshot, CalibrationMetricsSnapshot, CalibrationRecommendation,
    CalibrationRevision, CalibrationRevisionStatus, ExecutionKnobOverrides, ExecutionKnobs,
    ExecutionPolicySnapshot, ExecutionTransport, ModelBehaviorProfile, ProfileHealth,
    ProfileScopeKey, PromptProfile, RuntimeTuning,
};
pub use memory::*;
pub mod task;

pub use budget::{Budget, BudgetUsage};
pub use decision::{Decision, DecisionId, DeviationLevel, InterventionLevel};
pub use event::{AgentRole, Event, EventKind, EventSeq, ModelUsageReceipt, RecordedUsage, RoleStatus, ToolCall};
pub use goal::{Verification, Goal, GoalId};
pub use settings::{
    AppSettings, ContextSettings, FileSettings, ModelLimits, ModelOption, ModelSwitchTiming,
    PendingModelSwitch, PluginSetting, ProviderAccount, ProviderProfile, ReasoningEffort,
    RoleSettings,
};
pub use task::{LongTermTaskMeta, TaskId, TaskOwner, TaskState, TaskStatus, UnreadOutcome};

pub mod chat;
pub use chat::*;

pub mod agent;
pub use agent::*;

pub mod todo;
pub use todo::*;

pub mod autonomous;
pub use autonomous::*;
