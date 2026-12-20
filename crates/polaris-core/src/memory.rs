//! Memory is contextual evidence, never a new source of instruction authority.
use crate::{AgentRole, RoleSettings, TaskId};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct RemoteEmbeddingSettings {
    pub credential_id: String,
    pub endpoint: String,
    pub model: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingSettings {
    /// None selects only full-text and relationship recall.
    #[serde(deserialize_with = "crate::settings::required_option")]
    pub provider: Option<String>,
    pub remote: RemoteEmbeddingSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct MemorySettings {
    pub enabled: bool,
    pub maintenance_paused: bool,
    pub reflection: RoleSettings,
    /// Optional user ceiling on serialized recall. The model and available input govern by default.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPurpose {
    UserPreference,
    DesignDecision,
    CausalLesson,
    SourceNavigation,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub purpose: Option<MemoryPurpose>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub source_locator: Option<String>,
    pub id: String,
    pub version: u32,
    /// global or the canonical workspace path.
    pub scope: String,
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
    pub created_at: String,
    pub updated_at: String,
    /// All aliases address this same ID.
    pub paths: Vec<MemoryPath>,
    pub related_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryStability {
    /// Strength in units of evidence, not calibrated probability or certainty.
    pub resistance: f64,
    pub half_life_days: f64,
    #[serde(default)]
    pub half_life_tasks: f64,
    pub independent_tasks: u32,
    #[serde(default)]
    pub subsequent_tasks: u32,
    #[serde(default)]
    pub inapplicable_tasks: u32,
    #[serde(default)]
    pub activity_weight_pct: u32,
    #[serde(default)]
    pub dormant_protected: bool,
    pub last_supported_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryRevision {
    /// Computed on demand for the current revision. Never part of stored history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stability: Option<MemoryStability>,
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
    /// Unicode character offsets into this immutable revision.
    pub content_start: u32,
    pub content_total: u32,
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
pub struct MemoryUsage {
    pub id: String,
    pub task_id: TaskId,
    pub embedding_tokens: u32,
    pub packet: ContextPacket,
    pub excluded: std::collections::BTreeMap<String, u32>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct ReflectionMetrics {
    pub requests: u32,
    pub timeouts: u32,
    pub reused_sessions: u32,
    pub tool_rounds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_first_progress_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_first_text_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_finished_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_duration_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_outcome: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct MemoryJob {
    pub id: String,
    pub task_id: Option<TaskId>,
    pub status: String,
    pub attempts: u32,
    pub message: String,
    pub tokens_used: u32,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    pub cached_input_tokens: Option<u32>,
    pub unconfirmed_tokens: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub metrics: Option<ReflectionMetrics>,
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
