//! Provider profile settings.
//!
//! Each profile = (id, display name, protocol, endpoint, model id, api key).
//! Multiple profiles can coexist; each role (executor / supervisor / qa) picks
//! one by id. API keys live in the OS keychain via `keyring`; everything else
//! lives in SQLite so the UI can render the list without touching secrets.

use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::store::{Result, Store, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// Anthropic Messages API.
    Anthropic,
    /// OpenAI Chat Completions API. This is the umbrella for the many
    /// OpenAI-compatible gateways (OpenRouter, Together, Fireworks, Groq,
    /// vLLM, llama.cpp, LiteLLM, etc).
    OpenAi,
    /// Google Gemini API.
    Gemini,
    /// Local Ollama server.
    Ollama,
    /// xAI Grok.
    Xai,
    /// DeepSeek.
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
    /// Empty string = use protocol default endpoint.
    pub endpoint: String,
    /// Default model identifier for this provider, used when the role
    /// settings don't override.
    pub default_model: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoleSettings {
    /// Provider profile id chosen for this role. Empty = no provider set.
    pub profile_id: String,
    /// Optional model override; empty = use the provider's default.
    pub model_override: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxSettings {
    /// "local" or "docker"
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

const KEYRING_SERVICE: &str = "polaris.api_key";

impl Store {
    pub async fn settings_migrate(&self) -> Result<()> {
        let stmts = [
            "CREATE TABLE IF NOT EXISTS providers (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                protocol TEXT NOT NULL,
                endpoint TEXT NOT NULL,
                default_model TEXT NOT NULL,
                created_at TEXT NOT NULL
            )",
            "CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            )",
        ];
        for s in stmts {
            sqlx::query(s).execute(&self.pool).await?;
        }
        Ok(())
    }

    pub async fn list_providers(&self) -> Result<Vec<ProviderProfile>> {
        let rows = sqlx::query(
            "SELECT id, name, protocol, endpoint, default_model
             FROM providers ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let proto_str: String = r.get("protocol");
            out.push(ProviderProfile {
                id: r.get("id"),
                name: r.get("name"),
                protocol: Protocol::parse(&proto_str).ok_or_else(|| {
                    StoreError::Invalid(format!("unknown protocol {proto_str}"))
                })?,
                endpoint: r.get("endpoint"),
                default_model: r.get("default_model"),
            });
        }
        Ok(out)
    }

    pub async fn get_provider(&self, id: &str) -> Result<Option<ProviderProfile>> {
        let row = sqlx::query(
            "SELECT id, name, protocol, endpoint, default_model
             FROM providers WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = row else { return Ok(None) };
        let proto_str: String = r.get("protocol");
        Ok(Some(ProviderProfile {
            id: r.get("id"),
            name: r.get("name"),
            protocol: Protocol::parse(&proto_str)
                .ok_or_else(|| StoreError::Invalid(format!("unknown protocol {proto_str}")))?,
            endpoint: r.get("endpoint"),
            default_model: r.get("default_model"),
        }))
    }

    pub async fn put_provider(&self, p: &ProviderProfile) -> Result<()> {
        sqlx::query(
            "INSERT INTO providers(id, name, protocol, endpoint, default_model, created_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               protocol = excluded.protocol,
               endpoint = excluded.endpoint,
               default_model = excluded.default_model",
        )
        .bind(&p.id)
        .bind(&p.name)
        .bind(p.protocol.as_str())
        .bind(&p.endpoint)
        .bind(&p.default_model)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_provider(&self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM providers WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        // Also remove the key from the keychain. Errors are tolerated — the
        // entry may not exist (e.g. user wiped it manually).
        let _ = wipe_api_key(id);
        Ok(())
    }

    pub async fn load_app_settings(&self) -> Result<AppSettings> {
        let row = sqlx::query("SELECT value FROM app_settings WHERE key = 'app'")
            .fetch_optional(&self.pool)
            .await?;
        if let Some(r) = row {
            let raw: String = r.get("value");
            return Ok(serde_json::from_str(&raw).unwrap_or_else(|_| AppSettings::defaults()));
        }
        Ok(AppSettings::defaults())
    }

    pub async fn save_app_settings(&self, s: &AppSettings) -> Result<()> {
        let json = serde_json::to_string(s)?;
        sqlx::query(
            "INSERT INTO app_settings(key, value) VALUES ('app', ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(json)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

pub fn save_api_key(provider_id: &str, key: &str) -> std::result::Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, provider_id).map_err(|e| e.to_string())?;
    if key.is_empty() {
        let _ = entry.delete_credential();
        return Ok(());
    }
    entry.set_password(key).map_err(|e| e.to_string())
}

pub fn load_api_key(provider_id: &str) -> std::result::Result<Option<String>, String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, provider_id).map_err(|e| e.to_string())?;
    match entry.get_password() {
        Ok(s) => Ok(Some(s)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub fn wipe_api_key(provider_id: &str) -> std::result::Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, provider_id).map_err(|e| e.to_string())?;
    entry.delete_credential().map_err(|e| e.to_string())
}
