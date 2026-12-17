//! Autonomous assistance persistence, lightweight host sensors, and adaptive scheduling.
//!
//! Mechanical safety guardrails and objective factual sensing live here. Strategy
//! and judgment remain with the AI guided by user memory, feedback, and facts.

pub mod scheduler;
pub mod sensors;
pub mod store;

pub use scheduler::{
    evaluate, AutonomousDecision, CandidateOpportunity, OpportunityKind, SchedulerInput,
};
pub use sensors::{is_critical_battery, sample_host_telemetry, sample_host_telemetry_if_enabled};
pub use store::{
    AutonomousFeedbackRecord, AutonomousSettingsPatch, HostTelemetrySlotPattern, KnownWorkspace,
    ProviderUsageWindowStats, UncertainMemoryCandidate,
};
