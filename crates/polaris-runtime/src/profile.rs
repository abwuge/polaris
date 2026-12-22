//! Objective 4-layer execution knob resolution.
//!
//! Resolves effective execution loop knobs strictly by:
//! 0. `RuntimeTuning::default()` global baseline
//! 1. `ExecutionTransport` (`json` / `functions` / `agent`) transport layer
//! 2. Explicit user global `RuntimeTuning` (for fields differing from default)
//! 3. Telemetry-calibrated or explicit per-model / per-`(model × role × transport)` overrides
//!
//! No vendor-name, model-ID prefix, or protocol-name heuristics are used.

use polaris_core::{
    AgentRole, ExecutionKnobOverrides, ExecutionKnobs, ExecutionPolicySnapshot, ExecutionTransport,
    ProfileScopeKey, RuntimeTuning,
};

fn transport_defaults(transport: ExecutionTransport) -> ExecutionKnobOverrides {
    match transport {
        ExecutionTransport::Json | ExecutionTransport::Functions | ExecutionTransport::Agent => {
            ExecutionKnobOverrides::default()
        }
    }
}

/// Resolve effective execution knobs with strict, predictable 4-layer precedence:
/// 0. `RuntimeTuning::default()` global baseline
/// 1. `ExecutionTransport` (`json` / `functions` / `agent`) objective defaults
/// 2. Explicit user global `RuntimeTuning` (for each field differing from default)
/// 3. Calibrated or explicit per-model / per-`(model × role × transport)` override
pub(crate) fn resolve_execution_profile(
    policy: &ExecutionPolicySnapshot,
    model_id: &str,
    role: AgentRole,
    transport: ExecutionTransport,
) -> ExecutionKnobs {
    let defaults = RuntimeTuning::default();
    let mut knobs = ExecutionKnobs::from_tuning(&defaults);

    // Layer 1: transport-level defaults (objective transport capability, never vendor/model heuristics).
    transport_defaults(transport).apply_to(&mut knobs);

    // Layer 2: explicit user global RuntimeTuning adjustments override defaults.
    if policy.tuning.format_repairs != defaults.format_repairs {
        knobs.format_repairs = policy.tuning.format_repairs;
    }
    if policy.tuning.replace_kib != defaults.replace_kib {
        knobs.replace_kib = policy.tuning.replace_kib;
    }
    if policy.tuning.compact_at_pct != defaults.compact_at_pct {
        knobs.compact_at_pct = policy.tuning.compact_at_pct;
    }

    // Layer 3: calibrated or explicit per-model / per-(model × role × transport) overrides.
    if let Some(model_override) = policy.execution_overrides.get(model_id) {
        model_override.apply_to(&mut knobs);
    }
    let scope_key = ProfileScopeKey {
        model: model_id.to_owned(),
        role,
        transport,
    }
    .canonical_key();
    if let Some(scope_override) = policy.execution_overrides.get(&scope_key) {
        scope_override.apply_to(&mut knobs);
    }

    knobs
}

pub(crate) fn client_transport(client: &dyn crate::llm::LlmClient) -> ExecutionTransport {
    if client.agent().is_some() {
        ExecutionTransport::Agent
    } else if client.supports_native_tools() {
        ExecutionTransport::Functions
    } else {
        ExecutionTransport::Json
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_is_model_name_agnostic_and_follows_four_layers() {
        let mut policy = ExecutionPolicySnapshot::default();
        let baseline = ExecutionKnobs::from_tuning(&RuntimeTuning::default());

        // Different model IDs receive identical baseline knobs without vendor guessing.
        for model in ["alpha-model", "beta/model-v2", "local:latest"] {
            for transport in [
                ExecutionTransport::Json,
                ExecutionTransport::Functions,
                ExecutionTransport::Agent,
            ] {
                let knobs = resolve_execution_profile(&policy, model, AgentRole::Executor, transport);
                assert_eq!(knobs, baseline, "model={model} transport={transport:?}");
            }
        }

        // Layer 2: explicit user global tuning overrides baseline.
        policy.tuning.format_repairs = 4;
        policy.tuning.replace_kib = 32;
        let global_overridden = resolve_execution_profile(
            &policy,
            "alpha-model",
            AgentRole::Executor,
            ExecutionTransport::Json,
        );
        assert_eq!(global_overridden.format_repairs, 4);
        assert_eq!(global_overridden.replace_kib, 32);

        // Layer 3a: per-model override applies on top of global tuning.
        policy.execution_overrides.insert(
            "alpha-model".into(),
            ExecutionKnobOverrides {
                format_repairs: Some(5),
                compact_at_pct: Some(80),
                ..Default::default()
            },
        );
        let model_overridden = resolve_execution_profile(
            &policy,
            "alpha-model",
            AgentRole::Executor,
            ExecutionTransport::Json,
        );
        assert_eq!(model_overridden.format_repairs, 5);
        assert_eq!(model_overridden.replace_kib, 32);
        assert_eq!(model_overridden.compact_at_pct, 80);

        // Layer 3b: scoped (model × role × transport) telemetry calibration wins over per-model.
        let scope_key = ProfileScopeKey {
            model: "alpha-model".into(),
            role: AgentRole::Executor,
            transport: ExecutionTransport::Json,
        }
        .canonical_key();
        policy.execution_overrides.insert(
            scope_key,
            ExecutionKnobOverrides {
                format_repairs: Some(6),
                replace_kib: Some(16),
                ..Default::default()
            },
        );
        let calibrated = resolve_execution_profile(
            &policy,
            "alpha-model",
            AgentRole::Executor,
            ExecutionTransport::Json,
        );
        assert_eq!(calibrated.format_repairs, 6);
        assert_eq!(calibrated.replace_kib, 16);
        assert_eq!(calibrated.compact_at_pct, 80);

        // Unrelated transport does not receive the Json-scoped calibration override.
        let other_transport = resolve_execution_profile(
            &policy,
            "alpha-model",
            AgentRole::Executor,
            ExecutionTransport::Functions,
        );
        assert_eq!(other_transport.format_repairs, 5);
        assert_eq!(other_transport.replace_kib, 32);
    }
}
