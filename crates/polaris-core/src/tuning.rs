//! User-adjustable runtime policy. Range checks and the settings editor share
//! this declaration. Bounds constrain resource use even for non-UI clients.
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PromptProfile {
    #[default]
    Auto,
    Generic,
    Gpt,
    Gemini,
    Claude,
    Deepseek,
    Grok,
    Local,
}

impl PromptProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Generic => "generic",
            Self::Gpt => "gpt",
            Self::Gemini => "gemini",
            Self::Claude => "claude",
            Self::Deepseek => "deepseek",
            Self::Grok => "grok",
            Self::Local => "local",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionTransport {
    Json,
    Functions,
    Agent,
}

impl ExecutionTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Functions => "functions",
            Self::Agent => "agent",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "json" => Some(Self::Json),
            "functions" => Some(Self::Functions),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// Effective per-profile execution loop knobs resolved through layered defaults
/// (global default -> family -> transport -> model -> user global -> calibrated override).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ExecutionKnobs {
    pub format_repairs: u32,
    pub replace_kib: u32,
    pub compact_at_pct: u32,
    pub review_receipt_kib: u32,
}

impl ExecutionKnobs {
    pub fn from_tuning(tuning: &RuntimeTuning) -> Self {
        Self {
            format_repairs: tuning.format_repairs,
            replace_kib: tuning.replace_kib,
            compact_at_pct: tuning.compact_at_pct,
            review_receipt_kib: tuning.review_receipt_kib,
        }
    }
}

/// Sparse declarative or calibrated overrides for the four adaptive execution knobs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(default, deny_unknown_fields)]
pub struct ExecutionKnobOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub format_repairs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub replace_kib: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub compact_at_pct: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub review_receipt_kib: Option<u32>,
}

impl ExecutionKnobOverrides {
    pub fn is_empty(&self) -> bool {
        self.format_repairs.is_none()
            && self.replace_kib.is_none()
            && self.compact_at_pct.is_none()
            && self.review_receipt_kib.is_none()
    }

    pub fn apply_to(&self, knobs: &mut ExecutionKnobs) {
        if let Some(v) = self.format_repairs {
            knobs.format_repairs = v;
        }
        if let Some(v) = self.replace_kib {
            knobs.replace_kib = v;
        }
        if let Some(v) = self.compact_at_pct {
            knobs.compact_at_pct = v;
        }
        if let Some(v) = self.review_receipt_kib {
            knobs.review_receipt_kib = v;
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut check = RuntimeTuning::default();
        if let Some(v) = self.format_repairs {
            check.format_repairs = v;
        }
        if let Some(v) = self.replace_kib {
            check.replace_kib = v;
        }
        if let Some(v) = self.compact_at_pct {
            check.compact_at_pct = v;
        }
        if let Some(v) = self.review_receipt_kib {
            check.review_receipt_kib = v;
        }
        check.validate()
    }
}

/// Canonical `(model × role × transport)` scope key for behavior profiling and calibration.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
pub struct ProfileScopeKey {
    pub model: String,
    pub role: crate::AgentRole,
    pub transport: ExecutionTransport,
}

impl ProfileScopeKey {
    pub fn role_str(role: crate::AgentRole) -> &'static str {
        match role {
            crate::AgentRole::Assistant => "assistant",
            crate::AgentRole::Executor => "executor",
            crate::AgentRole::TechDirector => "tech_director",
            crate::AgentRole::QualityGate => "quality_gate",
        }
    }

    pub fn parse_role(value: &str) -> Option<crate::AgentRole> {
        match value {
            "assistant" => Some(crate::AgentRole::Assistant),
            "executor" => Some(crate::AgentRole::Executor),
            "tech_director" => Some(crate::AgentRole::TechDirector),
            "quality_gate" => Some(crate::AgentRole::QualityGate),
            _ => None,
        }
    }

    pub fn canonical_key(&self) -> String {
        format!(
            "{}::{}::{}",
            self.model,
            Self::role_str(self.role),
            self.transport.as_str()
        )
    }

    pub fn validate(&self) -> Result<(), String> {
        let id = self.model.as_str();
        if id.is_empty() || id.trim() != id || id.chars().any(char::is_control) || id.contains("::") {
            return Err("模型 ID 不能为空，也不能包含首尾空格、控制字符或 ::".into());
        }
        Ok(())
    }
}

/// Lightweight in-memory snapshot shared by `Store` so Executor, QA and durable
/// context compaction can resolve layered profiles without querying SQLite on
/// the hot path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutionPolicySnapshot {
    pub tuning: RuntimeTuning,
    pub prompt_overrides: std::collections::BTreeMap<String, PromptProfile>,
    pub execution_overrides: std::collections::BTreeMap<String, ExecutionKnobOverrides>,
}

impl ExecutionPolicySnapshot {
    pub fn from_settings(settings: &crate::AppSettings) -> Self {
        Self {
            tuning: settings.tuning,
            prompt_overrides: settings.prompt_overrides.clone(),
            execution_overrides: settings.execution_overrides.clone(),
        }
    }

    pub fn prompt_profile(&self, model_id: &str) -> PromptProfile {
        self.prompt_overrides
            .get(model_id)
            .copied()
            .unwrap_or(self.tuning.prompt_profile)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProfileHealth {
    Healthy,
    Watch,
    Degraded,
    InsufficientData,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct CalibrationMetricsSnapshot {
    pub sample_tasks: u64,
    pub turns: u64,
    pub format_repairs: u64,
    pub format_failure_rate: f64,
    pub repetitions: u64,
    pub repetition_rate: f64,
    pub replace_calls: u64,
    pub replace_conflicts: u64,
    pub replace_size_conflicts: u64,
    pub replace_conflict_rate: f64,
    pub qa_reviews: u64,
    pub qa_reworks: u64,
    pub qa_rework_rate: f64,
    pub compactions: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct CalibrationRecommendation {
    pub id: String,
    pub scope: ProfileScopeKey,
    pub reason_code: String,
    pub summary: String,
    pub current_knobs: ExecutionKnobs,
    pub proposed_overrides: ExecutionKnobOverrides,
    pub proposed_knobs: ExecutionKnobs,
    pub confidence: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationRevisionStatus {
    Active,
    RolledBack,
    AutoRolledBack,
    Superseded,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct CalibrationRevision {
    pub id: String,
    pub version: u64,
    pub scope: ProfileScopeKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub previous_overrides: Option<ExecutionKnobOverrides>,
    pub applied_overrides: ExecutionKnobOverrides,
    pub baseline_metrics: CalibrationMetricsSnapshot,
    pub status: CalibrationRevisionStatus,
    pub reason: String,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rolled_back_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rollback_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ModelBehaviorProfile {
    pub scope: ProfileScopeKey,
    pub profile: PromptProfile,
    pub metrics: CalibrationMetricsSnapshot,
    pub effective_knobs: ExecutionKnobs,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub active_override: Option<ExecutionKnobOverrides>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub active_revision_id: Option<String>,
    pub health: ProfileHealth,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct BehaviorProfileSnapshot {
    pub profiles: Vec<ModelBehaviorProfile>,
    pub recommendations: Vec<CalibrationRecommendation>,
    pub revisions: Vec<CalibrationRevision>,
    pub generated_at: String,
}

#[derive(Serialize)]
pub struct TuningField {
    pub key: &'static str,
    pub min: u32,
    pub max: u32,
    pub unit: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applies: Option<&'static str>,
}

#[derive(Serialize)]
pub struct TuningGroup {
    pub key: &'static str,
    pub applies: &'static str,
    pub fields: &'static [TuningField],
}

// Each line gives the effective default, inclusive range, and display unit.
// The UI translates keys and timing labels, without maintaining another list.
macro_rules! runtime_tuning {
    (@timing) => { None };
    (@timing $name:ident) => { Some(stringify!($name)) };
    ($($group:ident ($applies:ident) {
        $($key:ident: $default:literal, $min:literal..=$max:literal, $unit:literal $(, $timing:ident)?;)+
    })+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
        #[serde(default, deny_unknown_fields)]
        pub struct RuntimeTuning {
            pub prompt_profile: PromptProfile,
            $($(pub $key: u32,)+)+
        }

        impl Default for RuntimeTuning {
            fn default() -> Self {
                Self { prompt_profile: PromptProfile::default(), $($($key: $default,)+)+ }
            }
        }

        impl RuntimeTuning {
            pub const GROUPS: &'static [TuningGroup] = &[$(TuningGroup {
                key: stringify!($group),
                applies: stringify!($applies),
                fields: &[$(TuningField {
                    key: stringify!($key), min: $min, max: $max, unit: $unit,
                    applies: runtime_tuning!(@timing $($timing)?),
                },)+],
            },)+];

            pub fn validate(&self) -> Result<(), String> {
                $($(
                    if !($min..=$max).contains(&self.$key) {
                        return Err(format!("{} 必须在 {}–{} 之间", stringify!($key), $min, $max));
                    }
                )+)+
                Ok(())
            }
        }
    };
}

runtime_tuning! {
    tools(session) {
        replace_kib: 64, 1..=1_024, "KiB";
    }
    requests(request) {
        max_retries: 10, 0..=30, "";
        retry_delay_ms: 200, 1..=60_000, "ms";
        retry_cap_secs: 60, 1..=3_600, "s";
        retry_jitter_pct: 10, 0..=75, "%";
        format_repairs: 2, 0..=30, "";
        tool_repairs: 16, 0..=50, "";
    }
    models(lookup) {
        discovery_timeout_secs: 5, 1..=300, "s";
        catalog_connect_secs: 10, 1..=300, "s";
        catalog_timeout_secs: 10, 1..=3_600, "s";
        external_catalog_timeout_secs: 90, 1..=3_600, "s";
        catalog_ttl_secs: 30, 0..=86_400, "s";
        external_catalog_ttl_secs: 300, 0..=86_400, "s";
    }
    transport(client) {
        model_connect_secs: 15, 1..=3_600, "s";
        model_idle_secs: 300, 1..=86_400, "s";
    }
    repetition(client) {
        repeat_text_chars: 1_024, 128..=2_048, "chars";
        repeat_argument_chars: 4_096, 2_048..=8_192, "chars";
        repeat_window_chars: 8_192, 8_192..=32_768, "chars";
        repeat_stride_chars: 64, 8..=1_024, "chars";
        repeat_copies: 8, 3..=32, "";
        repeat_fill_chars: 1_024, 128..=32_768, "chars";
        repeat_tail_chars: 256, 64..=4_096, "chars";
        repeat_tail_symbols: 8, 1..=32, "";
    }
    plugins(worker) {
        plugin_in_flight: 64, 1..=1_024, "";
        plugin_frame_secs: 30, 1..=3_600, "s";
        plugin_request_secs: 360, 1..=86_400, "s";
        plugin_setup_secs: 5, 1..=3_600, "s";
        plugin_embedding_secs: 2, 1..=3_600, "s";
        plugin_session_close_secs: 5, 1..=3_600, "s";
        plugin_agent_usage_secs: 30, 1..=86_400, "s";
        plugin_agent_poll_secs: 45, 1..=86_400, "s";
        plugin_agent_close_secs: 10, 1..=3_600, "s";
    }
    labels(session) {
        task_title_chars: 80, 1..=512, "chars";
        phase_chars: 36, 1..=256, "chars";
        peer_title_chars: 80, 1..=512, "chars", request;
        peer_goal_chars: 160, 1..=4_096, "chars", request;
    }
    context(request) {
        compact_at_pct: 90, 1..=100, "%";
        tool_result_kib: 0, 0..=65_536, "KiB";
        conversation_page_kib: 16, 1..=4_096, "KiB";
        conversation_list_kib: 4, 1..=1_024, "KiB";
        match_excerpt_chars: 400, 16..=8_192, "chars";
        handoff_kib: 2, 0..=1_024, "KiB";
    }
    commands(command) {
        command_timeout_secs: 600, 1..=86_400, "s";
        command_output_kib: 2_048, 1..=65_536, "KiB";
        command_preview_kib: 16, 1..=256, "KiB";
        command_interval_ms: 80, 10..=5_000, "ms";
    }
    preview(stream) {
        preview_interval_ms: 60, 10..=5_000, "ms";
        tool_args_preview_kib: 64, 1..=1_024, "KiB";
        preview_text_kib: 16, 1..=256, "KiB";
        edit_preview_kib: 4, 1..=256, "KiB";
        intent_chars: 48, 8..=512, "chars";
    }
    diff(edit) {
        diff_preview_kib: 24, 1..=1_024, "KiB";
        diff_context_lines: 3, 0..=100, "lines";
        diff_cells: 250_000, 0..=4_000_000, "";
    }
    review(review) {
        document_edit_bytes: 4_096, 0..=1_048_576, "B", round;
        child_idle_secs: 90, 5..=86_400, "s";
        review_receipt_kib: 0, 0..=4_096, "KiB";
        review_tail_bytes: 512, 0..=65_536, "B";
        review_operation_bytes: 240, 16..=8_192, "B";
        workspace_summary_paths: 100, 1..=4_096, "";
        midrun_audit_max_per_task: 2, 0..=10, "";
        midrun_audit_cooldown_steps: 4, 0..=64, "";
        midrun_audit_repeat_failures: 3, 1..=20, "";
        midrun_audit_file_churn: 4, 2..=32, "";
        midrun_audit_unverified_writes: 6, 2..=64, "";
    }
    embeddings(lookup) {
        query_cache_entries: 128, 0..=4_096, "";
        embedding_timeout_secs: 30, 1..=600, "s";
    }
    recall(lookup) {
        recall_min_pct: 10, 1..=100, "%";
        recall_semantic_pct: 30, 0..=100, "%";
        recall_path_pct: 15, 0..=100, "%";
        recall_path_match_pct: 20, 0..=100, "%";
        recall_confidence_pct: 20, 0..=100, "%";
        recall_link_min_pct: 20, 0..=100, "%";
        recall_link_decay_pct: 50, 0..=100, "%";
    }
    calibration(lookup) {
        recall_specificity_pct: 50, 0..=100, "%";
        recall_coverage_pct: 50, 0..=100, "%";
        recall_outlier_pct: 150, 0..=1_000, "%";
        recall_words_per_hit: 3, 1..=64, "";
        recall_term_chars: 3, 1..=256, "chars";
        recall_ascii_title_chars: 4, 1..=256, "chars";
        recall_supporting_terms: 2, 2..=256, "";
        recall_semantic_samples: 4, 4..=65_536, "";
        history_coverage_pct: 50, 1..=100, "%";
        history_outlier_pct: 150, 0..=1_000, "%";
    }
    duplicates(lookup) {
        recall_literal_chars: 16, 1..=4_096, "chars";
        recall_duplicate_pct: 90, 1..=100, "%";
        recall_shared_pct: 35, 1..=100, "%";
        recall_similarity_pct: 97, 1..=100, "%";
    }
    reflection(cycle) {
        reflection_page_kib: 32, 0..=65_536, "KiB";
        reflection_recovery_pct: 50, 0..=100, "%";
        reflection_preview_kib: 1, 1..=256, "KiB";
        reflection_repeat_min_bytes: 24, 1..=131_072, "B";
        reflection_literal_min_bytes: 5, 1..=131_072, "B";
        reflection_edge_pct: 25, 1..=50, "%";
        reflection_diagnostic_kib: 4, 1..=256, "KiB";
        reflection_retries: 2, 0..=12, "";
        reflection_retry_secs: 30, 1..=3_600, "s";
        reflection_cooldown_secs: 3_600, 1..=86_400, "s";
    }
    consolidation(candidates) {
        dream_lexical_pct: 55, 0..=100, "%";
        dream_semantic_pct: 86, 0..=100, "%";
        dream_shared_pct: 30, 0..=100, "%";
        dream_linked_pct: 20, 0..=100, "%";
    }
    confidence(revision) {
        generalization_confidence_pct: 60, 0..=100, "%";
        inference_confidence_pct: 65, 0..=100, "%";
        active_confidence_pct: 70, 0..=100, "%";
        conflict_confidence_pct: 50, 0..=100, "%";
        memory_path_priority: 40, 0..=100, "";
    }
    decay(immediate) {
        decay_preference_half_tasks: 45, 5..=500, "tasks";
        decay_preference_half_days: 180, 14..=1_825, "d";
        decay_preference_activity_pct: 70, 0..=100, "%";
        decay_preference_dormant_floor_pct: 35, 0..=100, "%";
        decay_design_half_tasks: 40, 5..=500, "tasks";
        decay_design_half_days: 150, 14..=1_825, "d";
        decay_lesson_half_tasks: 35, 5..=500, "tasks";
        decay_lesson_half_days: 120, 14..=1_825, "d";
        decay_navigation_half_tasks: 20, 5..=500, "tasks";
        decay_navigation_half_days: 60, 7..=1_825, "d";
        decay_navigation_activity_pct: 85, 0..=100, "%";
        decay_default_activity_pct: 75, 0..=100, "%";
        decay_inapplicable_erosion_pct: 25, 0..=90, "%";
        decay_archive_threshold_pct: 8, 1..=50, "%";
        decay_challenge_half_days: 90, 7..=1_825, "d";
        decay_correction_half_days: 730, 30..=3_650, "d";
    }
    display(immediate) {
        recent_workspaces_limit: 6, 1..=100, "";
        activity_events_limit: 80, 1..=10_000, "";
        chat_group_secs: 300, 0..=86_400, "s";
        closed_todos_page: 20, 1..=500, "";
    }
    sidebar(immediate) {
        recent_tasks_limit: 8, 1..=500, "";
        task_group_rows: 5, 1..=500, "";
    }
    conversations(schedule) {
        temporary_archive_secs: 900, 1..=604_800, "s";
    }
    connections(connection) {
        client_hello_secs: 10, 1..=300, "s";
        client_write_secs: 15, 1..=300, "s";
        client_event_queue: 8, 1..=128, "";
        client_provider_requests: 8, 1..=128, "";
    }
    client_requests(request) {
        client_request_secs: 15, 1..=3_600, "s";
        client_provider_secs: 125, 1..=86_400, "s";
        client_upload_secs: 60, 1..=3_600, "s";
    }
    reconnect(reconnect) {
        reconnect_attempts: 5, 0..=30, "";
        reconnect_delay_ms: 1_000, 25..=60_000, "ms";
        reconnect_cap_ms: 8_000, 25..=3_600_000, "ms";
        reconnect_open_secs: 10, 1..=300, "s";
    }
    snapshots(subscription) {
        recent_events_limit: 500, 1..=10_000, "";
        relation_cache_entries: 512, 0..=32_768, "";
    }
    control(server) {
        desktop_probe_ms: 250, 10..=60_000, "ms";
        control_timeout_secs: 5, 1..=300, "s";
    }
    storage(server) {
        db_connections: 8, 2..=64, "";
        db_lock_timeout_ms: 5_000, 50..=120_000, "ms";
        task_update_queue: 1_024, 16..=16_384, "";
        chat_ready_queue: 64, 1..=4_096, "";
        task_metadata_queue: 64, 1..=4_096, "";
        system_event_queue: 256, 8..=8_192, "";
    }
    service(operation) {
        memory_refresh_ms: 250, 0..=60_000, "ms";
        update_drain_secs: 60, 1..=86_400, "s";
        credential_cache_secs: 5, 0..=5, "s";
    }
    maintenance(cycle) {
        maintenance_poll_secs: 60, 1..=3_600, "s";
        embedding_retry_secs: 60, 1..=86_400, "s";
        expiry_interval_secs: 60, 1..=86_400, "s";
        dream_start_secs: 60, 0..=86_400, "s";
        dream_interval_secs: 15, 1..=86_400, "s";
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tuning_schema_covers_defaults_and_enforces_every_range() {
        let tuning = RuntimeTuning::default();
        tuning.validate().unwrap();
        let defaults = serde_json::to_value(tuning).unwrap();
        let fields: Vec<_> = RuntimeTuning::GROUPS.iter().flat_map(|group| group.fields).collect();
        assert_eq!(fields.len() + 1, defaults.as_object().unwrap().len());
        for field in fields {
            let n = defaults[field.key].as_u64().unwrap() as u32;
            assert!((field.min..=field.max).contains(&n));
            for value in [field.min, field.max, field.max + 1, field.min.saturating_sub(1)] {
                let mut settings = defaults.clone();
                settings[field.key] = value.into();
                let settings: RuntimeTuning = serde_json::from_value(settings).unwrap();
                assert_eq!(
                    settings.validate().is_ok(),
                    (field.min..=field.max).contains(&value),
                    "{} = {value}", field.key,
                );
            }
        }
    }

    #[test]
    fn sparse_policy_overrides_are_typed() {
        let tuning: RuntimeTuning = serde_json::from_value(json!({
            "prompt_profile": "claude", "max_retries": 0,
        })).unwrap();
        assert_eq!(tuning, RuntimeTuning {
            prompt_profile: PromptProfile::Claude, max_retries: 0, ..RuntimeTuning::default()
        });
        for invalid in [
            json!({"max_retry": 1}), json!({"max_retries": -1}),
            json!({"max_retries": 1.5}), json!({"prompt_profile": "invalid"}),
        ] {
            assert!(serde_json::from_value::<RuntimeTuning>(invalid).is_err());
        }
    }
}
