//! WebSocket connection handler.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use polaris_core::{
    Budget, BudgetUsage, DefinitionOfDone, EventSeq, TaskId, TaskState, TaskStatus,
};
use polaris_protocol::{
    Command, Frame, ProgressView, ProviderListItem, ServerEvent, TaskRow, TaskScopedEvent,
    PROTOCOL_VERSION,
};
use polaris_runtime::llm::genai_client::GenaiClient;
use polaris_runtime::llm::ModelId;
use polaris_runtime::orchestrator::RoleClient;
use polaris_runtime::sandbox::{SandboxConfig, SandboxKind};
use polaris_runtime::settings::{
    load_api_key, save_api_key, AppSettings, ProviderProfile, RoleSettings,
};
use polaris_runtime::telemetry::RuleConfig;
use polaris_runtime::{Orchestrator, OrchestratorConfig, Store};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::app::AppState;
use crate::runtime_pool::spawn_task_tailer;

pub async fn handle_ws(ws: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = ws.split();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<InboundText>();
    let (raw_out_tx, mut raw_out_rx) = mpsc::unbounded_channel::<String>();

    let writer = tokio::spawn(async move {
        while let Some(text) = raw_out_rx.recv().await {
            if sender.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
        let _ = sender.close().await;
    });

    let reader = tokio::spawn(async move {
        while let Some(msg) = receiver.next().await {
            let msg = match msg {
                Ok(m) => m,
                Err(e) => {
                    warn!("ws recv error: {e}");
                    break;
                }
            };
            match msg {
                Message::Text(t) => {
                    if in_tx.send(InboundText::Text(t.to_string())).is_err() {
                        break;
                    }
                }
                Message::Binary(_) => {}
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Close(_) => break,
            }
        }
        let _ = in_tx.send(InboundText::Close);
    });

    handle_text_connection(in_rx, raw_out_tx, state, "ws").await;
    reader.abort();
    let _ = writer.await;
}

pub enum InboundText {
    Text(String),
    Close,
}

pub async fn handle_text_connection(
    mut receiver: mpsc::UnboundedReceiver<InboundText>,
    raw_out_tx: mpsc::UnboundedSender<String>,
    state: AppState,
    label: &'static str,
) {
    let conn_started = Instant::now();

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<(Option<u64>, ServerEvent)>();
    let server_seq = Arc::new(AtomicU64::new(0));

    // Writer task — single owner of the websocket sink.
    let server_seq_w = server_seq.clone();
    let writer = tokio::spawn(async move {
        while let Some((correlation, payload)) = out_rx.recv().await {
            let seq = server_seq_w.fetch_add(1, Ordering::Relaxed);
            let frame = Frame {
                seq,
                correlation,
                payload,
            };
            let text = match serde_json::to_string(&frame) {
                Ok(s) => s,
                Err(e) => {
                    warn!("ws encode failed: {e}");
                    continue;
                }
            };
            if raw_out_tx.send(text).is_err() {
                break;
            }
        }
    });

    // Per-task forwarder JoinHandles; dropping cancels.
    let mut task_subs: HashMap<TaskId, JoinHandle<()>> = HashMap::new();
    let mut authed = false;
    let mut alerts_subscribed = false;

    // Global broadcast pump (started after Hello accepted).
    let mut global_pump: Option<JoinHandle<()>> = None;

    while let Some(msg) = receiver.recv().await {
        let text = match msg {
            InboundText::Text(t) => t,
            InboundText::Close => break,
        };

        let frame: Frame<Command> = match serde_json::from_str(&text) {
            Ok(f) => f,
            Err(e) => {
                send_err(&out_tx, 0, &format!("decode error: {e}"));
                continue;
            }
        };
        let correlation = frame.seq;

        if !authed {
            match frame.payload {
                Command::Hello {
                    token,
                    protocol_version,
                    client_kind,
                    ..
                } => {
                    if token != state.token {
                        let _ = out_tx.send((
                            Some(correlation),
                            ServerEvent::HelloRejected {
                                reason: "invalid token".into(),
                            },
                        ));
                        break;
                    }
                    if protocol_version != PROTOCOL_VERSION {
                        warn!(
                            "client protocol version mismatch: got {protocol_version}, expected {PROTOCOL_VERSION}"
                        );
                    }
                    info!("client authed: kind={:?}", client_kind);
                    authed = true;
                    let _ = out_tx.send((
                        Some(correlation),
                        ServerEvent::HelloAccepted {
                            server_version: state.server_version.clone(),
                            server_id: state.server_id,
                        },
                    ));
                    // Start pumping global broadcasts to this client.
                    let mut grx = state.global_tx.subscribe();
                    let out2 = out_tx.clone();
                    global_pump = Some(tokio::spawn(async move {
                        while let Ok(ev) = grx.recv().await {
                            if out2.send((None, ev)).is_err() {
                                break;
                            }
                        }
                    }));
                    let _ = client_kind;
                    continue;
                }
                _ => {
                    let _ = out_tx.send((
                        Some(correlation),
                        ServerEvent::HelloRejected {
                            reason: "first frame must be Hello".into(),
                        },
                    ));
                    break;
                }
            }
        }

        match frame.payload {
            Command::Hello { .. } => {
                send_err(&out_tx, correlation, "already authed");
            }
            Command::Ping => {
                let _ = out_tx.send((Some(correlation), ServerEvent::Pong));
            }
            Command::ListTasks => match build_task_list(&state.store).await {
                Ok(tasks) => {
                    let _ = out_tx.send((Some(correlation), ServerEvent::TaskList { tasks }));
                }
                Err(e) => send_err(&out_tx, correlation, &format!("{e}")),
            },
            Command::ListProviders => match build_provider_list(&state.store).await {
                Ok(providers) => {
                    let _ =
                        out_tx.send((Some(correlation), ServerEvent::ProviderList { providers }));
                }
                Err(e) => send_err(&out_tx, correlation, &format!("{e}")),
            },
            Command::GetSettings => match state.store.load_app_settings().await {
                Ok(settings) => {
                    let _ = out_tx.send((Some(correlation), ServerEvent::Settings { settings }));
                }
                Err(e) => send_err(&out_tx, correlation, &format!("{e}")),
            },
            Command::GetTaskSnapshot { task_id } => {
                match build_snapshot(&state.store, task_id).await {
                    Ok(ev) => {
                        let _ = out_tx.send((Some(correlation), ev));
                    }
                    Err(e) => send_err(&out_tx, correlation, &format!("{e}")),
                }
            }
            Command::SubscribeTask { task_id, since_seq } => {
                if let Some(prev) = task_subs.remove(&task_id) {
                    prev.abort();
                }
                let channel = state.pool.ensure(task_id).await;
                let mut rx = channel.subscribe();
                let out2 = out_tx.clone();

                // Replay missed events from store.
                let after = since_seq.unwrap_or(EventSeq::ZERO);
                if let Ok(events) = state.store.events_after(task_id, after).await {
                    for ev in events {
                        let _ = out2.send((None, ServerEvent::TaskEvent { task_id, event: ev }));
                    }
                }

                let handle = tokio::spawn(async move {
                    while let Ok(ev) = rx.recv().await {
                        let payload = match ev {
                            TaskScopedEvent::Event(e) => {
                                ServerEvent::TaskEvent { task_id, event: e }
                            }
                            TaskScopedEvent::Decision(d) => ServerEvent::TaskDecision {
                                task_id,
                                decision: d,
                            },
                            TaskScopedEvent::Status(s) => {
                                ServerEvent::TaskStatusChanged { task_id, status: s }
                            }
                            TaskScopedEvent::Progress(p) => ServerEvent::TaskProgress {
                                task_id,
                                progress: p,
                            },
                        };
                        if out2.send((None, payload)).is_err() {
                            break;
                        }
                    }
                });
                task_subs.insert(task_id, handle);
                let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
            }
            Command::UnsubscribeTask { task_id } => {
                if let Some(h) = task_subs.remove(&task_id) {
                    h.abort();
                }
                let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
            }
            Command::SubscribeAlerts => {
                alerts_subscribed = true;
                let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
            }
            Command::StartTask {
                goal,
                dod,
                workspace,
            } => {
                let state2 = state.clone();
                let out2 = out_tx.clone();
                tokio::spawn(async move {
                    match start_task(&state2, goal, dod, workspace.clone()).await {
                        Ok(task_id) => {
                            let task = state2
                                .store
                                .get_task(task_id)
                                .await
                                .map(|(t, _)| t.branch.clone())
                                .unwrap_or_default();
                            let _ = out2.send((
                                Some(correlation),
                                ServerEvent::TaskStarted {
                                    task_id,
                                    branch: task,
                                },
                            ));
                            state2.broadcast_global(ServerEvent::TasksChanged);
                        }
                        Err(e) => {
                            let _ = out2.send((
                                Some(correlation),
                                ServerEvent::Err {
                                    correlation,
                                    message: format!("{e}"),
                                },
                            ));
                        }
                    }
                });
            }
            Command::StopTask { task_id } => {
                if let Some(channel) = state.pool.get(task_id).await {
                    if let Some(c) = &channel.cancel {
                        c.cancel();
                    }
                }
                let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
            }
            Command::GiveFeedback {
                task_id,
                kind,
                note,
            } => {
                match state
                    .store
                    .put_feedback(task_id, &kind, note.as_deref())
                    .await
                {
                    Ok(()) => {
                        let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
                    }
                    Err(e) => send_err(&out_tx, correlation, &format!("{e}")),
                }
            }
            Command::UpsertProvider(profile) => match state.store.put_provider(&profile).await {
                Ok(()) => {
                    let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
                    state.broadcast_global(ServerEvent::ProvidersChanged);
                }
                Err(e) => send_err(&out_tx, correlation, &format!("{e}")),
            },
            Command::DeleteProvider { id } => match state.store.delete_provider(&id).await {
                Ok(()) => {
                    let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
                    state.broadcast_global(ServerEvent::ProvidersChanged);
                }
                Err(e) => send_err(&out_tx, correlation, &format!("{e}")),
            },
            Command::SaveSettings(settings) => {
                match state.store.save_app_settings(&settings).await {
                    Ok(()) => {
                        let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
                        state.broadcast_global(ServerEvent::SettingsChanged);
                    }
                    Err(e) => send_err(&out_tx, correlation, &format!("{e}")),
                }
            }
            Command::SetApiKey { provider_id, key } => match save_api_key(&provider_id, &key) {
                Ok(()) => {
                    let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
                    state.broadcast_global(ServerEvent::ProvidersChanged);
                }
                Err(e) => send_err(&out_tx, correlation, &e),
            },
            Command::AnswerAlert { alert_id, answer } => {
                let _ = (alert_id, answer);
                let _ = out_tx.send((Some(correlation), ServerEvent::Ok { correlation }));
            }
        }
    }

    // Cleanup: drop all forwarder tasks; writer drains queued messages and exits when out_tx is dropped.
    for (_, h) in task_subs.drain() {
        h.abort();
    }
    if let Some(g) = global_pump {
        g.abort();
    }
    drop(out_tx);
    let _ = writer.await;
    let _ = alerts_subscribed;
    info!(
        "{label} connection closed after {:?}",
        conn_started.elapsed()
    );
}

fn send_err(
    out: &mpsc::UnboundedSender<(Option<u64>, ServerEvent)>,
    correlation: u64,
    message: &str,
) {
    let _ = out.send((
        Some(correlation),
        ServerEvent::Err {
            correlation,
            message: message.to_string(),
        },
    ));
}

async fn build_task_list(store: &Store) -> anyhow::Result<Vec<TaskRow>> {
    let raw = store.list_tasks().await?;
    let mut rows = Vec::with_capacity(raw.len());
    for (t, ws) in raw {
        let goal_text = match store.get_goal(t.goal_id).await {
            Ok(g) => g.text,
            Err(_) => "(unknown goal)".to_string(),
        };
        rows.push(TaskRow {
            id: t.id,
            goal_text,
            status: t.status,
            branch: t.branch,
            workspace: ws,
        });
    }
    Ok(rows)
}

async fn build_provider_list(store: &Store) -> anyhow::Result<Vec<ProviderListItem>> {
    let list = store.list_providers().await?;
    Ok(list
        .into_iter()
        .map(|p| {
            let has_key = load_api_key(&p.id).ok().flatten().is_some();
            ProviderListItem {
                profile: p,
                has_key,
            }
        })
        .collect())
}

async fn build_snapshot(store: &Store, task_id: TaskId) -> anyhow::Result<ServerEvent> {
    let (task, _) = store.get_task(task_id).await?;
    let goal = store.get_goal(task.goal_id).await?;
    let recent_events = store.recent_events(task_id, 500).await?;
    let decisions = store.list_decisions(task_id).await?;
    let progress = store
        .get_progress(task_id)
        .await?
        .map(|(s, t, w, p)| ProgressView {
            steps: s,
            tokens_used: t,
            wall_clock_secs: w,
            pct_used: p,
        })
        .unwrap_or(ProgressView {
            steps: 0,
            tokens_used: 0,
            wall_clock_secs: 0,
            pct_used: 0,
        });
    Ok(ServerEvent::TaskSnapshot {
        task_id,
        recent_events,
        decisions,
        status: task.status,
        branch: task.branch.clone(),
        goal_text: goal.text,
        progress,
    })
}

async fn start_task(
    state: &AppState,
    goal_text: String,
    dod: DefinitionOfDone,
    workspace: std::path::PathBuf,
) -> anyhow::Result<TaskId> {
    use anyhow::Context;

    let settings = state.store.load_app_settings().await?;
    let provider_fallback = resolve_provider_fallback(&state.store, &settings).await?;

    let exec_client = build_role_client(&state.store, &settings.executor, provider_fallback.as_ref())
        .await
        .context("Executor role not configured")?;
    let sup_client = build_role_client(&state.store, &settings.supervisor, provider_fallback.as_ref())
        .await
        .context("Supervisor role not configured")?;
    let qa_client = build_role_client(&state.store, &settings.qa, provider_fallback.as_ref())
        .await
        .context("QA role not configured")?;

    let sandbox_kind = match settings.sandbox.kind.as_str() {
        "docker" => SandboxKind::Docker {
            image: settings.sandbox.docker_image.clone(),
            network_allowlist: vec![],
            memory_mb: settings.sandbox.docker_memory_mb,
            cpus: settings.sandbox.docker_cpus,
        },
        _ => SandboxKind::Local,
    };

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

    let orchestrator = Orchestrator::new(state.store.clone(), cfg);
    let cancel = orchestrator.cancel_handle();

    // Grab an id by inspecting the store after the run begins. The
    // Orchestrator generates the TaskId internally; we run it in a tokio task
    // and rely on `list_tasks` to surface the id once committed.
    let start_marker = chrono::Utc::now();

    let store = state.store.clone();
    let pool = state.pool.clone();
    let global_tx = state.global_tx.clone();

    let join = tokio::spawn(async move {
        match orchestrator.run(goal_text, dod).await {
            Ok(report) => {
                info!(?report.status, "task finished {}", report.task_id);
                let _ = global_tx.send(ServerEvent::TasksChanged);
            }
            Err(e) => warn!("orchestrator failed: {e}"),
        }
    });

    // Poll the store briefly to pick up the just-created task id so the
    // caller has it for the response.
    let task_id = wait_for_new_task(&state.store, start_marker).await?;

    state.pool.set_cancel(task_id, cancel).await;
    spawn_task_tailer(store, pool, task_id, state.global_tx.clone());

    let _ = join; // detached
    let _ = BudgetUsage::default();
    let _ = TaskState {
        id: task_id,
        status: TaskStatus::Running,
        goal_id: polaris_core::GoalId::new(),
        branch: String::new(),
    };

    Ok(task_id)
}

async fn wait_for_new_task(
    store: &Store,
    after: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<TaskId> {
    use std::time::Duration;
    let _ = after;
    for _ in 0..50 {
        if let Ok(tasks) = store.list_tasks().await {
            // The task that's currently Running and most recent is what we just kicked off.
            if let Some((t, _)) = tasks
                .iter()
                .find(|(t, _)| matches!(t.status, TaskStatus::Running))
            {
                return Ok(t.id);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("task did not appear in store within 2.5s")
}

async fn resolve_provider_fallback(
    store: &Store,
    settings: &AppSettings,
) -> anyhow::Result<Option<ProviderProfile>> {
    let preferred = [
        settings.executor.profile_id.as_str(),
        settings.supervisor.profile_id.as_str(),
        settings.qa.profile_id.as_str(),
    ]
    .into_iter()
    .find(|id| !id.is_empty());

    if let Some(id) = preferred {
        if let Some(profile) = store.get_provider(id).await? {
            return Ok(Some(profile));
        }
    }

    Ok(store.list_providers().await?.into_iter().next())
}

async fn build_role_client(
    store: &Store,
    role: &RoleSettings,
    fallback: Option<&ProviderProfile>,
) -> anyhow::Result<RoleClient> {
    let profile = resolve_role_provider(store, role, fallback).await?;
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
        client: std::sync::Arc::new(client),
        model: ModelId::new(model),
    })
}

async fn resolve_role_provider(
    store: &Store,
    role: &RoleSettings,
    fallback: Option<&ProviderProfile>,
) -> anyhow::Result<ProviderProfile> {
    use anyhow::Context;
    let profile = if role.profile_id.is_empty() {
        fallback.cloned().context("no provider configured")?
    } else {
        match store.get_provider(&role.profile_id).await? {
            Some(profile) => profile,
            None => fallback
                .cloned()
                .with_context(|| format!("provider {} not found", role.profile_id))?,
        }
    };
    Ok(profile)
}

fn locate_prompt_override() -> Option<std::path::PathBuf> {
    let candidates = [
        std::env::var("POLARIS_PROMPTS")
            .ok()
            .map(|p| std::path::PathBuf::from(p).join("supervisor.md")),
        std::env::current_dir()
            .ok()
            .map(|p| p.join("prompts").join("supervisor.md")),
        std::env::current_exe().ok().and_then(|exe| {
            exe.parent()
                .map(|p| p.join("prompts").join("supervisor.md"))
        }),
    ];
    for c in candidates.into_iter().flatten() {
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use polaris_runtime::settings::{Protocol, ProviderProfile, RoleSettings};

    use super::resolve_role_provider;

    #[tokio::test]
    async fn role_provider_falls_back_when_bound_provider_is_missing() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let store = polaris_runtime::Store::open(dir.path().join("polaris.db"))
            .await
            .expect("open store");
        let fallback = ProviderProfile {
            id: "assistant".into(),
            name: "Assistant".into(),
            protocol: Protocol::OpenAiCc,
            endpoint: "http://127.0.0.1:1/v1".into(),
            default_model: "gpt-5".into(),
        };
        store.put_provider(&fallback).await.expect("save provider");

        let profile = resolve_role_provider(
            &store,
            &RoleSettings {
                profile_id: "deleted-provider".into(),
                model_override: String::new(),
            },
            Some(&fallback),
        )
        .await
        .expect("missing role provider should use fallback");

        assert_eq!(profile.id, "assistant");
    }
}
