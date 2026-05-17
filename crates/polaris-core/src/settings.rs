//! Settings types: providers, role bindings, sandbox.
//!
//! These are pure serde structs so the wire protocol crate (`polaris-protocol`)
//! can use them directly. Storage and OS keychain plumbing lives in
//! `polaris-runtime`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Anthropic,
    OpenAi,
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
            Protocol::Gemini,
            Protocol::Ollama,
            Protocol::Xai,
            Protocol::DeepSeek,
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    pub protocol: Protocol,
    pub endpoint: String,
    pub default_model: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoleSettings {
    pub profile_id: String,
    pub model_override: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
