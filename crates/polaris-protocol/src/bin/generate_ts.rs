use std::fs;
use std::path::PathBuf;

use polaris_core::{
    AgentRole, AgentWaitReason, AppSettings, AutonomousCollaborationMode,
    AutonomousDecisionSummary, AutonomousFeedbackKind, AutonomousItem, AutonomousItemKind,
    AutonomousItemResolution, AutonomousItemStatus, AutonomousLaunchpadStyle, AutonomousSettings,
    AutonomousSnapshot,
    BehaviorProfileSnapshot, BillingKind, Budget, BudgetUsage, CalibrationMetricsSnapshot,
    CalibrationRecommendation, CalibrationRevision, CalibrationRevisionStatus, ChatReviewStatus,
    Decision, DecisionId, DeviationLevel, Event, EventKind, EventSeq, ExecutionKnobOverrides,
    ExecutionKnobs, ExecutionTransport, FileSettings, Goal, GoalId, HostTelemetrySample,
    InterventionLevel, LongTermTaskMeta, ModelBehaviorProfile, ModelSwitchTiming,
    PendingModelSwitch, PendingSigningIntegration, ProfileHealth, ProfileScopeKey, ProviderProfile, ProviderUsageFact,
    RoleSettings, RoleStatus, TaskId, TaskState, TaskStatus, ToolCall, ToolStep, ToolStepKind,
    Verification,
};
use polaris_protocol::{
    AlertKind, ClientKind, Command, Frame, GitCommitSummary, PendingAccountLogin, ProgressView,
    ProviderListItem, ServerEvent, TaskRow, PROTOCOL_VERSION,
};
use ts_rs::{Config, TS};

fn main() -> anyhow::Result<()> {
    let out_dir = PathBuf::from("web/polaris-app/src/lib/protocol/generated");
    if out_dir.exists() {
        fs::remove_dir_all(&out_dir)?;
    }
    fs::create_dir_all(&out_dir)?;

    let cfg = Config::default()
        .with_out_dir(&out_dir)
        .with_large_int("number");

    export::<AppSettings>(&cfg)?;
    export::<ExecutionTransport>(&cfg)?;
    export::<ExecutionKnobs>(&cfg)?;
    export::<ExecutionKnobOverrides>(&cfg)?;
    export::<ProfileScopeKey>(&cfg)?;
    export::<ProfileHealth>(&cfg)?;
    export::<CalibrationMetricsSnapshot>(&cfg)?;
    export::<CalibrationRecommendation>(&cfg)?;
    export::<CalibrationRevisionStatus>(&cfg)?;
    export::<CalibrationRevision>(&cfg)?;
    export::<ModelBehaviorProfile>(&cfg)?;
    export::<BehaviorProfileSnapshot>(&cfg)?;
    export::<AutonomousSettings>(&cfg)?;
    export::<AutonomousCollaborationMode>(&cfg)?;
    export::<AutonomousLaunchpadStyle>(&cfg)?;
    export::<AutonomousItem>(&cfg)?;
    export::<AutonomousItemKind>(&cfg)?;
    export::<AutonomousItemStatus>(&cfg)?;
    export::<AutonomousItemResolution>(&cfg)?;
    export::<AutonomousFeedbackKind>(&cfg)?;
    export::<AutonomousDecisionSummary>(&cfg)?;
    export::<PendingSigningIntegration>(&cfg)?;
    export::<AutonomousSnapshot>(&cfg)?;
    export::<BillingKind>(&cfg)?;
    export::<ProviderUsageFact>(&cfg)?;
    export::<HostTelemetrySample>(&cfg)?;
    export::<FileSettings>(&cfg)?;
    export::<AgentRole>(&cfg)?;
    export::<AgentWaitReason>(&cfg)?;
    export::<RoleStatus>(&cfg)?;
    export::<Budget>(&cfg)?;
    export::<BudgetUsage>(&cfg)?;
    export::<ChatReviewStatus>(&cfg)?;
    export::<Decision>(&cfg)?;
    export::<DecisionId>(&cfg)?;
    export::<Verification>(&cfg)?;
    export::<DeviationLevel>(&cfg)?;
    export::<Event>(&cfg)?;
    export::<EventKind>(&cfg)?;
    export::<EventSeq>(&cfg)?;
    export::<Goal>(&cfg)?;
    export::<GoalId>(&cfg)?;
    export::<InterventionLevel>(&cfg)?;
    export::<ProviderProfile>(&cfg)?;
    export::<ModelSwitchTiming>(&cfg)?;
    export::<PendingModelSwitch>(&cfg)?;
    export::<RoleSettings>(&cfg)?;
    export::<TaskId>(&cfg)?;
    export::<LongTermTaskMeta>(&cfg)?;
    export::<TaskState>(&cfg)?;
    export::<TaskStatus>(&cfg)?;
    export::<ToolCall>(&cfg)?;
    export::<ToolStep>(&cfg)?;
    export::<ToolStepKind>(&cfg)?;

    export::<AlertKind>(&cfg)?;
    export::<ClientKind>(&cfg)?;
    export_all::<Command>(&cfg)?;
    export::<Frame<Command>>(&cfg)?;
    export::<Frame<ServerEvent>>(&cfg)?;
    export::<GitCommitSummary>(&cfg)?;
    export::<ProgressView>(&cfg)?;
    export::<PendingAccountLogin>(&cfg)?;
    export::<polaris_protocol::AccountLoginMode>(&cfg)?;
    export::<polaris_protocol::AccountPluginUi>(&cfg)?;
    export::<polaris_protocol::AgentPluginMeta>(&cfg)?;
    export::<polaris_protocol::PluginInfo>(&cfg)?;
    export::<polaris_protocol::PluginKind>(&cfg)?;
    export::<polaris_protocol::PluginManifest>(&cfg)?;
    export::<polaris_protocol::PreviewPluginMeta>(&cfg)?;
    export::<polaris_protocol::LocalePluginMeta>(&cfg)?;
    export::<polaris_protocol::ConversationSearchHit>(&cfg)?;
    export::<polaris_protocol::ConversationSearchMatchKind>(&cfg)?;
    export::<ProviderListItem>(&cfg)?;
    export_all::<ServerEvent>(&cfg)?;
    export::<TaskRow>(&cfg)?;

    fs::write(
        out_dir.join("constants.ts"),
        format!("export const PROTOCOL_VERSION = \"{PROTOCOL_VERSION}\";\n"),
    )?;

    let file_limits = serde_json::json!({
        "max_file_mib": FileSettings::MAX_FILE_MIB_LIMIT,
        "max_files": FileSettings::MAX_FILES_LIMIT,
        "max_total_mib": FileSettings::MAX_TOTAL_MIB_LIMIT,
    });
    fs::write(
        out_dir.join("settingsSchema.ts"),
        format!(
            "// Generated by `cargo run -p polaris-protocol --bin generate-ts`.\n\
            import type {{ AppSettings }} from \"./AppSettings\";\n\
            export const DEFAULT_SETTINGS: AppSettings = {};\n\
            export const FILE_LIMITS = {} as const;\n\
            export const TUNING_GROUPS = {} as const;\n",
            serde_json::to_string_pretty(&AppSettings::default())?,
            serde_json::to_string(&file_limits)?,
            serde_json::to_string_pretty(polaris_core::RuntimeTuning::GROUPS)?,
        ),
    )?;

    let mut index =
        String::from("// Generated by `cargo run -p polaris-protocol --bin generate-ts`.\n");
    for path in ts_files(&out_dir)? {
        if path.extension().and_then(|ext| ext.to_str()) != Some("ts") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if stem == "index" {
            continue;
        }
        let source = fs::read_to_string(&path)?;
        fs::write(
            &path,
            source
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )?;
        let relative = path.strip_prefix(&out_dir)?;
        let module = relative.with_extension("");
        let module = module.to_string_lossy().replace('\\', "/");
        index.push_str(&format!("export * from \"./{module}\";\n"));
    }
    fs::write(out_dir.join("index.ts"), index)?;

    Ok(())
}

fn export<T: TS + 'static>(cfg: &Config) -> anyhow::Result<()> {
    T::export(cfg).map_err(|err| anyhow::anyhow!("{err}"))
}

fn export_all<T: TS + 'static>(cfg: &Config) -> anyhow::Result<()> {
    T::export_all(cfg).map_err(|err| anyhow::anyhow!("{err}"))
}

fn ts_files(dir: &PathBuf) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_ts_files(dir, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_ts_files(dir: &PathBuf, files: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_ts_files(&path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}
