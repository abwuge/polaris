//! Wire protocol shared by `polaris-server` and `polaris-client`.
//!
//! Pure serde — no tokio, no axum. Compiles to wasm.

use std::{collections::BTreeMap, path::PathBuf};

use polaris_core::{AppSettings, Decision, Event, ProviderProfile, TaskId, TaskStatus};
pub use polaris_core::PluginSetting;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

pub const PROTOCOL_VERSION: &str = "0.68";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AccountLoginMode {
    Browser,
    Code,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    DesktopNative,
    Web,
    Cli,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Frame<T> {
    pub seq: u64,
    pub correlation: Option<u64>,
    pub payload: T,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    // ---- Auth ----
    Hello {
        token: String,
        client_id: Uuid,
        client_kind: ClientKind,
        protocol_version: String,
    },

    // ---- Tasks ----
    StartTask {
        request_id: Uuid,
        goal: String,
        workspace: PathBuf,
        use_memory: bool,
        temporary: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        reasoning: Option<TaskReasoning>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        images: Option<Vec<polaris_core::ImageAttachment>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        files: Option<Vec<polaris_core::UserFileAttachment>>,
    },
    RetryTask {
        request_id: Uuid,
        task_id: TaskId,
    },
    ResumeTask {
        request_id: Uuid,
        task_id: TaskId,
    },
    StopTask {
        task_id: TaskId,
    },
    StopAgent {
        task_id: TaskId,
        agent_id: polaris_core::AgentId,
    },
    MarkTaskRead {
        task_id: TaskId,
        revision: Uuid,
    },
    /// The target is the root conversation. Explicit restoration keeps it permanently.
    SetTaskArchived {
        task_id: TaskId,
        archived: bool,
    },
    /// Rename a conversation with a user-chosen title.
    RenameTask {
        task_id: TaskId,
        title: String,
    },
    /// Pin or unpin a root conversation at the top of the sidebar.
    SetTaskPinned {
        task_id: TaskId,
        pinned: bool,
    },
    /// Enable, update, or clear long-term patrol tracking on a task.
    SetTaskLongTerm {
        task_id: TaskId,
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        focus: Option<String>,
    },
    DeleteTask {
        task_id: TaskId,
    },
    SendMessage {
        task_id: TaskId,
        message_id: Uuid,
        content: String,
        recipients: Vec<polaris_core::AgentId>,
        broadcast: bool,
        confirmation: Option<String>,
        #[ts(optional)]
        private: Option<bool>,
        #[ts(optional)]
        quote: Option<polaris_core::ChatQuote>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        images: Option<Vec<polaris_core::ImageAttachment>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        files: Option<Vec<polaris_core::UserFileAttachment>>,
    },

    ListProjectTodos { workspace: String },
    CreateProjectTodo { todo: polaris_core::ProjectTodo },
    UpdateProjectTodo { id: Uuid, title: String, description: String, closed: bool },
    StartProjectTodo { id: Uuid, request_id: Uuid },

    // ---- Subscription ----
    /// The correlated snapshot precedes every live event on this subscription.
    SubscribeTask { task_id: TaskId },
    UnsubscribeTask {
        task_id: TaskId,
    },

    // ---- Queries ----
    ListTasks,
    /// Full-text search across conversations (title, goal, workspace, and message bodies).
    SearchConversations {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        workspace: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        status: Option<TaskStatus>,
        /// None = both active and archived; Some(true) = archived only; Some(false) = active only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        archived: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        limit: Option<u32>,
    },
    ListProviders,
    ListPlugins,
    BeginPluginInstall { bytes: u32 },
    UploadPluginChunk { data: String },
    FinishPluginInstall,
    CancelPluginInstall,
    SetPluginEnabled { id: String, enabled: bool },
    SetPluginConfig { id: String, config: BTreeMap<String, String> },
    RemovePlugin { id: String },
    GetPluginWeb { id: String },
    GetSettings,
    SetPrimaryModel {
        provider_id: String,
        model: String,
    },
    SetTaskModel {
        task_id: TaskId,
        provider_id: String,
        model: String,
        #[ts(type = "string")]
        effort: polaris_core::ReasoningEffort,
        #[serde(default)]
        timing: polaris_core::ModelSwitchTiming,
    },
    SetIgnoreCrossServiceSwitchWarning {
        ignore: bool,
    },
    RestoreDefaultSettings,
    BeginAccountLogin {
        protocol: String,
        provider_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        mode: Option<AccountLoginMode>,
    },
    SubmitAccountLoginCode {
        code: String,
    },
    CancelAccountLogin,
    SignOutAccount {
        provider_id: String,
    },
    ListProviderModels {
        provider_id: String,
    },
    GetAgentUsage {
        provider_id: String,
    },
    GetTaskSnapshot {
        task_id: TaskId,
    },
    GetTaskModels { task_id: TaskId },
    GetTaskUsage {
        task_id: TaskId,
        /// Exclusive sequence cursor. Omit the bound to start with the newest receipts.
        before: Option<polaris_core::EventSeq>,
    },
    GetTaskChat {
        task_id: TaskId,
        after_seq: u64,
        pending: Vec<Uuid>,
    },

    GetArtifactChunk {
        task_id: TaskId,
        artifact_id: Uuid,
        offset: u32,
    },
    /// Batch-resolve short or full Git commit hashes to commit subjects within a workspace.
    ResolveGitCommits {
        workspace: String,
        hashes: Vec<String>,
    },

    // ---- Memory (autonomous by default, always editable) ----
    GetMemories {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        history_limit: Option<u32>,
        workspace: Option<String>,
    },
    GetMemoryHistory {
        memory_id: String,
        history_limit: u32,
    },
    SaveMemory {
        record: Box<polaris_core::MemoryRecord>,
        expected_version: u32,
        reason: String,
    },
    RestoreMemory {
        memory_id: String,
        revision: u32,
        expected_version: u32,
    },
    UndoMemoryChange {
        change_id: String,
        expected_version: u32,
    },
    MemoryFeedback {
        usage_id: String,
        memory_id: String,
        kind: String,
        note: String,
    },
    SetTaskMemory {
        task_id: TaskId,
        enabled: bool,
    },
    RetryMemoryJob {
        job_id: String,
    },

    // ---- Autonomous assistance ----
    GetAutonomousSnapshot,
    StartAutonomousOnboarding {
        request_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        workspace: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        initial_message: Option<String>,
    },
    DismissAutonomousOnboarding,
    SetAutonomousLaunchpadStyle {
        style: polaris_core::AutonomousLaunchpadStyle,
    },
    ActOnAutonomousItem {
        id: Uuid,
        action: polaris_core::AutonomousFeedbackKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        request_id: Option<Uuid>,
    },
    /// Controlled resolution of an active obsolete/already-landed Launchpad card
    /// into `superseded` without recording negative dismissal feedback.
    ResolveAutonomousItem {
        id: Uuid,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        evidence: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        commit_sha: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        superseded_by_task_id: Option<TaskId>,
    },
    TriggerAutonomousCycle,
    /// Retry commit signing & linear integration for verified pending worktrees
    /// (all pending-signing worktrees when `task_ids` is empty, or the specified subset).
    RetryPendingIntegrations {
        #[serde(default)]
        task_ids: Vec<TaskId>,
    },

    // ---- Writes ----
    UpsertProvider(ProviderProfile),
    DeleteProvider {
        id: String,
    },
    SaveSettings(Box<AppSettings>),
    GetModelBehaviorProfiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        workspace: Option<String>,
    },
    ApplyProfileCalibration {
        scope: polaris_core::ProfileScopeKey,
        overrides: polaris_core::ExecutionKnobOverrides,
        reason: String,
    },
    RollbackProfileCalibration {
        revision_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        reason: Option<String>,
    },
    SetApiKey {
        provider_id: String,
        key: String,
    },

    // ---- Liveness ----
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TaskRow {
    pub id: TaskId,
    pub temporary: bool,
    #[serde(default)]
    pub autonomous: bool,
    /// True while this task is a background autonomous patrol run that has not
    /// been promoted into the user's primary task list via interaction.
    #[serde(default)]
    pub autonomous_background: bool,
    pub archived_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub pinned_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Active long-term tracking metadata when this task spans multiple rounds
    /// or has delayed effects requiring proactive patrol attention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub long_term: Option<polaris_core::LongTermTaskMeta>,
    pub unread: Option<polaris_core::UnreadOutcome>,
    pub owner: Option<polaris_core::TaskOwner>,
    pub title: Option<String>,
    pub goal_text: String,
    pub status: TaskStatus,
    pub workspace: String,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PendingAccountLogin {
    pub protocol: String,
    /// Authorization URL to open or copy in a browser.
    pub url: Option<String>,
    /// True when the login flow expects an authorization code or callback URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub needs_code: Option<bool>,
    /// Local account identity already detected on the server, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub detected_email: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentUsageGroup {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub models: Option<Vec<String>>,
    pub buckets: Vec<AgentUsageBucket>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentUsageBucket {
    pub name: String,
    pub remaining_fraction: Option<f64>,
    pub reset_time: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AccountPluginUi {
    pub protocol: String,
    pub name: String,
    pub login: String,
    pub pending: String,
    pub usage_url: Option<String>,
    pub cost_description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub billing_kind: Option<polaris_core::BillingKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Account,
    Agent,
    Embedding,
    Transport,
    Preview,
    Locale,
    Tool,
}

impl PluginKind {
    pub fn has_worker(self) -> bool {
        !matches!(self, Self::Preview | Self::Locale)
    }

    pub fn is_browser_extension(self) -> bool {
        matches!(self, Self::Transport | Self::Preview | Self::Locale)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AgentPluginMeta {
    pub protocol: String,
    pub name: String,
    pub cost_description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub billing_kind: Option<polaris_core::BillingKind>,
    #[serde(default)]
    pub native_resume: bool,
    #[serde(default)]
    pub native_fork: bool,
    #[serde(default)]
    pub local_memory_isolated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct PreviewPluginMeta {
    pub mimes: Vec<String>,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct LocalePluginMeta {
    pub locale: String,
    pub native_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ToolPluginMeta {
    pub namespace: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub version: u32,
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: PluginKind,
    #[serde(default)]
    pub agent: Option<AgentPluginMeta>,
    #[serde(default)]
    pub account: Option<AccountPluginUi>,
    #[serde(default)]
    pub embedding_space: Option<String>,
    /// Omit to sign all settings. An empty list declares a fixed embedding space.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub space_settings: Option<Vec<String>>,
    #[serde(default)]
    pub preview: Option<PreviewPluginMeta>,
    #[serde(default)]
    pub locale: Option<LocalePluginMeta>,
    #[serde(default)]
    pub tool: Option<ToolPluginMeta>,
    pub settings: Vec<PluginSetting>,
    pub browser_extension: bool,
}

impl PluginManifest {
    pub fn provider_protocol(&self) -> Option<&str> {
        self.agent
            .as_ref()
            .map(|agent| agent.protocol.as_str())
            .or_else(|| self.account.as_ref().map(|account| account.protocol.as_str()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginInfo {
    pub manifest: PluginManifest,
    /// Cache identity of the installed browser module, not the manifest schema version.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub web_sha256: Option<String>,
    pub enabled: bool,
    pub incompatible: bool,
    pub config: BTreeMap<String, String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProviderListItem {
    pub profile: ProviderProfile,
    pub has_key: bool,
    pub ready: bool,
    pub account: Option<polaris_core::ProviderAccount>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModelAssignment {
    pub role: String,
    pub connection_id: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "string")]
    pub reasoning_effort: Option<polaris_core::ReasoningEffort>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProgressView {
    pub steps: u64,
    pub tokens_used: u64,
    pub wall_clock_secs: u64,
    pub pct_used: u8,
    pub recorded_usage: polaris_core::RecordedUsage,
    pub subtree_usage: polaris_core::RecordedUsage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GitCommitSummary {
    pub hash: String,
    pub short_hash: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    TaskCompleted,
    AutonomousItemReady,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConversationSearchMatchKind {
    Title,
    Goal,
    Workspace,
    Message,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ConversationSearchHit {
    pub task_id: TaskId,
    pub title: String,
    pub workspace: String,
    pub status: TaskStatus,
    pub archived: bool,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub match_kind: ConversationSearchMatchKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub excerpt: Option<String>,
    pub message_match_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    // ---- Auth ----
    HelloAccepted {
        server_version: String,
        server_id: Uuid,
    },
    HelloRejected {
        reason: String,
    },

    // ---- Command responses ----
    Ok {
        correlation: u64,
    },
    Err {
        correlation: u64,
        message: String,
    },
    PluginList {
        plugins: Vec<PluginInfo>,
    },
    PluginInstalled {
        manifest: PluginManifest,
        source: Option<String>,
    },
    PluginsChanged,
    PluginWeb {
        source: String,
    },
    ProjectTodos { todos: Vec<polaris_core::ProjectTodo> },
    ProjectTodoSaved { todo: polaris_core::ProjectTodo },
    TaskList {
        tasks: Vec<TaskRow>,
    },
    ConversationSearchResults {
        query: String,
        hits: Vec<ConversationSearchHit>,
        total_matches: u32,
        elapsed_ms: u32,
    },
    ProviderList {
        providers: Vec<ProviderListItem>,
        pending_login: Option<PendingAccountLogin>,
        protocols: Vec<String>,
    },
    Settings {
        settings: Box<AppSettings>,
    },
    ModelBehaviorProfiles {
        snapshot: Box<polaris_core::BehaviorProfileSnapshot>,
    },
    ProfileCalibrationUpdated {
        revision: Box<polaris_core::CalibrationRevision>,
        snapshot: Box<polaris_core::BehaviorProfileSnapshot>,
    },
    AccountLoginStarted {
        url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        needs_code: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        detected_email: Option<String>,
    },
    AccountLoginFinished {
        provider_id: Option<String>,
        error: Option<String>,
    },
    AccountSignedOut {
        revocation_confirmed: bool,
    },
    ProviderModels {
        provider_id: String,
        models: Vec<polaris_core::ModelOption>,
    },
    AgentUsage {
        provider_id: String,
        groups: Vec<AgentUsageGroup>,
    },
    TaskSnapshot {
        task_id: TaskId,
        title: Option<String>,
        can_resume: bool,
        recent_events: Vec<Event>,
        models: Vec<ModelAssignment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        pending_model_switch: Option<polaris_core::PendingModelSwitch>,
        agents: Vec<polaris_core::AgentNode>,
        messages: Vec<polaris_core::ChatMessage>,
        use_memory: bool,
        decisions: Vec<Decision>,
        status: TaskStatus,
        goal_text: String,
        initial_images: Vec<polaris_core::ImageAttachment>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[ts(optional, as = "Option<_>")]
        initial_artifacts: Vec<polaris_core::ArtifactRef>,
        progress: ProgressView,
    },
    TaskStarted {
        task_id: TaskId,
    },

    // ---- Task subscription pushes ----
    TaskEvent {
        task_id: TaskId,
        event: Event,
    },
    TaskDecision {
        task_id: TaskId,
        decision: Decision,
    },
    TaskStatusChanged {
        task_id: TaskId,
        status: TaskStatus,
    },
    TaskProgress {
        task_id: TaskId,
        progress: ProgressView,
    },
    /// Replaces the agent's transient preview. All empty fields clear it.
    TaskGeneration {
        task_id: TaskId,
        agent_id: polaris_core::AgentId,
        status: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        detail: Option<String>,
    },

    TaskModels {
        task_id: TaskId,
        models: Vec<ModelAssignment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        pending_model_switch: Option<polaris_core::PendingModelSwitch>,
    },
    TaskModelsChanged {
        task_id: TaskId,
    },
    TaskUsage {
        task_id: TaskId,
        receipts: Vec<polaris_core::ModelUsageReceipt>,
        next_before: Option<polaris_core::EventSeq>,
    },
    TaskChat {
        task_id: TaskId,
        messages: Vec<polaris_core::ChatMessage>,
    },

    ArtifactChunk {
        task_id: TaskId,
        artifact_id: Uuid,
        offset: u32,
        data: String,
        eof: bool,
    },
    GitCommitsResolved {
        workspace: String,
        commits: BTreeMap<String, GitCommitSummary>,
    },

    // ---- Global alerts ----
    Alert {
        alert_id: Uuid,
        kind: AlertKind,
        payload: serde_json::Value,
    },

    MemorySnapshot {
        snapshot: polaris_core::MemorySnapshot,
    },
    MemoryHistory {
        memory_id: String,
        revisions: Vec<polaris_core::MemoryRevision>,
        evidence: Vec<polaris_core::MemoryEvidence>,
    },
    MemorySaved {
        record: Box<polaris_core::MemoryRecord>,
    },
    MemoryChanged,

    // ---- Autonomous assistance ----
    AutonomousSnapshot {
        snapshot: Box<polaris_core::AutonomousSnapshot>,
    },
    AutonomousItemUpdated {
        item: Box<polaris_core::AutonomousItem>,
    },
    PendingIntegrationsQueued {
        task_ids: Vec<TaskId>,
    },
    AutonomousChanged,

    // ---- Config broadcasts ----
    ProvidersChanged,
    SettingsChanged,
    UpdateStatus { updating: bool },
    RefreshState { updating: bool },
    TasksChanged,

    // ---- Liveness ----
    Pong,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct TaskReasoning {
    pub provider_id: String,
    pub model: String,
    #[ts(type = "string")]
    pub effort: polaris_core::ReasoningEffort,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub all_roles: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_commands_require_explicit_memory_and_archive_choices() {
        let mut value = serde_json::json!({"type":"start_task","goal":"task","workspace":"/tmp","request_id":Uuid::new_v4()});
        assert!(serde_json::from_value::<Command>(value.clone()).is_err());
        for enabled in [true, false] {
            value["use_memory"] = enabled.into();
            assert!(serde_json::from_value::<Command>(value.clone()).is_err());
            for temp in [true, false] {
                value["temporary"] = temp.into();
                let command: Command = serde_json::from_value(value.clone()).unwrap();
                assert!(matches!(command,
                    Command::StartTask { use_memory, temporary, .. }
                        if use_memory == enabled && temporary == temp));
            }
            value.as_object_mut().unwrap().remove("temporary");
        }
    }

    #[test]
    fn role_pinning_is_explicit_and_per_task() {
        let mut value = serde_json::json!({"provider_id":"team","model":"suite","effort":"extra"});
        let parsed: TaskReasoning = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(parsed.all_roles, None);
        assert_eq!(serde_json::to_value(parsed).unwrap(), value);
        value["all_roles"] = true.into();
        let parsed: TaskReasoning = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(parsed.all_roles, Some(true));
        assert_eq!(serde_json::to_value(parsed).unwrap(), value);
    }

    #[test]
    fn frame_round_trips() {
        let f = Frame {
            seq: 1,
            correlation: None,
            payload: Command::Ping,
        };
        let s = serde_json::to_string(&f).unwrap();
        let parsed: Frame<Command> = serde_json::from_str(&s).unwrap();
        assert_eq!(parsed.seq, 1);
        match parsed.payload {
            Command::Ping => {}
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn stop_agent_wire_shape() {
        let task_id = TaskId(Uuid::from_u128(1));
        let agent_id = polaris_core::AgentId(Uuid::from_u128(2));
        let expected = serde_json::json!({
            "type": "stop_agent",
            "task_id": "00000000-0000-0000-0000-000000000001",
            "agent_id": "00000000-0000-0000-0000-000000000002",
        });
        assert_eq!(
            serde_json::to_value(Command::StopAgent { task_id, agent_id }).unwrap(),
            expected
        );
        let decoded: Command = serde_json::from_value(expected).unwrap();
        assert!(matches!(
            decoded,
            Command::StopAgent { task_id: task, agent_id: agent }
                if task == task_id && agent == agent_id
        ));
    }

    #[test]
    fn runtime_model_switch_commands_default_to_next_user_request() {
        let task_id = TaskId(Uuid::from_u128(9));
        let wire = serde_json::json!({
            "type": "set_task_model",
            "task_id": "00000000-0000-0000-0000-000000000009",
            "provider_id": "provider-b",
            "model": "claude-sonnet",
            "effort": "high",
        });
        let decoded: Command = serde_json::from_value(wire).unwrap();
        assert!(matches!(
            decoded,
            Command::SetTaskModel {
                task_id: tid,
                provider_id,
                model,
                effort,
                timing: polaris_core::ModelSwitchTiming::NextUserRequest,
            } if tid == task_id
                && provider_id == "provider-b"
                && model == "claude-sonnet"
                && effort.as_str() == "high"
        ));

        let next_loop: Command = serde_json::from_value(serde_json::json!({
            "type": "set_task_model",
            "task_id": "00000000-0000-0000-0000-000000000009",
            "provider_id": "provider-b",
            "model": "claude-sonnet",
            "effort": "medium",
            "timing": "next_agent_loop",
        }))
        .unwrap();
        assert!(matches!(
            next_loop,
            Command::SetTaskModel {
                timing: polaris_core::ModelSwitchTiming::NextAgentLoop,
                ..
            }
        ));

        let ignore: Command = serde_json::from_value(serde_json::json!({
            "type": "set_ignore_cross_service_switch_warning",
            "ignore": true,
        }))
        .unwrap();
        assert!(matches!(
            ignore,
            Command::SetIgnoreCrossServiceSwitchWarning { ignore: true }
        ));
    }

    #[test]
    fn resolve_git_commits_round_trips() {
        let cmd = Command::ResolveGitCommits {
            workspace: "/repo/demo".into(),
            hashes: vec!["eea64a7".into(), "5dfc9b4".into()],
        };
        let wire = serde_json::to_value(&cmd).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "type": "resolve_git_commits",
                "workspace": "/repo/demo",
                "hashes": ["eea64a7", "5dfc9b4"],
            })
        );
        let decoded: Command = serde_json::from_value(wire).unwrap();
        assert!(matches!(
            decoded,
            Command::ResolveGitCommits { workspace, hashes }
                if workspace == "/repo/demo" && hashes == vec!["eea64a7", "5dfc9b4"]
        ));

        let mut commits = BTreeMap::new();
        commits.insert(
            "eea64a7".into(),
            GitCommitSummary {
                hash: "eea64a749d6f35414e531672c6a7644154c0fa72".into(),
                short_hash: "eea64a7".into(),
                subject: "feat(ui): add floating Quote + Copy selection toolbar".into(),
            },
        );
        let ev = ServerEvent::GitCommitsResolved {
            workspace: "/repo/demo".into(),
            commits: commits.clone(),
        };
        let ev_wire = serde_json::to_value(&ev).unwrap();
        let ev_decoded: ServerEvent = serde_json::from_value(ev_wire).unwrap();
        assert!(matches!(
            ev_decoded,
            ServerEvent::GitCommitsResolved { workspace, commits: map }
                if workspace == "/repo/demo" && map == commits
        ));
    }

    #[test]
    fn hello_round_trips() {
        let f = Frame {
            seq: 1,
            correlation: None,
            payload: Command::Hello {
                token: "abc".into(),
                client_id: Uuid::nil(),
                client_kind: ClientKind::Web,
                protocol_version: PROTOCOL_VERSION.into(),
            },
        };
        let s = serde_json::to_string(&f).unwrap();
        let parsed: Frame<Command> = serde_json::from_str(&s).unwrap();
        match parsed.payload {
            Command::Hello { token, .. } => assert_eq!(token, "abc"),
            _ => panic!("wrong variant"),
        }
    }
}
