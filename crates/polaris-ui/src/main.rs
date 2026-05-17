use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::cell::Cell;
use std::rc::Rc;

use anyhow::{Context, Result};
use polaris_core::{
    Budget, DefinitionOfDone, Event, EventKind, EventSeq, TaskId, TaskStatus,
};
use polaris_runtime::llm::genai_client::GenaiClient;
use polaris_runtime::llm::ModelId;
use polaris_runtime::orchestrator::RoleClient;
use polaris_runtime::sandbox::{SandboxConfig, SandboxKind};
use polaris_runtime::settings::{
    AppSettings, Protocol, ProviderProfile, RoleSettings, SandboxSettings, load_api_key, save_api_key,
};
use polaris_runtime::telemetry::RuleConfig;
use polaris_runtime::{CancelHandle, Orchestrator, OrchestratorConfig, Store};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use tokio::sync::Mutex;
use tracing_subscriber::EnvFilter;

mod mac_window;

slint::include_modules!();

#[derive(Default)]
struct ActiveTask {
    task_id: Option<TaskId>,
    cancel: Option<CancelHandle>,
    started: Option<Instant>,
    /// Currently selected task in the history list. May or may not equal
    /// `task_id` (e.g. user clicked an old task while a new one runs).
    viewing: Option<TaskId>,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_target(false)
        .init();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building tokio runtime")?;
    let _enter = runtime.enter();

    let home = polaris_home();
    std::fs::create_dir_all(&home)?;

    let store = runtime.block_on(async { Store::open(home.join("polaris.db")).await })?;
    let store = Arc::new(store);
    let active = Arc::new(Mutex::new(ActiveTask::default()));

    let window = MainWindow::new()?;

    // Initial state from store
    runtime.block_on(refresh_providers(&window, &store));
    runtime.block_on(refresh_app_settings(&window, &store));
    runtime.block_on(refresh_history(&window, &store));
    runtime.block_on(refresh_onboarding(&window, &store));

    // Default workspace = settings.default_workspace if set else cwd
    {
        let s = runtime.block_on(async { store.load_app_settings().await }).unwrap_or_default();
        if !s.default_workspace.is_empty() {
            window.set_workspace_path(s.default_workspace.into());
        } else {
            window.set_workspace_path(
                std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
                    .into(),
            );
        }
    }

    // ============== Run task ==============
    {
        let window_weak: Weak<MainWindow> = window.as_weak();
        let store = store.clone();
        let active = active.clone();
        let runtime_handle = runtime.handle().clone();
        window.on_start_task(move || {
            let Some(window) = window_weak.upgrade() else { return };
            let goal = window.get_goal_text().to_string();
            if goal.trim().is_empty() {
                window.set_error_banner("Goal cannot be empty.".into());
                return;
            }
            window.set_error_banner("".into());
            window.set_info_banner("".into());

            let criteria = lines_of(&window.get_criteria_text());
            let checks = lines_of(&window.get_checks_text());
            let workspace = PathBuf::from(window.get_workspace_path().to_string());

            let store = store.clone();
            let active = active.clone();
            let window_weak = window_weak.clone();
            let runtime_handle2 = runtime_handle.clone();

            window.set_can_run(false);
            window.set_can_stop(true);
            window.set_events(empty_events());
            window.set_decisions(empty_decisions());
            window.set_status(StatusCard {
                status: "running".into(),
                ..Default::default()
            });

            runtime_handle.spawn(async move {
                let result = launch_task(
                    store.clone(),
                    active.clone(),
                    window_weak.clone(),
                    goal,
                    criteria,
                    checks,
                    workspace,
                )
                .await;
                match result {
                    Ok(_) => {}
                    Err(e) => push_error(&window_weak, format!("{e}")),
                }
                push_can_run(&window_weak, true, false);
                refresh_history_async(&window_weak, &store, runtime_handle2).await;
            });
        });
    }

    // ============== Stop ==============
    {
        let active = active.clone();
        let runtime_handle = runtime.handle().clone();
        window.on_stop_task(move || {
            let active = active.clone();
            runtime_handle.spawn(async move {
                let a = active.lock().await;
                if let Some(c) = &a.cancel {
                    c.cancel();
                }
            });
        });
    }

    // ============== Workspace picker ==============
    {
        let window_weak: Weak<MainWindow> = window.as_weak();
        window.on_pick_workspace(move || {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                if let Some(w) = window_weak.upgrade() {
                    w.set_workspace_path(folder.display().to_string().into());
                }
            }
        });
    }

    // ============== Open task from history ==============
    {
        let active = active.clone();
        let runtime_handle = runtime.handle().clone();
        let window_weak: Weak<MainWindow> = window.as_weak();
        let store = store.clone();
        window.on_open_task(move |id_str| {
            let id_str = id_str.to_string();
            let active = active.clone();
            let store = store.clone();
            let window_weak = window_weak.clone();
            runtime_handle.spawn(async move {
                let task_id = match uuid::Uuid::parse_str(&id_str) {
                    Ok(u) => TaskId(u),
                    Err(_) => return,
                };
                {
                    let mut a = active.lock().await;
                    a.viewing = Some(task_id);
                }
                refresh_one_task(&window_weak, &store, task_id).await;
            });
        });
    }

    // ============== Prefill form from a past task ==============
    {
        let runtime_handle = runtime.handle().clone();
        let window_weak: Weak<MainWindow> = window.as_weak();
        let store = store.clone();
        window.on_prefill_from_task(move |id_str| {
            let id_str = id_str.to_string();
            let store = store.clone();
            let window_weak = window_weak.clone();
            runtime_handle.spawn(async move {
                let task_id = match uuid::Uuid::parse_str(&id_str) {
                    Ok(u) => TaskId(u),
                    Err(_) => return,
                };
                let (task, ws) = match store.get_task(task_id).await {
                    Ok(t) => t,
                    Err(_) => return,
                };
                let goal = match store.get_goal(task.goal_id).await {
                    Ok(g) => g,
                    Err(_) => return,
                };
                let goal_text = goal.text.clone();
                let criteria = goal.dod.criteria.join("\n");
                let checks = goal.dod.checks.join("\n");
                let window_weak2 = window_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = window_weak2.upgrade() {
                        w.set_goal_text(goal_text.into());
                        w.set_criteria_text(criteria.into());
                        w.set_checks_text(checks.into());
                        w.set_workspace_path(ws.into());
                        w.set_info_banner("Loaded goal & DoD into form. Edit and Run again.".into());
                    }
                });
            });
        });
    }

    // ============== Event detail panel ==============
    {
        let active = active.clone();
        let runtime_handle = runtime.handle().clone();
        let window_weak: Weak<MainWindow> = window.as_weak();
        let store = store.clone();
        window.on_open_event(move |seq| {
            let seq_val = seq;
            let active = active.clone();
            let store = store.clone();
            let window_weak = window_weak.clone();
            runtime_handle.spawn(async move {
                let task_id = {
                    let a = active.lock().await;
                    a.viewing.or(a.task_id)
                };
                let Some(task_id) = task_id else { return };
                let target = polaris_core::EventSeq(seq_val.max(0) as u64);
                let after = if target.0 == 0 {
                    polaris_core::EventSeq::ZERO
                } else {
                    polaris_core::EventSeq(target.0 - 1)
                };
                let evs = store.events_after(task_id, after).await.unwrap_or_default();
                let ev = match evs.into_iter().find(|e| e.seq == target) {
                    Some(e) => e,
                    None => return,
                };
                let raw = serde_json::to_string_pretty(&ev).unwrap_or_default();
                let row = event_to_row(ev.clone());
                let detail = EventDetail {
                    seq: row.seq,
                    timestamp: row.timestamp,
                    kind: row.kind,
                    summary: row.summary,
                    intent: row.intent,
                    raw_json: raw.into(),
                };
                let window_weak2 = window_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = window_weak2.upgrade() {
                        w.set_event_detail(detail);
                        w.set_event_detail_open(true);
                    }
                });
            });
        });
    }
    {
        let window_weak: Weak<MainWindow> = window.as_weak();
        window.on_close_event_detail(move || {
            if let Some(w) = window_weak.upgrade() {
                w.set_event_detail_open(false);
            }
        });
    }

    // ============== Feedback ==============
    {
        let store = store.clone();
        let active = active.clone();
        let runtime_handle = runtime.handle().clone();
        let window_weak: Weak<MainWindow> = window.as_weak();
        window.on_give_feedback(move |kind| {
            let store = store.clone();
            let active = active.clone();
            let window_weak = window_weak.clone();
            let kind = kind.to_string();
            runtime_handle.spawn(async move {
                let task = {
                    let a = active.lock().await;
                    a.viewing.or(a.task_id)
                };
                if let Some(task) = task {
                    if let Err(e) = store.put_feedback(task, &kind, None).await {
                        push_error(&window_weak, format!("feedback failed: {e}"));
                    } else {
                        push_info(&window_weak, format!("recorded {} feedback", kind));
                    }
                }
            });
        });
    }

    // ============== Providers tab ==============
    {
        let window_weak: Weak<MainWindow> = window.as_weak();
        window.on_select_provider(move |i| {
            if let Some(w) = window_weak.upgrade() {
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
        let window_weak: Weak<MainWindow> = window.as_weak();
        window.on_new_provider(move || {
            if let Some(w) = window_weak.upgrade() {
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
        let store = store.clone();
        let runtime_handle = runtime.handle().clone();
        let window_weak: Weak<MainWindow> = window.as_weak();
        window.on_save_provider(move || {
            let Some(w) = window_weak.upgrade() else { return };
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
            let api_key = draft.api_key.to_string();

            let store = store.clone();
            let window_weak = window_weak.clone();
            runtime_handle.spawn(async move {
                if let Err(e) = store.put_provider(&profile).await {
                    push_error(&window_weak, format!("save failed: {e}"));
                    return;
                }
                if !api_key.is_empty() {
                    if let Err(e) = save_api_key(&profile.id, &api_key) {
                        push_error(&window_weak, format!("keychain save failed: {e}"));
                        return;
                    }
                }
                push_info(&window_weak, format!("saved provider {}", profile.name));
                refresh_providers_async(&window_weak, &store).await;
                refresh_onboarding_async(&window_weak, &store).await;
            });
        });
    }
    {
        let store = store.clone();
        let runtime_handle = runtime.handle().clone();
        let window_weak: Weak<MainWindow> = window.as_weak();
        window.on_delete_provider(move || {
            let Some(w) = window_weak.upgrade() else { return };
            let draft = w.get_provider_draft();
            if draft.id.is_empty() {
                return;
            }
            let id = draft.id.to_string();
            let store = store.clone();
            let window_weak = window_weak.clone();
            runtime_handle.spawn(async move {
                if let Err(e) = store.delete_provider(&id).await {
                    push_error(&window_weak, format!("delete failed: {e}"));
                    return;
                }
                push_info(&window_weak, "deleted provider".to_string());
                refresh_providers_async(&window_weak, &store).await;
                refresh_onboarding_async(&window_weak, &store).await;
                if let Some(w) = window_weak.upgrade() {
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
        });
    }

    // ============== Settings tab ==============
    {
        let store = store.clone();
        let runtime_handle = runtime.handle().clone();
        let window_weak: Weak<MainWindow> = window.as_weak();
        window.on_save_app_settings(move || {
            let Some(w) = window_weak.upgrade() else { return };
            let v = w.get_app_settings();
            let store = store.clone();
            let window_weak = window_weak.clone();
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
            runtime_handle.spawn(async move {
                if let Err(e) = store.save_app_settings(&s).await {
                    push_error(&window_weak, format!("save settings failed: {e}"));
                } else {
                    push_info(&window_weak, "settings saved".into());
                    refresh_onboarding_async(&window_weak, &store).await;
                }
            });
        });
    }
    {
        let window_weak: Weak<MainWindow> = window.as_weak();
        window.on_pick_default_workspace(move || {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                if let Some(w) = window_weak.upgrade() {
                    let mut s = w.get_app_settings();
                    s.default_workspace = folder.display().to_string().into();
                    w.set_app_settings(s);
                }
            }
        });
    }

    // ============== Polling: events + decisions + status + history ==============
    let timer = slint::Timer::default();
    {
        let window_weak: Weak<MainWindow> = window.as_weak();
        let store = store.clone();
        let active = active.clone();
        let runtime_handle = runtime.handle().clone();
        let last_seen = Arc::new(Mutex::new((None::<TaskId>, EventSeq::ZERO)));
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(500),
            move || {
                let window_weak = window_weak.clone();
                let store = store.clone();
                let active = active.clone();
                let last_seen = last_seen.clone();
                runtime_handle.spawn(async move {
                    let task_id = {
                        let a = active.lock().await;
                        a.viewing.or(a.task_id)
                    };
                    let task_id = match task_id {
                        Some(id) => id,
                        None => {
                            // Fall back to most recent task in store
                            let tasks = store.list_tasks().await.ok().unwrap_or_default();
                            match tasks.first() {
                                Some((t, _)) => t.id,
                                None => return,
                            }
                        }
                    };

                    // If we're viewing a different task than last poll, reset
                    let mut last = last_seen.lock().await;
                    if last.0 != Some(task_id) {
                        *last = (Some(task_id), EventSeq::ZERO);
                        // Clear visible events on switch
                        let window_weak = window_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = window_weak.upgrade() {
                                w.set_events(empty_events());
                            }
                        });
                    }
                    let after = last.1;
                    drop(last);

                    let new_events = match store.events_after(task_id, after).await {
                        Ok(e) => e,
                        Err(_) => return,
                    };
                    if let Some(tail) = new_events.last() {
                        last_seen.lock().await.1 = tail.seq;
                    }

                    let decisions = store.list_decisions(task_id).await.ok().unwrap_or_default();
                    let task_meta = store.get_task(task_id).await.ok();
                    let progress = store.get_progress(task_id).await.ok().flatten();
                    let started = active.lock().await.started;

                    push_incremental(
                        &window_weak,
                        new_events,
                        decisions,
                        task_id,
                        task_meta,
                        progress,
                        started,
                    );
                });
            },
        );
    }

    // History refresh timer (every 2s)
    let history_timer = slint::Timer::default();
    {
        let window_weak: Weak<MainWindow> = window.as_weak();
        let store = store.clone();
        let runtime_handle = runtime.handle().clone();
        history_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(2),
            move || {
                let window_weak = window_weak.clone();
                let store = store.clone();
                runtime_handle.spawn(async move {
                    refresh_history_async(&window_weak, &store, tokio::runtime::Handle::current())
                        .await;
                });
            },
        );
    }

    // Materialise the platform window synchronously so we can position it
    // before AppKit commits the first frame, avoiding the "appear at default
    // origin then jump to center" flash. show() creates the NSWindow but
    // the actual on-screen composition happens on the next vsync, so a
    // setFrameOrigin in the same tick is invisible to the user.
    window.show()?;
    if !center_on_active_display(&window) {
        // Defensive fallback: some backends defer NSWindow creation past
        // show(); retry from the event loop a few times.
        let timer = Rc::new(Timer::default());
        let timer_cb = timer.clone();
        let weak = window.as_weak();
        let attempts = Cell::new(0u32);
        timer.start(
            TimerMode::Repeated,
            Duration::from_millis(20),
            move || {
                attempts.set(attempts.get() + 1);
                let done = match weak.upgrade() {
                    Some(w) => center_on_active_display(&w),
                    None => true,
                };
                if done || attempts.get() >= 10 {
                    timer_cb.stop();
                }
            },
        );
        // The closure holds an Rc<Timer>, keeping the timer alive until it
        // stops itself.
    }

    slint::run_event_loop()?;
    Ok(())
}

/// Center the window on the display under the cursor; returns false if the
/// platform window doesn't exist yet.
fn center_on_active_display(window: &MainWindow) -> bool {
    #[cfg(target_os = "macos")]
    {
        mac_window::center_on_active_display(window.window())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        // Other platforms rely on the windowing system's default placement.
        true
    }
}

async fn launch_task(
    store: Arc<Store>,
    active: Arc<Mutex<ActiveTask>>,
    window_weak: Weak<MainWindow>,
    goal: String,
    criteria: Vec<String>,
    checks: Vec<String>,
    workspace: PathBuf,
) -> anyhow::Result<()> {
    let settings = store.load_app_settings().await?;

    // Resolve role bindings to RoleClients.
    let exec_client = build_role_client(&store, &settings.executor)
        .await
        .context("Executor role not configured. Open Settings → choose a provider.")?;
    let sup_client = build_role_client(&store, &settings.supervisor)
        .await
        .context("Supervisor role not configured.")?;
    let qa_client = build_role_client(&store, &settings.qa)
        .await
        .context("QA role not configured.")?;

    let sandbox_kind = match settings.sandbox.kind.as_str() {
        "docker" => SandboxKind::Docker {
            image: settings.sandbox.docker_image.clone(),
            network_allowlist: vec![],
            memory_mb: settings.sandbox.docker_memory_mb,
            cpus: settings.sandbox.docker_cpus,
        },
        _ => SandboxKind::Local,
    };

    let dod = DefinitionOfDone { criteria, checks };
    let cfg = OrchestratorConfig {
        workspace: workspace.clone(),
        budget: Budget {
            max_tokens: 1_000_000,
            max_wall_clock_secs: 60 * 60,
            max_steps: settings.default_max_steps.max(1),
            degrade_at_pct: 80,
        },
        rule_config: RuleConfig::default(),
        supervisor_every_n_steps: settings.default_supervise_every.max(1),
        checkpoint_every_n_steps: settings.default_checkpoint_every.max(1),
        supervisor_prompt_override: locate_prompt_override(),
        executor: exec_client,
        supervisor: sup_client,
        qa: qa_client,
        sandbox: SandboxConfig {
            workspace: workspace.clone(),
            kind: sandbox_kind,
        },
    };

    let orchestrator = Orchestrator::new(store.clone(), cfg);
    let cancel = orchestrator.cancel_handle();
    {
        let mut a = active.lock().await;
        a.cancel = Some(cancel);
        a.started = Some(Instant::now());
        a.task_id = None;
        a.viewing = None;
    }

    let report = orchestrator.run(goal, dod).await?;

    {
        let mut a = active.lock().await;
        a.cancel = None;
        a.task_id = Some(report.task_id);
        a.viewing = Some(report.task_id);
    }

    let qa_line = report
        .qa
        .as_ref()
        .map(|q| {
            format!(
                "QA {}: {}",
                if q.passed { "PASS" } else { "FAIL" },
                q.reason
            )
        })
        .unwrap_or_default();
    let card = StatusCard {
        task_id: report.task_id.to_string().into(),
        status: format!("{:?}", report.status).to_lowercase().into(),
        branch: report.branch.into(),
        steps: report.steps as i32,
        tokens_used: report.usage.tokens_used as i32,
        seconds: report.usage.wall_clock_secs as i32,
        pct_used: 100.min(
            (((report.usage.tokens_used as f32) / 1_000_000.0) * 100.0) as i32,
        ),
        qa_line: qa_line.into(),
        final_sha: report.final_sha.unwrap_or_default().into(),
    };
    push_status(&window_weak, card);

    Ok(())
}

async fn build_role_client(
    store: &Store,
    role: &RoleSettings,
) -> anyhow::Result<RoleClient> {
    if role.profile_id.is_empty() {
        anyhow::bail!("no provider selected");
    }
    let profile = store
        .get_provider(&role.profile_id)
        .await?
        .with_context(|| format!("provider {} not found", role.profile_id))?;
    let model = if role.model_override.is_empty() {
        profile.default_model.clone()
    } else {
        role.model_override.clone()
    };
    if model.is_empty() {
        anyhow::bail!("no model configured for provider {}", profile.name);
    }
    let client = GenaiClient::from_profile(&profile)?;
    Ok(RoleClient {
        client: Arc::new(client),
        model: ModelId::new(model),
    })
}

fn lines_of(s: &SharedString) -> Vec<String> {
    s.as_str()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn empty_events() -> ModelRc<EventRow> {
    ModelRc::new(VecModel::<EventRow>::default())
}
fn empty_decisions() -> ModelRc<DecisionRow> {
    ModelRc::new(VecModel::<DecisionRow>::default())
}

fn push_status(window: &Weak<MainWindow>, card: StatusCard) {
    let window = window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.set_status(card);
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

fn push_can_run(window: &Weak<MainWindow>, can_run: bool, can_stop: bool) {
    let window = window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.set_can_run(can_run);
            w.set_can_stop(can_stop);
        }
    });
}

fn push_incremental(
    window: &Weak<MainWindow>,
    new_events: Vec<Event>,
    decisions: Vec<polaris_core::Decision>,
    task_id: TaskId,
    task_meta: Option<(polaris_core::TaskState, String)>,
    progress: Option<(u64, u64, u64, u8)>,
    _started: Option<Instant>,
) {
    let window = window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(w) = window.upgrade() else { return };

        let mut current = collect_events(&w);
        current.extend(new_events.into_iter().map(event_to_row));
        if current.len() > 500 {
            let drop = current.len() - 500;
            current.drain(..drop);
        }
        w.set_events(ModelRc::new(VecModel::from(current)));

        let drows: Vec<DecisionRow> = decisions.into_iter().map(decision_to_row).collect();
        w.set_decisions(ModelRc::new(VecModel::from(drows)));

        let status_str = match task_meta.as_ref().map(|(t, _)| t.status) {
            Some(TaskStatus::Running) => "running",
            Some(TaskStatus::Succeeded) => "succeeded",
            Some(TaskStatus::Failed) => "failed",
            Some(TaskStatus::Halted) => "halted",
            Some(TaskStatus::Aborted) => "aborted",
            Some(TaskStatus::Pending) => "pending",
            None => "idle",
        };
        let branch = task_meta
            .as_ref()
            .map(|(t, _)| t.branch.clone())
            .unwrap_or_default();

        let mut card = w.get_status();
        card.task_id = task_id.to_string().into();
        card.status = status_str.into();
        card.branch = branch.into();
        if let Some((steps, tokens, secs, pct)) = progress {
            card.steps = steps as i32;
            card.tokens_used = tokens as i32;
            card.seconds = secs as i32;
            card.pct_used = pct as i32;
        }
        w.set_status(card);
    });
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

fn event_to_row(e: Event) -> EventRow {
    let (kind, summary) = match &e.kind {
        EventKind::ToolCall(tc) => {
            let mut s = format!("{}", tc.tool);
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
        EventKind::AnomalySignal { rule, details } => (
            "anomaly",
            format!("{}: {}", rule, truncate(details, 120)),
        ),
        EventKind::InterventionApplied { decision_id } => (
            "intervention",
            format!("decision {}", decision_id),
        ),
        EventKind::CheckpointCreated { checkpoint_id } => (
            "checkpoint",
            format!("checkpoint {}", checkpoint_id.0),
        ),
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

fn decision_to_row(d: polaris_core::Decision) -> DecisionRow {
    DecisionRow {
        applies_at: d.applies_at.0 as i32,
        deviation: format!("{:?}", d.deviation).to_lowercase().into(),
        level: format!("{:?}", d.level).to_lowercase().into(),
        rationale: d.rationale.into(),
        instruction: d.instruction.unwrap_or_default().into(),
        confidence: d.confidence,
    }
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

fn short_id(id: TaskId) -> String {
    id.to_string().chars().take(8).collect()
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
    if let Some(base) = dirs_home() {
        return base.join(".polaris");
    }
    PathBuf::from(".polaris")
}

fn dirs_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        return Some(PathBuf::from(home));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return Some(PathBuf::from(profile));
    }
    None
}

fn locate_prompt_override() -> Option<PathBuf> {
    // Allow power users to override the bundled supervisor prompt by placing
    // a `supervisor.md` either via $POLARIS_PROMPTS, the cwd's prompts/ dir,
    // or alongside the binary. Otherwise the bundled prompt is used.
    let candidates = [
        std::env::var("POLARIS_PROMPTS")
            .ok()
            .map(|p| PathBuf::from(p).join("supervisor.md")),
        std::env::current_dir()
            .ok()
            .map(|p| p.join("prompts").join("supervisor.md")),
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.join("prompts").join("supervisor.md"))),
    ];
    for c in candidates.into_iter().flatten() {
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

// ----- store → UI hydration --------------------------------------------------

async fn refresh_providers(window: &MainWindow, store: &Store) {
    let list = store.list_providers().await.unwrap_or_default();
    let rows: Vec<ProviderRow> = list
        .iter()
        .map(|p| ProviderRow {
            id: p.id.clone().into(),
            name: p.name.clone().into(),
            protocol: p.protocol.as_str().to_string().into(),
            endpoint: p.endpoint.clone().into(),
            default_model: p.default_model.clone().into(),
            has_key: load_api_key(&p.id)
                .ok()
                .flatten()
                .is_some(),
        })
        .collect();
    let id_list: Vec<SharedString> = list
        .iter()
        .map(|p| SharedString::from(p.id.clone()))
        .collect();
    window.set_providers(ModelRc::new(VecModel::from(rows)));
    window.set_provider_id_list(ModelRc::new(VecModel::from(id_list)));
}

async fn refresh_providers_async(window: &Weak<MainWindow>, store: &Store) {
    let list = store.list_providers().await.unwrap_or_default();
    let rows: Vec<ProviderRow> = list
        .iter()
        .map(|p| ProviderRow {
            id: p.id.clone().into(),
            name: p.name.clone().into(),
            protocol: p.protocol.as_str().to_string().into(),
            endpoint: p.endpoint.clone().into(),
            default_model: p.default_model.clone().into(),
            has_key: load_api_key(&p.id)
                .ok()
                .flatten()
                .is_some(),
        })
        .collect();
    let id_list: Vec<SharedString> = list
        .iter()
        .map(|p| SharedString::from(p.id.clone()))
        .collect();
    let window = window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.set_providers(ModelRc::new(VecModel::from(rows)));
            w.set_provider_id_list(ModelRc::new(VecModel::from(id_list)));
        }
    });
}

async fn refresh_onboarding(window: &MainWindow, store: &Store) {
    let providers = store.list_providers().await.unwrap_or_default();
    let s = store.load_app_settings().await.unwrap_or_default();
    let needs = providers.is_empty()
        || s.executor.profile_id.is_empty()
        || s.supervisor.profile_id.is_empty()
        || s.qa.profile_id.is_empty();
    window.set_needs_onboarding(needs);
}

async fn refresh_onboarding_async(window: &Weak<MainWindow>, store: &Store) {
    let providers = store.list_providers().await.unwrap_or_default();
    let s = store.load_app_settings().await.unwrap_or_default();
    let needs = providers.is_empty()
        || s.executor.profile_id.is_empty()
        || s.supervisor.profile_id.is_empty()
        || s.qa.profile_id.is_empty();
    let window = window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.set_needs_onboarding(needs);
        }
    });
}

async fn refresh_app_settings(window: &MainWindow, store: &Store) {
    let s = store.load_app_settings().await.unwrap_or_default();
    window.set_app_settings(AppSettingsView {
        executor: RoleBinding {
            profile_id: s.executor.profile_id.into(),
            model_override: s.executor.model_override.into(),
        },
        supervisor: RoleBinding {
            profile_id: s.supervisor.profile_id.into(),
            model_override: s.supervisor.model_override.into(),
        },
        qa: RoleBinding {
            profile_id: s.qa.profile_id.into(),
            model_override: s.qa.model_override.into(),
        },
        default_workspace: s.default_workspace.into(),
        default_max_steps: s.default_max_steps as i32,
        default_supervise_every: s.default_supervise_every as i32,
        default_checkpoint_every: s.default_checkpoint_every as i32,
        sandbox_kind: s.sandbox.kind.into(),
        docker_image: s.sandbox.docker_image.into(),
        docker_memory_mb: s.sandbox.docker_memory_mb as i32,
        docker_cpus: s.sandbox.docker_cpus,
    });
}

async fn refresh_history(window: &MainWindow, store: &Store) {
    let tasks = store.list_tasks().await.unwrap_or_default();
    let mut rows = Vec::with_capacity(tasks.len());
    for (t, _) in tasks {
        let goal = match store.get_goal(t.goal_id).await {
            Ok(g) => g.text,
            Err(_) => "(unknown goal)".to_string(),
        };
        rows.push(TaskHistoryRow {
            id: t.id.to_string().into(),
            short_id: short_id(t.id).into(),
            status: format!("{:?}", t.status).to_lowercase().into(),
            goal: goal.into(),
            branch: t.branch.into(),
        });
    }
    window.set_history(ModelRc::new(VecModel::from(rows)));
}

async fn refresh_history_async(
    window: &Weak<MainWindow>,
    store: &Store,
    _handle: tokio::runtime::Handle,
) {
    let tasks = store.list_tasks().await.unwrap_or_default();
    let mut rows = Vec::with_capacity(tasks.len());
    for (t, _) in tasks {
        let goal = match store.get_goal(t.goal_id).await {
            Ok(g) => g.text,
            Err(_) => "(unknown goal)".to_string(),
        };
        rows.push(TaskHistoryRow {
            id: t.id.to_string().into(),
            short_id: short_id(t.id).into(),
            status: format!("{:?}", t.status).to_lowercase().into(),
            goal: goal.into(),
            branch: t.branch.into(),
        });
    }
    let window = window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.set_history(ModelRc::new(VecModel::from(rows)));
        }
    });
}

async fn refresh_one_task(window: &Weak<MainWindow>, store: &Store, task_id: TaskId) {
    let events = store.recent_events(task_id, 500).await.unwrap_or_default();
    let decisions = store.list_decisions(task_id).await.unwrap_or_default();
    let task_meta = store.get_task(task_id).await.ok();
    let progress = store.get_progress(task_id).await.ok().flatten();
    push_incremental(window, events, decisions, task_id, task_meta, progress, None);
}
