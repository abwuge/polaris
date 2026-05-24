//! Settings types: providers, role bindings, sandbox.
//!
//! These are pure serde structs so the wire protocol crate (`polaris-protocol`)
//! can use them directly. Storage and OS keychain plumbing lives in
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
    pub executor: RoleSettings,
    pub supervisor: RoleSettings,
    pub qa: RoleSettings,
    pub default_workspace: String,
    pub default_max_steps: u64,
    pub default_supervise_every: u64,
    pub default_checkpoint_every: u64,
    #[serde(default)]
    pub sandbox: SandboxSettings,
}

impl AppSettings {
    pub fn defaults() -> Self {
        Self {
            executor: RoleSettings::default(),
            supervisor: RoleSettings::default(),
            qa: RoleSettings::default(),
            default_workspace: String::new(),
            default_max_steps: 30,
            default_supervise_every: 5,
            default_checkpoint_every: 5,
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
