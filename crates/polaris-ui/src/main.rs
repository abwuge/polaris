use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use anyhow::{Context, Result};
use polaris_client::{Client, ConnectOptions};
use polaris_core::{
    AppSettings, Decision, DefinitionOfDone, Event, EventKind, EventSeq, Protocol, ProviderProfile,
    RoleSettings, SandboxSettings, TaskId,
};
use polaris_protocol::{ClientKind, Command, ProviderListItem, ServerEvent, TaskRow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use tokio::sync::Mutex as AsyncMutex;
use tracing_subscriber::EnvFilter;

mod mac_window;

slint::include_modules!();

#[derive(Default)]
struct AppState {
    client: AsyncMutex<Option<Arc<Client>>>,
    viewing: StdMutex<Option<TaskId>>,
    last_seen: StdMutex<HashMap<TaskId, EventSeq>>,
    providers: StdMutex<Vec<ProviderListItem>>,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building tokio runtime")?;
    let _enter = runtime.enter();

    let home = polaris_home();
    std::fs::create_dir_all(&home)?;

    let state = Arc::new(AppState::default());
    let window = MainWindow::new()?;

    install_callbacks(&window, state.clone(), runtime.handle().clone());

    // Connect to (or spawn) the server.
    let weak: Weak<MainWindow> = window.as_weak();
    let state2 = state.clone();
    runtime.handle().spawn(async move {
        match ensure_server_and_connect().await {
            Ok(client) => {
                push_info(&weak, "Connected to polaris-server.".into());
                *state2.client.lock().await = Some(client.clone());
                let _ = client.send(Command::SubscribeAlerts);
                let _ = client.send(Command::ListProviders);
                let _ = client.send(Command::GetSettings);
                let _ = client.send(Command::ListTasks);
            }
            Err(e) => {
                push_error(&weak, format!("Connect failed: {e}"));
            }
        }
    });

    // Drain events from the client into the UI on a Slint timer.
    let pump = Timer::default();
    {
        let weak: Weak<MainWindow> = window.as_weak();
        let state = state.clone();
        let runtime_handle = runtime.handle().clone();
        pump.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let weak = weak.clone();
            let state = state.clone();
            runtime_handle.spawn(async move {
                let client = state.client.lock().await.as_ref().cloned();
                let Some(client) = client else { return };
                let events = client.try_drain();
                if events.is_empty() {
                    return;
                }
                let weak2 = weak.clone();
                let state2 = state.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak2.upgrade() {
                        for ev in events {
                            handle_server_event(&w, &state2, ev);
                        }
                    }
                });
            });
        });
    }

    // Responsive breakpoint: poll the window's logical size on a slow
    // timer and push is-mobile / is-narrow. Slint's `changed width` is
    // unreliable on some backends, so we drive the property externally.
    let breakpoint_timer = Timer::default();
    {
        let weak: Weak<MainWindow> = window.as_weak();
        breakpoint_timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
            if let Some(w) = weak.upgrade() {
                let size = w.window().size().to_logical(w.window().scale_factor());
                let width = size.width;
                let height = size.height;
                let new_mobile = width < 720.0;
                let new_narrow = width < 1080.0;
                if w.get_is_mobile() != new_mobile {
                    w.set_is_mobile(new_mobile);
                }
                if w.get_is_narrow() != new_narrow {
                    w.set_is_narrow(new_narrow);
                }
                if (w.get_viewport_width() - width).abs() > 0.5 {
                    w.set_viewport_width(width);
                }
                if (w.get_viewport_height() - height).abs() > 0.5 {
                    w.set_viewport_height(height);
                }
            }
        });
    }

    // macOS centering.
    window.show()?;
    if !center_on_active_display(&window) {
        let timer = Rc::new(Timer::default());
        let timer_cb = timer.clone();
        let weak = window.as_weak();
        let attempts = Cell::new(0u32);
        timer.start(TimerMode::Repeated, Duration::from_millis(20), move || {
            attempts.set(attempts.get() + 1);
            let done = match weak.upgrade() {
                Some(w) => center_on_active_display(&w),
                None => true,
            };
            if done || attempts.get() >= 10 {
                timer_cb.stop();
            }
        });
    }

    slint::run_event_loop()?;
    drop(pump);
    drop(breakpoint_timer);
    Ok(())
}

fn install_callbacks(window: &MainWindow, state: Arc<AppState>, handle: tokio::runtime::Handle) {
    {
        let weak = window.as_weak();
        let state = state.clone();
        let h = handle.clone();
        window.on_start_task(move || {
            let Some(w) = weak.upgrade() else { return };
            let goal = w.get_goal_text().to_string();
            if goal.trim().is_empty() {
                w.set_error_banner("Goal cannot be empty.".into());
                return;
            }
            w.set_error_banner("".into());
            let criteria = lines_of(&w.get_criteria_text());
            let checks = lines_of(&w.get_checks_text());
            let workspace = PathBuf::from(w.get_workspace_path().to_string());
            let dod = DefinitionOfDone { criteria, checks };
            let cmd = Command::StartTask {
                goal,
                dod,
                workspace,
            };
            w.set_can_run(false);
            w.set_can_stop(true);
            send_command(&state, &h, cmd);
        });
    }
    {
        let state = state.clone();
        let h = handle.clone();
        window.on_stop_task(move || {
            let task_id = *state.viewing.lock().unwrap();
            if let Some(task_id) = task_id {
                send_command(&state, &h, Command::StopTask { task_id });
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_pick_workspace(move || {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                if let Some(w) = weak.upgrade() {
                    w.set_workspace_path(folder.display().to_string().into());
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        let h = handle.clone();
        window.on_open_task(move |id_str| {
            let Some(w) = weak.upgrade() else { return };
            let Ok(uu) = uuid::Uuid::parse_str(id_str.as_str()) else {
                return;
            };
            let task_id = TaskId(uu);
            *state.viewing.lock().unwrap() = Some(task_id);
            w.set_events(empty_events());
            w.set_decisions(empty_decisions());
            send_command(
                &state,
                &h,
                Command::SubscribeTask {
                    task_id,
                    since_seq: state.last_seen.lock().unwrap().get(&task_id).copied(),
                },
            );
            send_command(&state, &h, Command::GetTaskSnapshot { task_id });
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        let h = handle.clone();
        window.on_prefill_from_task(move |id_str| {
            let Some(_w) = weak.upgrade() else { return };
            let Ok(uu) = uuid::Uuid::parse_str(id_str.as_str()) else {
                return;
            };
            send_command(
                &state,
                &h,
                Command::GetTaskSnapshot {
                    task_id: TaskId(uu),
                },
            );
        });
    }
    {
        let weak = window.as_weak();
        window.on_open_event(move |seq| {
            if let Some(w) = weak.upgrade() {
                let target = seq.max(0) as i32;
                let model = w.get_events();
                for i in 0..model.row_count() {
                    if let Some(r) = model.row_data(i) {
                        if r.seq == target {
                            let raw = format!(
                                "{{\n  \"seq\": {},\n  \"kind\": {:?},\n  \"summary\": {:?}\n}}",
                                r.seq,
                                r.kind.to_string(),
                                r.summary.to_string()
                            );
                            w.set_event_detail(EventDetail {
                                seq: r.seq,
                                timestamp: r.timestamp.clone(),
                                kind: r.kind.clone(),
                                summary: r.summary.clone(),
                                intent: r.intent.clone(),
                                raw_json: raw.into(),
                            });
                            w.set_event_detail_open(true);
                            break;
                        }
                    }
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_close_event_detail(move || {
            if let Some(w) = weak.upgrade() {
                w.set_event_detail_open(false);
            }
        });
    }
    {
        let state = state.clone();
        let h = handle.clone();
        window.on_give_feedback(move |kind| {
            let task_id = *state.viewing.lock().unwrap();
            if let Some(task_id) = task_id {
                send_command(
                    &state,
                    &h,
                    Command::GiveFeedback {
                        task_id,
                        kind: kind.to_string(),
                        note: None,
                    },
                );
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_select_provider(move |i| {
            if let Some(w) = weak.upgrade() {
                let providers = w.get_providers();
                if i >= 0 && (i as usize) < providers.row_count() {
                    if let Some(row) = providers.row_data(i as usize) {
                        w.set_provider_selected_index(i);
                        w.set_provider_draft(ProviderDraft {
                            id: row.id,
                            name: row.name,
                            protocol: row.protocol,
                            endpoint: row.endpoint,
                            default_model: row.default_model,
                            api_key: "".into(),
                        });
                    }
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_new_provider(move || {
            if let Some(w) = weak.upgrade() {
                w.set_provider_selected_index(-1);
                w.set_provider_draft(ProviderDraft {
                    id: "".into(),
                    name: "".into(),
                    protocol: "anthropic".into(),
                    endpoint: "".into(),
                    default_model: "".into(),
                    api_key: "".into(),
                });
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        let h = handle.clone();
        window.on_save_provider(move || {
            let Some(w) = weak.upgrade() else { return };
            let draft = w.get_provider_draft();
            if draft.name.trim().is_empty() {
                w.set_error_banner("Provider name is required.".into());
                return;
            }
            let proto = match Protocol::parse(draft.protocol.as_str()) {
                Some(p) => p,
                None => {
                    w.set_error_banner(format!("Unknown protocol: {}", draft.protocol).into());
                    return;
                }
            };
            let id = if draft.id.is_empty() {
                slug_id(draft.name.as_str())
            } else {
                draft.id.to_string()
            };
            let profile = ProviderProfile {
                id: id.clone(),
                name: draft.name.to_string(),
                protocol: proto,
                endpoint: draft.endpoint.to_string(),
                default_model: draft.default_model.to_string(),
            };
            send_command(&state, &h, Command::UpsertProvider(profile));
            if !draft.api_key.is_empty() {
                send_command(
                    &state,
                    &h,
                    Command::SetApiKey {
                        provider_id: id,
                        key: draft.api_key.to_string(),
                    },
                );
            }
            send_command(&state, &h, Command::ListProviders);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        let h = handle.clone();
        window.on_delete_provider(move || {
            let Some(w) = weak.upgrade() else { return };
            let draft = w.get_provider_draft();
            if draft.id.is_empty() {
                return;
            }
            send_command(
                &state,
                &h,
                Command::DeleteProvider {
                    id: draft.id.to_string(),
                },
            );
            send_command(&state, &h, Command::ListProviders);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        let h = handle.clone();
        window.on_save_app_settings(move || {
            let Some(w) = weak.upgrade() else { return };
            let v = w.get_app_settings();
            let s = AppSettings {
                executor: RoleSettings {
                    profile_id: v.executor.profile_id.into(),
                    model_override: v.executor.model_override.into(),
                },
                supervisor: RoleSettings {
                    profile_id: v.supervisor.profile_id.into(),
                    model_override: v.supervisor.model_override.into(),
                },
                qa: RoleSettings {
                    profile_id: v.qa.profile_id.into(),
                    model_override: v.qa.model_override.into(),
                },
                default_workspace: v.default_workspace.into(),
                default_max_steps: v.default_max_steps as u64,
                default_supervise_every: v.default_supervise_every as u64,
                default_checkpoint_every: v.default_checkpoint_every as u64,
                sandbox: SandboxSettings {
                    kind: v.sandbox_kind.into(),
                    docker_image: v.docker_image.into(),
                    docker_memory_mb: v.docker_memory_mb as u64,
                    docker_cpus: v.docker_cpus,
                },
            };
            send_command(&state, &h, Command::SaveSettings(s));
        });
    }
    {
        let weak = window.as_weak();
        window.on_pick_default_workspace(move || {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                if let Some(w) = weak.upgrade() {
                    let mut s = w.get_app_settings();
                    s.default_workspace = folder.display().to_string().into();
                    w.set_app_settings(s);
                }
            }
        });
    }
}

fn handle_server_event(w: &MainWindow, state: &AppState, ev: ServerEvent) {
    match ev {
        ServerEvent::HelloAccepted { .. } | ServerEvent::Pong | ServerEvent::Ok { .. } => {}
        ServerEvent::HelloRejected { reason } => {
            w.set_error_banner(format!("Auth rejected: {reason}").into());
        }
        ServerEvent::Err { message, .. } => {
            w.set_error_banner(message.into());
            w.set_can_run(true);
            w.set_can_stop(false);
        }
        ServerEvent::TaskList { tasks } => {
            update_history(w, &tasks);
        }
        ServerEvent::ProviderList { providers } => {
            *state.providers.lock().unwrap() = providers.clone();
            update_providers(w, &providers);
        }
        ServerEvent::Settings { settings } => {
            update_settings(w, &settings);
            recompute_onboarding(w, state, &settings);
            // Use default_workspace if set and form path empty.
            if w.get_workspace_path().is_empty() && !settings.default_workspace.is_empty() {
                w.set_workspace_path(settings.default_workspace.clone().into());
            }
            if w.get_workspace_path().is_empty() {
                if let Ok(d) = std::env::current_dir() {
                    w.set_workspace_path(d.display().to_string().into());
                }
            }
        }
        ServerEvent::TaskSnapshot {
            task_id,
            recent_events,
            decisions,
            status,
            branch,
            goal_text,
            progress,
        } => {
            *state.viewing.lock().unwrap() = Some(task_id);
            if let Some(seq) = recent_events.iter().map(|e| e.seq).max() {
                state.last_seen.lock().unwrap().insert(task_id, seq);
            }
            let rows: Vec<EventRow> = recent_events.into_iter().map(event_to_row).collect();
            w.set_events(ModelRc::new(VecModel::from(rows)));
            let drows: Vec<DecisionRow> = decisions.into_iter().map(decision_to_row).collect();
            w.set_decisions(ModelRc::new(VecModel::from(drows)));
            let card = StatusCard {
                task_id: task_id.to_string().into(),
                status: format!("{:?}", status).to_lowercase().into(),
                branch: branch.into(),
                steps: progress.steps as i32,
                tokens_used: progress.tokens_used as i32,
                seconds: progress.wall_clock_secs as i32,
                pct_used: progress.pct_used as i32,
                qa_line: "".into(),
                final_sha: "".into(),
            };
            w.set_status(card);
            w.set_goal_text(goal_text.into());
        }
        ServerEvent::TaskStarted { task_id, branch } => {
            *state.viewing.lock().unwrap() = Some(task_id);
            w.set_info_banner(
                format!("Task started: {} ({})", short(&task_id.to_string()), branch).into(),
            );
            // Subscribe so live events flow.
            if let Some(client_arc) = state.try_client() {
                let _ = client_arc.send(Command::SubscribeTask {
                    task_id,
                    since_seq: state.last_seen.lock().unwrap().get(&task_id).copied(),
                });
                let _ = client_arc.send(Command::ListTasks);
            }
        }
        ServerEvent::TaskEvent { task_id, event } => {
            state.last_seen.lock().unwrap().insert(task_id, event.seq);
            if state.viewing.lock().unwrap().as_ref() == Some(&task_id) {
                push_event(w, event);
            }
        }
        ServerEvent::TaskDecision { task_id, decision } => {
            if state.viewing.lock().unwrap().as_ref() == Some(&task_id) {
                push_decision(w, decision);
            }
        }
        ServerEvent::TaskStatusChanged { task_id, status } => {
            if state.viewing.lock().unwrap().as_ref() == Some(&task_id) {
                let mut card = w.get_status();
                card.status = format!("{:?}", status).to_lowercase().into();
                w.set_status(card);
                use polaris_core::TaskStatus;
                if matches!(
                    status,
                    TaskStatus::Succeeded
                        | TaskStatus::Failed
                        | TaskStatus::Halted
                        | TaskStatus::Aborted
                ) {
                    w.set_can_run(true);
                    w.set_can_stop(false);
                }
            }
        }
        ServerEvent::TaskProgress { task_id, progress } => {
            if state.viewing.lock().unwrap().as_ref() == Some(&task_id) {
                let mut card = w.get_status();
                card.steps = progress.steps as i32;
                card.tokens_used = progress.tokens_used as i32;
                card.seconds = progress.wall_clock_secs as i32;
                card.pct_used = progress.pct_used as i32;
                w.set_status(card);
            }
        }
        ServerEvent::Alert { kind, payload, .. } => {
            if matches!(kind, polaris_protocol::AlertKind::TaskCompleted) {
                let status = payload
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("finished");
                w.set_info_banner(format!("Task completed: {status}").into());
                if let Some(c) = state.try_client() {
                    let _ = c.send(Command::ListTasks);
                }
            }
        }
        ServerEvent::AlertResolved { .. } => {}
        ServerEvent::ProvidersChanged => {
            if let Some(c) = state.try_client() {
                let _ = c.send(Command::ListProviders);
            }
        }
        ServerEvent::SettingsChanged => {
            if let Some(c) = state.try_client() {
                let _ = c.send(Command::GetSettings);
            }
        }
        ServerEvent::TasksChanged => {
            if let Some(c) = state.try_client() {
                let _ = c.send(Command::ListTasks);
            }
        }
    }
}

impl AppState {
    fn try_client(&self) -> Option<Arc<Client>> {
        self.client.try_lock().ok().and_then(|g| g.clone())
    }
}

fn push_event(w: &MainWindow, e: Event) {
    let mut current = collect_events(w);
    current.push(event_to_row(e));
    if current.len() > 500 {
        let drop = current.len() - 500;
        current.drain(..drop);
    }
    w.set_events(ModelRc::new(VecModel::from(current)));
}

fn push_decision(w: &MainWindow, d: Decision) {
    let model = w.get_decisions();
    let mut current: Vec<DecisionRow> = Vec::new();
    for i in 0..model.row_count() {
        if let Some(r) = model.row_data(i) {
            current.push(r);
        }
    }
    current.push(decision_to_row(d));
    w.set_decisions(ModelRc::new(VecModel::from(current)));
}

fn collect_events(w: &MainWindow) -> Vec<EventRow> {
    let model = w.get_events();
    let mut out = Vec::new();
    for i in 0..model.row_count() {
        if let Some(r) = model.row_data(i) {
            out.push(r);
        }
    }
    out
}

fn update_history(w: &MainWindow, tasks: &[TaskRow]) {
    let mut rows = Vec::with_capacity(tasks.len());
    for t in tasks {
        rows.push(TaskHistoryRow {
            id: t.id.to_string().into(),
            short_id: short(&t.id.to_string()).into(),
            status: format!("{:?}", t.status).to_lowercase().into(),
            goal: t.goal_text.clone().into(),
            branch: t.branch.clone().into(),
        });
    }
    w.set_history(ModelRc::new(VecModel::from(rows)));
}

fn update_providers(w: &MainWindow, providers: &[ProviderListItem]) {
    let rows: Vec<ProviderRow> = providers
        .iter()
        .map(|p| ProviderRow {
            id: p.profile.id.clone().into(),
            name: p.profile.name.clone().into(),
            protocol: p.profile.protocol.as_str().to_string().into(),
            endpoint: p.profile.endpoint.clone().into(),
            default_model: p.profile.default_model.clone().into(),
            has_key: p.has_key,
        })
        .collect();
    let id_list: Vec<SharedString> = providers
        .iter()
        .map(|p| SharedString::from(p.profile.id.clone()))
        .collect();
    w.set_providers(ModelRc::new(VecModel::from(rows)));
    w.set_provider_id_list(ModelRc::new(VecModel::from(id_list)));
}

fn update_settings(w: &MainWindow, s: &AppSettings) {
    w.set_app_settings(AppSettingsView {
        executor: RoleBinding {
            profile_id: s.executor.profile_id.clone().into(),
            model_override: s.executor.model_override.clone().into(),
        },
        supervisor: RoleBinding {
            profile_id: s.supervisor.profile_id.clone().into(),
            model_override: s.supervisor.model_override.clone().into(),
        },
        qa: RoleBinding {
            profile_id: s.qa.profile_id.clone().into(),
            model_override: s.qa.model_override.clone().into(),
        },
        default_workspace: s.default_workspace.clone().into(),
        default_max_steps: s.default_max_steps as i32,
        default_supervise_every: s.default_supervise_every as i32,
        default_checkpoint_every: s.default_checkpoint_every as i32,
        sandbox_kind: s.sandbox.kind.clone().into(),
        docker_image: s.sandbox.docker_image.clone().into(),
        docker_memory_mb: s.sandbox.docker_memory_mb as i32,
        docker_cpus: s.sandbox.docker_cpus,
    });
}

fn recompute_onboarding(w: &MainWindow, state: &AppState, s: &AppSettings) {
    let no_providers = state.providers.lock().unwrap().is_empty();
    let needs = no_providers
        || s.executor.profile_id.is_empty()
        || s.supervisor.profile_id.is_empty()
        || s.qa.profile_id.is_empty();
    w.set_needs_onboarding(needs);
}

fn event_to_row(e: Event) -> EventRow {
    let (kind, summary) = match &e.kind {
        EventKind::ToolCall(tc) => {
            let mut s = tc.tool.clone();
            if let Some(f) = &tc.file {
                s.push_str(&format!(" {}", f));
            }
            if let Some(c) = &tc.command {
                s.push_str(&format!(" `{}`", truncate(c, 80)));
            }
            if let Some(err) = &tc.error {
                s.push_str(&format!(" ⚠ {}", truncate(err, 80)));
            }
            ("tool", s)
        }
        EventKind::SelfReport {
            current_action,
            self_assessment,
            ..
        } => (
            "report",
            format!(
                "{} | {}",
                current_action,
                self_assessment.clone().unwrap_or_default()
            ),
        ),
        EventKind::AnomalySignal { rule, details } => {
            ("anomaly", format!("{}: {}", rule, truncate(details, 120)))
        }
        EventKind::InterventionApplied { decision_id } => {
            ("intervention", format!("decision {}", decision_id))
        }
        EventKind::CheckpointCreated { checkpoint_id } => {
            ("checkpoint", format!("checkpoint {}", checkpoint_id.0))
        }
        EventKind::ExecutorExited { exit_code, reason } => {
            ("exit", format!("exit={} {}", exit_code, reason))
        }
    };
    EventRow {
        seq: e.seq.0 as i32,
        timestamp: e.timestamp.format("%H:%M:%S").to_string().into(),
        kind: kind.into(),
        summary: summary.into(),
        intent: e.executor_intent.unwrap_or_default().into(),
    }
}

fn decision_to_row(d: Decision) -> DecisionRow {
    DecisionRow {
        applies_at: d.applies_at.0 as i32,
        deviation: format!("{:?}", d.deviation).to_lowercase().into(),
        level: format!("{:?}", d.level).to_lowercase().into(),
        rationale: d.rationale.into(),
        instruction: d.instruction.unwrap_or_default().into(),
        confidence: d.confidence,
    }
}

fn empty_events() -> ModelRc<EventRow> {
    ModelRc::new(VecModel::<EventRow>::default())
}
fn empty_decisions() -> ModelRc<DecisionRow> {
    ModelRc::new(VecModel::<DecisionRow>::default())
}

fn lines_of(s: &SharedString) -> Vec<String> {
    s.as_str()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        let mut end = n;
        while !s.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        format!("{}…", &s[..end])
    }
}

fn short(s: &str) -> String {
    s.chars().take(8).collect()
}

fn slug_id(name: &str) -> String {
    let mut s = String::with_capacity(name.len() + 6);
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.is_empty() && !s.ends_with('-') {
            s.push('-');
        }
    }
    let s = s.trim_matches('-').to_string();
    if s.is_empty() {
        return uuid::Uuid::new_v4().to_string();
    }
    let suffix: String = uuid::Uuid::new_v4().to_string().chars().take(6).collect();
    format!("{s}-{suffix}")
}

fn polaris_home() -> PathBuf {
    if let Ok(env) = std::env::var("POLARIS_HOME") {
        return PathBuf::from(env);
    }
    if let Some(home) = dirs::home_dir() {
        return home.join(".polaris");
    }
    PathBuf::from(".polaris")
}

fn send_command(state: &Arc<AppState>, handle: &tokio::runtime::Handle, command: Command) {
    let state = state.clone();
    handle.spawn(async move {
        let client = state.client.lock().await.as_ref().cloned();
        if let Some(c) = client {
            let _ = c.send(command);
        }
    });
}

fn push_error(window: &Weak<MainWindow>, msg: String) {
    let window = window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.set_error_banner(msg.into());
            w.set_can_run(true);
            w.set_can_stop(false);
        }
    });
}

fn push_info(window: &Weak<MainWindow>, msg: String) {
    let window = window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.set_info_banner(msg.into());
        }
    });
}

fn center_on_active_display(window: &MainWindow) -> bool {
    #[cfg(target_os = "macos")]
    {
        mac_window::center_on_active_display(window.window())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        true
    }
}

// ----------------------------- server discovery + spawn ------------------------------

#[derive(Debug)]
struct ServerJson {
    host: String,
    port: u16,
    token: String,
    pid: u32,
}

async fn ensure_server_and_connect() -> anyhow::Result<Arc<Client>> {
    let home = polaris_home();
    std::fs::create_dir_all(&home).ok();
    let server_json = home.join("server.json");

    // Try existing
    if let Ok(s) = read_server_json(&server_json) {
        if pid_alive(s.pid) {
            if let Ok(c) = try_connect(&s).await {
                return Ok(c);
            }
        }
    }

    // Spawn a new server.
    spawn_server(&home)?;
    // Poll for server.json freshness.
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(8) {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if let Ok(s) = read_server_json(&server_json) {
            if pid_alive(s.pid) {
                if let Ok(c) = try_connect(&s).await {
                    return Ok(c);
                }
            }
        }
    }
    anyhow::bail!("polaris-server failed to start within 8s")
}

async fn try_connect(s: &ServerJson) -> anyhow::Result<Arc<Client>> {
    let url = format!("ws://{}:{}/ws", s.host, s.port);
    let opts = ConnectOptions {
        url,
        token: s.token.clone(),
        client_id: uuid::Uuid::new_v4(),
        client_kind: ClientKind::DesktopNative,
        transport: polaris_client::Transport::WebSocket,
    };
    Ok(Client::connect(opts).await?)
}

fn read_server_json(path: &PathBuf) -> anyhow::Result<ServerJson> {
    let s = std::fs::read_to_string(path)?;
    let v: serde_json::Value = serde_json::from_str(&s)?;
    Ok(ServerJson {
        host: v
            .get("host")
            .and_then(|x| x.as_str())
            .unwrap_or("127.0.0.1")
            .to_string(),
        port: v
            .get("port")
            .and_then(|x| x.as_u64())
            .ok_or_else(|| anyhow::anyhow!("server.json: port missing"))? as u16,
        token: v
            .get("token")
            .and_then(|x| x.as_str())
            .ok_or_else(|| anyhow::anyhow!("server.json: token missing"))?
            .to_string(),
        pid: v
            .get("pid")
            .and_then(|x| x.as_u64())
            .ok_or_else(|| anyhow::anyhow!("server.json: pid missing"))? as u32,
    })
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // kill(pid, 0) returns 0 if process exists, -1 with ESRCH otherwise.
        unsafe {
            let res = libc_kill(pid as i32, 0);
            res == 0
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

#[cfg(unix)]
unsafe fn libc_kill(pid: i32, sig: i32) -> i32 {
    kill(pid, sig)
}

fn spawn_server(home: &PathBuf) -> anyhow::Result<()> {
    let exe = locate_server_binary()?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--data-dir")
        .arg(home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
        .with_context(|| format!("spawning {}", exe.display()))?;
    Ok(())
}

fn locate_server_binary() -> anyhow::Result<PathBuf> {
    let candidates = [
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(server_bin_name()))),
        Some(PathBuf::from("./target/release").join(server_bin_name())),
        Some(PathBuf::from("./target/debug").join(server_bin_name())),
    ];
    for c in candidates.into_iter().flatten() {
        if c.is_file() {
            return Ok(c);
        }
    }
    // Fall back to PATH lookup.
    if let Ok(p) = which_binary("polaris-server") {
        return Ok(p);
    }
    anyhow::bail!("polaris-server binary not found alongside polaris-ui or in target/")
}

fn server_bin_name() -> &'static str {
    if cfg!(windows) {
        "polaris-server.exe"
    } else {
        "polaris-server"
    }
}

fn which_binary(name: &str) -> anyhow::Result<PathBuf> {
    let path = std::env::var_os("PATH").context("no PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    anyhow::bail!("{name} not in PATH");
}
