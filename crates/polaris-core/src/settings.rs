//! Settings types: providers, role bindings, sandbox.
//!
//! These are pure serde structs so the wire protocol crate (`polaris-protocol`)
//! can use them directly. Storage and private credential files live in
//! `polaris-runtime`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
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

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct AppSettings {
    #[serde(default)]
    pub memory: crate::MemorySettings,
    pub executor: RoleSettings,
    // COMPAT: read pre-company settings until all saved profiles use explicit role names.
    #[serde(default, alias = "supervisor")]
    pub goal_keeper: RoleSettings,
    #[serde(default, alias = "qa")]
    pub quality_gate: RoleSettings,
    #[serde(default)]
    pub tech_director: RoleSettings,
    pub default_workspace: String,
    pub default_max_steps: u64,
    pub default_supervise_every: u64,
    pub default_checkpoint_every: u64,
    #[serde(default = "default_max_revisions")]
    pub default_max_revisions: u64,
    #[serde(default)]
    pub sandbox: SandboxSettings,
}

impl AppSettings {
    pub fn defaults() -> Self {
        Self {
            memory: crate::MemorySettings::default(),
            executor: RoleSettings::default(),
            goal_keeper: RoleSettings::default(),
            quality_gate: RoleSettings::default(),
            tech_director: RoleSettings::default(),
            default_workspace: String::new(),
            default_max_steps: 30,
            default_supervise_every: 5,
            default_checkpoint_every: 5,
            default_max_revisions: default_max_revisions(),
            sandbox: SandboxSettings::default(),
        }
    }
}

fn default_max_revisions() -> u64 {
    2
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
mod migration_tests {
    use super::*;
    #[test]
    fn previous_role_bindings_survive_settings_migration() {
        let mut old = serde_json::to_value(AppSettings::defaults()).unwrap();
        let obj = old.as_object_mut().unwrap();
        obj.remove("goal_keeper");
        obj.remove("quality_gate");
        obj.remove("tech_director");
        obj.remove("memory");
        obj.remove("default_max_revisions");
        obj.insert(
            "supervisor".into(),
            serde_json::json!({"profile_id":"high", "model_override":"gpt-6.1-sol"}),
        );
        obj.insert(
            "qa".into(),
            serde_json::json!({"profile_id":"low", "model_override":"gpt-6-luna"}),
        );
        let settings: AppSettings = serde_json::from_value(old).unwrap();
        assert_eq!(settings.goal_keeper.profile_id, "high");
        assert_eq!(settings.quality_gate.model_override, "gpt-6-luna");
        assert_eq!(settings.default_max_revisions, 2);
        assert!(settings.memory.enabled);
        assert_eq!(settings.memory.embedding.backend, "local");
        let saved = serde_json::to_value(settings).unwrap();
        assert!(saved.get("supervisor").is_none());
        assert!(saved.get("qa").is_none());
    }
}
