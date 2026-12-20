//! Declarative layered model & transport execution profiles.
//!
//! Unifies model catalog metadata, family/model workflow guidance, QA hints,
//! and execution loop knob resolution into one embedded declarative source
//! (`llm/models/catalog.json`), layered cleanly with user settings and
//! versioned telemetry calibration overrides.

use polaris_core::{
    AgentRole, ExecutionKnobOverrides, ExecutionKnobs, ExecutionPolicySnapshot, ExecutionTransport,
    ProfileScopeKey, PromptProfile, RuntimeTuning,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;

const CATALOG_JSON: &str = include_str!("llm/models/catalog.json");

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct EconomyExecutor {
    pub model: String,
    pub protocols: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct PriceEstimate {
    pub currency: String,
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub basis: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct ModelNotes {
    pub capabilities: String,
    pub cost_hint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_price: Option<PriceEstimate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub economy_executor: Option<EconomyExecutor>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FamilyProfileSpec {
    guidance: String,
    qa_guidance: String,
    knobs: ExecutionKnobOverrides,
    transports: BTreeMap<ExecutionTransport, ExecutionKnobOverrides>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ModelProfileSpec {
    family: Option<PromptProfile>,
    guidance: Option<String>,
    qa_guidance: Option<String>,
    knobs: ExecutionKnobOverrides,
    capabilities: Option<String>,
    cost_hint: Option<String>,
    estimated_price: Option<PriceEstimate>,
    economy_executor: Option<EconomyExecutor>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileCatalog {
    #[serde(default)]
    families: BTreeMap<PromptProfile, FamilyProfileSpec>,
    #[serde(default)]
    transports: BTreeMap<ExecutionTransport, ExecutionKnobOverrides>,
    #[serde(default)]
    models: BTreeMap<String, ModelProfileSpec>,
}

static PROFILE_CATALOG: LazyLock<ProfileCatalog> = LazyLock::new(|| {
    let raw: ProfileCatalog =
        serde_json::from_str(CATALOG_JSON).expect("embedded model catalog must be valid JSON");
    // Validate declarative knob bounds on load so invalid edits fail fast in tests.
    for family in raw.families.values() {
        family
            .knobs
            .validate()
            .expect("family profile knobs must satisfy RuntimeTuning bounds");
        for overlay in family.transports.values() {
            overlay
                .validate()
                .expect("family transport knobs must satisfy RuntimeTuning bounds");
        }
    }
    for overlay in raw.transports.values() {
        overlay
            .validate()
            .expect("transport profile knobs must satisfy RuntimeTuning bounds");
    }
    for model in raw.models.values() {
        model
            .knobs
            .validate()
            .expect("model profile knobs must satisfy RuntimeTuning bounds");
    }
    raw
});

pub(crate) fn model_name(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// Match a complete family component, including gateway-prefixed model IDs.
/// OpenAI-compatible endpoints and agent hosts can serve multiple vendors.
pub(crate) fn automatic_profile(id: &str, protocol: Option<&str>) -> PromptProfile {
    use PromptProfile::*;
    let name = model_name(id).to_ascii_lowercase();
    match name.split(['-', ':', '@']).next().unwrap_or_default() {
        "gpt" | "chatgpt" | "o1" | "o3" | "o4" => Gpt,
        "gemini" => Gemini,
        "claude" => Claude,
        "deepseek" => Deepseek,
        "grok" => Grok,
        _ => match protocol {
            Some("anthropic") => Claude,
            Some("gemini") => Gemini,
            Some("deepseek") => Deepseek,
            Some("xai") => Grok,
            Some("ollama") => Local,
            _ => Generic,
        },
    }
}

pub(crate) fn resolve_prompt_profile(
    policy: &ExecutionPolicySnapshot,
    model_id: &str,
    protocol: Option<&str>,
) -> PromptProfile {
    match policy.prompt_profile(model_id) {
        PromptProfile::Auto => automatic_profile(model_id, protocol),
        selected => selected,
    }
}

/// Look up short workflow guidance for `(profile, model_name)`.
/// Model-specific guidance applies only when its declared family matches the
/// active `PromptProfile`, so explicit profile overrides stay respected.
pub(crate) fn guidance_for(profile: PromptProfile, model: &str) -> &'static str {
    if matches!(profile, PromptProfile::Generic | PromptProfile::Auto) {
        return "";
    }
    let catalog = &*PROFILE_CATALOG;
    let key = model_name(model).to_ascii_lowercase();
    if let Some(spec) = catalog.models.get(&key) {
        if spec.family.is_none_or(|f| f == profile) {
            if let Some(text) = spec.guidance.as_deref() {
                return text;
            }
        }
    }
    catalog
        .families
        .get(&profile)
        .map(|spec| spec.guidance.as_str())
        .unwrap_or("")
}

pub(crate) fn qa_guidance_for(profile: PromptProfile, model: &str) -> &'static str {
    if matches!(profile, PromptProfile::Generic | PromptProfile::Auto) {
        return "";
    }
    let catalog = &*PROFILE_CATALOG;
    let key = model_name(model).to_ascii_lowercase();
    if let Some(spec) = catalog.models.get(&key) {
        if spec.family.is_none_or(|f| f == profile) {
            if let Some(text) = spec.qa_guidance.as_deref() {
                return text;
            }
        }
    }
    catalog
        .families
        .get(&profile)
        .map(|spec| spec.qa_guidance.as_str())
        .unwrap_or("")
}

pub(crate) fn model_notes(model_id: &str) -> Option<ModelNotes> {
    let key = model_name(model_id).to_ascii_lowercase();
    let spec = PROFILE_CATALOG.models.get(&key)?;
    let (Some(capabilities), Some(cost_hint)) =
        (spec.capabilities.as_ref(), spec.cost_hint.as_ref())
    else {
        return None;
    };
    Some(ModelNotes {
        capabilities: capabilities.clone(),
        cost_hint: cost_hint.clone(),
        estimated_price: spec.estimated_price.clone(),
        economy_executor: spec.economy_executor.clone(),
    })
}

pub(crate) fn economy_executor(model_id: &str) -> Option<&'static EconomyExecutor> {
    let key = model_name(model_id).to_ascii_lowercase();
    PROFILE_CATALOG.models.get(&key)?.economy_executor.as_ref()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResolvedExecutionProfile {
    pub profile: PromptProfile,
    pub knobs: ExecutionKnobs,
}

/// Resolve effective execution knobs with strict, predictable 6-layer precedence:
/// 0. `RuntimeTuning::default()` baseline
/// 1. Built-in declarative family knobs (`catalog.families[profile].knobs`)
/// 2. Built-in declarative transport overlay (`catalog.transports[transport]` + family transport)
/// 3. Built-in declarative model knobs (`catalog.models[model_name].knobs`)
/// 4. Explicit user global `RuntimeTuning` (for each field differing from default)
/// 5. Explicit/calibrated per-scope override (`policy.execution_overrides[scope]` or `[model]`)
pub(crate) fn resolve_execution_profile(
    policy: &ExecutionPolicySnapshot,
    model_id: &str,
    protocol: Option<&str>,
    role: AgentRole,
    transport: ExecutionTransport,
) -> ResolvedExecutionProfile {
    let profile = resolve_prompt_profile(policy, model_id, protocol);
    let defaults = RuntimeTuning::default();
    let mut knobs = ExecutionKnobs::from_tuning(&defaults);

    let catalog = &*PROFILE_CATALOG;
    if let Some(family) = catalog.families.get(&profile) {
        family.knobs.apply_to(&mut knobs);
    }
    if let Some(overlay) = catalog.transports.get(&transport) {
        overlay.apply_to(&mut knobs);
    }
    if let Some(family) = catalog.families.get(&profile) {
        if let Some(overlay) = family.transports.get(&transport) {
            overlay.apply_to(&mut knobs);
        }
    }
    let key = model_name(model_id).to_ascii_lowercase();
    if let Some(spec) = catalog.models.get(&key) {
        if spec.family.is_none_or(|f| f == profile) {
            spec.knobs.apply_to(&mut knobs);
        }
    }

    // Layer 4: explicit global RuntimeTuning adjustments override built-in
    // profile defaults so operator/test tuning choices always take effect.
    if policy.tuning.format_repairs != defaults.format_repairs {
        knobs.format_repairs = policy.tuning.format_repairs;
    }
    if policy.tuning.replace_kib != defaults.replace_kib {
        knobs.replace_kib = policy.tuning.replace_kib;
    }
    if policy.tuning.compact_at_pct != defaults.compact_at_pct {
        knobs.compact_at_pct = policy.tuning.compact_at_pct;
    }
    if policy.tuning.review_receipt_kib != defaults.review_receipt_kib {
        knobs.review_receipt_kib = policy.tuning.review_receipt_kib;
    }

    // Layer 5: calibrated or explicit per-model / per-(model x role x transport) overrides.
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

    ResolvedExecutionProfile { profile, knobs }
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
    fn catalog_loads_all_families_models_and_valid_knobs() {
        assert!(!guidance_for(PromptProfile::Gpt, "gpt-6.3-astra").is_empty());
        assert!(!guidance_for(PromptProfile::Gemini, "gemini-4-neon").is_empty());
        assert!(!guidance_for(PromptProfile::Claude, "claude-opus-5-5").is_empty());
        assert!(model_notes("gemini-4-neon").is_some());
        assert!(economy_executor("gemini-4-neon").is_some());
        assert!(qa_guidance_for(PromptProfile::Local, "llama3").contains("JSON"));
        assert!(qa_guidance_for(PromptProfile::Generic, "anything").is_empty());
    }

    #[test]
    fn layered_resolution_follows_six_level_precedence() {
        let mut policy = ExecutionPolicySnapshot::default();
        // Local model with default tuning gets declarative family knobs.
        let local = resolve_execution_profile(
            &policy,
            "llama3:latest",
            Some("ollama"),
            AgentRole::QualityGate,
            ExecutionTransport::Functions,
        );
        assert_eq!(local.profile, PromptProfile::Local);
        assert_eq!(local.knobs.format_repairs, 4);
        assert_eq!(local.knobs.replace_kib, 32);
        assert_eq!(local.knobs.compact_at_pct, 80);
        assert_eq!(local.knobs.review_receipt_kib, 32);

        // Local + JSON transport overlays family transport format_repairs on top of family knobs.
        let local_json = resolve_execution_profile(
            &policy,
            "llama3:latest",
            Some("ollama"),
            AgentRole::Executor,
            ExecutionTransport::Json,
        );
        assert_eq!(local_json.knobs.format_repairs, 5);
        assert_eq!(local_json.knobs.replace_kib, 32);

        // GPT stays at global defaults unless overridden or calibrated.
        let gpt_json = resolve_execution_profile(
            &policy,
            "gpt-6.3-astra",
            Some("openai"),
            AgentRole::Executor,
            ExecutionTransport::Json,
        );
        assert_eq!(gpt_json.knobs.format_repairs, 2);
        assert_eq!(gpt_json.knobs.replace_kib, 64);

        // Explicit global tuning overrides built-in declarative profile defaults.
        policy.tuning.format_repairs = 0;
        policy.tuning.replace_kib = 12;
        let overridden = resolve_execution_profile(
            &policy,
            "llama3:latest",
            Some("ollama"),
            AgentRole::Executor,
            ExecutionTransport::Functions,
        );
        assert_eq!(overridden.knobs.format_repairs, 0);
        assert_eq!(overridden.knobs.replace_kib, 12);

        // Scope-specific calibrated override wins over explicit global tuning.
        let scope = ProfileScopeKey {
            model: "llama3:latest".into(),
            role: AgentRole::Executor,
            transport: ExecutionTransport::Functions,
        };
        policy.execution_overrides.insert(
            scope.canonical_key(),
            ExecutionKnobOverrides {
                format_repairs: Some(6),
                replace_kib: None,
                compact_at_pct: Some(75),
                review_receipt_kib: None,
            },
        );
        let calibrated = resolve_execution_profile(
            &policy,
            "llama3:latest",
            Some("ollama"),
            AgentRole::Executor,
            ExecutionTransport::Functions,
        );
        assert_eq!(calibrated.knobs.format_repairs, 6);
        assert_eq!(calibrated.knobs.replace_kib, 12);
        assert_eq!(calibrated.knobs.compact_at_pct, 75);
    }
}
