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
    detect_autonomous_kind, fallback_autonomous_title, is_background_autonomous,
    user_visible_goal_text, ActiveAutonomousItemRecord, AutonomousFeedbackRecord,
    AutonomousRunRecord, AutonomousSettingsPatch, AutonomousTaskOptions, HostTelemetrySlotPattern,
    KnownWorkspace, ProviderUsageWindowStats, UncertainMemoryCandidate, AUTONOMOUS_CYCLE_MARKER,
    AUTONOMOUS_KIND_CYCLE, AUTONOMOUS_KIND_ONBOARDING, AUTONOMOUS_ONBOARDING_MARKER,
    DEFAULT_CYCLE_TITLE, DEFAULT_ONBOARDING_TITLE,
};
