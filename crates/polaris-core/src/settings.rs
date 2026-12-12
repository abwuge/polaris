//! Settings types: providers, role bindings and execution limits.
//!
//! These are pure serde structs so the wire protocol crate (`polaris-protocol`)
//! can use them directly. Storage lives in the runtime; the credential contract is in the plugin SDK.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub(crate) fn required_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProviderAccount {
    pub email: String,
    pub client_id: String,
    pub signed_in: bool,
    pub authorized: bool,
}

/// Provider-defined identifier, passed unchanged to Responses.
pub type ReasoningEffort = String;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ModelLimits {
    pub context: Option<u32>,
    pub input: Option<u32>,
    pub output: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModelOption {
    /// Advertised combined context, independent input limit and output capacity, in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub limits: Option<ModelLimits>,
    pub id: String,
    pub name: String,
    pub capabilities: Option<String>,
    pub cost_hint: Option<String>,
    /// None means unreported. An explicit empty list disables overrides.
    pub reasoning_efforts: Option<Vec<ReasoningEffort>>,
}

impl ModelOption {
    pub fn accepts_effort(&self, protocol: &str, effort: &str) -> bool {
        match &self.reasoning_efforts {
            Some(levels) => levels.iter().any(|level| level == effort),
            None => protocol == "openai" && !effort.is_empty() && effort.len() <= 64
                && effort.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub endpoint: String,
    pub default_model: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RoleSettings {
    pub profile_id: String,
    pub model_override: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ContextSettings {
    pub enabled: bool,
    /// Optional proactive trigger measured in serialized history UTF-8 bytes.
    /// None uses observed provider tokens near the advertised model limit,
    /// or context-length rejection when no capacity is advertised.
    #[serde(deserialize_with = "required_option")]
    pub trigger_bytes: Option<u64>,
    pub keep_recent_steps: u32,
}

impl Default for ContextSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger_bytes: None,
            keep_recent_steps: 1,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AppSettings {
    pub memory: crate::MemorySettings,
    pub executor: RoleSettings,
    pub primary_provider: String,
    pub model_preference: String,
    pub quality_gate: RoleSettings,
    pub tech_director: RoleSettings,
    pub default_workspace: String,
    pub task_budget: crate::Budget,
    pub context: ContextSettings,
    #[serde(deserialize_with = "required_option")]
    pub default_max_revisions: Option<u64>,
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn settings_require_current_fields_and_role_names() {
        let value = serde_json::to_value(AppSettings::default()).unwrap();
        let settings: AppSettings = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(settings).unwrap(), value);

        for field in [
            "memory",
            "task_budget",
            "context",
            "primary_provider",
            "model_preference",
            "quality_gate",
            "tech_director",
            "default_max_revisions",
        ] {
            let mut incomplete = value.clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<AppSettings>(incomplete).is_err(),
                "missing {field}"
            );
        }
        let mut with_extra_fields = value.clone();
        with_extra_fields["unexpected"] = serde_json::json!(5);
        assert!(serde_json::from_value::<AppSettings>(with_extra_fields).is_err());

        let mut incomplete_memory = value;
        incomplete_memory["memory"]
            .as_object_mut()
            .unwrap()
            .remove("embedding");
        assert!(serde_json::from_value::<AppSettings>(incomplete_memory).is_err());
    }
}

#[test]
fn effort_overrides_respect_advertised_limits_and_transport() {
    let mut model = ModelOption {
        id: "new-model".into(),
        name: "New model".into(),
        limits: None,
        capabilities: None,
        cost_hint: None,
        reasoning_efforts: None,
    };
    assert!(model.accepts_effort("openai", "future"));
    assert!(!model.accepts_effort("openai_cc", "future"));
    assert!(!model.accepts_effort("openai", "  "));
    model.reasoning_efforts = Some(vec![]);
    assert!(!model.accepts_effort("openai", "future"));
    model.reasoning_efforts = Some(vec!["future".into()]);
    assert!(model.accepts_effort("openai", "future"));
    assert!(!model.accepts_effort("openai", "high"));
}
