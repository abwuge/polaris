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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    ChatGpt,
    Anthropic,
    OpenAi,
    OpenAiCc,
    Gemini,
    Ollama,
    Xai,
    DeepSeek,
}

impl Protocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Protocol::ChatGpt => "chatgpt",
            Protocol::Anthropic => "anthropic",
            Protocol::OpenAi => "openai",
            Protocol::OpenAiCc => "openai_cc",
            Protocol::Gemini => "gemini",
            Protocol::Ollama => "ollama",
            Protocol::Xai => "xai",
            Protocol::DeepSeek => "deepseek",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "chatgpt" => Protocol::ChatGpt,
            "anthropic" => Protocol::Anthropic,
            "openai" => Protocol::OpenAi,
            "openai_cc" => Protocol::OpenAiCc,
            "gemini" => Protocol::Gemini,
            "ollama" => Protocol::Ollama,
            "xai" => Protocol::Xai,
            "deepseek" => Protocol::DeepSeek,
            _ => return None,
        })
    }

    pub fn all() -> &'static [Protocol] {
        &[
            Protocol::ChatGpt,
            Protocol::Anthropic,
            Protocol::OpenAi,
            Protocol::OpenAiCc,
            Protocol::Gemini,
            Protocol::Ollama,
            Protocol::Xai,
            Protocol::DeepSeek,
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ChatGptAccount {
    pub email: String,
    pub client_id: String,
    pub signed_in: bool,
    pub plan_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    pub protocol: Protocol,
    pub endpoint: String,
    pub default_model: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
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
    pub goal_keeper: RoleSettings,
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
            goal_keeper: RoleSettings::default(),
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
mod tests {
    use super::Protocol;

    #[test]
    fn parses_openai_protocol_variants() {
        assert_eq!(Protocol::parse("openai"), Some(Protocol::OpenAi));
        assert_eq!(Protocol::parse("openai_cc"), Some(Protocol::OpenAiCc));
    }

    #[test]
    fn lists_openai_responses_before_chat_completions() {
        let protocols = Protocol::all();

        let openai = protocols
            .iter()
            .position(|p| *p == Protocol::OpenAi)
            .expect("openai protocol should be listed");
        let openai_cc = protocols
            .iter()
            .position(|p| *p == Protocol::OpenAiCc)
            .expect("openai_cc protocol should be listed");

        assert!(openai < openai_cc);
        assert_eq!(Protocol::OpenAi.as_str(), "openai");
        assert_eq!(Protocol::OpenAiCc.as_str(), "openai_cc");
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
            "goal_keeper",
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
