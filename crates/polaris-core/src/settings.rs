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
#[serde(deny_unknown_fields)]
pub struct PluginSetting {
    pub id: String,
    pub label: String,
    pub placeholder: String,
    pub default: String,
    /// An inclusive integer range. Omit for a text setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub range: Option<[u32; 2]>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProviderAccount {
    pub email: String,
    pub client_id: String,
    pub signed_in: bool,
    pub authorized: bool,
}

/// Provider-defined identifier, passed unchanged to Responses.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ReasoningEffort(std::sync::Arc<String>);

impl ReasoningEffort {
    pub fn new(value: impl Into<String>) -> Result<Self, String> {
        let value = value.into();
        if value.trim().is_empty() || value.trim() != value || value.chars().any(char::is_control) {
            return Err("思考强度必须是非空的模型档位".into());
        }
        Ok(Self(value.into()))
    }

    pub fn as_str(&self) -> &str { &self.0 }
}

impl TryFrom<String> for ReasoningEffort {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> { Self::new(value) }
}

impl Default for ReasoningEffort {
    fn default() -> Self { Self(std::sync::Arc::new("medium".to_owned())) }
}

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
    /// Provider order is significant. Absence of a catalog does not unset effort.
    pub reasoning_efforts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub default_reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub endpoint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub model_catalog_url: Option<String>,
    pub default_model: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RoleSettings {
    pub profile_id: String,
    pub model_override: String,
    /// A choice on this assignment. Omission means inherit from its owner.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "string")]
    pub reasoning_effort: Option<ReasoningEffort>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct FileSettings {
    /// Maximum size of a single delivered attachment in MiB (1..=64).
    pub max_file_mib: u32,
    /// Maximum number of attachments in a single delivery (1..=24).
    pub max_files: u32,
    /// Maximum combined size of attachments in a single delivery in MiB (1..=256).
    pub max_total_mib: u32,
}

impl FileSettings {
    pub const MAX_FILE_MIB_LIMIT: u32 = 64;
    pub const MAX_FILES_LIMIT: u32 = 24;
    pub const MAX_TOTAL_MIB_LIMIT: u32 = 256;

    pub fn max_file_bytes(self) -> usize {
        (self.max_file_mib as usize).saturating_mul(1024 * 1024)
    }

    pub fn max_total_bytes(self) -> usize {
        (self.max_total_mib as usize).saturating_mul(1024 * 1024)
    }
}

impl Default for FileSettings {
    fn default() -> Self {
        Self {
            max_file_mib: 16,
            max_files: 12,
            max_total_mib: 64,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ModelSwitchTiming {
    #[default]
    NextUserRequest,
    NextAgentLoop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PendingModelSwitch {
    pub connection_id: String,
    pub model: String,
    #[ts(type = "string")]
    pub reasoning_effort: ReasoningEffort,
    pub timing: ModelSwitchTiming,
    /// True once a user request has been sent (or timing is `next_agent_loop`),
    /// instructing a running assistant loop to apply this switch on its next step.
    #[serde(default)]
    pub armed: bool,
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
    pub files: FileSettings,
    /// Optional runtime overrides. The server returns every effective value.
    #[serde(default)]
    pub tuning: crate::RuntimeTuning,
    #[serde(default)]
    pub prompt_overrides: std::collections::BTreeMap<String, crate::PromptProfile>,
    #[serde(default)]
    pub execution_overrides: std::collections::BTreeMap<String, crate::ExecutionKnobOverrides>,
    #[serde(default)]
    pub autonomous: crate::AutonomousSettings,
    #[serde(default)]
    pub ignore_cross_service_switch_warning: bool,
    #[serde(deserialize_with = "required_option")]
    pub default_max_revisions: Option<u64>,
}

impl AppSettings {
    pub fn prompt_profile(&self, model_id: &str) -> crate::PromptProfile {
        self.prompt_overrides.get(model_id).copied().unwrap_or(self.tuning.prompt_profile)
    }

    pub fn validate_tuning(&self) -> Result<(), String> {
        self.tuning.validate()?;
        if self.prompt_overrides.keys().any(|id| {
            id.is_empty() || id.trim() != id || id.chars().any(char::is_control)
        }) {
            return Err("请填写不含首尾空格和控制字符的模型 ID".into());
        }
        for (scope_key, overrides) in &self.execution_overrides {
            if scope_key.is_empty()
                || scope_key.trim() != scope_key
                || scope_key.chars().any(char::is_control)
            {
                return Err("请填写不含首尾空格和控制字符的执行策略覆盖键".into());
            }
            overrides.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn model_overrides_are_exact_and_can_restore_automatic_selection() {
        use crate::PromptProfile;
        let mut settings = AppSettings::default();
        settings.tuning.prompt_profile = PromptProfile::Generic;
        settings.prompt_overrides.insert("model".into(), PromptProfile::Auto);
        assert_eq!(settings.prompt_profile("model"), PromptProfile::Auto);
        assert_eq!(settings.prompt_profile("model-2"), PromptProfile::Generic);
        settings.prompt_overrides.insert(" ".into(), PromptProfile::Gpt);
        assert!(settings.validate_tuning().is_err());
    }

    #[test]
    fn settings_require_current_fields_and_role_names() {
        let value = serde_json::to_value(AppSettings::default()).unwrap();
        let settings: AppSettings = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(settings).unwrap(), value);

        for field in [
            "memory",
            "task_budget",
            "context",
            "files",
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
