//! Memory is contextual evidence, never a new source of instruction authority.
use crate::{AgentRole, RoleSettings, TaskId};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct EmbeddingSettings {
    /// local, remote, or disabled. Never falls back to a remote service.
    pub backend: String,
    pub local_model_dir: String,
    pub provider_id: String,
    pub endpoint: String,
    pub model: String,
}
impl Default for EmbeddingSettings {
    fn default() -> Self {
        Self {
            backend: "disabled".into(),
            local_model_dir: String::new(),
            provider_id: String::new(),
            endpoint: String::new(),
            model: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct MemorySettings {
    pub enabled: bool,
    pub maintenance_paused: bool,
    pub reflection: RoleSettings,
    pub max_items: u32,
    #[serde(deserialize_with = "crate::settings::required_option")]
    pub recall_max_chars: Option<u32>,
    #[serde(deserialize_with = "crate::settings::required_option")]
    pub reflection_max_tokens: Option<u32>,
    #[serde(deserialize_with = "crate::settings::required_option")]
    pub reflection_daily_tokens: Option<u32>,
    pub reflection_timeout_secs: u64,
    pub embedding: EmbeddingSettings,
}
impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            maintenance_paused: false,
            reflection: RoleSettings::default(),
            max_items: 8,
            recall_max_chars: None,
            reflection_max_tokens: None,
            reflection_daily_tokens: None,
            reflection_timeout_secs: 90,
            embedding: EmbeddingSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryEvidence {
    pub id: String,
    pub task_id: TaskId,
    /// user_statement, tool_observation, acceptance_result, agent_statement, model_inference
    pub kind: String,
    pub content: String,
    pub content_hash: String,
    pub truncated: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryPath {
    pub uri: String,
    pub disclosure: String,
    /// Larger values have higher recall priority.
    pub priority: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryRecord {
    pub id: String,
    pub version: u32,
    /// global or the canonical workspace path.
    pub scope: String,
    /// episode, fact, preference, procedure, project_state, identity
    pub kind: String,
    pub title: String,
    pub content: String,
    /// active, tentative, conflict, archived, deleted
    pub status: String,
    pub confidence: f32,
    pub source_ids: Vec<String>,
    pub inference: bool,
    pub scope_reason: String,
    pub valid_from: Option<String>,
    pub valid_until: Option<String>,
    pub supersedes: Vec<String>,
    pub roles: Vec<AgentRole>,
    pub locked: bool,
    pub created_at: String,
    pub updated_at: String,
    /// All aliases address this same ID. Children also bind to IDs.
    pub paths: Vec<MemoryPath>,
    pub related_ids: Vec<String>,
    pub parent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryRevision {
    pub memory_id: String,
    pub version: u32,
    pub record: MemoryRecord,
    pub actor: String,
    pub reason: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryChange {
    pub id: String,
    pub memory_id: String,
    pub before: Option<MemoryRecord>,
    pub after: MemoryRecord,
    pub actor: String,
    pub reason: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ContextItem {
    pub memory_id: String,
    pub version: u32,
    pub title: String,
    pub content: String,
    pub confidence: f32,
    pub status: String,
    pub source_ids: Vec<String>,
    pub purpose: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ContextPacket {
    pub scope: String,
    pub role: AgentRole,
    pub items: Vec<ContextItem>,
    pub estimated_chars: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryExclusion {
    pub memory_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryUsage {
    pub id: String,
    pub task_id: TaskId,
    pub embedding_tokens: u32,
    pub packet: ContextPacket,
    pub excluded: Vec<MemoryExclusion>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryJob {
    pub id: String,
    pub task_id: TaskId,
    pub status: String,
    pub attempts: u32,
    pub message: String,
    pub tokens_used: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemorySnapshot {
    pub records: Vec<MemoryRecord>,
    pub revisions: Vec<MemoryRevision>,
    pub changes: Vec<MemoryChange>,
    pub usages: Vec<MemoryUsage>,
    pub evidence: Vec<MemoryEvidence>,
    pub jobs: Vec<MemoryJob>,
    pub index_status: String,
}
