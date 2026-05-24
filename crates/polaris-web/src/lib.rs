//! Polaris web UI — Slint compiled to wasm32, talks to polaris-server over WebSocket.

#![cfg(target_arch = "wasm32")]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use polaris_client::{Client, ConnectOptions, Transport};
use polaris_core::{Decision, Event, EventKind, EventSeq, TaskId, TaskStatus};
use polaris_protocol::{ClientKind, Command, ProgressView, ServerEvent, TaskRow};
use slint::{ComponentHandle, LogicalSize, Model, ModelRc, SharedString, VecModel, Weak};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

slint::include_modules!();

const POLL_INTERVAL_MS: u64 = 100;

#[wasm_bindgen(start)]
pub fn main() -> Result<(), JsValue> {
    console_error_panic_hook::set_once();
    let ui = MainWindow::new().map_err(|e| JsValue::from_str(&format!("{e}")))?;

    // Slint's wasm backend renders into a canvas at the window's
    // preferred-size unless we tell it otherwise. Push the actual CSS
    // viewport size on init and on resize so the responsive breakpoint
    // (and layout) sees the real device size.
    push_viewport_size(&ui);
    install_resize_listener(&ui);

    // The HTML loader stays in the DOM until index.html flips the body
    // to .app-running on init success. Slint's wasm backend exits run()
    // via a thrown JS exception, so we can't reliably remove anything
    // from a Rust-side `.then`-equivalent.

    // index.html injects the user-selected profile onto window.POLARIS_PROFILE
    // before importing this wasm module. The profile object holds the WS URL
    // and the auth token chosen on the login screen — there is no fixed
    // origin or single token any more.
    let profile = read_profile();
    let token = profile.token.clone();
    let url = profile.ws.clone();
    let profile_summary = connection_profile_summary(&profile);
    ui.set_connection_state("Starting".into());
    ui.set_connection_detail(profile_summary.clone().into());
    if token.is_empty() || url.is_empty() {
        ui.set_error_banner("Server profile missing. Reload the page.".into());
        ui.set_connection_state("Failed".into());
        ui.set_connection_detail("Server profile missing.".into());
    }

    let opts = ConnectOptions {
        url,
        token,
        client_id: uuid::Uuid::new_v4(),
        client_kind: ClientKind::Web,
        transport: profile.transport,
    };

    let app_state = Rc::new(AppState::default());
    install_callbacks(&ui, app_state.clone());
    install_connection_status_listener(&ui);

    // Connect asynchronously.
    let weak: Weak<MainWindow> = ui.as_weak();
    let app_state2 = app_state.clone();
    wasm_bindgen_futures::spawn_local(async move {
        if let Some(w) = weak.upgrade() {
            w.set_connection_state("Connecting".into());
            w.set_connection_detail(profile_summary.into());
        }
        match Client::connect(opts).await {
            Ok(client) => {
                if let Some(w) = weak.upgrade() {
                    w.set_info_banner("Connected.".into());
                    w.set_error_banner("".into());
                    w.set_connection_state("Connected".into());
                    w.set_connection_detail(
                        "Direct data channel open; Polaris hello sent.".into(),
                    );
                }
                *app_state2.client.borrow_mut() = Some(client.clone());
                // Bootstrap: ask for tasks + providers + settings.
                let _ = client.send(Command::SubscribeAlerts);
                let _ = client.send(Command::ListTasks);
                let _ = client.send(Command::ListProviders);
                let _ = client.send(Command::GetSettings);
            }
            Err(e) => {
                if let Some(w) = weak.upgrade() {
                    w.set_error_banner(format!("Connect failed: {e}").into());
                    w.set_connection_state("Failed".into());
                    w.set_connection_detail(format!("{e}").into());
                }
            }
        }
    });

    // Pump events from the client into the Slint model on a timer.
    let timer = slint::Timer::default();
    let weak2: Weak<MainWindow> = ui.as_weak();
    let app_state3 = app_state.clone();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(POLL_INTERVAL_MS),
        move || {
            let Some(client) = app_state3.client.borrow().clone() else {
                return;
            };
            let events = client.try_drain();
            if events.is_empty() {
                return;
            }
            let Some(w) = weak2.upgrade() else { return };
            for ev in events {
                handle_server_event(&w, &app_state3, ev);
            }
        },
    );

    ui.run().map_err(|e| JsValue::from_str(&format!("{e}")))?;

    // Hold the timer for the lifetime of the app — main returns when run() exits.
    drop(timer);
    Ok(())
}

#[derive(Default)]
struct AppState {
    client: RefCell<Option<Arc<Client>>>,
    viewing: RefCell<Option<TaskId>>,
    last_seen: RefCell<HashMap<TaskId, EventSeq>>,
    /// Cached task → goal text (for history rendering when ListTasks not handy).
    task_goals: RefCell<HashMap<TaskId, String>>,
    /// Provider id list seeded from server.
    providers: RefCell<Vec<polaris_protocol::ProviderListItem>>,
}

fn install_callbacks(ui: &MainWindow, state: Rc<AppState>) {
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_start_task(move || {
            let Some(w) = weak.upgrade() else { return };
            let goal = w.get_goal_text().to_string();
            if goal.trim().is_empty() {
                w.set_error_banner("Goal cannot be empty.".into());
                return;
            }
            let criteria = lines_of(&w.get_criteria_text());
            let checks = lines_of(&w.get_checks_text());
            let workspace = w.get_workspace_path().to_string();
            let dod = polaris_core::DefinitionOfDone { criteria, checks };
            let cmd = Command::StartTask {
                goal,
                dod,
                workspace: std::path::PathBuf::from(workspace),
            };
            send(&state, cmd, &w);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_stop_task(move || {
            let Some(w) = weak.upgrade() else { return };
            let viewing = state.viewing.borrow().clone();
            if let Some(task_id) = viewing {
                send(&state, Command::StopTask { task_id }, &w);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pick_workspace(move || {
            // Browser file pickers can't return a host path; user types it.
            if let Some(w) = weak.upgrade() {
                w.set_info_banner(
                    "Type the workspace path (the server resolves it on the host).".into(),
                );
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_open_task(move |id_str| {
            let Some(w) = weak.upgrade() else { return };
            let Ok(uu) = uuid::Uuid::parse_str(id_str.as_str()) else {
                return;
            };
            let task_id = TaskId(uu);
            *state.viewing.borrow_mut() = Some(task_id);
            // Empty current event view; snapshot will hydrate.
            w.set_events(empty_events());
            w.set_decisions(empty_decisions());
            send(
                &state,
                Command::SubscribeTask {
                    task_id,
                    since_seq: state.last_seen.borrow().get(&task_id).copied(),
                },
                &w,
            );
            send(&state, Command::GetTaskSnapshot { task_id }, &w);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_prefill_from_task(move |id_str| {
            let Some(w) = weak.upgrade() else { return };
            let Ok(uu) = uuid::Uuid::parse_str(id_str.as_str()) else {
                return;
            };
            *state.viewing.borrow_mut() = Some(TaskId(uu));
            send(
                &state,
                Command::GetTaskSnapshot {
                    task_id: TaskId(uu),
                },
                &w,
            );
            w.set_info_banner("Loaded task. Adjust goal/DoD then Run.".into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_open_event(move |seq| {
            if let Some(w) = weak.upgrade() {
                let target = seq.max(0) as i32;
                let events = w.get_events();
                let mut found: Option<EventDetail> = None;
                for i in 0..events.row_count() {
                    if let Some(r) = events.row_data(i) {
                        if r.seq == target {
                            found = Some(EventDetail {
                                seq: r.seq,
                                timestamp: r.timestamp.clone(),
                                kind: r.kind.clone(),
                                summary: r.summary.clone(),
                                intent: r.intent.clone(),
                                raw_json: SharedString::from(format!(
                                    "{{\n  \"seq\": {},\n  \"summary\": {:?}\n}}",
                                    r.seq,
                                    r.summary.to_string()
                                )),
                            });
                            break;
                        }
                    }
                }
                if let Some(d) = found {
                    w.set_event_detail(d);
                    w.set_event_detail_open(true);
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_close_event_detail(move || {
            if let Some(w) = weak.upgrade() {
                w.set_event_detail_open(false);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_give_feedback(move |kind| {
            let Some(w) = weak.upgrade() else { return };
            let viewing = state.viewing.borrow().clone();
            if let Some(task_id) = viewing {
                send(
                    &state,
                    Command::GiveFeedback {
                        task_id,
                        kind: kind.to_string(),
                        note: None,
                    },
                    &w,
                );
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_select_provider(move |i| {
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
            let _ = state;
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_new_provider(move || {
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
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_save_provider(move || {
            let Some(w) = weak.upgrade() else { return };
            let draft = w.get_provider_draft();
            if draft.name.trim().is_empty() {
                w.set_error_banner("Provider name is required.".into());
                return;
            }
            let proto = match polaris_core::Protocol::parse(draft.protocol.as_str()) {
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
            let profile = polaris_core::ProviderProfile {
                id: id.clone(),
                name: draft.name.to_string(),
                protocol: proto,
                endpoint: draft.endpoint.to_string(),
                default_model: draft.default_model.to_string(),
            };
            send(&state, Command::UpsertProvider(profile), &w);
            if !draft.api_key.is_empty() {
                send(
                    &state,
                    Command::SetApiKey {
                        provider_id: id,
                        key: draft.api_key.to_string(),
                    },
                    &w,
                );
            }
            // Refresh provider list.
            send(&state, Command::ListProviders, &w);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_delete_provider(move || {
            let Some(w) = weak.upgrade() else { return };
            let draft = w.get_provider_draft();
            if draft.id.is_empty() {
                return;
            }
            send(
                &state,
                Command::DeleteProvider {
                    id: draft.id.to_string(),
                },
                &w,
            );
            send(&state, Command::ListProviders, &w);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_save_app_settings(move || {
            let Some(w) = weak.upgrade() else { return };
            let v = w.get_app_settings();
            let s = polaris_core::AppSettings {
                executor: polaris_core::RoleSettings {
                    profile_id: v.executor.profile_id.into(),
                    model_override: v.executor.model_override.into(),
                },
                supervisor: polaris_core::RoleSettings {
                    profile_id: v.supervisor.profile_id.into(),
                    model_override: v.supervisor.model_override.into(),
                },
                qa: polaris_core::RoleSettings {
                    profile_id: v.qa.profile_id.into(),
                    model_override: v.qa.model_override.into(),
                },
                default_workspace: v.default_workspace.into(),
                default_max_steps: v.default_max_steps as u64,
                default_supervise_every: v.default_supervise_every as u64,
                default_checkpoint_every: v.default_checkpoint_every as u64,
                sandbox: polaris_core::SandboxSettings {
                    kind: v.sandbox_kind.into(),
                    docker_image: v.docker_image.into(),
                    docker_memory_mb: v.docker_memory_mb as u64,
                    docker_cpus: v.docker_cpus,
                },
            };
            send(&state, Command::SaveSettings(s), &w);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pick_default_workspace(move || {
            if let Some(w) = weak.upgrade() {
                w.set_info_banner("Type the workspace path (server resolves on host).".into());
            }
        });
    }
}

fn handle_server_event(w: &MainWindow, state: &AppState, ev: ServerEvent) {
    match ev {
        ServerEvent::HelloAccepted { .. } => {
            w.set_connection_state("Connected".into());
            w.set_connection_detail("Server accepted Polaris client hello.".into());
        }
        ServerEvent::HelloRejected { reason } => {
            w.set_error_banner(format!("Auth rejected: {reason}").into());
            w.set_connection_state("Failed".into());
            w.set_connection_detail(format!("Auth rejected: {reason}").into());
        }
        ServerEvent::Ok { .. } | ServerEvent::Pong => {}
        ServerEvent::Err { message, .. } => {
            w.set_error_banner(message.into());
        }
        ServerEvent::TaskList { tasks } => {
            update_history(w, state, &tasks);
        }
        ServerEvent::ProviderList { providers } => {
            *state.providers.borrow_mut() = providers.clone();
            update_providers(w, &providers);
        }
        ServerEvent::Settings { settings } => {
            update_settings(w, &settings);
            recompute_onboarding(w, state, &settings);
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
            *state.viewing.borrow_mut() = Some(task_id);
            if let Some(seq) = recent_events.iter().map(|e| e.seq).max() {
                state.last_seen.borrow_mut().insert(task_id, seq);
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
            // Cache the goal text for history hover.
            state
                .task_goals
                .borrow_mut()
                .insert(task_id, goal_text.clone());
            // Prefill form so user sees what task this is.
            w.set_goal_text(goal_text.into());
        }
        ServerEvent::TaskStarted { task_id, branch } => {
            *state.viewing.borrow_mut() = Some(task_id);
            w.set_info_banner(
                format!("Started {} ({})", short(&task_id.to_string()), branch).into(),
            );
            // Subscribe so we receive its events.
            if let Some(client) = state.client.borrow().as_ref().cloned() {
                let _ = client.send(Command::SubscribeTask {
                    task_id,
                    since_seq: state.last_seen.borrow().get(&task_id).copied(),
                });
                let _ = client.send(Command::ListTasks);
            }
        }
        ServerEvent::TaskEvent { task_id, event } => {
            state.last_seen.borrow_mut().insert(task_id, event.seq);
            if state.viewing.borrow().as_ref() == Some(&task_id) {
                push_event(w, event);
            }
        }
        ServerEvent::TaskDecision { task_id, decision } => {
            if state.viewing.borrow().as_ref() == Some(&task_id) {
                push_decision(w, decision);
            }
        }
        ServerEvent::TaskStatusChanged { task_id, status } => {
            if state.viewing.borrow().as_ref() == Some(&task_id) {
                let mut card = w.get_status();
                card.status = format!("{:?}", status).to_lowercase().into();
                w.set_status(card);
            }
        }
        ServerEvent::TaskProgress { task_id, progress } => {
            if state.viewing.borrow().as_ref() == Some(&task_id) {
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
                if let Some(client) = state.client.borrow().as_ref().cloned() {
                    let _ = client.send(Command::ListTasks);
                }
            }
        }
        ServerEvent::AlertResolved { .. } => {}
        ServerEvent::ProvidersChanged => {
            if let Some(client) = state.client.borrow().as_ref().cloned() {
                let _ = client.send(Command::ListProviders);
            }
        }
        ServerEvent::SettingsChanged => {
            if let Some(client) = state.client.borrow().as_ref().cloned() {
                let _ = client.send(Command::GetSettings);
            }
        }
        ServerEvent::TasksChanged => {
            if let Some(client) = state.client.borrow().as_ref().cloned() {
                let _ = client.send(Command::ListTasks);
            }
        }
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

fn update_history(w: &MainWindow, state: &AppState, tasks: &[TaskRow]) {
    let mut rows = Vec::with_capacity(tasks.len());
    for t in tasks {
        state
            .task_goals
            .borrow_mut()
            .insert(t.id, t.goal_text.clone());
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

fn update_providers(w: &MainWindow, providers: &[polaris_protocol::ProviderListItem]) {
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

fn update_settings(w: &MainWindow, s: &polaris_core::AppSettings) {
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

fn recompute_onboarding(w: &MainWindow, state: &AppState, s: &polaris_core::AppSettings) {
    let no_providers = state.providers.borrow().is_empty();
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

fn send(state: &AppState, command: Command, w: &MainWindow) {
    let Some(client) = state.client.borrow().as_ref().cloned() else {
        w.set_error_banner("Not connected.".into());
        return;
    };
    if let Err(e) = client.send(command) {
        w.set_error_banner(format!("Send failed: {e}").into());
    }
}

fn ws_url() -> String {
    // Fallback used only when window.POLARIS_PROFILE is missing (e.g.
    // the user navigated here directly without going through the login
    // screen). Same-origin guess is the safest default.
    let win = web_sys::window().expect("no window");
    let loc = win.location();
    let proto = loc.protocol().unwrap_or_else(|_| "http:".into());
    let host = loc.host().unwrap_or_else(|_| "localhost".into());
    let scheme = if proto == "https:" { "wss" } else { "ws" };
    format!("{scheme}://{host}/ws")
}

#[derive(Default, Clone)]
struct ProfileBoot {
    label: String,
    ws: String,
    token: String,
    transport: Transport,
}

fn read_profile() -> ProfileBoot {
    let Some(win) = web_sys::window() else {
        return ProfileBoot::default();
    };
    let Ok(obj) = js_sys::Reflect::get(&win, &JsValue::from_str("POLARIS_PROFILE")) else {
        return ProfileBoot::default();
    };
    if obj.is_undefined() || obj.is_null() {
        // Same-origin fallback (rare; login flow normally sets POLARIS_PROFILE).
        return ProfileBoot {
            label: String::new(),
            ws: ws_url(),
            token: String::new(),
            transport: Transport::WebSocket,
        };
    }
    let label = js_sys::Reflect::get(&obj, &JsValue::from_str("label"))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let ws = js_sys::Reflect::get(&obj, &JsValue::from_str("ws"))
        .ok()
        .and_then(|v| v.as_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(ws_url);
    let token = js_sys::Reflect::get(&obj, &JsValue::from_str("token"))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let transport_label = js_sys::Reflect::get(&obj, &JsValue::from_str("transport"))
        .ok()
        .and_then(|v| v.as_string());
    let transport = if transport_label.as_deref() == Some("webrtc-direct")
        || (transport_label.is_none() && ws_path_is_p2p(&ws))
    {
        Transport::WebRtcDirect
    } else {
        Transport::WebSocket
    };
    ProfileBoot {
        label,
        ws,
        token,
        transport,
    }
}

fn connection_profile_summary(profile: &ProfileBoot) -> String {
    let transport = match profile.transport {
        Transport::WebRtcDirect => "WebRTC direct",
        Transport::WebSocket => "WebSocket",
    };
    let target = if profile.label.is_empty() {
        profile.ws.as_str()
    } else {
        profile.label.as_str()
    };
    let suffix = if profile.token.len() > 8 {
        &profile.token[profile.token.len() - 8..]
    } else {
        profile.token.as_str()
    };
    if suffix.is_empty() {
        format!("{transport} -> {target}")
    } else {
        format!("{transport} -> {target} · token ...{suffix}")
    }
}

fn ws_path_is_p2p(url: &str) -> bool {
    let Some(path_start) = url
        .find("://")
        .and_then(|idx| url[idx + 3..].find('/').map(|p| idx + 3 + p))
    else {
        return false;
    };
    let path = &url[path_start..];
    let path = path.split(['?', '#']).next().unwrap_or(path);
    path.ends_with("/p2p")
}

fn install_connection_status_listener(ui: &MainWindow) {
    let Some(win) = web_sys::window() else { return };
    let weak = ui.as_weak();
    let cb = Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |event: web_sys::CustomEvent| {
        let detail = event.detail();
        let stage = js_sys::Reflect::get(&detail, &JsValue::from_str("stage"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_else(|| "connection".into());
        let message = js_sys::Reflect::get(&detail, &JsValue::from_str("detail"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        let state = match stage.as_str() {
            "failed" => "Failed",
            "datachannel-open" | "hello-sent" => "Connected",
            "unexpected-signaling" => "Signaling",
            _ => "Connecting",
        };
        if let Some(ui) = weak.upgrade() {
            ui.set_connection_state(state.into());
            ui.set_connection_detail(connection_stage_detail(&stage, &message).into());
        }
    });
    let _ = win.add_event_listener_with_callback(
        "polaris-connection-status",
        cb.as_ref().unchecked_ref(),
    );
    cb.forget();
}

fn connection_stage_detail(stage: &str, detail: &str) -> String {
    let label = match stage {
        "connecting" => "Opening signaling",
        "signaling-open" => "Signaling open",
        "offer" => "Creating offer",
        "offer-sent" => "Offer sent",
        "waiting-answer" => "Waiting answer",
        "answer-received" => "Answer received",
        "ice-candidate" => "ICE candidate",
        "signaling-complete" => "Signaling complete",
        "waiting-datachannel" => "Waiting data channel",
        "datachannel-open" => "Data channel open",
        "hello-sent" => "Polaris hello sent",
        "unexpected-signaling" => "Unexpected signaling frame",
        "failed" => "Failed",
        _ => stage,
    };
    if detail.is_empty() {
        label.to_string()
    } else {
        format!("{label}: {detail}")
    }
}

/// Push the current CSS viewport size into the Slint window so its
/// `width`/`height` properties match what the user actually sees.
///
/// Skipped while a text input is focused or for 600ms after any focus
/// transition — those windows produce transient innerWidth/Height
/// values from the soft-keyboard / address-bar animation that, if
/// pushed, manifest as a flash of wrong canvas width.
fn push_viewport_size(ui: &MainWindow) {
    let Some(win) = web_sys::window() else { return };

    if focus_lockout_active() {
        return;
    }
    if is_text_input_focused() {
        return;
    }

    let (w, h) = css_viewport_size(&win);

    let cur_w = ui.get_viewport_width();
    let cur_h = ui.get_viewport_height();

    let width_delta = (cur_w - w).abs();
    let height_delta = (cur_h - h).abs();

    // Sub-pixel / browser-chrome jitter — ignore.
    if width_delta < 24.0 && height_delta < 120.0 {
        return;
    }

    // Width unchanged + height changed = address bar / keyboard / browser
    // chrome. Update bookkeeping but skip layout re-pass.
    if width_delta < 24.0 {
        ui.set_viewport_height(h);
        return;
    }

    ui.window().set_size(LogicalSize::new(w, h));
    ui.set_viewport_width(w);
    ui.set_viewport_height(h);
    ui.set_is_mobile(w < 720.0);
    ui.set_is_narrow(w < 1080.0);
}

fn css_viewport_size(win: &web_sys::Window) -> (f32, f32) {
    if let Some(vv) = win.visual_viewport() {
        let w = vv.width() as f32;
        let h = vv.height() as f32;
        if w > 0.0 && h > 0.0 {
            return (w, h);
        }
    }

    let w = win
        .inner_width()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(1320.0) as f32;
    let h = win
        .inner_height()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(840.0) as f32;
    (w, h)
}

fn is_text_input_focused() -> bool {
    let Some(win) = web_sys::window() else {
        return false;
    };
    let Some(doc) = win.document() else {
        return false;
    };
    let Some(active) = doc.active_element() else {
        return false;
    };
    let tag = active.tag_name().to_uppercase();
    matches!(tag.as_str(), "INPUT" | "TEXTAREA")
}

// Timestamp (ms since page load) of the last focus/blur transition. We
// freeze viewport pushes for FOCUS_LOCKOUT_MS after any focus change so the
// layout stays put while the keyboard animation finishes.
thread_local! {
    static FOCUS_LOCKOUT_UNTIL: std::cell::Cell<f64> = std::cell::Cell::new(0.0);
}
const FOCUS_LOCKOUT_MS: f64 = 600.0;

fn now_ms() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map(|p| p.now())
        .unwrap_or(0.0)
}

fn arm_focus_lockout() {
    FOCUS_LOCKOUT_UNTIL.with(|c| c.set(now_ms() + FOCUS_LOCKOUT_MS));
}

fn focus_lockout_active() -> bool {
    FOCUS_LOCKOUT_UNTIL.with(|c| c.get()) > now_ms()
}

/// Listen for browser resize / focus events and forward them.
fn install_resize_listener(ui: &MainWindow) {
    let Some(win) = web_sys::window() else { return };
    let weak: Weak<MainWindow> = ui.as_weak();

    // Debounce resize via requestAnimationFrame so a burst during the
    // keyboard animation collapses to one push.
    let pending = std::rc::Rc::new(std::cell::Cell::new(false));

    {
        let weak = weak.clone();
        let pending = pending.clone();
        let cb = Closure::<dyn FnMut()>::new(move || {
            if pending.replace(true) {
                return;
            }
            let weak2 = weak.clone();
            let pending2 = pending.clone();
            let raf_cb = Closure::once_into_js(move || {
                pending2.set(false);
                if let Some(ui) = weak2.upgrade() {
                    push_viewport_size(&ui);
                }
            });
            if let Some(win) = web_sys::window() {
                let _ = win.request_animation_frame(raf_cb.as_ref().unchecked_ref());
            }
        });
        let _ = win.add_event_listener_with_callback("resize", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Any focus change (in or out) arms a 600ms lockout. After it expires,
    // the next resize / pointerup re-syncs naturally. We do NOT
    // schedule a forced re-push from the focus listener — that fires
    // mid-animation and reads transient innerWidth/Height values that
    // produce the very "异常宽度" symptom we're trying to avoid.
    {
        let cb = Closure::<dyn FnMut(web_sys::FocusEvent)>::new(move |_ev| {
            arm_focus_lockout();
        });
        let _ = win.add_event_listener_with_callback("focusin", cb.as_ref().unchecked_ref());
        let _ = win.add_event_listener_with_callback("focusout", cb.as_ref().unchecked_ref());
        cb.forget();
    }

    // Note: do NOT add a pointerdown listener that blurs the hidden Slint
    // <input> when target!=INPUT. Slint draws LineEdit/TextEdit on the
    // canvas, so pointer events have target=CANVAS even when the user is
    // tapping a Slint text widget. A blanket blur breaks all input.
    // Slint's wasm_input_helper has its own blur logic; trust it.

    // visualViewport (iOS Safari) — height-only events from the keyboard
    // raise/lower animation. Same lockout/jitter guards apply via
    // push_viewport_size.
    if let Some(vv) = win.visual_viewport() {
        let weak = weak.clone();
        let cb = Closure::<dyn FnMut()>::new(move || {
            if let Some(ui) = weak.upgrade() {
                push_viewport_size(&ui);
            }
        });
        let _ = vv.add_event_listener_with_callback("resize", cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

#[allow(dead_code)]
fn _suppress_unused() {
    let _ = EventSeq::ZERO;
    let _ = TaskStatus::Pending;
    let _ = ProgressView {
        steps: 0,
        tokens_used: 0,
        wall_clock_secs: 0,
        pct_used: 0,
    };
}
