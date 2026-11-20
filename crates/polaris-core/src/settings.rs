//! Settings types: providers, role bindings, sandbox.
//!
//! These are pure serde structs so the wire protocol crate (`polaris-protocol`)
//! can use them directly. Storage and private credential files live in
//! `polaris-runtime`.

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
    pub plan_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    pub capabilities: Option<String>,
    pub cost_hint: Option<String>,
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
pub struct SandboxSettings {
    pub kind: String,
    pub docker_image: String,
    pub docker_memory_mb: u64,
    pub docker_cpus: f32,
}

impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            kind: "local".to_string(),
            docker_image: "alpine:3.20".to_string(),
            docker_memory_mb: 4096,
            docker_cpus: 2.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ContextSettings {
    pub enabled: bool,
    /// Optional proactive trigger measured in serialized history UTF-8 bytes.
    /// None uses the provider's context-length rejection as the trigger.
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

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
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
    pub default_supervise_every: u64,
    pub default_checkpoint_every: u64,
    #[serde(deserialize_with = "required_option")]
    pub default_max_revisions: Option<u64>,
    pub sandbox: SandboxSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            memory: crate::MemorySettings::default(),
            executor: RoleSettings::default(),
            primary_provider: String::new(),
            model_preference: String::new(),
            quality_gate: RoleSettings::default(),
            tech_director: RoleSettings::default(),
            default_workspace: String::new(),
            task_budget: crate::Budget::default(),
            context: ContextSettings::default(),
            default_supervise_every: 5,
            default_checkpoint_every: 5,
            default_max_revisions: None,
            sandbox: SandboxSettings::default(),
        }
    }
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
            "sandbox",
        ] {
            let mut incomplete = value.clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<AppSettings>(incomplete).is_err(),
                "missing {field}"
            );
        }
        for name in ["supervisor", "qa"] {
            let mut invalid = value.clone();
            invalid.as_object_mut().unwrap().insert(
                name.into(),
                serde_json::json!({"profile_id":"old", "model_override":""}),
            );
            assert!(
                serde_json::from_value::<AppSettings>(invalid).is_err(),
                "unknown {name}"
            );
        }
        let mut incomplete_memory = value;
        incomplete_memory["memory"]
            .as_object_mut()
            .unwrap()
            .remove("embedding");
        assert!(serde_json::from_value::<AppSettings>(incomplete_memory).is_err());
    }
}
