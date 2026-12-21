//! WebSocket connection handler.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use polaris_core::{AppSettings, RoleSettings, TaskId, TaskStatus};
use polaris_protocol::{
    AlertKind, Command, ConversationSearchHit, ConversationSearchMatchKind, Frame,
    PendingAccountLogin, ProviderListItem, ServerEvent, TaskReasoning, TaskRow, PROTOCOL_VERSION,
};
use polaris_runtime::{
    llm::models::ModelPlan, store::InitialImages,
    ConversationSearchMatchKind as RuntimeSearchMatchKind, Orchestrator, OrchestratorConfig,
    RoleClients, Store, UiConversationSearch,
};
use tokio::sync::{mpsc, OwnedSemaphorePermit};
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::app::{AppState, PendingLogin};
use crate::maintenance::Phase;
use crate::plugins::PackageUpload;

mod task_stream;
#[cfg(all(test, unix))]
mod agent_tests;
use task_stream::{build_snapshot, stream_task_updates, task_models};

pub const MAX_PRE_AUTH_TEXT_BYTES: usize = 16 * 1024;

type Outbound = (Option<u64>, ServerEvent);
type Output = mpsc::Sender<Outbound>;

enum InboundFrame {
    Text(String),
    Binary,
    OversizedPreAuth,
}

struct Reply<'a> {
    permit: mpsc::Permit<'a, Outbound>,
    correlation: u64,
}

impl Reply<'_> {
    fn send(self, event: ServerEvent) {
        self.permit.send((Some(self.correlation), event));
    }

    fn ok(self) {
        let correlation = self.correlation;
        self.send(ServerEvent::Ok { correlation });
    }

    fn error(self, error: impl std::fmt::Display) {
        let correlation = self.correlation;
        self.send(ServerEvent::Err { correlation, message: error.to_string() });
    }
}

pub async fn handle_ws(ws: WebSocket, state: AppState) {
    handle_ws_with_permit(ws, state, None).await;
}

pub async fn handle_ws_with_permit(
    ws: WebSocket,
    state: AppState,
    pre_auth_permit: Option<OwnedSemaphorePermit>,
) {
    let write_timeout = Duration::from_secs(state.store.tuning().client_write_secs.into());
    let (mut sender, mut receiver) = ws.split();
    // At most one encoded frame per direction. Snapshot frames can carry images.
    let (in_tx, in_rx) = mpsc::channel::<InboundFrame>(1);
    let (raw_out_tx, mut raw_out_rx) = mpsc::channel::<String>(1);
    let authed_flag = Arc::new(AtomicBool::new(false));
    let reader_authed = authed_flag.clone();

    let writer = tokio::spawn(async move {
        while let Some(text) = raw_out_rx.recv().await {
            if !matches!(tokio::time::timeout(write_timeout, sender.send(Message::Text(text))).await, Ok(Ok(()))) {
                return;
            }
        }
        let _ = tokio::time::timeout(write_timeout, sender.close()).await;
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
                    if !reader_authed.load(Ordering::Acquire) && t.len() > MAX_PRE_AUTH_TEXT_BYTES {
                        let _ = in_tx.send(InboundFrame::OversizedPreAuth).await;
                        break;
                    }
                    if in_tx.send(InboundFrame::Text(t)).await.is_err() {
                        break;
                    }
                }
                Message::Binary(_) => {
                    if !reader_authed.load(Ordering::Acquire) {
                        let _ = in_tx.send(InboundFrame::Binary).await;
                        break;
                    }
                }
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Close(_) => break,
            }
        }
    });

    handle_inbound_connection(in_rx, raw_out_tx, state, "ws", authed_flag, pre_auth_permit).await;
    reader.abort();
    let _ = writer.await;
}

/// Handles authenticated protocol frames shared by the registered transports.
pub async fn handle_text_connection(
    mut receiver: mpsc::Receiver<String>,
    raw_out_tx: mpsc::Sender<String>,
    state: AppState,
    label: &'static str,
) {
    let (in_tx, in_rx) = mpsc::channel::<InboundFrame>(1);
    let pump = tokio::spawn(async move {
        while let Some(text) = receiver.recv().await {
            if in_tx.send(InboundFrame::Text(text)).await.is_err() {
                break;
            }
        }
    });
    let authed_flag = Arc::new(AtomicBool::new(false));
    handle_inbound_connection(in_rx, raw_out_tx, state, label, authed_flag, None).await;
    pump.abort();
}

async fn handle_inbound_connection(
    mut receiver: mpsc::Receiver<InboundFrame>,
    raw_out_tx: mpsc::Sender<String>,
    state: AppState,
    label: &'static str,
    authed_flag: Arc<AtomicBool>,
    mut pre_auth_permit: Option<OwnedSemaphorePermit>,
) {
    let conn_started = Instant::now();

    let mut provider_requests = tokio::task::JoinSet::new();
    let mut git_requests = tokio::task::JoinSet::new();
    let tuning = state.store.tuning();
    let write_timeout = Duration::from_secs(tuning.client_write_secs.into());
    let hello_timeout = Duration::from_secs(tuning.client_hello_secs.into());
    let hello_deadline = tokio::time::Instant::now() + hello_timeout;
    let (out_tx, mut out_rx) = mpsc::channel::<Outbound>(tuning.client_event_queue as usize);
    let writer = tokio::spawn(async move {
        let mut seq = 0;
        while let Some((correlation, payload)) = tokio::select! {
            _ = raw_out_tx.closed() => None,
            frame = out_rx.recv() => frame,
        } {
            let frame = Frame {
                seq,
                correlation,
                payload,
            };
            let text = match serde_json::to_string(&frame) {
                Ok(s) => s,
                Err(e) => {
                    warn!("ws encode failed: {e}");
                    break;
                }
            };
            if raw_out_tx.send_timeout(text, write_timeout).await.is_err() {
                break;
            }
            seq += 1;
        }
    });

    // Abort a forwarder on unsubscribe or when the connection closes.
    let mut task_subs: HashMap<TaskId, JoinHandle<()>> = HashMap::new();
    let mut authed = false;

    // Global broadcast pump (started after Hello accepted).
    let mut global_pump: Option<JoinHandle<()>> = None;
    let mut package_upload: Option<PackageUpload> = None;

    let mut closing = state.pool.maintenance.closing();
    while let Some(inbound) = tokio::select! {
        biased;
        _ = closing.wait_for(|closing| *closing) => None,
        _ = out_tx.closed() => None,
        inbound = async { if authed {
        receiver.recv().await
    } else {
        match tokio::time::timeout_at(hello_deadline, receiver.recv()).await {
            Ok(msg) => msg,
            Err(_) => {
                state.pool.pre_auth.record_failure();
                let _ = out_tx.send((
                    None,
                    ServerEvent::HelloRejected {
                        reason: "hello timeout".into(),
                    },
                )).await;
                None
            }
        }
    } } => inbound,
    } {
        // Apply backpressure before command execution, never while holding a
        // task admission guard or the login mutex.
        let Ok(permit) = out_tx.reserve().await else { break };
        let text = match inbound {
            InboundFrame::Binary => {
                if !authed {
                    state.pool.pre_auth.record_failure();
                    Reply { permit, correlation: 0 }.send(ServerEvent::HelloRejected {
                        reason: "binary frames are not allowed before hello".into(),
                    });
                    break;
                }
                continue;
            }
            InboundFrame::OversizedPreAuth => {
                state.pool.pre_auth.record_failure();
                Reply { permit, correlation: 0 }.send(ServerEvent::HelloRejected {
                    reason: format!(
                        "pre-auth frame exceeds {} byte limit",
                        MAX_PRE_AUTH_TEXT_BYTES
                    ),
                });
                break;
            }
            InboundFrame::Text(t) => {
                if !authed && t.len() > MAX_PRE_AUTH_TEXT_BYTES {
                    state.pool.pre_auth.record_failure();
                    Reply { permit, correlation: 0 }.send(ServerEvent::HelloRejected {
                        reason: format!(
                            "pre-auth frame exceeds {} byte limit",
                            MAX_PRE_AUTH_TEXT_BYTES
                        ),
                    });
                    break;
                }
                t
            }
        };
        let frame: Frame<Command> = match serde_json::from_str(&text) {
            Ok(f) => f,
            Err(e) => {
                Reply { permit, correlation: 0 }.error(format_args!("decode error: {e}"));
                if !authed {
                    state.pool.pre_auth.record_failure();
                    break;
                }
                continue;
            }
        };
        let correlation = frame.seq;
        let reply = Reply { permit, correlation };

        if !authed {
            match frame.payload {
                Command::Hello {
                    token,
                    protocol_version,
                    client_kind,
                    ..
                } => {
                    if !constant_time_eq(&token, &state.token) {
                        state.pool.pre_auth.record_failure();
                        reply.send(ServerEvent::HelloRejected {
                            reason: "invalid token".into(),
                        });
                        break;
                    }
                    if protocol_version != PROTOCOL_VERSION {
                        state.pool.pre_auth.record_failure();
                        reply.send(ServerEvent::HelloRejected {
                            reason: format!(
                                "protocol version mismatch: expected {PROTOCOL_VERSION}"
                            ),
                        });
                        break;
                    }
                    info!("client authed: kind={:?}", client_kind);
                    authed = true;
                    authed_flag.store(true, Ordering::Release);
                    state.pool.pre_auth.record_success();
                    pre_auth_permit.take();
                    reply.send(ServerEvent::HelloAccepted {
                        server_version: state.server_version.clone(),
                        server_id: state.server_id,
                    });
                    // Start pumping global broadcasts to this client.
                    let mut grx = state.global_tx.subscribe();
                    let mut metadata = state.store.subscribe_task_metadata();
                    if *state.pool.maintenance.admission().await != Phase::Open {
                        let _ = out_tx.send((None, ServerEvent::UpdateStatus { updating: true })).await;
                    }
                    let out2 = out_tx.clone();
                    let pool = state.pool.clone();
                    global_pump = Some(tokio::spawn(async move {
                        loop {
                            let event = tokio::select! {
                                result = grx.recv() => match result {
                                    Ok(event) => event,
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                        grx = grx.resubscribe();
                                        ServerEvent::RefreshState {
                                            updating: *pool.maintenance.admission().await != Phase::Open,
                                        }
                                    }
                                    Err(_) => break,
                                },
                                result = metadata.recv() => match result {
                                    Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => ServerEvent::TasksChanged,
                                    Err(_) => break,
                                }
                            };
                            if out2.send((None, event)).await.is_err() { break; }
                        }
                    }));
                    continue;
                }
                _ => {
                    state.pool.pre_auth.record_failure();
                    reply.send(ServerEvent::HelloRejected {
                        reason: "first frame must be Hello".into(),
                    });
                    break;
                }
            }
        }

        match frame.payload {
            Command::Hello { .. } => {
                reply.error("already authed");
            }
            Command::Ping => {
                reply.send(ServerEvent::Pong);
            }
            Command::ListProjectTodos { workspace } => {
                match state.store.project_todos(&workspace).await {
                    Ok(todos) => reply.send(ServerEvent::ProjectTodos { todos }),
                    Err(error) => reply.error(error),
                }
            }
            Command::CreateProjectTodo { todo } => {
                match state.store.create_project_todo(todo).await {
                    Ok(todo) => reply.send(ServerEvent::ProjectTodoSaved { todo }),
                    Err(error) => reply.error(error),
                }
            }
            Command::UpdateProjectTodo { id, title, description, closed } => {
                match state.store.update_project_todo(id, title, description, closed).await {
                    Ok(todo) => reply.send(ServerEvent::ProjectTodoSaved { todo }),
                    Err(error) => reply.error(error),
                }
            }
            Command::StartProjectTodo { id, request_id } => {
                let result = async {
                    let signature = format!("start-project-todo:{id}");
                    if let Some(task) = state.store.submitted_task(TaskId(request_id), &signature).await? {
                        return Ok(task);
                    }
                    let todo = state.store.project_todo(id).await?;
                    anyhow::ensure!(!todo.closed, "请先重新打开待办");
                    let goal = if todo.description.is_empty() { todo.title } else { format!("{}\n\n{}", todo.title, todo.description) };
                    start_task(&state, (TaskId(request_id), &signature), goal, todo.workspace.into(), true, false, InitialImages::Pasted(&[]), None).await
                }.await;
                match result {
                    Ok(task_id) => {
                        reply.send(ServerEvent::TaskStarted { task_id });
                        state.broadcast_global(ServerEvent::TasksChanged);
                    }
                    Err(error) if error.is::<Cutover>() => break,
                    Err(error) => reply.error(error),
                }
            }
            Command::ListTasks => match build_task_list(&state.store).await {
                Ok(tasks) => {
                    reply.send(ServerEvent::TaskList { tasks });
                }
                Err(e) => reply.error(e),
            },
            Command::SearchConversations {
                query,
                workspace,
                status,
                archived,
                limit,
            } => {
                let search = UiConversationSearch {
                    query: query.clone(),
                    workspace,
                    status,
                    archived,
                    limit: limit.unwrap_or(30) as usize,
                };
                match state.store.search_ui_conversations(search).await {
                    Ok(page) => {
                        let hits = page
                            .hits
                            .into_iter()
                            .map(|hit| ConversationSearchHit {
                                task_id: hit.task_id,
                                title: hit.title,
                                workspace: hit.workspace,
                                status: hit.status,
                                archived: hit.archived,
                                updated_at: hit.updated_at,
                                match_kind: match hit.match_kind {
                                    RuntimeSearchMatchKind::Title => {
                                        ConversationSearchMatchKind::Title
                                    }
                                    RuntimeSearchMatchKind::Goal => {
                                        ConversationSearchMatchKind::Goal
                                    }
                                    RuntimeSearchMatchKind::Workspace => {
                                        ConversationSearchMatchKind::Workspace
                                    }
                                    RuntimeSearchMatchKind::Message => {
                                        ConversationSearchMatchKind::Message
                                    }
                                },
                                message_id: hit.message_id,
                                message_kind: hit.message_kind,
                                excerpt: hit.excerpt,
                                message_match_count: hit.message_match_count,
                            })
                            .collect();
                        reply.send(ServerEvent::ConversationSearchResults {
                            query,
                            hits,
                            total_matches: page.total_matches,
                            elapsed_ms: page.elapsed_ms,
                        });
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::ListPlugins => {
                let plugins = match &state.plugins {
                    Some(manager) => manager.list().await,
                    None => Vec::new(),
                };
                reply.send(ServerEvent::PluginList { plugins });
            }
            Command::GetPluginWeb { id } => match async {
                let manager = state.plugins.as_ref().ok_or_else(|| anyhow::anyhow!("插件管理未启用"))?;
                manager.web_source(&id).await
            }.await {
                Ok(source) => reply.send(ServerEvent::PluginWeb { source }),
                Err(error) => reply.error(error),
            },
            Command::BeginPluginInstall { bytes } => {
                package_upload = None;
                match PackageUpload::begin(bytes) {
                    Ok(upload) => {
                        package_upload = Some(upload);
                        reply.ok();
                    }
                    Err(error) => reply.error(error),
                }
            }
            Command::UploadPluginChunk { data } => {
                let result = package_upload.as_mut()
                    .ok_or_else(|| anyhow::anyhow!("请重新选择 ZIP 插件包"))
                    .and_then(|upload| upload.append(&data));
                match result {
                    Ok(()) => reply.ok(),
                    Err(error) => {
                        package_upload = None;
                        reply.error(error);
                    }
                }
            }
            Command::CancelPluginInstall => {
                package_upload = None;
                reply.ok();
            }
            Command::FinishPluginInstall => {
                let result = async {
                    let manager = state.plugins.as_ref().ok_or_else(|| anyhow::anyhow!("插件管理未启用"))?;
                    let file = package_upload.take()
                        .ok_or_else(|| anyhow::anyhow!("请重新选择 ZIP 插件包"))?.finish()?;
                    manager.install(file).await
                }.await;
                match result {
                    Ok((manifest, source)) => {
                        reply.send(ServerEvent::PluginInstalled { manifest, source });
                        state.broadcast_global(ServerEvent::PluginsChanged);
                        state.broadcast_global(ServerEvent::ProvidersChanged);
                    }
                    Err(error) => reply.error(format_args!("{error:#}")),
                }
            }
            command @ (Command::SetPluginEnabled { .. }
            | Command::SetPluginConfig { .. } | Command::RemovePlugin { .. }) => {
                let result = async {
                    let manager = state.plugins.as_ref().ok_or_else(|| anyhow::anyhow!("插件管理未启用"))?;
                    match command {
                        Command::SetPluginEnabled { id, enabled } => manager.set_enabled(&id, enabled).await,
                        Command::SetPluginConfig { id, config } => manager.configure_settings(&id, config).await,
                        Command::RemovePlugin { id } => manager.remove(&id).await,
                        _ => unreachable!(),
                    }
                }.await;
                match result {
                    Ok(()) => {
                        reply.ok();
                        state.broadcast_global(ServerEvent::PluginsChanged);
                        state.broadcast_global(ServerEvent::ProvidersChanged);
                    }
                    Err(error) => reply.error(error),
                }
            }
            Command::ListProviders => match build_provider_list(&state).await {
                Ok(providers) => {
                    let pending_login = state
                        .login
                        .lock()
                        .await
                        .as_ref()
                        .map(|login| login.connection.clone());
                    reply.send(ServerEvent::ProviderList {
                        providers,
                        pending_login,
                        protocols: state.models.protocols(),
                    });
                }
                Err(e) => reply.error(e),
            },
            Command::BeginAccountLogin {
                protocol,
                provider_id,
                mode,
            } => {
                let attempt_seq = state.pool.next_login_seq();
                let prev = state.login.lock().await.take();
                if let Some(prev) = prev {
                    if let Some(aid) = &prev.attempt_id {
                        if let Ok(provider) = state.models.provider(&prev.connection.protocol) {
                            let _ = provider.cancel_login(aid).await;
                        }
                    }
                    prev.task.abort();
                    let _ = prev.task.await;
                }
                let sdk_mode = mode.map(|m| match m {
                    polaris_protocol::AccountLoginMode::Browser => {
                        polaris_plugin_sdk::llm::models::AccountLoginMode::Browser
                    }
                    polaris_protocol::AccountLoginMode::Code => {
                        polaris_plugin_sdk::llm::models::AccountLoginMode::Code
                    }
                });
                let begin = async {
                    if let Some(id) = &provider_id {
                        anyhow::ensure!(
                            state.models.profile(id).await?.protocol == protocol,
                            "账号连接方式不匹配"
                        );
                    }
                    state
                        .models
                        .provider(&protocol)?
                        .begin_with_mode(provider_id, sdk_mode)
                        .await
                }
                .await;
                match begin {
                    Ok(attempt) => {
                        let attempt_id = uuid::Uuid::new_v4();
                        let url = (!attempt.url.is_empty()).then_some(attempt.url);
                        let needs_code = attempt.needs_code.then_some(true);
                        let detected_email = attempt.detected_email;
                        let worker_attempt_id = attempt.attempt_id;

                        // Re-acquire lock briefly and compare against the latest attempt sequence
                        // so a newer BeginAccountLogin or CancelAccountLogin is never overwritten.
                        let superseded = {
                            let mut login = state.login.lock().await;
                            if state.pool.current_login_seq() != attempt_seq {
                                true
                            } else {
                                let app = state.clone();
                                let finish = attempt.finish;
                                let task = tokio::spawn(async move {
                                    let result = async {
                                        let connected = finish.await?;
                                        let mut profile = connected.profile;
                                        let id = profile.id.clone();
                                        if let Some(existing) = app.store.get_provider(&id).await? {
                                            if connected.models.is_none_or(|models| {
                                                models
                                                    .iter()
                                                    .any(|model| model.id == existing.default_model)
                                            }) {
                                                profile.default_model = existing.default_model;
                                            }
                                        }
                                        app.store.put_provider(&profile).await?;
                                        app.store.invalidate_secret_cache().await;
                                        app.models.invalidate_provider(&id);
                                        if let Some(plugins) = &app.plugins {
                                            plugins.invalidate_agent_usage(&id).await;
                                        }
                                        Ok::<_, anyhow::Error>(id)
                                    }
                                    .await;
                                    let (provider_id, error) = match result {
                                        Ok(id) => (Some(id), None),
                                        Err(e) => (None, Some(e.to_string())),
                                    };
                                    let mut slot = app.login.lock().await;
                                    if slot.as_ref().is_some_and(|pending| {
                                        pending.id == attempt_id && pending.seq == attempt_seq
                                    }) {
                                        slot.take();
                                    }
                                    drop(slot);
                                    app.broadcast_global(ServerEvent::ProvidersChanged);
                                    app.broadcast_global(ServerEvent::AccountLoginFinished {
                                        provider_id,
                                        error,
                                    });
                                });
                                *login = Some(PendingLogin {
                                    id: attempt_id,
                                    seq: attempt_seq,
                                    attempt_id: worker_attempt_id.clone(),
                                    connection: PendingAccountLogin {
                                        protocol: protocol.clone(),
                                        url: url.clone(),
                                        needs_code,
                                        detected_email: detected_email.clone(),
                                    },
                                    task,
                                });
                                false
                            }
                        };

                        if superseded {
                            if let Some(aid) = &worker_attempt_id {
                                if let Ok(provider) = state.models.provider(&protocol) {
                                    let _ = provider.cancel_login(aid).await;
                                }
                            }
                            reply.error("登录请求已被更新的操作取代");
                        } else {
                            reply.send(ServerEvent::AccountLoginStarted {
                                url,
                                needs_code,
                                detected_email,
                            });
                        }
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::SubmitAccountLoginCode { code } => {
                let target = {
                    let login = state.login.lock().await;
                    login.as_ref().map(|pending| {
                        (
                            pending.connection.protocol.clone(),
                            pending.connection.needs_code,
                            pending.attempt_id.clone(),
                        )
                    })
                };
                let result = async {
                    let (protocol, needs_code, aid) =
                        target.ok_or_else(|| anyhow::anyhow!("当前没有进行中的登录请求"))?;
                    anyhow::ensure!(needs_code == Some(true), "当前登录方式不需要输入授权码");
                    let aid = aid.ok_or_else(|| anyhow::anyhow!("当前登录尝试不支持授权码"))?;
                    state
                        .models
                        .provider(&protocol)?
                        .submit_login_code(&aid, &code)
                        .await
                }
                .await;
                match result {
                    Ok(()) => reply.ok(),
                    Err(e) => reply.error(e),
                }
            }
            Command::CancelAccountLogin => {
                state.pool.next_login_seq();
                let prev = state.login.lock().await.take();
                if let Some(login) = prev {
                    if let Some(aid) = &login.attempt_id {
                        if let Ok(provider) = state.models.provider(&login.connection.protocol) {
                            let _ = provider.cancel_login(aid).await;
                        }
                    }
                    login.task.abort();
                    let _ = login.task.await;
                    state.broadcast_global(ServerEvent::ProvidersChanged);
                }
                reply.ok();
            }
            Command::SignOutAccount { provider_id } => {
                let result = async {
                    let profile = state.models.profile(&provider_id).await?;
                    state
                        .models
                        .provider(&profile.protocol)?
                        .sign_out(&provider_id)
                        .await
                }
                .await;
                match result {
                    Ok(revocation_confirmed) => {
                        state.models.invalidate_provider(&provider_id);
                        if let Some(plugins) = &state.plugins {
                            plugins.invalidate_agent_usage(&provider_id).await;
                        }
                        reply.send(ServerEvent::AccountSignedOut {
                            revocation_confirmed,
                        });
                        state.broadcast_global(ServerEvent::ProvidersChanged);
                    }
                    Err(e) => reply.error(e),
                }
            }
            command @ (Command::ListProviderModels { .. } | Command::GetAgentUsage { .. }) => {
                // Provider I/O must not reserve a response slot while waiting.
                drop(reply);
                while provider_requests.try_join_next().is_some() {}
                if provider_requests.len() >= tuning.client_provider_requests as usize {
                    provider_requests.join_next().await;
                }
                let models_service = state.models.clone();
                let plugins = state.plugins.clone();
                let out_tx = out_tx.clone();
                provider_requests.spawn(async move {
                    let result = async {
                        Ok::<_, anyhow::Error>(match command {
                            Command::ListProviderModels { provider_id } => {
                                let profile = models_service.profile(&provider_id).await?;
                                let models = models_service.model_options(&profile).await?;
                                ServerEvent::ProviderModels { provider_id, models }
                            }
                            Command::GetAgentUsage { provider_id } => {
                                let profile = models_service.profile(&provider_id).await?;
                                let manager = plugins.ok_or_else(|| anyhow::anyhow!("插件管理未启用"))?;
                                let groups = manager
                                    .agent_usage_cached(&profile, Duration::from_secs(5))
                                    .await?;
                                ServerEvent::AgentUsage { provider_id, groups }
                            }
                            _ => unreachable!(),
                        })
                    }
                    .await;
                    let Ok(permit) = out_tx.reserve().await else { return };
                    let reply = Reply { permit, correlation };
                    match result {
                        Ok(event) => reply.send(event),
                        Err(e) => reply.error(e),
                    }
                });
            }
            Command::SetPrimaryModel { provider_id, model } => {
                let result = async {
                    let profile = state.models.profile(&provider_id).await?;
                    anyhow::ensure!(
                        state
                            .models
                            .provider(&profile.protocol)?
                            .ready(&profile)
                            .await?,
                        "请先完成模型连接"
                    );
                    state.store.set_primary_model(&provider_id, &model).await?;
                    state.models.invalidate_provider(&provider_id);
                    Ok::<_, anyhow::Error>(())
                }
                .await;
                match result {
                    Ok(()) => {
                        reply.ok();
                        state.broadcast_global(ServerEvent::SettingsChanged);
                        state.broadcast_global(ServerEvent::ProvidersChanged);
                    }
                    Err(error) => reply.error(error),
                }
            }
            Command::SetTaskModel {
                task_id,
                provider_id,
                model,
                effort,
                timing,
            } => {
                let result = set_task_model(&state, task_id, &provider_id, &model, effort, timing).await;
                match result {
                    Ok(()) => {
                        reply.ok();
                        state.broadcast_global(ServerEvent::TaskModelsChanged { task_id });
                    }
                    Err(error) => reply.error(error),
                }
            }
            Command::SetIgnoreCrossServiceSwitchWarning { ignore } => {
                match state.store.set_ignore_cross_service_switch_warning(ignore).await {
                    Ok(()) => {
                        reply.ok();
                        state.broadcast_global(ServerEvent::SettingsChanged);
                    }
                    Err(error) => reply.error(error),
                }
            }
            Command::GetSettings => match state.store.load_app_settings().await {
                Ok(settings) => {
                    reply.send(ServerEvent::Settings {
                        settings: Box::new(settings),
                    });
                }
                Err(polaris_runtime::store::StoreError::Json(_)) => reply.error("设置格式错误，请在设置中恢复默认设置。"),
                Err(e) => reply.error(e),
            },
            Command::GetModelBehaviorProfiles { workspace } => {
                match state.store.behavior_profile_snapshot(workspace.as_deref()).await {
                    Ok(snapshot) => {
                        reply.send(ServerEvent::ModelBehaviorProfiles {
                            snapshot: Box::new(snapshot),
                        });
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::ApplyProfileCalibration {
                scope,
                overrides,
                reason,
            } => match state.store.apply_calibration(scope, overrides, reason).await {
                Ok(revision) => match state.store.behavior_profile_snapshot(None).await {
                    Ok(snapshot) => {
                        state.broadcast_global(ServerEvent::SettingsChanged);
                        reply.send(ServerEvent::ProfileCalibrationUpdated {
                            revision: Box::new(revision),
                            snapshot: Box::new(snapshot),
                        });
                    }
                    Err(e) => reply.error(e),
                },
                Err(e) => reply.error(e),
            },
            Command::RollbackProfileCalibration {
                revision_id,
                reason,
            } => match state.store.rollback_calibration(&revision_id, reason).await {
                Ok(revision) => match state.store.behavior_profile_snapshot(None).await {
                    Ok(snapshot) => {
                        state.broadcast_global(ServerEvent::SettingsChanged);
                        reply.send(ServerEvent::ProfileCalibrationUpdated {
                            revision: Box::new(revision),
                            snapshot: Box::new(snapshot),
                        });
                    }
                    Err(e) => reply.error(e),
                },
                Err(e) => reply.error(e),
            },
            Command::RestoreDefaultSettings => {
                let settings = AppSettings::default();
                match state.store.save_app_settings(&settings).await {
                    Ok(()) => {
                        reply.send(ServerEvent::Settings {
                            settings: Box::new(settings),
                        });
                        state.broadcast_global(ServerEvent::SettingsChanged);
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::GetTaskSnapshot { task_id } => {
                match build_snapshot(&state, task_id).await {
                    Ok((ev, _)) => {
                        reply.send(ev);
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::GetTaskModels { task_id } => {
                match task_models(&state.store, task_id).await {
                    Ok((models, pending_model_switch)) => {
                        reply.send(ServerEvent::TaskModels {
                            task_id,
                            models,
                            pending_model_switch,
                        });
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::GetTaskUsage { task_id, before } => {
                match state.store.model_usage_page(task_id, before).await {
                    Ok((receipts, next_before)) => {
                        reply.send(ServerEvent::TaskUsage { task_id, receipts, next_before });
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::GetTaskChat {
                task_id,
                after_seq,
                pending,
            } => match state.store.chat_since(task_id, after_seq, &pending).await {
                Ok(messages) => {
                    reply.send(ServerEvent::TaskChat { task_id, messages });
                }
                Err(e) => reply.error(e),
            },
            Command::GetArtifactChunk { task_id, artifact_id, offset } => {
                match state.store.artifact_chunk(task_id, artifact_id, offset).await {
                    Ok((data, eof)) => reply.send(ServerEvent::ArtifactChunk { task_id, artifact_id, offset, data, eof }),
                    Err(error) => reply.error(error),
                }
            }
            Command::ResolveGitCommits { workspace, hashes } => {
                while git_requests.try_join_next().is_some() {}
                if git_requests.len() >= 4 {
                    reply.send(ServerEvent::GitCommitsResolved {
                        workspace,
                        commits: BTreeMap::new(),
                    });
                    continue;
                }
                drop(reply);
                let cache = state.git_commits.clone();
                let store = state.store.clone();
                let out_tx = out_tx.clone();
                git_requests.spawn(async move {
                    let commits = if is_known_task_workspace(&store, &workspace).await {
                        cache.resolve(&workspace, hashes).await
                    } else {
                        BTreeMap::new()
                    };
                    let Ok(permit) = out_tx.reserve().await else { return };
                    let reply = Reply { permit, correlation };
                    reply.send(ServerEvent::GitCommitsResolved { workspace, commits });
                });
            }
            Command::SubscribeTask { task_id } => {
                if let Some(prev) = task_subs.remove(&task_id) { prev.abort(); }
                let updates = state.store.subscribe_updates();
                let (snapshot, projection) = match build_snapshot(&state, task_id).await {
                    Ok(value) => value,
                    Err(error) => {
                        reply.error(error);
                        continue;
                    }
                };
                reply.send(snapshot);
                let app = state.clone();
                let out = out_tx.clone();
                task_subs.insert(task_id, tokio::spawn(async move {
                    if let Err(error) = stream_task_updates(app, out, task_id, projection, updates).await {
                        warn!(%task_id, "task subscription failed: {error}");
                    }
                }));
            }
            Command::UnsubscribeTask { task_id } => {
                if let Some(h) = task_subs.remove(&task_id) {
                    h.abort();
                }
                reply.ok();
            }
            mut command @ (Command::StartTask { .. } | Command::RetryTask { .. } | Command::ResumeTask { .. }) => {
                let (images, files) = match &mut command {
                    Command::StartTask { images, files, .. } => (images.take(), files.take()),
                    _ => (None, None),
                };
                let signature = serde_json::to_string(&command).expect("serializable task request");
                let result = match command {
                    Command::StartTask { request_id, goal, workspace, use_memory, temporary, reasoning, .. } => {
                        start_task_with_autonomous(
                            &state,
                            (TaskId(request_id), &signature),
                            goal,
                            workspace,
                            use_memory,
                            temporary,
                            InitialImages::Pasted(images.as_deref().unwrap_or_default()),
                            files.as_deref().unwrap_or_default(),
                            reasoning,
                            None,
                        ).await
                    }
                    Command::RetryTask { request_id, task_id } => {
                        retry_task(&state, (TaskId(request_id), &signature), task_id).await
                    }
                    Command::ResumeTask { request_id, task_id } => {
                        resume_task(&state, (TaskId(request_id), &signature), task_id).await
                    }
                    _ => unreachable!(),
                };
                match result {
                    Ok(task_id) => {
                        reply.send(ServerEvent::TaskStarted { task_id });
                        state.broadcast_global(ServerEvent::TasksChanged);
                    }
                    Err(error) if error.is::<Cutover>() => break,
                    Err(error) => reply.error(error),
                }
            }
            Command::StopTask { task_id } => {
                match stop_task_tree(&state, task_id).await {
                    Ok(()) => reply.ok(),
                    Err(error) => reply.error(error),
                }
            }
            Command::StopAgent { task_id, agent_id } => {
                let requested = state.pool.get(task_id).await.is_some_and(|cancel| cancel.stop_agent(agent_id));
                if requested {
                    reply.ok();
                } else {
                    reply.error("无法请求停止此成员，请查看任务和成员的当前状态");
                }
            }
            Command::MarkTaskRead { task_id, revision } => {
                match state.store.mark_task_read(task_id, revision).await {
                    Ok(()) => reply.ok(),
                    Err(error) => reply.error(error),
                }
            }
            Command::SetTaskArchived { task_id, archived } => {
                match state.store.set_task_archived(task_id, archived).await {
                    Ok(()) => reply.ok(),
                    Err(error) => reply.error(error),
                }
            }
            Command::RenameTask { task_id, title } => {
                match state.store.rename_task(task_id, &title).await {
                    Ok(_) => reply.ok(),
                    Err(error) => reply.error(error),
                }
            }
            Command::SetTaskPinned { task_id, pinned } => {
                match state.store.set_task_pinned(task_id, pinned).await {
                    Ok(()) => reply.ok(),
                    Err(error) => reply.error(error),
                }
            }
            Command::SetTaskLongTerm {
                task_id,
                enabled,
                focus,
            } => {
                let clean_focus = match focus {
                    Some(raw) => Some(state.store.redact(&raw).await),
                    None => None,
                };
                match state
                    .store
                    .set_task_long_term(task_id, enabled, clean_focus.as_deref())
                    .await
                {
                    Ok(_) => reply.ok(),
                    Err(error) => reply.error(error),
                }
            }
            Command::DeleteTask { task_id } => {
                let result = async {
                    let lock = state.pool.chat_lock(task_id).await;
                    let _guard = lock.try_lock().map_err(|_| anyhow::anyhow!("此对话仍在运行或回复，结束后即可移除"))?;
                    let agent_sessions = state.store.task_agent_sessions(task_id).await?;
                    state.store.delete_task(task_id).await?;
                    Ok::<_, anyhow::Error>(agent_sessions)
                }.await;
                match result {
                    Ok(agent_sessions) => {
                        state.pool.remove(task_id).await;
                        if let Some(sub) = task_subs.remove(&task_id) {
                            sub.abort();
                        }
                        if let Some(plugins) = &state.plugins {
                            plugins.forget_agent_sessions(&agent_sessions).await;
                        }
                        reply.ok();
                        state.broadcast_global(ServerEvent::TasksChanged);
                    }
                    Err(error) => reply.error(error),
                }
            }
            Command::SendMessage {
                task_id,
                message_id,
                content,
                recipients,
                broadcast,
                confirmation,
                private,
                quote,
                images,
                files,
            } => {
                let admission = state.pool.maintenance.admission().await;
                if *admission != Phase::Open {
                    reply.error("Polaris 正在更新，请在更新完成后发送消息");
                    continue;
                }
                let targets_root = if !private.unwrap_or(false) || broadcast || recipients.is_empty() {
                    true
                } else {
                    state
                        .store
                        .agents(task_id)
                        .await
                        .ok()
                        .and_then(|nodes| {
                            nodes
                                .into_iter()
                                .find(|node| {
                                    node.role == polaris_core::AgentRole::Assistant
                                        && node.parent_id.is_none()
                                })
                                .map(|root| recipients.contains(&root.id))
                        })
                        .unwrap_or(false)
                };
                let result = state.store.submit_user_message(polaris_runtime::chat::UserMessage {
                    task: task_id,
                    id: message_id,
                    content,
                    recipients,
                    broadcast,
                    confirmation: confirmation.as_deref(),
                    private: private.unwrap_or(false),
                    quote,
                    images: images.unwrap_or_default(),
                    files: files.unwrap_or_default(),
                }).await;
                match result {
                    Ok(_) => {
                        if targets_root
                            && state
                                .store
                                .arm_task_pending_model_switch(task_id)
                                .await
                                .unwrap_or(false)
                        {
                            state.broadcast_global(ServerEvent::TaskModelsChanged { task_id });
                        }
                        reply.ok();
                        dispatch_chat(state.clone(), task_id);
                    }
                    Err(error) => reply.error(error),
                }
            }
            Command::GetMemories { history_limit, workspace } => {
                match state.memory.snapshot_page(workspace.as_deref(), None, history_limit).await {
                    Ok(snapshot) => {
                        reply.send(ServerEvent::MemorySnapshot { snapshot });
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::GetMemoryHistory { memory_id, history_limit } => {
                match state.store.memory_history(&memory_id, Some(history_limit)).await {
                    Ok((revisions, evidence)) => {
                        reply.send(ServerEvent::MemoryHistory {
                        memory_id, revisions, evidence,
                    });
                    }
                    Err(e) => reply.error(e),
                }
            }
            command @ (Command::SaveMemory { .. }
                | Command::RestoreMemory { .. }
                | Command::UndoMemoryChange { .. }) => {
                let store = &state.store;
                let result = match command {
                    Command::SaveMemory { record, expected_version, reason } =>
                        store.memory_commit(*record, expected_version, "user", &reason).await,
                    Command::RestoreMemory { memory_id, revision, expected_version } =>
                        store.memory_restore(&memory_id, revision, expected_version).await,
                    Command::UndoMemoryChange { change_id, expected_version } =>
                        store.memory_undo(&change_id, expected_version).await,
                    _ => unreachable!(),
                };
                match result {
                    Ok(change) => {
                        reply.send(ServerEvent::MemorySaved {
                        record: Box::new(change.after),
                    });
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::MemoryFeedback {
                usage_id,
                memory_id,
                kind,
                note,
            } => match state
                .store
                .memory_usage_feedback(&usage_id, &memory_id, &kind, &note)
                .await
            {
                Ok(_) => {
                    reply.ok();
                }
                Err(e) => reply.error(e),
            },
            Command::SetTaskMemory { task_id, enabled } => {
                match state.store.set_memory_task_enabled(task_id, enabled).await {
                    Ok(_) => {
                        reply.ok();
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::RetryMemoryJob { job_id } => match state.store.memory_retry_job(&job_id).await
            {
                Ok(_) => {
                    reply.ok();
                }
                Err(e) => reply.error(e),
            },
            Command::GetAutonomousSnapshot => {
                match crate::autonomous::build_autonomous_snapshot(&state).await {
                    Ok(snapshot) => {
                        reply.send(ServerEvent::AutonomousSnapshot {
                            snapshot: Box::new(snapshot),
                        });
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::StartAutonomousOnboarding {
                request_id,
                workspace,
                initial_message,
            } => {
                match crate::autonomous::start_autonomous_onboarding(
                    &state,
                    request_id,
                    workspace,
                    initial_message,
                )
                .await
                {
                    Ok(task_id) => {
                        reply.send(ServerEvent::TaskStarted { task_id });
                        state.broadcast_global(ServerEvent::TasksChanged);
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                    }
                    Err(error) if error.is::<Cutover>() => break,
                    Err(error) => reply.error(error),
                }
            }
            Command::DismissAutonomousOnboarding => {
                match state
                    .store
                    .update_autonomous_settings(polaris_runtime::autonomous::AutonomousSettingsPatch {
                        onboarding_dismissed: Some(true),
                        ..Default::default()
                    })
                    .await
                {
                    Ok(_) => {
                        reply.ok();
                        state.broadcast_global(ServerEvent::SettingsChanged);
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::SetAutonomousLaunchpadStyle { style } => {
                match state
                    .store
                    .update_autonomous_settings(polaris_runtime::autonomous::AutonomousSettingsPatch {
                        launchpad_style: Some(style),
                        ..Default::default()
                    })
                    .await
                {
                    Ok(_) => {
                        reply.ok();
                        state.broadcast_global(ServerEvent::SettingsChanged);
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::ActOnAutonomousItem {
                id,
                action,
                note,
                request_id,
            } => {
                match crate::autonomous::act_on_autonomous_item(
                    &state, id, action, note, request_id,
                )
                .await
                {
                    Ok((item, started_task)) => {
                        if let Some(task_id) = started_task {
                            reply.send(ServerEvent::TaskStarted { task_id });
                            state.broadcast_global(ServerEvent::AutonomousItemUpdated {
                                item: Box::new(item),
                            });
                            state.broadcast_global(ServerEvent::TasksChanged);
                            state.broadcast_global(ServerEvent::AutonomousChanged);
                        } else {
                            reply.send(ServerEvent::AutonomousItemUpdated {
                                item: Box::new(item),
                            });
                            if action == polaris_core::AutonomousFeedbackKind::Accept {
                                state.broadcast_global(ServerEvent::TasksChanged);
                            }
                            state.broadcast_global(ServerEvent::AutonomousChanged);
                        }
                    }
                    Err(error) if error.is::<Cutover>() => break,
                    Err(error) => reply.error(error),
                }
            }
            Command::ResolveAutonomousItem {
                id,
                reason,
                evidence,
                commit_sha,
                superseded_by_task_id,
            } => {
                match crate::autonomous::resolve_autonomous_item(
                    &state,
                    id,
                    reason,
                    evidence,
                    commit_sha,
                    superseded_by_task_id,
                )
                .await
                {
                    Ok(item) => {
                        reply.send(ServerEvent::AutonomousItemUpdated {
                            item: Box::new(item),
                        });
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                    }
                    Err(error) if error.is::<Cutover>() => break,
                    Err(error) => reply.error(error),
                }
            }
            Command::TriggerAutonomousCycle => {
                let service = crate::autonomous::AutonomousService::new(state.clone());
                match service.run_cycle_with_options(true).await {
                    Ok(decision) if decision.should_act => {
                        reply.ok();
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                    }
                    Ok(decision) => {
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                        reply.error(crate::autonomous::explain_autonomous_skip_reason(
                            &decision.reason,
                        ));
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::RetryPendingIntegrations { task_ids } => {
                let admission = state.pool.maintenance.admission().await;
                if *admission == Phase::Closing {
                    break;
                }
                if *admission != Phase::Open {
                    reply.error("服务正在更新，暂时无法签名合入");
                    continue;
                }
                drop(admission);
                match state.store.queue_pending_signing_retries(&task_ids).await {
                    Ok(queued) => {
                        let queued_ids: Vec<TaskId> =
                            queued.iter().map(|(task_id, _)| *task_id).collect();
                        let mut notified_repos = std::collections::HashSet::new();
                        for (task_id, repo_root) in queued {
                            if notified_repos.insert(repo_root) {
                                state.store.notify_worktree_pending_if_present(task_id).await;
                            }
                        }
                        reply.send(ServerEvent::PendingIntegrationsQueued {
                            task_ids: queued_ids,
                        });
                        state.broadcast_global(ServerEvent::TasksChanged);
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                    }
                    Err(error) => reply.error(error),
                }
            }
            Command::UpsertProvider(profile) => match async {
                if let Some(url) = &profile.model_catalog_url {
                    polaris_api_models::catalog::validate_url(&profile.endpoint, url)?;
                }
                state.models.provider(&profile.protocol)?;
                state.store.put_provider(&profile).await?;
                state.models.invalidate_provider(&profile.id);
                Ok::<_, anyhow::Error>(())
            }
            .await
            {
                Ok(()) => {
                    reply.ok();
                    state.broadcast_global(ServerEvent::ProvidersChanged);
                }
                Err(e) => reply.error(e),
            },
            Command::DeleteProvider { id } => {
                let result = async {
                    let profile = state.store.get_provider(&id).await?;
                    let confirmed =
                        match profile.and_then(|p| state.models.provider(&p.protocol).ok()) {
                            Some(plugin) => plugin.forget(&id).await?,
                            None => None,
                        };
                    state.store.delete_provider(&id).await?;
                    state.models.invalidate_provider(&id);
                    if let Some(plugins) = &state.plugins {
                        plugins.invalidate_agent_usage(&id).await;
                    }
                    Ok::<_, anyhow::Error>(confirmed)
                }
                .await;
                match result {
                    Ok(confirmed) => {
                        let event = match confirmed {
                            Some(revocation_confirmed) => ServerEvent::AccountSignedOut {
                                revocation_confirmed,
                            },
                            None => ServerEvent::Ok { correlation },
                        };
                        reply.send(event);
                        state.broadcast_global(ServerEvent::ProvidersChanged);
                        state.broadcast_global(ServerEvent::SettingsChanged);
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::SaveSettings(settings) => {
                match state.store.save_app_settings(&settings).await {
                    Ok(()) => {
                        reply.ok();
                        state.broadcast_global(ServerEvent::SettingsChanged);
                        state.broadcast_global(ServerEvent::AutonomousChanged);
                    }
                    Err(e) => reply.error(e),
                }
            }
            Command::SetApiKey { provider_id, key } => {
                let result = async {
                    let profile = state.models.profile(&provider_id).await?;
                    state
                        .models
                        .provider(&profile.protocol)?
                        .set_api_key(&profile, &key)
                }
                .await;
                match result {
                    Ok(()) => {
                        state.store.invalidate_secret_cache().await;
                        state.models.invalidate_provider(&provider_id);
                        reply.ok();
                        state.broadcast_global(ServerEvent::ProvidersChanged);
                    }
                    Err(e) => reply.error(e),
                }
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
    provider_requests.shutdown().await;
    git_requests.shutdown().await;
    drop(out_tx);
    let _ = writer.await;
    info!(
        "{label} connection closed after {:?}",
        conn_started.elapsed()
    );
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let max = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ba ^ bb);
    }
    diff == 0
}

async fn is_known_task_workspace(store: &Store, workspace: &str) -> bool {
    let requested = workspace.trim();
    if requested.is_empty() {
        return false;
    }
    let Ok(tasks) = store.list_tasks().await else {
        return false;
    };
    if tasks.iter().any(|(_, ws)| ws.trim() == requested) {
        return true;
    }
    let Ok(req_canon) = tokio::fs::canonicalize(requested).await else {
        return false;
    };
    for (_, ws) in tasks {
        let trimmed = ws.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(known_canon) = tokio::fs::canonicalize(trimmed).await {
            if known_canon == req_canon {
                return true;
            }
        }
    }
    false
}

async fn build_task_list(store: &Store) -> anyhow::Result<Vec<TaskRow>> {
    Ok(store
        .list_task_summaries()
        .await?
        .into_iter()
        .map(|row| TaskRow {
            id: row.id,
            temporary: row.temporary,
            autonomous: row.autonomous,
            autonomous_background: row.autonomous_background,
            archived_at: row.archived_at,
            pinned_at: row.pinned_at,
            long_term: row.long_term,
            unread: row.unread,
            owner: row.owner,
            title: row.title,
            goal_text: row.goal_text,
            status: row.status,
            workspace: row.workspace,
            updated_at: row.updated_at,
        })
        .collect())
}

async fn build_provider_list(state: &AppState) -> anyhow::Result<Vec<ProviderListItem>> {
    let mut result = Vec::new();
    for profile in state.store.list_providers().await? {
        let Ok(plugin) = state.models.provider(&profile.protocol) else {
            continue;
        };
        let (account, ready) = tokio::try_join!(
            plugin.account(&profile.id),
            plugin.ready(&profile),
        )?;
        let has_key = plugin.has_api_key(&profile)?;
        result.push(ProviderListItem {
            profile,
            has_key,
            ready,
            account,
        });
    }
    Ok(result)
}

pub(crate) async fn has_ready_provider(state: &AppState) -> anyhow::Result<bool> {
    Ok(build_provider_list(state).await?.iter().any(|p| p.ready))
}

#[derive(Debug, thiserror::Error)]
#[error("server update cutover")]
struct Cutover;

async fn check_task_admission(
    state: &AppState,
    phase: &Phase,
    request_id: TaskId,
    digest: &str,
) -> anyhow::Result<Option<TaskId>> {
    if *phase == Phase::Closing {
        return Err(Cutover.into());
    }
    if let Some(task) = state.store.submitted_task_digest(request_id, digest).await? {
        return Ok(Some(task));
    }
    anyhow::ensure!(*phase == Phase::Open, "Polaris 正在更新，请在更新完成后启动任务");
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn start_task(
    state: &AppState,
    (request_id, signature): (TaskId, &str),
    goal_text: String,
    workspace: std::path::PathBuf,
    use_memory: bool,
    temporary: bool,
    images: InitialImages<'_>,
    reasoning: Option<TaskReasoning>,
) -> anyhow::Result<TaskId> {
    start_task_with_autonomous(
        state,
        (request_id, signature),
        goal_text,
        workspace,
        use_memory,
        temporary,
        images,
        &[],
        reasoning,
        None,
    )
    .await
}

pub(crate) async fn start_autonomous_task_with_options(
    state: &AppState,
    request: (TaskId, &str),
    goal_text: String,
    workspace: std::path::PathBuf,
    use_memory: bool,
    temporary: bool,
    options: polaris_runtime::autonomous::AutonomousTaskOptions<'_>,
) -> anyhow::Result<TaskId> {
    start_task_with_autonomous(
        state,
        request,
        goal_text,
        workspace,
        use_memory,
        temporary,
        InitialImages::Pasted(&[]),
        &[],
        None,
        Some(options),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn start_task_with_autonomous(
    state: &AppState,
    (request_id, signature): (TaskId, &str),
    goal_text: String,
    workspace: std::path::PathBuf,
    use_memory: bool,
    temporary: bool,
    images: InitialImages<'_>,
    files: &[polaris_core::UserFileAttachment],
    reasoning: Option<TaskReasoning>,
    autonomous: Option<polaris_runtime::autonomous::AutonomousTaskOptions<'_>>,
) -> anyhow::Result<TaskId> {
    let digest = images.digest_with_files(signature, files);
    let mut admission = state.pool.maintenance.admission().await;
    if let Some(task) = check_task_admission(state, &admission, request_id, &digest).await? {
        return Ok(task);
    }
    let selected = if let Some(reasoning) = reasoning {
        drop(admission);
        let profile = state.models.profile(&reasoning.provider_id).await?;
        if profile.default_model != reasoning.model {
            let available = state.models.model_options(&profile).await?;
            anyhow::ensure!(available.iter().any(|model| model.id == reasoning.model),
                "当前连接没有所选模型，请重新选择");
        }
        admission = state.pool.maintenance.admission().await;
        if let Some(task) = check_task_admission(state, &admission, request_id, &digest).await? {
            return Ok(task);
        }
        Some(ModelPlan {
            assistant: RoleSettings {
                reasoning_effort: None,
                profile_id: profile.id,
                model_override: reasoning.model,
            },
            reasoning_effort: reasoning.effort,
            all_roles: reasoning.all_roles,
            ..ModelPlan::default()
        })
    } else {
        None
    };
    let workspace = std::fs::canonicalize(workspace)?;
    let workspace_text = workspace.display().to_string();
    let (orchestrator, initial) = task_runner(state, workspace, use_memory, selected.as_ref(), false).await?;
    let task_id = if let Some(options) = autonomous {
        state.store.create_submitted_autonomous_task_with_options(
            request_id, &digest, goal_text, &workspace_text, use_memory, temporary, TaskStatus::Running, images, Some(&initial), options,
        ).await?
    } else {
        state.store.create_submitted_task_with_attachments(
            request_id, &digest, goal_text, &workspace_text, use_memory, temporary, TaskStatus::Running, images, files, Some(&initial),
        ).await?
    };
    state.pool.set_cancel(task_id, orchestrator.cancel_handle()).await;
    let activity = state.pool.maintenance.activity();
    drop(admission);

    let state = state.clone();
    tokio::spawn(async move {
        let _activity = activity;
        {
            let lock = state.pool.chat_lock(task_id).await;
            let _guard = lock.lock().await;
            run_task_round(&state, task_id, orchestrator, TaskRound::Prepared).await;
        }
        state.pool.prune_chat_lock(task_id).await;
        state.store.notify_worktree_pending_if_present(task_id).await;
    });

    Ok(task_id)
}

/// Resume durable requests at startup, or if a replacement could not launch.
pub async fn restore_queued_work(state: &AppState) -> anyhow::Result<()> {
    let admission = state.pool.maintenance.admission().await;
    if *admission != Phase::Open {
        return Ok(());
    }
    let tasks = state.store.queued_tasks().await?;
    for task in state.store.tasks_with_pending_chat().await? {
        dispatch_chat(state.clone(), task);
    }
    drop(admission);
    for task in tasks {
        schedule_queued_task(state.clone(), task);
    }
    Ok(())
}

async fn run_queued_task(state: &AppState, task: TaskId) {
    let result = execute_queued_task(state, task).await;
    state.pool.prune_chat_lock(task).await;
    state.store.notify_worktree_pending_if_present(task).await;
    if let Err(error) = result {
        let admission = state.pool.maintenance.admission().await;
        if *admission != Phase::Open {
            return;
        }
        warn!(%task, %error, "could not start queued task");
        let _ = state.store.finish_task_and_pending_chat(task, TaskStatus::Failed).await;
        state.broadcast_global(ServerEvent::TasksChanged);
    }
}

async fn set_task_model(
    state: &AppState,
    task_id: TaskId,
    provider_id: &str,
    model: &str,
    effort: polaris_core::ReasoningEffort,
    timing: polaris_core::ModelSwitchTiming,
) -> anyhow::Result<()> {
    let model = model.trim();
    anyhow::ensure!(!model.is_empty(), "请选择模型");
    let (task, _) = state.store.get_task(task_id).await?;
    let profile = state.models.profile(provider_id).await?;
    let provider = state.models.provider(&profile.protocol)?;
    anyhow::ensure!(provider.ready(&profile).await?, "请先完成模型连接");
    let settings = state.store.load_app_settings().await?;
    if provider.agent_only() {
        anyhow::ensure!(
            settings.task_budget.max_tokens.is_none(),
            "代理连接无法保证 token 上限。请清空任务 token 上限或选择支持该限制的连接。"
        );
    }
    let resolved_binding = RoleSettings {
        profile_id: provider_id.to_owned(),
        model_override: model.to_owned(),
        reasoning_effort: Some(effort.clone()),
    };
    let effective = state
        .models
        .binding_with_effort(&resolved_binding, &effort)
        .await?;
    if provider.agent_only() {
        anyhow::ensure!(
            effective.model.effort == effort,
            "所选模型已不提供该思考强度，请重新选择"
        );
    }
    let mut plan = match state.store.task_model_plan(task_id).await? {
        Some(plan) => plan,
        None => {
            let primary = state.models.primary(&settings).await?;
            let fresh = ModelPlan::new(&settings, &primary);
            state.store.save_task_model_plan(task_id, &fresh).await?;
            fresh
        }
    };
    if plan.is_same_assistant(provider_id, &effective.model.id, &effective.model.effort) {
        state
            .store
            .set_task_pending_model_switch(task_id, None)
            .await?;
        return Ok(());
    }
    if task.status == TaskStatus::Pending {
        let next_assistant = RoleSettings {
            profile_id: provider_id.to_owned(),
            model_override: effective.model.id.clone(),
            reasoning_effort: Some(effective.model.effort.clone()),
        };
        state
            .store
            .commit_task_assistant_model(task_id, &next_assistant, &effective.model.effort)
            .await?;
        sync_root_model_binding(state, task_id, &next_assistant).await;
        return Ok(());
    }
    let pending = polaris_core::PendingModelSwitch {
        connection_id: provider_id.to_owned(),
        model: effective.model.id,
        reasoning_effort: effective.model.effort,
        timing,
        armed: timing == polaris_core::ModelSwitchTiming::NextAgentLoop,
    };
    plan.pending_switch = Some(pending.clone());
    state
        .store
        .set_task_pending_model_switch(task_id, Some(&pending))
        .await?;
    Ok(())
}

async fn sync_root_model_binding(state: &AppState, task_id: TaskId, assistant: &RoleSettings) {
    if let Ok(agents) = state.store.agents(task_id).await {
        if let Some(mut root) = agents.into_iter().find(|node| {
            node.role == polaris_core::AgentRole::Assistant && node.parent_id.is_none()
        }) {
            if root.model_binding.as_ref() != Some(assistant) {
                root.model_binding = Some(assistant.clone());
                let _ = state.store.put_agent(&root).await;
            }
        }
    }
}

async fn execute_queued_task(state: &AppState, task: TaskId) -> anyhow::Result<()> {
    let lock = state.pool.chat_lock(task).await;
    let _chat = lock.lock().await;
    let (row, workspace) = state.store.get_task(task).await?;
    if row.status != TaskStatus::Pending {
        return Ok(());
    }
    let workspace = std::fs::canonicalize(workspace)?;
    let admission = state.pool.maintenance.admission().await;
    if *admission != Phase::Open {
        return Ok(());
    }
    let _activity = state.pool.maintenance.activity();
    drop(admission);
    let use_memory = state.store.memory_task_enabled(task).await?;
    let mut selected = state.store.task_model_plan(task).await?;
    if selected.is_none() {
        if let Some(owner) = state.store.task_owner(task).await? {
            if let Some(mut plan) = state.store.task_model_plan(owner.task_id).await? {
                let node = state.store.agent(owner.task_id, owner.agent_id).await?;
                let role = node.model_binding.as_ref().unwrap_or_else(|| plan.role(node.role));
                if let Some(effort) = &role.reasoning_effort {
                    plan.reasoning_effort = effort.clone();
                }
                selected = Some(plan);
            }
        }
    }
    // The durable turn identity, not event count, determines whether this
    // is new work or a previously admitted round.
    let continuing = state.store.task_round(task).await?.is_some();
    anyhow::ensure!(continuing || state.store.last_event_seq(task).await? == polaris_core::EventSeq::ZERO,
        "待执行任务缺少轮次状态；请在原会话显式继续，不能按新任务启动");
    let mut effective_selected = selected.clone();
    let switched = effective_selected
        .as_mut()
        .and_then(ModelPlan::apply_pending_switch)
        .is_some();
    let (orchestrator, plan) = task_runner(state, workspace, use_memory, effective_selected.as_ref(), continuing && effective_selected.is_some()).await?;
    // Runner construction can await provider setup. Serialize the final admission
    // against a stop or service update, rather than starting a cancelled task.
    let admission = state.pool.maintenance.admission().await;
    if *admission != Phase::Open || state.store.get_task(task).await?.0.status != TaskStatus::Pending { return Ok(()); }
    state.store.save_task_model_plan(task, &plan).await?;
    if switched {
        sync_root_model_binding(state, task, &plan.assistant).await;
        state.broadcast_global(ServerEvent::TaskModelsChanged { task_id: task });
    }
    state.pool.set_cancel(task, orchestrator.cancel_handle()).await;
    state.store.set_task_status(task, TaskStatus::Running).await?;
    let round = if continuing { TaskRound::Continue } else { TaskRound::Prepared };
    drop(admission);
    run_task_round(state, task, orchestrator, round).await;
    Ok(())
}

async fn task_runner(
    state: &AppState,
    workspace: std::path::PathBuf,
    use_memory: bool,
    selected: Option<&ModelPlan>,
    reuse_model: bool,
) -> anyhow::Result<(Orchestrator, ModelPlan)> {
    let settings = state.store.load_app_settings().await?;
    let models = &state.models;
    let selected = if reuse_model {
        let plan = selected
            .filter(|plan| !plan.assistant.profile_id.is_empty() && !plan.assistant.model_override.is_empty())
            .ok_or_else(|| anyhow::anyhow!("缺少原助理模型配置，无法继续"))?;
        Some(plan)
    } else {
        selected
    };
    let primary = if let Some(plan) = selected {
        let mut profile = models.profile(&plan.assistant.profile_id).await?;
        profile.default_model.clone_from(&plan.assistant.model_override);
        profile
    } else {
        models.primary(&settings).await?
    };
    let mut initial = if let Some(saved) = selected.filter(|_| reuse_model) {
        saved.clone()
    } else {
        ModelPlan {
            executor: Default::default(),
            tech_director: Default::default(),
            quality_gate: Default::default(),
            ..ModelPlan::new(&settings, &primary)
        }
    };
    let assistant = match selected {
        Some(plan) => models.binding_with_effort(&initial.assistant, &plan.reasoning_effort).await?,
        None => models.role(&initial.assistant, &primary).await?,
    };
    let pinned = selected.is_some_and(|plan| plan.all_roles == Some(true));
    if assistant.client.agent().is_some() {
        anyhow::ensure!(settings.task_budget.max_tokens.is_none(),
            "代理连接无法保证 token 上限。请清空任务 token 上限或选择支持该限制的连接。");
    }
    if pinned || assistant.client.agent().is_some() {
        if let Some(plan) = selected {
            anyhow::ensure!(assistant.model.effort == plan.reasoning_effort,
                "所选模型已不提供该思考强度，请重新选择");
        }
    }
    initial.reasoning_effort = assistant.model.effort.clone();
    if pinned {
        initial.pin_to_assistant();
    }
    // A user can enable memory later without starting another turn. Keep
    // their task-level pin independent of the current permission to reflect.
    if !pinned && (!use_memory || !settings.memory.enabled) {
        initial.reflection = Default::default();
    }

    let preview_formats = match &state.plugins {
        Some(plugins) => plugins.preview_formats().await,
        None => Vec::new(),
    };
    let model_updates = state.global_tx.clone();
    let cfg = OrchestratorConfig {
        workspace: workspace.clone(),
        budget: settings.task_budget,
        context: settings.context.clone(),
        files: settings.files,
        preview_formats,
        max_revisions: settings.default_max_revisions,
        roles: RoleClients::dynamic(
            assistant,
            state.models.clone(),
            settings,
            primary,
            move |task_id| {
                let _ = model_updates.send(ServerEvent::TaskModelsChanged { task_id });
            },
        ),
    };

    let chat_state = state.clone();
    let orchestrator = Orchestrator::new(state.store.clone(), cfg)
        .with_memory(state.memory.clone())
        .with_tools(state.tools.clone())
        .with_update_signal(state.pool.maintenance.update_signal())
        .with_chat_dispatch(move |task_id, action| match action {
            polaris_runtime::TaskDispatch::Wake => dispatch_chat(chat_state.clone(), task_id),
            polaris_runtime::TaskDispatch::Stop => {
                let state = chat_state.clone();
                tokio::spawn(async move {
                    if let Err(error) = stop_task_tree(&state, task_id).await {
                        warn!(%task_id, %error, "could not stop owned task");
                    }
                });
            }
        });
    Ok((orchestrator, initial))
}

enum TaskRound {
    Prepared,
    Followup(TaskStatus),
    Retry,
    Continue,
}

async fn run_task_round(
    state: &AppState,
    task: TaskId,
    orchestrator: Orchestrator,
    round: TaskRound,
) {
    state.store.publish_status(task, TaskStatus::Running);
    state.broadcast_global(ServerEvent::TasksChanged);
    let result = match round {
        TaskRound::Prepared => Box::pin(orchestrator.run_prepared(task)).await,
        TaskRound::Followup(previous_status) => Box::pin(orchestrator.run_followup(task, previous_status)).await,
        TaskRound::Retry => Box::pin(orchestrator.run_retry(task)).await,
        TaskRound::Continue => Box::pin(orchestrator.run_continued(task)).await,
    };
    match result {
        Ok(report) => info!(?report.status, "task finished {}", report.task_id),
        Err(e) => {
            warn!("orchestrator failed: {e}");
            if state
                .store
                .get_task(task)
                .await
                .is_ok_and(|(task, _)| task.status == TaskStatus::Running)
            {
                let _ = state
                    .store
                    .finish_task_and_pending_chat(task, TaskStatus::Failed)
                    .await;
            }
        }
    }
    state.pool.clear_cancel(task).await;
    state.broadcast_global(ServerEvent::TasksChanged);
    if let Ok((row, _)) = state.store.get_task(task).await {
        state.store.publish_status(task, row.status);
        let awaiting_worktree = row.status == TaskStatus::Halted
            && state
                .store
                .awaiting_automatic_integration(task)
                .await
                .unwrap_or(false);
        if !awaiting_worktree {
            if row.status == TaskStatus::Halted
                && state
                    .store
                    .has_pending_signing_integration(task)
                    .await
                    .unwrap_or(false)
            {
                state.broadcast_global(ServerEvent::AutonomousChanged);
            }
            emit_task_completion_notifications(state, task, row.status).await;
        }
        // Failed/cancelled parents may not leave independent executions running.
        // A Pending round is a graceful-update handoff, not a cancellation.
        if matches!(row.status, TaskStatus::Aborted | TaskStatus::Failed) {
            let _ = stop_task_tree(state, task).await;
        }
        if matches!(
            row.status,
            TaskStatus::Succeeded | TaskStatus::Failed | TaskStatus::Aborted | TaskStatus::Halted
        ) {
            prewarm_agent_usage_after_task(state);
        }
    }
    // An update timeout may reopen admission just before this round records
    // Pending. Recheck after persisting the round, not just at the drain scan.
    if state.store.get_task(task).await.is_ok_and(|(row, _)| row.status == TaskStatus::Pending)
        && *state.pool.maintenance.admission().await == Phase::Open
    {
        schedule_queued_task(state.clone(), task);
    }
}

fn is_terminal_task_status(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Succeeded | TaskStatus::Failed | TaskStatus::Aborted | TaskStatus::Halted
    )
}

fn task_notification_title(meta: Option<&polaris_runtime::store::TaskNotificationMeta>) -> String {
    let Some(meta) = meta else {
        return String::new();
    };
    if let Some(title) = meta
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
    {
        return title.chars().take(120).collect();
    }
    let goal = meta.goal_text.trim();
    if goal.is_empty() || goal.starts_with("[AUTONOMOUS_") {
        return String::new();
    }
    goal.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect()
}

pub(crate) async fn emit_task_completion_notifications(
    state: &AppState,
    task: TaskId,
    status: TaskStatus,
) {
    if !is_terminal_task_status(status) {
        return;
    }
    if !state
        .store
        .task_owner(task)
        .await
        .is_ok_and(|owner| owner.is_none())
    {
        return;
    }
    let meta = state.store.task_notification_meta(task).await.ok().flatten();
    let is_autonomous = meta.as_ref().is_some_and(|meta| {
        meta.autonomous || meta.goal_text.trim_start().starts_with("[AUTONOMOUS_")
    });
    let title = task_notification_title(meta.as_ref());
    state.broadcast_global(ServerEvent::Alert {
        alert_id: uuid::Uuid::new_v4(),
        kind: AlertKind::TaskCompleted,
        payload: serde_json::json!({
            "task_id": task,
            "status": status,
            "title": title,
            "is_autonomous": is_autonomous,
        }),
    });
    if !is_autonomous {
        if let Ok(settings) = state.store.load_app_settings().await {
            if settings.autonomous.task_completion_webhook {
                if let Some(url) = settings.autonomous.notification_webhook_url {
                    let workspace = meta
                        .as_ref()
                        .map(|meta| meta.workspace.clone())
                        .unwrap_or_default();
                    crate::autonomous_notify::spawn_task_completion_webhook_delivery(
                        url,
                        crate::autonomous_notify::TaskCompletionNotice {
                            task_id: task,
                            status,
                            title,
                            workspace,
                        },
                    );
                }
            }
        }
    }
}

fn prewarm_agent_usage_after_task(state: &AppState) {
    let Some(plugins) = state.plugins.clone() else {
        return;
    };
    let store = state.store.clone();
    tokio::spawn(async move {
        let agent_protocols: std::collections::HashSet<String> = plugins
            .list()
            .await
            .into_iter()
            .filter(|info| {
                !info.incompatible
                    && info.enabled
                    && info.manifest.kind == polaris_protocol::PluginKind::Agent
                    && info.manifest.account.is_some()
            })
            .filter_map(|info| info.manifest.provider_protocol().map(str::to_owned))
            .collect();
        if agent_protocols.is_empty() {
            return;
        }
        let Ok(profiles) = store.list_providers().await else {
            return;
        };
        for profile in profiles {
            if agent_protocols.contains(&profile.protocol) {
                plugins.refresh_agent_usage_background(profile);
            }
        }
    });
}

// Box the dispatch boundary: run_queued_task can itself pause and schedule
// another round. The task lock and durable status prevent double execution.
fn schedule_queued_task(state: AppState, task: TaskId) {
    tokio::spawn(Box::pin(async move { run_queued_task(&state, task).await }));
}

async fn resume_task(state: &AppState, request: (TaskId, &str), task: TaskId) -> anyhow::Result<TaskId> {
    recover_task(state, request, task, true).await
}

/// Automatically resume a halted task when event-driven worktree integration
/// clears a dirty-tree blocker and encounters a real Git rebase conflict that
/// requires the assistant to resolve and re-verify in its worktree.
pub(crate) async fn spawn_auto_resume_worktree_task(
    state: &AppState,
    task: TaskId,
    chat_guard: tokio::sync::OwnedMutexGuard<()>,
) -> anyhow::Result<()> {
    let admission = state.pool.maintenance.admission().await;
    anyhow::ensure!(*admission == Phase::Open, "服务正在更新，暂时无法自动续跑");
    let (row, workspace) = state.store.get_task(task).await?;
    anyhow::ensure!(
        row.status == TaskStatus::Halted,
        "任务已不再处于等待合入暂停状态"
    );
    let workspace = std::fs::canonicalize(workspace)?;
    let use_memory = state.store.memory_task_enabled(task).await?;
    let selected = state.store.task_model_plan(task).await?;
    let (runner, plan) =
        task_runner(state, workspace, use_memory, selected.as_ref(), selected.is_some()).await?;
    if selected.is_none() {
        state.store.save_task_model_plan(task, &plan).await?;
    }
    if !state.store.resume_halted_task_for_worktree(task).await? {
        return Ok(());
    }
    state.pool.set_cancel(task, runner.cancel_handle()).await;
    let activity = state.pool.maintenance.activity();
    drop(admission);
    let state = state.clone();
    tokio::spawn(async move {
        let _activity = activity;
        {
            let _chat = chat_guard;
            run_task_round(&state, task, runner, TaskRound::Continue).await;
        }
        state.pool.prune_chat_lock(task).await;
        state.store.notify_worktree_pending_if_present(task).await;
    });
    Ok(())
}

async fn retry_task(state: &AppState, request: (TaskId, &str), task: TaskId) -> anyhow::Result<TaskId> {
    recover_task(state, request, task, false).await
}

async fn recover_task(state: &AppState, request: (TaskId, &str), task: TaskId, resume: bool) -> anyhow::Result<TaskId> {
    // Serialize admission and replay checks before trying the task lock.
    let admission = state.pool.maintenance.admission().await;
    if *admission == Phase::Closing {
        return Err(Cutover.into());
    }
    if let Some(task) = state.store.submitted_task(request.0, request.1).await? {
        return Ok(task);
    }
    anyhow::ensure!(*admission == Phase::Open, "服务正在更新，暂时无法继续执行");
    let chat_guard = state.pool.chat_lock(task).await.try_lock_owned()
        .map_err(|_| anyhow::anyhow!("任务仍在结束或回复，请稍后继续"))?;
    let (row, workspace) = state.store.get_task(task).await?;
    anyhow::ensure!(
        row.status == TaskStatus::Failed || (resume && matches!(row.status, TaskStatus::Aborted | TaskStatus::Halted)),
        if resume { "只能继续已暂停、停止或失败的任务" } else { "只能重试失败的任务" }
    );
    if resume && row.status == TaskStatus::Halted
        && state.store.has_pending_worktree_integration(task).await?
    {
        let queued = state.store.retry_submitted_integration(request.0, request.1, task).await?;
        drop(chat_guard);
        state.pool.prune_chat_lock(task).await;
        if queued {
            state.store.notify_worktree_pending_if_present(task).await;
        }
        return Ok(task);
    }
    let workspace = std::fs::canonicalize(workspace)?;
    let use_memory = state.store.memory_task_enabled(task).await?;
    let mut selected = state.store.task_model_plan(task).await?;
    let switched = selected
        .as_mut()
        .and_then(ModelPlan::apply_pending_switch)
        .is_some();
    let (runner, plan) = task_runner(state, workspace, use_memory, selected.as_ref(), selected.is_some()).await?;
    let round = if resume { TaskRound::Continue } else { TaskRound::Retry };
    if !state.store.resume_submitted_task(request.0, request.1, task).await? {
        return Ok(task);
    }
    if switched {
        state
            .store
            .commit_task_assistant_model(task, &plan.assistant, &plan.reasoning_effort)
            .await?;
        sync_root_model_binding(state, task, &plan.assistant).await;
        state.broadcast_global(ServerEvent::TaskModelsChanged { task_id: task });
    }
    state.pool.set_cancel(task, runner.cancel_handle()).await;
    let activity = state.pool.maintenance.activity();
    drop(admission);
    let state = state.clone();
    tokio::spawn(async move {
        let _activity = activity;
        {
            let _chat = chat_guard;
            run_task_round(&state, task, runner, round).await;
        }
        state.pool.prune_chat_lock(task).await;
        state.store.notify_worktree_pending_if_present(task).await;
    });
    Ok(task)
}

pub fn dispatch_chat(state: AppState, task_id: TaskId) {
    tokio::spawn(async move {
        let Ok((task, _)) = state.store.get_task(task_id).await else { return; };
        if task.status == TaskStatus::Pending {
            schedule_queued_task(state, task_id);
        } else if task.status != TaskStatus::Running {
            let admission = state.pool.maintenance.admission().await;
            if *admission == Phase::Open {
                let _activity = state.pool.maintenance.activity();
                drop(admission);
                handle_followup(&state, task_id).await;
            }
        }
    });
}

/// Stop pending descendants before they can be admitted; running tasks use the
/// same cooperative cancellation path as ordinary user-created tasks.
async fn stop_task_tree(state: &AppState, task: TaskId) -> anyhow::Result<()> {
    let _admission = state.pool.maintenance.admission().await;
    for id in state.store.task_subtree(task).await? {
        let (row, _) = state.store.get_task(id).await?;
        if row.status == TaskStatus::Pending {
            state.store.finish_task_and_pending_chat(id, TaskStatus::Aborted).await?;
            state.store.publish_status(id, TaskStatus::Aborted);
        } else if row.status == TaskStatus::Running {
            if let Some(cancel) = state.pool.get(id).await { cancel.cancel(); }
        }
    }
    state.broadcast_global(ServerEvent::TasksChanged);
    Ok(())
}

async fn handle_followup(state: &AppState, task_id: TaskId) {
    let lock = state.pool.chat_lock(task_id).await;
    let _guard = lock.lock().await;
    let result = async {
        let (task, workspace) = state.store.get_task(task_id).await?;
        if matches!(task.status, TaskStatus::Running | TaskStatus::Pending) {
            return Ok(());
        }
        let root = state
            .store
            .agents(task_id)
            .await?
            .into_iter()
            .find(|node| {
                node.role == polaris_core::AgentRole::Assistant && node.parent_id.is_none()
            })
            .ok_or_else(|| anyhow::anyhow!("任务缺少助理节点"))?;
        if state.store.pending_chat(task_id, root.id).await?.is_some() {
            let workspace = std::fs::canonicalize(workspace)?;
            let use_memory = state.store.memory_task_enabled(task_id).await?;
            let mut selected = state.store.task_model_plan(task_id).await?;
            let switched = selected
                .as_mut()
                .and_then(ModelPlan::apply_pending_switch)
                .is_some();
            let (runner, plan) = task_runner(state, workspace, use_memory, selected.as_ref(), false).await?;
            state.store.save_task_model_plan(task_id, &plan).await?;
            if switched {
                sync_root_model_binding(state, task_id, &plan.assistant).await;
                state.broadcast_global(ServerEvent::TaskModelsChanged { task_id });
            }
            state.store.put_progress(task_id, 0, 0, 0, 0).await?;
            state.pool.set_cancel(task_id, runner.cancel_handle()).await;
            state.store.begin_task_round(task_id, Some(task.status)).await?;
            run_task_round(state, task_id, runner, TaskRound::Followup(task.status)).await;
        }
        respond_closed_chat(state, task_id).await
    }
    .await;
    if let Err(error) = result {
        for node in state.store.agents(task_id).await.unwrap_or_default() {
            while let Ok(Some(message)) = state.store.pending_chat(task_id, node.id).await {
                if state
                    .store
                    .finish_delivery(message.id, node.id, Some(&error.to_string()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    drop(_guard);
    drop(lock);
    state.pool.prune_chat_lock(task_id).await;
    state.store.notify_worktree_pending_if_present(task_id).await;
}

async fn respond_closed_chat(state: &AppState, task: TaskId) -> anyhow::Result<()> {
    let settings = state.store.load_app_settings().await?;
    let models = &state.models;
    let plan = match state.store.task_model_plan(task).await? {
        Some(plan) => plan,
        None => {
            let primary = models.primary(&settings).await?;
            polaris_runtime::llm::models::ModelPlan::new(&settings, &primary)
        }
    };
    for node in state.store.agents(task).await? {
        if node.role == polaris_core::AgentRole::Assistant && node.parent_id.is_none() {
            continue;
        }
        let role = node.id;
        if state.store.pending_chat(task, role).await?.is_none() {
            continue;
        }
        let planned = plan.role(node.role);
        let configured;
        let assignment = if node.role != polaris_core::AgentRole::QualityGate {
            let binding = node.model_binding.as_ref().unwrap_or(planned);
            if binding.profile_id.is_empty() { &plan.assistant } else { binding }
        } else if plan.all_roles == Some(true) {
            &plan.assistant
        } else if let Some(binding) = node.model_binding.as_ref()
            .filter(|binding| !binding.profile_id.is_empty())
            .or_else(|| (!planned.profile_id.is_empty()).then_some(planned))
        {
            binding
        } else {
            // Legacy QA nodes may not have a recorded binding. Resolve only
            // that empty slot without treating it as a message for the assistant.
            let mut role = settings.quality_gate.clone();
            if role.profile_id.is_empty() {
                role.profile_id = if plan.assistant.profile_id.is_empty() {
                    models.primary(&settings).await?.id
                } else {
                    plan.assistant.profile_id.clone()
                };
                if settings.quality_gate == RoleSettings::default() {
                    role.model_override.clone_from(&plan.assistant.model_override);
                }
            }
            configured = role;
            &configured
        };
        let selected = models.binding_with_effort(assignment, &plan.reasoning_effort).await?;
        let client = polaris_runtime::chat::persistent_reply_client(&state.store, task, role, selected.client.clone());
        while let Some(message) = state.store.pending_chat(task, role).await? {
            if *state.pool.maintenance.admission().await != Phase::Open {
                return Ok(());
            }
            state.store.mark_chat_processing(message.id, role).await?;
            // The model transport owns its idle timeout. An active reply
            // may outlive a fixed request deadline.
            match polaris_runtime::chat::respond_pending_with_context(
                &state.store, task, role, &client, &selected.model,
                polaris_runtime::chat::ReplyContext {memory:Some(&state.memory),models:Some(models),task_tokens_left:None},
            ).await {
                Ok((_, tokens)) => {
                    // A closed member chat is separate from the last execution
                    // budget, but belongs to the lifetime usage ledger.
                    let binding = RoleSettings {
                        profile_id: assignment.profile_id.clone(),
                        model_override: selected.model.id.clone(),
                        reasoning_effort: Some(selected.model.effort.clone()),
                    };
                    state.store.append_closed_chat_usage(task, &node, binding, tokens).await?;
                }
                Err(error) => {
                    let error = error.to_string();
                    state
                        .store
                        .finish_delivery(message.id, role, Some(&error))
                        .await?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) async fn roundtrip(
    tx: &mpsc::Sender<String>,
    rx: &mut mpsc::Receiver<String>,
    seq: u64,
    command: Command,
) -> ServerEvent {
    tx.send(
        serde_json::to_string(&Frame {
            seq,
            correlation: None,
            payload: command,
        })
        .unwrap(),
    )
    .await
    .unwrap();
    loop {
        let frame = receive(rx).await;
        if frame.correlation == Some(seq) {
            return frame.payload;
        }
    }
}

#[cfg(test)]
async fn receive(rx: &mut mpsc::Receiver<String>) -> Frame<ServerEvent> {
    let text = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
    serde_json::from_str(&text).unwrap()
}

#[cfg(test)]
mod memory_protocol_tests {
    use super::*;
    use polaris_core::*;
    use std::sync::Arc;
    use tokio::sync::{broadcast, mpsc};
    use uuid::Uuid;
    fn assert_recovery_request(
        request: &polaris_runtime::llm::LlmRequest,
        action: &str,
        original_goal: &str,
        activity: &str,
    ) {
        assert!(request.system.as_deref().unwrap_or_default().contains("the user's general-purpose assistant"));
        for expected in [format!("{action} the latest unfinished request").as_str(), original_goal, activity] {
            assert!(request.messages.iter().any(|m| m.content.contains(expected)),
                "missing original conversation context: {expected}");
        }
    }

    // These scenarios send one user message per turn. The execution context
    // identifies it by ID and the addressed stream carries its original body.
    fn current_followup(request: &polaris_runtime::llm::LlmRequest) -> Option<(&str, serde_json::Value)> {
        let turn = request.messages.iter().rev()
            .find(|m| m.content.contains("Previous task status:"))?;
        let mut selected = request.messages.iter()
            .filter_map(|m| m.content.strip_prefix("Messages addressed to your role:\n"))
            .flat_map(|body| serde_json::from_str::<Vec<serde_json::Value>>(body).unwrap())
            .filter(|entry| entry["sender"]["type"] == "user"
                && turn.content.contains(entry["id"].as_str().unwrap()));
        let current = selected.next().expect("the current turn must select a visible user message");
        assert!(selected.next().is_none(), "the same turn selected multiple user messages");
        let text = current["content"].as_str().unwrap();
        assert_eq!(request.messages.iter().map(|m| m.content.matches(text).count()).sum::<usize>(), 1);
        Some((&turn.content, current))
    }

    fn acceptance_input(request: &polaris_runtime::llm::LlmRequest) -> serde_json::Value {
        assert!(request.system.as_deref().unwrap_or_default().contains("independent acceptance review"));
        request.messages.iter().rev()
            .filter_map(|m| serde_json::from_str::<serde_json::Value>(&m.content).ok())
            .find(|value| value.get("check_results").is_some())
            .expect("independent review must receive actual acceptance evidence")
    }

    #[tokio::test]
    async fn project_todo_protocol_keeps_source_after_reopen_without_starting_work() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap().display().to_string();
        let db = dir.path().join("store.db");
        let store = Store::open(&db).await.unwrap();
        let task_id = store.queue_task("Source".into(), &workspace, false).await.unwrap();
        let message_id = Uuid::new_v4();
        store.send_user_message(task_id, message_id, "Record this follow-up".into(), vec![], false, None).await.unwrap();
        drop(store);
        let todo = ProjectTodo { id: Uuid::new_v4(), workspace: workspace.clone(), title: "Follow-up".into(), description: "Verify later".into(), source: Some(TodoSource { task_id, message_id: Some(message_id) }), closed: false };
        for create in [true, false] {
            let store = Arc::new(Store::open(&db).await.unwrap());
            store.put_provider(&ProviderProfile {
                id: "test".into(), name: "Test".into(), protocol: "test".into(),
                model_catalog_url: None, endpoint: String::new(), default_model: "main".into(),
            }).await.unwrap();
            let state = AppState {
                models: Arc::new(polaris_runtime::llm::models::Models::new(store.clone(), vec![Arc::new(ConversationModel::default())])),
                memory: polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into()),
                store: store.clone(), plugins: None, login: Default::default(), pool: Default::default(), git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
                global_tx: broadcast::channel(16).0, token: "token".into(),
                server_id: Uuid::new_v4(), server_version: "test".into(),
            };
            let (tx, receiver) = mpsc::channel(1);
            let (out, mut rx) = mpsc::channel(8);
            let connection = tokio::spawn(handle_text_connection(receiver, out, state, "todo-test"));
            assert!(matches!(roundtrip(&tx, &mut rx, 1, Command::Hello {
                token: "token".into(), client_id: Uuid::new_v4(),
                client_kind: polaris_protocol::ClientKind::Web, protocol_version: PROTOCOL_VERSION.into(),
            }).await, ServerEvent::HelloAccepted { .. }));
            if create {
                for seq in [2, 3] {
                    assert!(matches!(roundtrip(&tx, &mut rx, seq, Command::CreateProjectTodo { todo: todo.clone() }).await,
                        ServerEvent::ProjectTodoSaved { todo: saved } if saved == todo));
                }
            }
            assert!(matches!(roundtrip(&tx, &mut rx, 4, Command::ListProjectTodos { workspace: workspace.clone() }).await,
                ServerEvent::ProjectTodos { todos } if todos == vec![todo.clone()]));
            assert!(matches!(roundtrip(&tx, &mut rx, 5, Command::GetTaskSnapshot { task_id }).await,
                ServerEvent::TaskSnapshot { messages, .. } if messages.iter().any(|message| message.id == message_id)));
            assert_eq!(store.list_tasks().await.unwrap().len(), 1);
            assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Pending);
            if !create {
                let request_id = Uuid::new_v4();
                let command = Command::StartProjectTodo { id: todo.id, request_id };
                let ServerEvent::TaskStarted { task_id: started } =
                    roundtrip(&tx, &mut rx, 6, command.clone()).await
                else {
                    panic!("explicit start did not create a task");
                };
                assert_ne!(started, task_id);
                assert!(matches!(roundtrip(&tx, &mut rx, 7, command).await,
                    ServerEvent::TaskStarted { task_id } if task_id == started));
                assert_ne!(store.get_task(started).await.unwrap().0.status, TaskStatus::Pending);
                assert_eq!(store.list_tasks().await.unwrap().len(), 2);
                assert_eq!(store.project_todo(todo.id).await.unwrap(), todo);
            }
            drop(tx);
            connection.await.unwrap();
        }
    }

    #[tokio::test]
    async fn resolve_git_commits_over_ws_returns_subjects() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run_git = |args: &[&str]| -> String {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .expect("git should run");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        run_git(&["init"]);
        run_git(&["config", "user.name", "Polaris Test"]);
        run_git(&["config", "user.email", "test@polaris.invalid"]);
        run_git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_git(&["add", "README.md"]);
        run_git(&["commit", "-m", "feat(ui): render git commit badges"]);
        let short = run_git(&["rev-parse", "--short", "HEAD"]);
        let full = run_git(&["rev-parse", "HEAD"]);

        let store = Arc::new(Store::open(dir.path().join("polaris.db")).await.unwrap());
        let state = AppState {
            models: Arc::new(polaris_runtime::llm::models::Models::new(store.clone(), vec![])),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into()),
            store: store.clone(),
            plugins: None,
            login: Default::default(),
            pool: Default::default(),
            git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx: broadcast::channel(16).0,
            token: "token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };
        let (tx, receiver) = mpsc::channel(4);
        let (out, mut rx) = mpsc::channel(8);
        let connection = tokio::spawn(handle_text_connection(receiver, out, state, "git-commits-test"));
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                1,
                Command::Hello {
                    token: "token".into(),
                    client_id: Uuid::new_v4(),
                    client_kind: polaris_protocol::ClientKind::Web,
                    protocol_version: PROTOCOL_VERSION.into(),
                }
            )
            .await,
            ServerEvent::HelloAccepted { .. }
        ));

        // Before any task uses this workspace, ResolveGitCommits must refuse to inspect it.
        let workspace = repo.display().to_string();
        let ServerEvent::GitCommitsResolved {
            workspace: unknown_ws,
            commits: unknown_commits,
        } = roundtrip(
            &tx,
            &mut rx,
            2,
            Command::ResolveGitCommits {
                workspace: workspace.clone(),
                hashes: vec![short.clone()],
            },
        )
        .await
        else {
            panic!("expected GitCommitsResolved");
        };
        assert_eq!(unknown_ws, workspace);
        assert!(
            unknown_commits.is_empty(),
            "unknown workspace outside known tasks must not resolve git commits"
        );

        // Register a task in this workspace; now commit resolution succeeds.
        store
            .create_submitted_task(
                TaskId::new(),
                "git-ws-req",
                "inspect repo".into(),
                &workspace,
                true,
                TaskStatus::Running,
                InitialImages::Pasted(&[]),
                None,
            )
            .await
            .unwrap();

        let ServerEvent::GitCommitsResolved {
            workspace: returned_ws,
            commits,
        } = roundtrip(
            &tx,
            &mut rx,
            3,
            Command::ResolveGitCommits {
                workspace: workspace.clone(),
                hashes: vec![short.clone(), "deadbeef".into()],
            },
        )
        .await
        else {
            panic!("expected GitCommitsResolved");
        };
        assert_eq!(returned_ws, workspace);
        let summary = commits.get(&short).expect("short hash resolved");
        assert_eq!(summary.hash, full);
        assert_eq!(summary.short_hash, short);
        assert_eq!(summary.subject, "feat(ui): render git commit badges");
        assert!(!commits.contains_key("deadbeef"));

        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn pre_auth_rejects_oversized_binary_and_malformed_frames_and_disconnects() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("preauth.db")).await.unwrap());
        let state = AppState {
            models: Arc::new(polaris_runtime::llm::models::Models::new(store.clone(), vec![])),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into()),
            store,
            plugins: None,
            login: Default::default(),
            pool: Default::default(),
            git_commits: Default::default(),
            tools: polaris_runtime::ToolRegistry::new(),
            global_tx: broadcast::channel(16).0,
            token: "secret-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };

        // 1. Malformed JSON before Hello replies with Err and closes immediately.
        {
            let (tx, receiver) = mpsc::channel(4);
            let (out, mut rx) = mpsc::channel(8);
            let conn = tokio::spawn(handle_text_connection(receiver, out, state.clone(), "bad-json"));
            tx.send("{not valid json".into()).await.unwrap();
            let raw = rx.recv().await.expect("should reply with decode error");
            let frame: Frame<ServerEvent> = serde_json::from_str(&raw).unwrap();
            assert!(matches!(frame.payload, ServerEvent::Err { .. }));
            // Connection closes without waiting for tx drop or hello timeout.
            tokio::time::timeout(Duration::from_secs(1), conn)
                .await
                .expect("pre-auth malformed json must disconnect immediately")
                .unwrap();
            assert!(matches!(
                state.pool.pre_auth.try_acquire(),
                Err(crate::runtime_pool::PreAuthReject::Backoff(_))
            ));
            state.pool.pre_auth.record_success();
        }

        // 2. Oversized text (> 16 KiB) before Hello replies with HelloRejected and closes immediately.
        {
            let (tx, receiver) = mpsc::channel(4);
            let (out, mut rx) = mpsc::channel(8);
            let conn = tokio::spawn(handle_text_connection(receiver, out, state.clone(), "oversized"));
            tx.send("x".repeat(MAX_PRE_AUTH_TEXT_BYTES + 1)).await.unwrap();
            let raw = rx.recv().await.expect("should reply with HelloRejected");
            let frame: Frame<ServerEvent> = serde_json::from_str(&raw).unwrap();
            assert!(matches!(frame.payload, ServerEvent::HelloRejected { .. }));
            tokio::time::timeout(Duration::from_secs(1), conn)
                .await
                .expect("oversized pre-auth frame must disconnect immediately")
                .unwrap();
            state.pool.pre_auth.record_success();
        }

        // 3. Binary frame before Hello replies with HelloRejected and closes immediately.
        {
            let (tx, receiver) = mpsc::channel::<InboundFrame>(4);
            let (out, mut rx) = mpsc::channel(8);
            let permit = state.pool.pre_auth.try_acquire().unwrap();
            let conn = tokio::spawn(handle_inbound_connection(
                receiver,
                out,
                state.clone(),
                "binary-preauth",
                Arc::new(AtomicBool::new(false)),
                Some(permit),
            ));
            tx.send(InboundFrame::Binary).await.unwrap();
            let raw = rx.recv().await.expect("should reply with HelloRejected");
            let frame: Frame<ServerEvent> = serde_json::from_str(&raw).unwrap();
            assert!(matches!(frame.payload, ServerEvent::HelloRejected { .. }));
            tokio::time::timeout(Duration::from_secs(1), conn)
                .await
                .expect("binary pre-auth frame must disconnect immediately")
                .unwrap();
            assert_eq!(
                state.pool.pre_auth.available_permits(),
                crate::runtime_pool::MAX_UNAUTHED_WS_CONNS
            );
            state.pool.pre_auth.record_success();
        }

        // 4. Concurrency permit cap rejects above MAX_UNAUTHED_WS_CONNS and releases on auth.
        {
            let gate = crate::runtime_pool::PreAuthGate::new(2);
            let p1 = gate.try_acquire().unwrap();
            let p2 = gate.try_acquire().unwrap();
            assert_eq!(
                gate.try_acquire().unwrap_err(),
                crate::runtime_pool::PreAuthReject::TooManyPending
            );
            drop(p1);
            assert!(gate.try_acquire().is_ok());
            drop(p2);
        }
    }

    #[tokio::test]
    async fn begin_account_login_releases_lock_during_plugin_call_and_rejects_stale_writeback() {
        use polaris_plugin_sdk::llm::models::{
            AccountLogin, AccountLoginMode, ConnectedAccount, ModelProvider,
        };
        use tokio::sync::Notify;

        struct SlowLoginProvider {
            started: Arc<Notify>,
            release: Arc<Notify>,
            cancelled: Arc<std::sync::Mutex<Vec<String>>>,
        }

        #[async_trait::async_trait]
        impl ModelProvider for SlowLoginProvider {
            fn protocols(&self) -> Vec<&str> {
                vec!["slow-oauth"]
            }

            async fn client(
                &self,
                _profile: &polaris_core::ProviderProfile,
            ) -> anyhow::Result<Arc<dyn polaris_runtime::llm::LlmClient>> {
                anyhow::bail!("unused")
            }

            async fn begin_with_mode(
                &self,
                _profile_id: Option<String>,
                _mode: Option<AccountLoginMode>,
            ) -> anyhow::Result<AccountLogin> {
                self.started.notify_one();
                self.release.notified().await;
                let (_tx, rx) = tokio::sync::oneshot::channel::<anyhow::Result<ConnectedAccount>>();
                Ok(AccountLogin {
                    url: "https://example.invalid/login".into(),
                    attempt_id: Some("stale-attempt".into()),
                    needs_code: false,
                    detected_email: None,
                    finish: Box::pin(async move {
                        rx.await
                            .unwrap_or_else(|_| Err(anyhow::anyhow!("cancelled")))
                    }),
                })
            }

            async fn cancel_login(&self, attempt_id: &str) -> anyhow::Result<()> {
                self.cancelled.lock().unwrap().push(attempt_id.to_owned());
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("login.db")).await.unwrap());
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let cancelled = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let provider: Arc<dyn ModelProvider> = Arc::new(SlowLoginProvider {
            started: started.clone(),
            release: release.clone(),
            cancelled: cancelled.clone(),
        });
        let models = Arc::new(polaris_runtime::llm::models::Models::new(
            store.clone(),
            vec![provider],
        ));
        let state = AppState {
            models,
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into()),
            store,
            plugins: None,
            login: Default::default(),
            pool: Default::default(),
            git_commits: Default::default(),
            tools: polaris_runtime::ToolRegistry::new(),
            global_tx: broadcast::channel(16).0,
            token: "token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };

        let (tx1, receiver1) = mpsc::channel(4);
        let (out1, mut rx1) = mpsc::channel(8);
        let conn1 = tokio::spawn(handle_text_connection(receiver1, out1, state.clone(), "login-1"));
        assert!(matches!(
            roundtrip(
                &tx1,
                &mut rx1,
                1,
                Command::Hello {
                    token: "token".into(),
                    client_id: Uuid::new_v4(),
                    client_kind: polaris_protocol::ClientKind::Web,
                    protocol_version: PROTOCOL_VERSION.into(),
                }
            )
            .await,
            ServerEvent::HelloAccepted { .. }
        ));

        let (tx2, receiver2) = mpsc::channel(4);
        let (out2, mut rx2) = mpsc::channel(8);
        let conn2 = tokio::spawn(handle_text_connection(receiver2, out2, state.clone(), "login-2"));
        assert!(matches!(
            roundtrip(
                &tx2,
                &mut rx2,
                1,
                Command::Hello {
                    token: "token".into(),
                    client_id: Uuid::new_v4(),
                    client_kind: polaris_protocol::ClientKind::Web,
                    protocol_version: PROTOCOL_VERSION.into(),
                }
            )
            .await,
            ServerEvent::HelloAccepted { .. }
        ));

        // Client 1 starts slow BeginAccountLogin; wait until it enters begin_with_mode.
        let begin_frame = serde_json::to_string(&Frame {
            seq: 2,
            correlation: None,
            payload: Command::BeginAccountLogin {
                protocol: "slow-oauth".into(),
                provider_id: None,
                mode: None,
            },
        })
        .unwrap();
        tx1.send(begin_frame).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("begin_with_mode should start");

        // While client 1 is awaiting begin_with_mode, client 2 calls CancelAccountLogin.
        // Because state.login is NOT held across begin_with_mode, CancelAccountLogin completes immediately!
        let cancel_ev = tokio::time::timeout(
            Duration::from_secs(1),
            roundtrip(&tx2, &mut rx2, 2, Command::CancelAccountLogin),
        )
        .await
        .expect("CancelAccountLogin must not block while BeginAccountLogin awaits plugin");
        assert!(matches!(cancel_ev, ServerEvent::Ok { correlation: 2 }));

        // Now release client 1's stale BeginAccountLogin; it must detect superseding seq,
        // cancel the orphaned attempt, leave state.login empty, and reply Err.
        release.notify_one();
        let raw = tokio::time::timeout(Duration::from_secs(2), rx1.recv())
            .await
            .expect("client 1 should receive response")
            .unwrap();
        let frame: Frame<ServerEvent> = serde_json::from_str(&raw).unwrap();
        assert!(matches!(frame.payload, ServerEvent::Err { correlation: 2, .. }));
        assert!(state.login.lock().await.is_none());
        assert_eq!(cancelled.lock().unwrap().as_slice(), &["stale-attempt"]);

        drop(tx1);
        drop(tx2);
        conn1.await.unwrap();
        conn2.await.unwrap();
    }

    async fn start_checked_fixture(
        state: &AppState,
        goal: String,
        contract: polaris_core::Verification,
        workspace: std::path::PathBuf,
    ) -> anyhow::Result<TaskId> {
        let task = state.store.queue_task(goal, workspace.to_str().unwrap(), false).await?;
        let mut root = state.store.agents(task).await?.remove(0);
        root.verification = Some(contract);
        state.store.put_agent(&root).await?;
        // Use the same admitted execution path as a freshly submitted task.
        let (runner, plan) = task_runner(state, workspace, false, None, false).await?;
        state.store.save_task_model_plan(task, &plan).await?;
        state.pool.set_cancel(task, runner.cancel_handle()).await;
        state.store.set_task_status(task, TaskStatus::Running).await?;
        let activity = state.pool.maintenance.activity();
        let state = state.clone();
        tokio::spawn(async move {
            let _activity = activity;
            let lock = state.pool.chat_lock(task).await;
            let _guard = lock.lock().await;
            run_task_round(&state, task, runner, TaskRound::Prepared).await;
        });
        Ok(task)
    }

    #[tokio::test]
    async fn maintenance_defers_the_next_model_call_and_rejects_new_work() {
        use polaris_runtime::llm::{
            models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse,
        };
        use tokio::{sync::Notify, time::{sleep, timeout, Duration}};

        #[derive(Clone, Default)]
        struct Model {
            calls: Arc<std::sync::atomic::AtomicUsize>,
            entered: Arc<Notify>,
            release: Arc<Notify>,
        }
        #[async_trait::async_trait]
        impl ModelProvider for Model {
            fn protocols(&self) -> Vec<&str> { vec!["test"] }
            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(self.clone()))
            }

        }
        #[async_trait::async_trait]
        impl LlmClient for Model {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let text = match self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => {
                        self.entered.notify_one();
                        self.release.notified().await;
                        if cfg!(windows) {
                            r#"{"step":"run","command":"echo x>>../handoff-marker","intent":"write once"}"#
                        } else {
                            r#"{"step":"run","command":"printf x >> ../handoff-marker","intent":"write once"}"#
                        }
                    }
                    1 => {
                        assert_recovery_request(&request, "Continue", "original goal", "handoff-marker");
                        r#"{"step":"done","summary":"finished after handoff"}"#
                    }
                    2 => {
                        let review = acceptance_input(&request);
                        assert_eq!(review["check_results"], serde_json::json!([]));
                        assert!(review["checks_without_current_receipt"][0].as_str().unwrap().contains("handoff-marker"));
                        assert!(review["new_tool_output_excerpts"].to_string().contains("handoff-marker"));
                        r#"{"passed":true,"criteria":["marker written once"],"reason":"verified"}"#
                    },
                    n => panic!("unexpected model request {n}: {:?}", request.messages.iter().map(|message| message.content.chars().take(120).collect::<String>()).collect::<Vec<_>>()),
                };
                Ok(LlmResponse { tool_calls: vec![], replay: None, text: text.into(), usage: Default::default() })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let db = dir.path().join("test.db");
        let store = Arc::new(Store::open(&db).await.unwrap());
        store.put_provider(&ProviderProfile {
            id: "test".into(), name: "Test".into(), protocol: "test".into(),
            model_catalog_url: None, endpoint: String::new(), default_model: "main".into(),
        }).await.unwrap();
        let model = Model::default();
        let make_state = |store: Arc<Store>| AppState {
            models: Arc::new(polaris_runtime::llm::models::Models::new(store.clone(), vec![Arc::new(model.clone())])),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), workspace.clone()),
            store, plugins: None, login: Default::default(), pool: Default::default(), git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx: broadcast::channel(16).0, token: "token".into(),
            server_id: Uuid::new_v4(), server_version: "test".into(),
        };
        let old = make_state(store.clone());
        let check = if cfg!(windows) {
            "findstr /x x ..\\handoff-marker >nul"
        } else {
            "test \"$(cat ../handoff-marker)\" = x"
        };
        let dod = polaris_core::Verification { criteria: vec!["marker written once".into()], checks: vec![check.into()] };
        let original = start_checked_fixture(&old, "original goal".into(), dod, workspace.clone()).await.unwrap();
        timeout(Duration::from_secs(3), model.entered.notified()).await.unwrap();
        {
            let mut admission = old.pool.maintenance.admission().await;
            old.pool.maintenance.set_draining(&mut admission, true);
        }

        let (tx, receiver) = mpsc::channel(1);
        let (out, mut rx) = mpsc::channel(8);
        let connection = tokio::spawn(handle_text_connection(receiver, out, old.clone(), "maintenance-test"));
        assert!(matches!(roundtrip(&tx, &mut rx, 1, Command::Hello {
            token: "token".into(), client_id: Uuid::new_v4(),
            client_kind: polaris_protocol::ClientKind::Web, protocol_version: PROTOCOL_VERSION.into(),
        }).await, ServerEvent::HelloAccepted { .. }));
        let message_id = Uuid::new_v4();
        assert!(matches!(roundtrip(&tx, &mut rx, 2, Command::SendMessage {
            images: None, files: None,
            task_id: original, message_id, content: "deferred question".into(),
            recipients: vec![], broadcast: false, confirmation: None, private: None, quote: None,
        }).await, ServerEvent::Err { message, .. } if message.contains("正在更新")));
        let new_task = Command::StartTask {
            images: None, files: None,
            request_id: Uuid::new_v4(),
            goal: "new task during update".into(), workspace: workspace.clone(), use_memory: false, temporary: false,
            reasoning: None,
        };
        assert!(matches!(roundtrip(&tx, &mut rx, 3, new_task).await,
            ServerEvent::Err { message, .. } if message.contains("正在更新")));
        assert!(!store.chat_messages(original).await.unwrap().iter().any(|m| m.id == message_id));
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
        assert!(timeout(Duration::from_millis(30), old.pool.maintenance.idle()).await.is_err());
        model.release.notify_one();
        timeout(Duration::from_secs(5), old.pool.maintenance.idle()).await.unwrap();
        assert_eq!(store.get_task(original).await.unwrap().0.status, TaskStatus::Pending);
        assert_eq!(model.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(std::fs::read_to_string(dir.path().join("handoff-marker")).unwrap().trim(), "x");
        old.pool.maintenance.seal(old.pool.maintenance.admission().await);
        drop(tx);
        timeout(Duration::from_secs(3), connection).await.unwrap().unwrap();
        drop(old);
        drop(store);

        let store = Arc::new(Store::open(&db).await.unwrap());
        assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 0);
        let replacement = make_state(store.clone());
        restore_queued_work(&replacement).await.unwrap();
        timeout(Duration::from_secs(6), async {
            loop {
                match store.get_task(original).await.unwrap().0.status {
                    TaskStatus::Succeeded => break,
                    TaskStatus::Pending | TaskStatus::Running => sleep(Duration::from_millis(20)).await,
                    status => panic!("handoff ended with {status:?} after {} model calls",
                        model.calls.load(std::sync::atomic::Ordering::SeqCst)),
                }
            }
            replacement.pool.maintenance.idle().await;
        }).await.unwrap();
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(dir.path().join("handoff-marker")).unwrap().trim(), "x");
        assert_eq!(store.get_task(original).await.unwrap().1, workspace.to_str().unwrap());
        assert_eq!(model.calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert!(store.chat_messages(original).await.unwrap().iter().any(|m| m.content == "finished after handoff"));
    }

    #[tokio::test]
    async fn maintenance_drains_task_sleeping_in_retry_backoff_and_resumes_to_succeeded() {
        use polaris_runtime::llm::{
            models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse, TransientKind,
        };
        use tokio::{sync::Notify, time::{sleep, timeout, Duration}};

        #[derive(Clone, Default)]
        struct RetryModel {
            calls: Arc<std::sync::atomic::AtomicUsize>,
            entered_retry: Arc<Notify>,
        }
        #[async_trait::async_trait]
        impl ModelProvider for RetryModel {
            fn protocols(&self) -> Vec<&str> { vec!["test"] }
            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(self.clone()))
            }
        }
        #[async_trait::async_trait]
        impl LlmClient for RetryModel {
            async fn complete(&self, _request: LlmRequest) -> Result<LlmResponse, LlmError> {
                match self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => {
                        self.entered_retry.notify_one();
                        Err(LlmError::Transient {
                            kind: TransientKind::Timeout,
                            retry_after: Some(Duration::from_secs(300)),
                            detail: Some("simulated outage backoff".into()),
                        })
                    }
                    1 => Ok(LlmResponse {
                        tool_calls: vec![],
                        replay: None,
                        text: r#"{"step":"done","summary":"recovered after update"}"#.into(),
                        usage: Default::default(),
                    }),
                    2 => Ok(LlmResponse {
                        tool_calls: vec![],
                        replay: None,
                        text: r#"{"passed":true,"criteria":[],"reason":"verified"}"#.into(),
                        usage: Default::default(),
                    }),
                    n => panic!("unexpected model request {n}"),
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let db = dir.path().join("test.db");
        let store = Arc::new(Store::open(&db).await.unwrap());
        store.put_provider(&ProviderProfile {
            id: "test".into(), name: "Test".into(), protocol: "test".into(),
            model_catalog_url: None, endpoint: String::new(), default_model: "main".into(),
        }).await.unwrap();
        let model = RetryModel::default();
        let make_state = |store: Arc<Store>| AppState {
            models: Arc::new(polaris_runtime::llm::models::Models::new(store.clone(), vec![Arc::new(model.clone())])),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), workspace.clone()),
            store, plugins: None, login: Default::default(), pool: Default::default(), git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx: broadcast::channel(16).0, token: "token".into(),
            server_id: Uuid::new_v4(), server_version: "test".into(),
        };
        let old = make_state(store.clone());
        let task_id = start_checked_fixture(
            &old,
            "finish despite transient outage".into(),
            polaris_core::Verification::default(),
            workspace.clone(),
        ).await.unwrap();

        timeout(Duration::from_secs(3), model.entered_retry.notified()).await.unwrap();
        // Give the runtime a moment to enter the 300s retry backoff sleep.
        sleep(Duration::from_millis(30)).await;
        {
            let mut admission = old.pool.maintenance.admission().await;
            old.pool.maintenance.set_draining(&mut admission, true);
        }
        // Must drain immediately (well under 300s) and preserve task as Pending, not Failed/Halted.
        timeout(Duration::from_secs(3), old.pool.maintenance.idle()).await.unwrap();
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Pending);
        assert_eq!(model.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        old.pool.maintenance.seal(old.pool.maintenance.admission().await);
        drop(old);
        drop(store);

        let store = Arc::new(Store::open(&db).await.unwrap());
        assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 0);
        let replacement = make_state(store.clone());
        restore_queued_work(&replacement).await.unwrap();
        timeout(Duration::from_secs(6), async {
            loop {
                match store.get_task(task_id).await.unwrap().0.status {
                    TaskStatus::Succeeded => break,
                    TaskStatus::Pending | TaskStatus::Running => sleep(Duration::from_millis(20)).await,
                    status => panic!("resumed task ended unexpectedly with {status:?}"),
                }
            }
            replacement.pool.maintenance.idle().await;
        }).await.unwrap();
        assert!(store.chat_messages(task_id).await.unwrap().iter().any(|m| m.content == "recovered after update"));
    }

    #[tokio::test]
    async fn retry_keeps_task_and_passes_saved_history() {
        recovery_passes_saved_history(false).await;
    }

    #[tokio::test]
    async fn resume_stopped_task_passes_saved_history() {
        recovery_passes_saved_history(true).await;
    }

    async fn recovery_passes_saved_history(stopped: bool) {
        use polaris_runtime::llm::{
            models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse,
        };

        #[derive(Clone, Default)]
        struct OfflineModel(Arc<std::sync::Mutex<Vec<LlmRequest>>>, Arc<std::sync::Mutex<Vec<String>>>);

        #[async_trait::async_trait]
        impl ModelProvider for OfflineModel {
            fn protocols(&self) -> Vec<&str> {
                vec!["test"]
            }

            async fn client(&self, profile: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                self.1.lock().unwrap().push(profile.id.clone());
                Ok(Arc::new(self.clone()))
            }
        }

        #[async_trait::async_trait]
        impl LlmClient for OfflineModel {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                self.0.lock().unwrap().push(request);
                Err(LlmError::Provider("offline test model".into()))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        store
            .put_provider(&ProviderProfile {
                id: "test".into(),
                name: "Test".into(),
                protocol: "test".into(),
                model_catalog_url: None, endpoint: String::new(),
                default_model: "test".into(),
            })
            .await
            .unwrap();
        store.put_provider(&ProviderProfile {
            id: "original".into(),
            name: "Original".into(),
            protocol: "test".into(),
            model_catalog_url: None, endpoint: String::new(),
            default_model: "changed-default".into(),
        }).await.unwrap();
        let mut settings = store.load_app_settings().await.unwrap();
        settings.primary_provider = "test".into();
        store.save_app_settings(&settings).await.unwrap();
        let (global_tx, _) = broadcast::channel(16);
        let model = OfflineModel::default();
        let state = AppState {
            plugins: None,
            models: Arc::new(polaris_runtime::llm::models::Models::new(
                store.clone(),
                vec![Arc::new(model.clone())],
            )),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into()),
            store: store.clone(),
            login: Arc::new(tokio::sync::Mutex::new(None)),
            pool: Arc::new(crate::runtime_pool::RuntimePool::new()),
            git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };
        let goal = Goal {
            id: GoalId::new(),
            text: "Original question".into(),
        };
        let original = TaskState {
            id: TaskId::new(),
            goal_id: goal.id,
            status: TaskStatus::Running,
        };
        store.put_goal(&goal).await.unwrap();
        store
            .put_task(&original, workspace.to_str().unwrap())
            .await
            .unwrap();
        store
            .set_memory_task_enabled(original.id, false)
            .await
            .unwrap();

        let root = polaris_core::AgentId::new();
        store.put_agent(&polaris_core::AgentNode {
            id: root, task_id: original.id, parent_id: None, model_binding: None,
            role: polaris_core::AgentRole::Assistant, title: "Assistant".into(),
            instruction: goal.text.clone(), verification: Some(polaris_core::Verification {
                criteria: vec!["Keep this criterion".into()], checks: vec!["true".into()],
            }),
            status: polaris_core::AgentStatus::Failed, wait_reason: None, wait_target: None,
            result: "Model request failed".into(),
        }).await.unwrap();
        store.send_user_message(
            original.id, Uuid::new_v4(), "Prior follow-up to resume".into(), vec![root], false, None,
        ).await.unwrap();
        // The correction is older than the activity window and must still reach the model.
        for n in 0..45 {
            store.role_message(original.id, root, vec![], polaris_core::ChatKind::Tool,
                format!("prior tool result {n}"), None).await.unwrap();
        }


        let (tx, receiver) = mpsc::channel(1);
        let (out, mut rx) = mpsc::channel(8);
        let handle = tokio::spawn(handle_text_connection(receiver, out, state.clone(), "retry-test"));
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                1,
                Command::Hello {
                    token: "test-token".into(),
                    client_id: Uuid::new_v4(),
                    client_kind: polaris_protocol::ClientKind::Web,
                    protocol_version: PROTOCOL_VERSION.into(),
                }
            )
            .await,
            ServerEvent::HelloAccepted { .. }
        ));
        let request_id = Uuid::new_v4();
        let retry_command = if stopped {
            Command::ResumeTask { request_id, task_id: original.id }
        } else {
            Command::RetryTask { request_id, task_id: original.id }
        };
        assert!(
            matches!(roundtrip(&tx, &mut rx, 2, retry_command.clone()).await,
            ServerEvent::Err { message, .. } if message == if stopped { "只能继续已暂停、停止或失败的任务" } else { "只能重试失败的任务" })
        );
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
        let saved_plan = ModelPlan {
            assistant: polaris_core::RoleSettings { reasoning_effort: None, profile_id: "original".into(), model_override: "original-model".into() },
            ..Default::default()
        };
        store.save_task_model_plan(original.id, &saved_plan).await.unwrap();
        let saved_plan = store.task_model_plan(original.id).await.unwrap().unwrap();
        let (_, recovered) = task_runner(&state, workspace.clone(), false, Some(&saved_plan), true).await.unwrap();
        let (_, ordinary) = task_runner(&state, workspace.clone(), false, Some(&saved_plan), false).await.unwrap();
        assert_eq!(recovered.assistant, saved_plan.assistant);
        assert_eq!(recovered.reasoning_effort.as_str(), "medium");
        assert_eq!(ordinary.assistant, saved_plan.assistant);
        assert_eq!(*model.1.lock().unwrap(), ["original", "original"]);

        let interrupted = if stopped { TaskStatus::Aborted } else { TaskStatus::Failed };
        store.set_task_status(original.id, interrupted).await.unwrap();
        assert!(matches!(build_snapshot(&state, original.id).await.unwrap().0,
            ServerEvent::TaskSnapshot { can_resume: true, .. }));
        assert!(store.pending_chat(original.id, root).await.unwrap().is_some());
        assert!(model.0.lock().unwrap().is_empty());

        let ServerEvent::TaskStarted {
            task_id: retry_id, ..
        } = roundtrip(&tx, &mut rx, 3, retry_command.clone()).await
        else {
            panic!("expected retry of the existing task");
        };
        assert_eq!(retry_id, original.id);
        assert!(matches!(roundtrip(&tx, &mut rx, 4, retry_command).await,
            ServerEvent::TaskStarted { task_id } if task_id == retry_id));
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
        let (retry, retry_workspace) = store.get_task(retry_id).await.unwrap();
        let retry_goal = store.get_goal(retry.goal_id).await.unwrap();
        assert_eq!(retry_workspace, workspace.to_str().unwrap());
        assert_eq!(retry_goal.text, goal.text);
        assert!(!store.memory_task_enabled(retry_id).await.unwrap());
        tokio::time::timeout(std::time::Duration::from_secs(5), state.pool.maintenance.idle()).await.unwrap();
        let requests = model.0.lock().unwrap().clone();
        assert!(!requests.is_empty());
        let action = if stopped { "Continue" } else { "Retry" };
        assert!(requests[0].messages.iter().any(|m| m.content.contains(&format!("{action} the latest unfinished request"))));
        assert!(requests[0].messages.iter().any(|m| m.content.contains("Prior follow-up to resume")));
        assert!(requests[0].messages.iter().any(|m| m.content.contains("prior tool result 44")));
        assert!(requests[0].messages.iter().any(|m| m.content.contains("Original question")));
        assert!(store.chat_messages(original.id).await.unwrap().iter().any(|m| m.content == "Prior follow-up to resume"));
        drop(tx);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn stop_task_resumes_assistant_or_acceptance_without_replaying_completed_write() {
        use polaris_runtime::llm::{models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::time::{timeout, Duration};

        #[derive(Clone)]
        struct ScriptedModel {
            calls: Arc<AtomicUsize>,
            requests: mpsc::UnboundedSender<LlmRequest>,
        }

        #[async_trait::async_trait]
        impl ModelProvider for ScriptedModel {
            fn protocols(&self) -> Vec<&str> { vec!["test"] }

            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(self.clone()))
            }
        }

        #[async_trait::async_trait]
        impl LlmClient for ScriptedModel {
            fn execution_identity(&self) -> Option<u64> { Some(2) }

            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                self.requests.send(request).unwrap();
                let text = match call {
                    0 if cfg!(windows) => r#"{"step":"run","command":"echo x>>out.txt","intent":"one-time append"}"#,
                    0 => r#"{"step":"run","command":"printf x >> out.txt","intent":"one-time append"}"#,
                    1 | 4 => return std::future::pending().await,
                    2 => r#"{"step":"done","summary":"stopped task delivered"}"#,
                    3 if cfg!(windows) => r#"{"run_check":{"command":"findstr /x x out.txt >nul && (echo c)>check-marker.txt","intent":"verify contents"}}"#,
                    3 => r#"{"run_check":{"command":"test \"$(cat out.txt)\" = x && printf c > check-marker.txt","intent":"verify contents"}}"#,
                    5 => r#"{"passed":true,"criteria":["file written"],"reason":"Reviewed the earlier check and removal of its marker"}"#,
                    n => panic!("unexpected model request {n}"),
                };
                Ok(LlmResponse { tool_calls: vec![], replay: None, text: text.into(), usage: Default::default() })
            }
        }

        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let workspace = work.path().canonicalize().unwrap();
        let store = Arc::new(Store::open(data.path().join("test.db")).await.unwrap());
        store.put_provider(&ProviderProfile {
            id: "test".into(), name: "Test".into(), protocol: "test".into(),
            model_catalog_url: None, endpoint: String::new(), default_model: "main".into(),
        }).await.unwrap();
        let (requests, mut observed) = mpsc::unbounded_channel();
        let model = ScriptedModel { calls: Default::default(), requests };
        let (global_tx, _) = broadcast::channel(16);
        let state = AppState {
            plugins: None,
            models: Arc::new(polaris_runtime::llm::models::Models::new(store.clone(), vec![Arc::new(model.clone())])),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), data.path().into()),
            store: store.clone(),
            login: Arc::new(tokio::sync::Mutex::new(None)),
            pool: Arc::new(crate::runtime_pool::RuntimePool::new()),
            git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };
        let (tx, receiver) = mpsc::channel(1);
        let (out, mut rx) = mpsc::channel(8);
        let handle = tokio::spawn(handle_text_connection(receiver, out, state.clone(), "stop-resume-test"));
        assert!(matches!(roundtrip(&tx, &mut rx, 1, Command::Hello {
            token: "test-token".into(), client_id: Uuid::new_v4(),
            client_kind: polaris_protocol::ClientKind::Web, protocol_version: PROTOCOL_VERSION.into(),
        }).await, ServerEvent::HelloAccepted { .. }));
        let acceptance_check = if cfg!(windows) {
            "findstr /x x out.txt >nul && (echo c)>check-marker.txt"
        } else {
            "test \"$(cat out.txt)\" = x && printf c > check-marker.txt"
        };
        let task_id = start_checked_fixture(
            &state,
            "Write the file and finish".into(),
            polaris_core::Verification {
                criteria: vec!["The output contains exactly one x".into()],
                checks: vec![acceptance_check.into()],
            },
            workspace.clone(),
        ).await.unwrap();

        let deadline = Duration::from_secs(5);
        let _first_assistant = timeout(deadline, observed.recv()).await.unwrap().unwrap();
        let _stalled_assistant = timeout(deadline, observed.recv()).await.unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(workspace.join("out.txt")).unwrap().trim(), "x");

        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                2,
                Command::StopAgent { task_id, agent_id: AgentId(Uuid::new_v4()) },
            )
            .await,
            ServerEvent::Err { correlation: 2, message } if message.contains("查看任务和成员的当前状态")
        ));

        // The original request must survive an interrupted execution with its
        // identity unchanged; stopping must not automatically run it again.
        let message_id = Uuid::new_v4();
        let guidance = "Preserve the existing marker without appending it again.";
        store.send_user_message(task_id, message_id, guidance.into(), vec![], false, None).await.unwrap();
        for (stop, snapshot, resume) in [(3, 4, 5), (6, 7, 8)] {
            assert!(matches!(roundtrip(&tx, &mut rx, stop, Command::StopTask { task_id }).await,
                ServerEvent::Ok { .. }));
            timeout(deadline, state.pool.maintenance.idle()).await.unwrap();
            assert!(matches!(roundtrip(&tx, &mut rx, snapshot, Command::GetTaskSnapshot { task_id }).await,
                ServerEvent::TaskSnapshot { status: TaskStatus::Aborted, can_resume: true, .. }));
            let messages = store.chat_messages(task_id).await.unwrap();
            let original = messages.iter().find(|message| message.id == message_id).unwrap();
            assert_eq!(original.deliveries[0].status, polaris_core::DeliveryStatus::Interrupted);
            assert!(!store.tasks_with_pending_chat().await.unwrap().contains(&task_id));
            if stop == 6 {
                // A workspace change invalidates the prior receipt. Resume must not recreate this file.
                std::fs::remove_file(workspace.join("check-marker.txt")).unwrap();
            }
            let command = Command::ResumeTask { request_id: Uuid::new_v4(), task_id };
            assert!(matches!(roundtrip(&tx, &mut rx, resume, command).await,
                ServerEvent::TaskStarted { task_id: resumed } if resumed == task_id));
            let first_resumed = timeout(deadline, observed.recv()).await.unwrap().unwrap();
            let qa = if stop == 3 {
                assert_recovery_request(&first_resumed, "Continue", "Write the file and finish", "one-time append");
                assert!(first_resumed.messages.iter().any(|message| message.content.contains(guidance)));
                let messages = store.chat_messages(task_id).await.unwrap();
                let original = messages.iter().find(|message| message.id == message_id).unwrap();
                assert_eq!(original.deliveries[0].status, polaris_core::DeliveryStatus::Processing);
                let before = timeout(deadline, observed.recv()).await.unwrap().unwrap();
                assert_eq!(acceptance_input(&before)["checks_without_current_receipt"], serde_json::json!([acceptance_check]));
                timeout(deadline, observed.recv()).await.unwrap().unwrap()
            } else {
                // The proposal is already durable. Resume acceptance directly;
                // the removed marker invalidates its saved check fingerprint.
                first_resumed
            };
            let review = acceptance_input(&qa);
            if stop == 3 {
                assert_eq!(review["check_results"][0]["exit_code"], 0);
                assert_eq!(review["check_results"][0]["command"], acceptance_check);
            } else {
                assert_eq!(review["check_results"], serde_json::json!([]));
                assert_eq!(review["checks_without_current_receipt"], serde_json::json!([acceptance_check]));
            }
        }

        timeout(deadline, state.pool.maintenance.idle()).await.unwrap();
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Succeeded);
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
        assert_eq!(store.get_task(task_id).await.unwrap().1, workspace.to_str().unwrap());
        assert_eq!(std::fs::read_to_string(workspace.join("out.txt")).unwrap().trim(), "x");
        assert!(!workspace.join("check-marker.txt").exists());
        let messages = store.chat_messages(task_id).await.unwrap();
        assert_eq!(messages.iter().filter(|message| message.id == message_id).count(), 1);
        assert_eq!(messages.iter().find(|message| message.id == message_id).unwrap().deliveries[0].status,
            polaris_core::DeliveryStatus::Delivered);
        assert_eq!(model.calls.load(Ordering::SeqCst), 6);
        drop(tx);
        handle.await.unwrap();
    }

    mod process_recovery {
        use super::*;
        use polaris_runtime::llm::{
            models::{ModelProvider, Models},
            LlmClient, LlmError, LlmRequest, LlmResponse,
        };
        use std::path::Path;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Notify;
        use tokio::time::{timeout, Duration};

        const DEADLINE: Duration = Duration::from_secs(10);

        #[derive(Clone)]
        struct ScriptedModel {
            calls: Arc<AtomicUsize>,
            requests: mpsc::UnboundedSender<LlmRequest>,
            finish_review: Option<Arc<Notify>>,
        }

        #[async_trait::async_trait]
        impl ModelProvider for ScriptedModel {
            fn protocols(&self) -> Vec<&str> {
                vec!["test"]
            }

            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(self.clone()))
            }
        }

        #[async_trait::async_trait]
        impl LlmClient for ScriptedModel {
            fn execution_identity(&self) -> Option<u64> {
                Some(2)
            }

            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let review = request
                    .system
                    .as_deref()
                    .is_some_and(|system| system.contains("independent acceptance review"));
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                self.requests.send(request).unwrap();
                let text = if review {
                    match &self.finish_review {
                        Some(release) => release.notified().await,
                        None => return std::future::pending().await,
                    }
                    r#"{"passed":true,"criteria":["file written"],"reason":"verified"}"#
                } else if call == 0 && self.finish_review.is_none() {
                    if cfg!(windows) {
                        r#"{"step":"run","command":"echo x>>out.txt","intent":"one-time append"}"#
                    } else {
                        r#"{"step":"run","command":"printf x >> out.txt","intent":"one-time append"}"#
                    }
                } else if call == 1 && self.finish_review.is_none() {
                    if cfg!(windows) {
                        r#"{"step":"run","required":true,"command":"findstr /x x out.txt >nul && (echo c)>>check-marker.txt","intent":"verify contents"}"#
                    } else {
                        r#"{"step":"run","required":true,"command":"test \"$(cat out.txt)\" = x && printf c >> check-marker.txt","intent":"verify contents"}"#
                    }
                } else {
                    r#"{"step":"done","summary":"recovery fixture delivered"}"#
                };
                Ok(LlmResponse { tool_calls: vec![], replay: None,
                    text: text.into(),
                    usage: Default::default(),
                })
            }
        }

        fn state(store: Arc<Store>, data: &Path, model: impl ModelProvider + 'static) -> AppState {
            let (global_tx, _) = broadcast::channel(16);
            AppState {
                plugins: None,
                models: Arc::new(Models::new(store.clone(), vec![Arc::new(model)])),
                memory: polaris_runtime::memory::MemoryService::new(store.clone(), data.into()),
                store,
                login: Arc::new(tokio::sync::Mutex::new(None)),
                pool: Arc::new(crate::runtime_pool::RuntimePool::new()),
            git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
                global_tx,
                token: "test-token".into(),
                server_id: Uuid::new_v4(),
                server_version: "test".into(),
            }
        }

        const FOLLOWUP_QUESTION: &str = "Why did the original task fail?";
        const FOLLOWUP_ANSWER: &str = "The original check failed; the task remains incomplete.";

        #[derive(Clone)]
        struct FollowupModel {
            before_cutover: Option<Arc<Notify>>,
            requests: mpsc::UnboundedSender<LlmRequest>,
        }

        #[async_trait::async_trait]
        impl ModelProvider for FollowupModel {
            fn protocols(&self) -> Vec<&str> { vec!["test"] }

            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(self.clone()))
            }
        }

        #[async_trait::async_trait]
        impl LlmClient for FollowupModel {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let review = request.system.as_deref()
                    .is_some_and(|system| system.contains("independent acceptance review"));
                self.requests.send(request).unwrap();
                let text = if review {
                    r#"{"passed":true,"criteria":[],"reason":"answered the current question"}"#.into()
                } else if let Some(release) = &self.before_cutover {
                    release.notified().await;
                    let command = if cfg!(windows) { "echo x>>followup.txt" } else { "printf x >> followup.txt" };
                    serde_json::json!({"step":"run","command":command,"intent":"record one diagnostic step"}).to_string()
                } else {
                    serde_json::json!({"step":"reply","summary":FOLLOWUP_ANSWER}).to_string()
                };
                Ok(LlmResponse { tool_calls: vec![], replay: None, text, usage: Default::default() })
            }
        }

        #[test]
        fn process_recovery_preserves_paused_followup() {
            const CHILD: &str = "POLARIS_TEST_FOLLOWUP_CHILD";
            let run = |future| {
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
            };
            if let Some(data) = std::env::var_os(CHILD).map(std::path::PathBuf::from) {
                run(Box::pin(async move {
                    let workspace = data.join("workspace").canonicalize().unwrap();
                    let store = Arc::new(Store::open(&data.join("test.db")).await.unwrap());
                    store.put_provider(&ProviderProfile {
                        id: "test".into(), name: "Test".into(), protocol: "test".into(),
                        model_catalog_url: None, endpoint: String::new(), default_model: "main".into(),
                    }).await.unwrap();
                    let task = store.queue_task("Complete the original assignment".into(), workspace.to_str().unwrap(), false).await.unwrap();
                    store.set_task_status(task, TaskStatus::Failed).await.unwrap();
                    let mut root = store.agents(task).await.unwrap().remove(0);
                    root.status = polaris_core::AgentStatus::Failed;
                    root.result = "Original check failed".into();
                    store.put_agent(&root).await.unwrap();
                    let id = Uuid::new_v4();
                    store.send_user_message(task, id, FOLLOWUP_QUESTION.into(), vec![root.id], false, None).await.unwrap();
                    let release = Arc::new(Notify::new());
                    let (requests, mut observed) = mpsc::unbounded_channel();
                    let server = state(store.clone(), &data, FollowupModel { before_cutover: Some(release.clone()), requests });
                    dispatch_chat(server.clone(), task);
                    timeout(DEADLINE, observed.recv()).await.unwrap().unwrap();
                    {
                        let mut admission = server.pool.maintenance.admission().await;
                        server.pool.maintenance.set_draining(&mut admission, true);
                    }
                    release.notify_one();
                    timeout(DEADLINE, server.pool.maintenance.idle()).await.unwrap();
                    assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Pending);
                    std::fs::write(data.join("followup.json"), serde_json::to_vec(&(task, id, root.id)).unwrap()).unwrap();
                }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>);
                return;
            }
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().canonicalize().unwrap();
            std::fs::create_dir(data.join("workspace")).unwrap();
            assert!(std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "ws::memory_protocol_tests::process_recovery::process_recovery_preserves_paused_followup", "--nocapture"])
                .env(CHILD, &data).status().unwrap().success());
            run(Box::pin(async move {
                let (task, question, root): (TaskId, Uuid, polaris_core::AgentId) = serde_json::from_slice(
                    &std::fs::read(data.join("followup.json")).unwrap()).unwrap();
                let store = Arc::new(Store::open(&data.join("test.db")).await.unwrap());
                let (requests, mut observed) = mpsc::unbounded_channel();
                let server = state(store.clone(), &data, FollowupModel { before_cutover: None, requests });
                restore_queued_work(&server).await.unwrap();
                let first = timeout(DEADLINE, observed.recv()).await.unwrap().unwrap();
                let (turn, current) = current_followup(&first).unwrap();
                assert!(turn.contains("Previous task status: Failed"));
                assert_eq!(current["id"], question.to_string());
                assert_eq!(current["content"], FOLLOWUP_QUESTION);
                assert!(first.messages.iter().any(|message| message.content.contains("record one diagnostic step")));
                let review = timeout(DEADLINE, observed.recv()).await.unwrap().unwrap();
                assert!(acceptance_input(&review)["check_results"].as_array().unwrap().is_empty());
                timeout(DEADLINE, server.pool.maintenance.idle()).await.unwrap();
                assert_eq!(store.get_task(task).await.unwrap().0.status, TaskStatus::Failed);
                assert_eq!(store.list_tasks().await.unwrap().len(), 1);
                let agent = store.agent(task, root).await.unwrap();
                assert_eq!(agent.status, polaris_core::AgentStatus::Failed);
                assert_eq!(agent.result, "Original check failed");
                let messages = store.chat_messages(task).await.unwrap();
                assert_eq!(messages.iter().filter(|message| message.kind == polaris_core::ChatKind::Reply
                    && message.reply_to == Some(question) && message.content == FOLLOWUP_ANSWER).count(), 1);
                assert!(!messages.iter().any(|message| message.kind == polaris_core::ChatKind::Delivery));
                assert!(store.task_round(task).await.unwrap().is_none());
                let marker = std::fs::read_to_string(data.join("workspace/followup.txt")).unwrap();
                assert_eq!(marker, if cfg!(windows) { "x\r\n" } else { "x" });
                assert_eq!(messages.iter().filter(|message| message.kind == polaris_core::ChatKind::Tool
                    && message.content.contains("followup.txt")).count(), 1);
                assert!(matches!(observed.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
            }));
        }

        fn verify_once(workspace: &Path) -> anyhow::Result<()> {
            for (file, marker) in [("out.txt", "x"), ("check-marker.txt", "c")] {
                // cmd's echo terminates each marker with CRLF; printf writes only the byte.
                let expected = if cfg!(windows) {
                    format!("{marker}\r\n")
                } else {
                    marker.into()
                };
                let contents = std::fs::read_to_string(workspace.join(file))?;
                anyhow::ensure!(
                    contents == expected,
                    "{file}: expected exactly one marker, got {contents:?}"
                );
            }
            Ok(())
        }

        fn review_evidence(request: &LlmRequest) -> serde_json::Value {
            assert!(
                request
                    .system
                    .as_deref()
                    .unwrap_or_default()
                    .contains("independent acceptance review"),
                "expected pending acceptance, not another executor step"
            );
            let value = request
                .messages
                .iter()
                .filter_map(|message| serde_json::from_str::<serde_json::Value>(&message.content).ok())
                .find(|value| value.get("workspace_evidence").is_some())
                .expect("acceptance must receive the interrupted round's evidence");
            assert!(value["workspace_evidence"]
                .as_str()
                .unwrap()
                .contains("out.txt"));
            assert!(value["new_execution_events"]
                .to_string()
                .contains("one-time append"));
            assert_eq!(value["check_results"][0]["exit_code"], 0);
            assert!(value["check_results"][0]["command"]
                .as_str()
                .unwrap()
                .contains("check-marker.txt"));
            value
        }

        #[test]
        fn process_recovery_fixture_rejects_duplicate_markers() {
            let workspace = tempfile::tempdir().unwrap();
            let (command, check) = if cfg!(windows) {
                ("x\r\n", "c\r\n")
            } else {
                ("x", "c")
            };
            let output = workspace.path().join("out.txt");
            let checks = workspace.path().join("check-marker.txt");
            std::fs::write(&output, command).unwrap();
            std::fs::write(&checks, check).unwrap();
            verify_once(workspace.path()).unwrap();

            std::fs::write(&output, command.repeat(2)).unwrap();
            assert!(verify_once(workspace.path())
                .unwrap_err()
                .to_string()
                .contains("out.txt: expected exactly one marker"));
            std::fs::write(&output, command).unwrap();
            std::fs::write(&checks, check.repeat(2)).unwrap();
            assert!(verify_once(workspace.path())
                .unwrap_err()
                .to_string()
                .contains("check-marker.txt: expected exactly one marker"));
        }

        #[test]
        fn process_recovery_resumes_pending_acceptance_without_replaying_steps() {
            const CHILD: &str = "POLARIS_TEST_RECOVERY_CHILD";
            let dirs = std::env::var_os(CHILD).is_none().then(|| {
                (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap())
            });
            let data = dirs.as_ref().map(|(dir, _)| dir.path().to_owned())
                .or_else(|| std::env::var_os(CHILD).map(std::path::PathBuf::from)).unwrap();
            let workspace = dirs.as_ref().map(|(_, dir)| dir.path().canonicalize().unwrap())
                .or_else(|| std::env::var_os("POLARIS_TEST_RECOVERY_WORKSPACE").map(std::path::PathBuf::from)).unwrap();
            let db = data.join("test.db");
            let ready = data.join("ready.json");
            let make_runtime = || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
            };

            if dirs.is_none() {
                make_runtime().block_on(async {
                let store = Arc::new(Store::open(&db).await.unwrap());
                store
                    .put_provider(&ProviderProfile {
                        id: "test".into(),
                        name: "Test".into(),
                        protocol: "test".into(),
                        model_catalog_url: None, endpoint: String::new(),
                        default_model: "main".into(),
                    })
                    .await
                    .unwrap();
                let (requests, mut observed) = mpsc::unbounded_channel();
                let server = state(
                    store.clone(),
                    &data,
                    ScriptedModel {
                        calls: Default::default(),
                        requests,
                        finish_review: None,
                    },
                );
                let hard_check = if cfg!(windows) {
                    "findstr /x x out.txt >nul && (echo c)>>check-marker.txt"
                } else {
                    "test \"$(cat out.txt)\" = x && printf c >> check-marker.txt"
                };
                let task_id = start_checked_fixture(
                    &server,
                    "Write the file and finish".into(),
                    polaris_core::Verification {
                        criteria: vec!["The output contains exactly one x".into()],
                        checks: vec![hard_check.into()],
                    },
                    workspace.clone(),
                )
                .await
                .unwrap();
                timeout(DEADLINE, async {
                    for _ in 0..3 {
                        let request = observed.recv().await.unwrap();
                        assert!(!request
                            .system
                            .as_deref()
                            .unwrap_or_default()
                            .contains("independent acceptance review"));
                    }
                    let review = observed.recv().await.unwrap();
                    review_evidence(&review);
                })
                .await
                .expect("initial round reached acceptance");
                assert_eq!(
                    store.get_task(task_id).await.unwrap().0.status,
                    TaskStatus::Running
                );
                verify_once(&workspace).unwrap();
                let staging = ready.with_extension("tmp");
                std::fs::write(&staging, serde_json::to_vec(&task_id).unwrap()).unwrap();
                std::fs::rename(staging, &ready).unwrap();
                std::future::pending::<()>().await;
                });
                return;
            }
            struct Child(std::process::Child);
            impl Drop for Child {
                fn drop(&mut self) {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
            let mut child = Child(std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "ws::memory_protocol_tests::process_recovery::process_recovery_resumes_pending_acceptance_without_replaying_steps", "--nocapture"])
                .env(CHILD, &data).env("POLARIS_TEST_RECOVERY_WORKSPACE", &workspace)
                .spawn().unwrap());
            let deadline = std::time::Instant::now() + DEADLINE;
            let task_id: TaskId = loop {
                if let Ok(bytes) = std::fs::read(&ready) {
                    break serde_json::from_slice(&bytes).unwrap();
                }
                assert!(child.0.try_wait().unwrap().is_none(), "original process exited before writing the recovery fixture");
                assert!(std::time::Instant::now() < deadline, "original process did not reach acceptance");
                std::thread::sleep(Duration::from_millis(10));
            };
            child.0.kill().unwrap();
            assert!(!child.0.wait().unwrap().success());
            // The interrupted review already ran the check. Preserve its
            // workspace fingerprint so the saved result can be reused.

            make_runtime().block_on(async {
                let store = Arc::new(Store::open(&db).await.unwrap());
                let (requests, mut observed) = mpsc::unbounded_channel();
                let release = Arc::new(Notify::new());
                let server = state(store.clone(), &data, ScriptedModel {
                    calls: Default::default(), requests, finish_review: Some(release.clone()),
                });
                assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 1);
                let (task, saved_workspace) = store.get_task(task_id).await.unwrap();
                assert_eq!(task.status, TaskStatus::Aborted);
                assert_eq!(saved_workspace, workspace.to_str().unwrap());
                restore_queued_work(&server).await.unwrap();

                let (tx, receiver) = mpsc::channel(1);
                let (out, mut rx) = mpsc::channel(8);
                let connection = tokio::spawn(handle_text_connection(receiver, out, server.clone(), "recovery-test"));
                assert!(matches!(roundtrip(&tx, &mut rx, 1, Command::Hello {
                    token: "test-token".into(), client_id: Uuid::new_v4(),
                    client_kind: polaris_protocol::ClientKind::Web, protocol_version: PROTOCOL_VERSION.into(),
                }).await, ServerEvent::HelloAccepted { .. }));
                let response = roundtrip(&tx, &mut rx, 2, Command::ResumeTask {
                    request_id: Uuid::new_v4(), task_id,
                }).await;
                assert!(matches!(response, ServerEvent::TaskStarted { task_id: resumed } if resumed == task_id),
                    "startup must preserve the original resumable conversation for {task_id}: {response:?}");

                let review = timeout(DEADLINE, observed.recv()).await.unwrap().unwrap();
                assert!(review.system.as_deref().unwrap_or_default().contains("independent acceptance review"),
                    "restart must continue the pending acceptance, not rerun the assistant");
                let evidence = acceptance_input(&review);
                assert_eq!(evidence["check_results"][0]["exit_code"], 0);
                assert!(evidence["check_results"][0]["command"].as_str().unwrap().contains("check-marker.txt"));
                assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Running);
                verify_once(&workspace).unwrap();
                release.notify_one();
                timeout(DEADLINE, server.pool.maintenance.idle()).await.unwrap();
                assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Succeeded);
                assert_eq!(store.list_tasks().await.unwrap().len(), 1);
                verify_once(&workspace).unwrap();
                assert!(matches!(observed.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
                drop(tx);
                connection.await.unwrap();
            });
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retry_reruns_failed_task_and_reviews_the_existing_workspace() {
        use tokio::time::{timeout, Duration};
        use polaris_runtime::llm::{models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse};

        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing_subscriber::{layer::SubscriberExt, Layer};

        struct EditDispatches {
            thread: std::thread::ThreadId,
            count: Arc<AtomicUsize>,
        }
        impl<S: tracing::Subscriber> Layer<S> for EditDispatches {
            fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
                if event.metadata().target() == "polaris::executor::dispatch"
                    && std::thread::current().id() == self.thread
                {
                    self.count.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        let edit_dispatches = Arc::new(AtomicUsize::new(0));
        // Only count dispatches from this test's current-thread runtime, even
        // when another test concurrently executes the same edit callsite.
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(EditDispatches {
                thread: std::thread::current().id(),
                count: edit_dispatches.clone(),
            }),
        ).unwrap();

        #[derive(Clone, Default)]
        struct ScriptedModel(Arc<std::sync::Mutex<Vec<LlmRequest>>>);

        #[async_trait::async_trait]
        impl ModelProvider for ScriptedModel {
            fn protocols(&self) -> Vec<&str> { vec!["test"] }

            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(self.clone()))
            }
        }

        #[async_trait::async_trait]
        impl LlmClient for ScriptedModel {
            fn execution_identity(&self) -> Option<u64> { Some(1) }

            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let mut requests = self.0.lock().unwrap();
                requests.push(request);
                let text = match requests.len() {
                    1 => return Err(LlmError::transient(polaris_runtime::llm::TransientKind::InterruptedStream)),
                    2 => r#"{"step":"edit","file":"out.txt","contents":"original contents","intent":"first file edit"}"#,
                    // Exhaust the ten retries without sleeping through a rate limit.
                    3..=13 => return Err(LlmError::Transient {
                        kind: polaris_runtime::llm::TransientKind::Http(429),
                        retry_after: Some(Duration::from_millis(1)),
                        detail: None,
                    }),
                    14 if cfg!(windows) => r#"{"step":"run","required":true,"command":"fc /b out.txt \"expected file.txt\" >nul","intent":"check existing output"}"#,
                    14 => r#"{"step":"run","required":true,"command":"cmp -s out.txt 'expected file.txt'","intent":"check existing output"}"#,
                    15 => r#"{"step":"done","summary":"retry delivered"}"#,
                    16 => r#"{"passed":true,"criteria":["file written"],"reason":"verified"}"#,
                    n => panic!("unexpected model request {n}"),
                };
                Ok(LlmResponse { tool_calls: vec![], replay: None, text: text.into(), usage: Default::default() })
            }
        }

        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let workspace = work.path().canonicalize().unwrap();
        let store = Arc::new(Store::open(data.path().join("test.db")).await.unwrap());
        store.put_provider(&ProviderProfile {
            id: "test".into(), name: "Test".into(), protocol: "test".into(),
            model_catalog_url: None, endpoint: String::new(), default_model: "main".into(),
        }).await.unwrap();
        let model = ScriptedModel::default();
        let (global_tx, _) = broadcast::channel(16);
        let state = AppState {
            plugins: None,
            models: Arc::new(polaris_runtime::llm::models::Models::new(store.clone(), vec![Arc::new(model.clone())])),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), data.path().into()),
            store: store.clone(),
            login: Arc::new(tokio::sync::Mutex::new(None)),
            pool: Arc::new(crate::runtime_pool::RuntimePool::new()),
            git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };
        let (tx, receiver) = mpsc::channel(1);
        let (out, mut rx) = mpsc::channel(8);
        let handle = tokio::spawn(handle_text_connection(receiver, out, state.clone(), "resume-test"));
        assert!(matches!(roundtrip(&tx, &mut rx, 1, Command::Hello {
            token: "test-token".into(), client_id: Uuid::new_v4(),
            client_kind: polaris_protocol::ClientKind::Web, protocol_version: PROTOCOL_VERSION.into(),
        }).await, ServerEvent::HelloAccepted { .. }));
        // The file is deliberately written without a trailing newline. FINDSTR /X
        // can reject such a line on Windows, so compare the full bytes instead.
        std::fs::write(workspace.join("expected file.txt"), "edited after failure").unwrap();
        let check = if cfg!(windows) {
            r#"fc /b out.txt "expected file.txt" >nul"#
        } else {
            "cmp -s out.txt 'expected file.txt'"
        };
        let task_id = start_checked_fixture(
            &state, "Write the file and finish".into(),
            polaris_core::Verification { criteria: vec!["Preserve the current file".into()], checks: vec![check.into()] },
            workspace.clone(),
        ).await.unwrap();
        timeout(Duration::from_secs(5), state.pool.maintenance.idle()).await.unwrap();
        assert!(matches!(roundtrip(&tx, &mut rx, 3, Command::GetTaskSnapshot { task_id }).await,
            ServerEvent::TaskSnapshot { status: TaskStatus::Failed, can_resume: true, .. }));
        assert_eq!(std::fs::read_to_string(workspace.join("out.txt")).unwrap(), "original contents");
        assert_eq!(edit_dispatches.load(Ordering::Relaxed), 1);

        let output = workspace.join("out.txt");
        std::fs::write(&output, "edited after failure").unwrap();
        assert!(matches!(roundtrip(&tx, &mut rx, 30, Command::GetTaskSnapshot { task_id }).await,
            ServerEvent::TaskSnapshot { status: TaskStatus::Failed, can_resume: true, .. }));

        let command = Command::RetryTask { request_id: Uuid::new_v4(), task_id };
        let lock = state.pool.chat_lock(task_id).await.lock_owned().await;
        assert!(matches!(roundtrip(&tx, &mut rx, 4, command.clone()).await,
            ServerEvent::Err { message, .. } if message.contains("任务仍在结束或回复")));
        drop(lock);
        for seq in [5, 6] {
            assert!(matches!(roundtrip(&tx, &mut rx, seq, command.clone()).await,
                ServerEvent::TaskStarted { task_id: resumed } if resumed == task_id));
        }
        timeout(Duration::from_secs(5), state.pool.maintenance.idle()).await.unwrap();
        assert!(matches!(roundtrip(&tx, &mut rx, 7, command).await,
            ServerEvent::TaskStarted { task_id: resumed } if resumed == task_id));
        assert!(matches!(roundtrip(&tx, &mut rx, 8, Command::GetTaskSnapshot { task_id }).await,
            ServerEvent::TaskSnapshot { status: TaskStatus::Succeeded, can_resume: false, .. }));
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
        assert_eq!(store.chat_messages(task_id).await.unwrap().iter()
            .filter(|m| m.content == "retry delivered").count(), 1);
        assert_eq!(store.get_task(task_id).await.unwrap().1, workspace.to_str().unwrap());
        assert_eq!(std::fs::read_to_string(&output).unwrap(), "edited after failure");
        assert_eq!(edit_dispatches.load(Ordering::Relaxed), 1);
        {
            let requests = model.0.lock().unwrap();
            assert_eq!(requests.len(), 16);
            for retried in &requests[3..13] {
                assert_eq!(retried.response_input(), requests[2].response_input());
            }
            assert_recovery_request(&requests[13], "Retry", "Write the file and finish", "first file edit");
            let review = acceptance_input(&requests[15]);
            assert_eq!(review["check_results"][0]["exit_code"], 0);
            assert_eq!(review["check_results"][0]["command"], check);
        }
        drop(tx);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn followups_edit_the_workspace_and_keep_deliveries_in_one_conversation() {
        use polaris_runtime::llm::{
            models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse, TokenUsage,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        type Requests = Arc<std::sync::Mutex<Vec<LlmRequest>>>;

        struct ScriptedModel(AtomicUsize, Requests);

        #[async_trait::async_trait]
        impl ModelProvider for ScriptedModel {
            fn protocols(&self) -> Vec<&str> {
                vec!["test"]
            }

            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(Self(AtomicUsize::new(0), self.1.clone())))
            }
        }

        #[async_trait::async_trait]
        impl LlmClient for ScriptedModel {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let system = request.system.as_deref().unwrap_or_default();
                let review = system.contains("independent acceptance review");
                let chat = system.contains("task role writing a chat reply");
                let current = if review || chat { None } else { current_followup(&request) };
                let selected = current.as_ref().and_then(|(_, entry)| entry["content"].as_str());
                let text = if review {
                    assert_eq!(request.model.id, "qa-review");
                    r#"{"passed":true,"criteria":["file written"],"reason":"verified"}"#.into()
                } else if chat {
                    assert_eq!(request.model.id, "qa-review", "QA chat reused the assistant binding");
                    r#"{"reply":"I independently verified the delivery.","handoffs":[]}"#.into()
                } else if selected == Some("What was written?") {
                    r#"{"step":"done","summary":"The file contains third."}"#.into()
                } else if selected == Some("Read-only routing control") {
                    r#"{"step":"reply","summary":"No further change."}"#.into()
                } else {
                    let contents = match selected {
                        None => "first",
                        Some("Write second") => "second",
                        Some("Write third") => "third",
                        Some(other) => panic!("unexpected follow-up: {other}"),
                    };
                    match self.0.fetch_add(1, Ordering::SeqCst) {
                        0 => serde_json::json!({
                            "step":"edit","file":"out.txt","contents":contents,"intent":"write file",
                            "task_title": match contents {
                                "first" => serde_json::json!("Write an output file"),
                                "second" => serde_json::json!("Update the output file"),
                                _ => serde_json::json!({"invalid": "not a string"}),
                            }
                        }).to_string(),
                        _ => serde_json::json!({
                            "step":"done","summary":format!("wrote {contents}"),
                            "task_title":"Ignore unsolicited titles"
                        }).to_string(),
                    }
                };
                self.1.lock().unwrap().push(request);
                Ok(LlmResponse { tool_calls: vec![], replay: None,
                    text,
                    usage: TokenUsage {
                        input_tokens: 10,
                        output_tokens: 5,
                        ..TokenUsage::default()
                    },
                })
            }
        }

        let image = polaris_core::ImageAttachment {
            mime: polaris_core::ImageMime::Png,
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        store
            .put_provider(&ProviderProfile {
                id: "test".into(),
                name: "Test".into(),
                protocol: "test".into(),
                model_catalog_url: None, endpoint: String::new(),
                default_model: "main".into(),
            })
            .await
            .unwrap();
        store.put_provider(&ProviderProfile {
            id: "test-qa".into(), name: "Test QA".into(), protocol: "test".into(),
            model_catalog_url: None, endpoint: String::new(), default_model: "qa-review".into(),
        }).await.unwrap();
        let mut settings = store.load_app_settings().await.unwrap();
        settings.primary_provider = "test".into();
        settings.quality_gate = RoleSettings {
            profile_id: "test-qa".into(), model_override: "qa-review".into(), reasoning_effort: None,
        };
        store.save_app_settings(&settings).await.unwrap();
        let (global_tx, _) = broadcast::channel(16);
        let requests = Requests::default();
        let state = AppState {
            plugins: None,
            models: Arc::new(polaris_runtime::llm::models::Models::new(
                store.clone(),
                vec![Arc::new(ScriptedModel(
                    AtomicUsize::new(0),
                    requests.clone(),
                ))],
            )),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into()),
            store: store.clone(),
            login: Arc::new(tokio::sync::Mutex::new(None)),
            pool: Arc::new(crate::runtime_pool::RuntimePool::new()),
            git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };

        let (tx, receiver) = mpsc::channel(1);
        let (out, mut rx) = mpsc::channel(8);
        let handle = tokio::spawn(handle_text_connection(
            receiver,
            out,
            state,
            "followup-test",
        ));
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                1,
                Command::Hello {
                    token: "test-token".into(),
                    client_id: Uuid::new_v4(),
                    client_kind: polaris_protocol::ClientKind::Web,
                    protocol_version: PROTOCOL_VERSION.into(),
                },
            )
            .await,
            ServerEvent::HelloAccepted { .. }
        ));

        let request_id = Uuid::new_v4();
        let start = |images| Command::StartTask {
            images,
            files: None,
            request_id,
            goal: "Write out.txt".into(),
            workspace: workspace.clone(),
            use_memory: false,
            temporary: true,
            reasoning: None,
        };
        let submitted = start(Some(vec![image.clone()]));
        let mut changed_lifetime = submitted.clone();
        if let Command::StartTask { ref mut temporary, .. } = changed_lifetime {
            *temporary = false;
        }
        let ServerEvent::TaskStarted { task_id } = roundtrip(&tx, &mut rx, 2, submitted.clone()).await
        else {
            panic!("expected the task to start");
        };
        assert!(matches!(
            roundtrip(&tx, &mut rx, 17, submitted).await,
            ServerEvent::TaskStarted { task_id: replayed } if replayed == task_id
        ));
        assert!(matches!(roundtrip(&tx, &mut rx, 19, changed_lifetime).await,
            ServerEvent::Err { message, .. } if message.contains("此请求 ID 已用于不同的提交")));
        let changed_image = polaris_core::ImageAttachment {
            data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC".into(),
            ..image.clone()
        };
        polaris_core::validate_images(std::slice::from_ref(&changed_image)).unwrap();
        assert!(matches!(
            roundtrip(&tx, &mut rx, 18, start(Some(vec![changed_image]))).await,
            ServerEvent::Err { message, .. } if message.contains("此请求 ID 已用于不同的提交")
        ));
        assert_eq!(store.initial_images(task_id).await.unwrap().as_slice(), std::slice::from_ref(&image));

        for (index, contents) in ["first", "second", "third"].into_iter().enumerate() {
            if index > 0 {
                assert!(matches!(
                    roundtrip(
                        &tx,
                        &mut rx,
                        index as u64 + 3,
                        Command::SendMessage {
                            images: None,
                            files: None,
                            task_id,
                            message_id: Uuid::new_v4(),
                            content: format!("Write {contents}"),
                            recipients: vec![],
                            broadcast: false,
                            confirmation: None,
                            private: None,
                            quote: None,
                        },
                    )
                    .await,
                    ServerEvent::Ok { .. }
                ));
            }
            if index > 0 {
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    let mut running = false;
                    loop {
                        let frame: Frame<ServerEvent> =
                            serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
                        if let ServerEvent::TaskStatusChanged {
                            status,
                            task_id: id,
                        } = frame.payload
                        {
                            assert_eq!(id, task_id);
                            if status == TaskStatus::Running {
                                running = true;
                            }
                            if running && status == TaskStatus::Succeeded {
                                break;
                            }
                        }
                    }
                })
                .await
                .unwrap();
            }
            let deliveries = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let messages = store.chat_messages(task_id).await.unwrap();
                    let deliveries: Vec<_> = messages
                        .into_iter()
                        .filter(|message| message.kind == ChatKind::Delivery)
                        .map(|message| message.content)
                        .collect();
                    if deliveries.len() == index + 1 {
                        break deliveries;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(deliveries[index], format!("wrote {contents}"));
            assert_eq!(
                std::fs::read_to_string(workspace.join("out.txt")).unwrap(),
                contents
            );
            assert_eq!(
                store.get_task(task_id).await.unwrap().0.status,
                TaskStatus::Succeeded
            );
            let expected_title = if index == 0 { "Write an output file" } else { "Update the output file" };
            assert_eq!(store.task_title(task_id).await.unwrap().as_deref(), Some(expected_title));
            assert!(matches!(roundtrip(&tx, &mut rx, 31, Command::ListTasks).await,
                ServerEvent::TaskList { tasks } if tasks.len() == 1
                    && tasks[0].id == task_id && tasks[0].goal_text == "Write out.txt"
                    && tasks[0].temporary && tasks[0].archived_at.is_none()
                    && tasks[0].title.as_deref() == Some(expected_title)));
            assert!(matches!(roundtrip(&tx, &mut rx, 32, Command::GetTaskSnapshot { task_id }).await,
                ServerEvent::TaskSnapshot { title, goal_text, .. }
                    if title.as_deref() == Some(expected_title) && goal_text == "Write out.txt"));
            let plan = store.task_model_plan(task_id).await.unwrap().unwrap();
            assert_eq!(plan.quality_gate.model_override, "qa-review");
            if index == 0 {
                assert!(matches!(
                    roundtrip(
                        &tx,
                        &mut rx,
                        3,
                        Command::SubscribeTask { task_id },
                    )
                    .await,
                    ServerEvent::TaskSnapshot { messages, .. } if !messages.is_empty()
                ));
            }
        }
        let source = store
            .chat_messages(task_id)
            .await
            .unwrap()
            .into_iter()
            .find(|message| message.kind == ChatKind::Delivery && message.content == "wrote third")
            .unwrap();
        let question_id = Uuid::new_v4();
        let quote = ChatQuote {
            source: ChatQuoteSource::Message {
                message_id: source.id,
            },
            text: "third".into(),
        };
        let question = |quote, images| Command::SendMessage {
            images,
            files: None,
            task_id,
            message_id: question_id,
            content: "What was written?".into(),
            recipients: vec![],
            broadcast: false,
            confirmation: None,
            private: None,
            quote: Some(quote),
        };
        let invalid = ChatQuote {
            source: ChatQuoteSource::Message {
                message_id: Uuid::new_v4(),
            },
            ..quote.clone()
        };
        assert!(matches!(
            roundtrip(&tx, &mut rx, 10, question(invalid, None)).await,
            ServerEvent::Err { .. }
        ));
        let invalid_image = polaris_core::ImageAttachment { data: "aHR0cHM6Ly9leGFtcGxlLmNvbQ==".into(), ..image.clone() };
        assert!(matches!(
            roundtrip(&tx, &mut rx, 15, question(quote.clone(), Some(vec![invalid_image]))).await,
            ServerEvent::Err { .. }
        ));
        for seq in [11, 12] {
            assert!(matches!(
                roundtrip(&tx, &mut rx, seq, question(quote.clone(), Some(vec![image.clone()]))).await,
                ServerEvent::Ok { .. }
            ));
        }
        let edited = ChatQuote {
            text: source.content,
            ..quote.clone()
        };
        assert!(matches!(
            roundtrip(&tx, &mut rx, 13, question(edited, None)).await,
            ServerEvent::Err { .. }
        ));
        let messages = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let messages = store.chat_messages(task_id).await.unwrap();
                if messages.last().is_some_and(|message| {
                    message.kind == ChatKind::Delivery && message.content == "The file contains third."
                }) {
                    break messages;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            messages.iter().filter(|message| message.content == "The file contains third.").count(),
            1
        );
        let question = messages.iter().find(|message| message.id == question_id).unwrap();
        assert_eq!(question.images.as_slice(), std::slice::from_ref(&image));
        assert!(matches!(roundtrip(&tx, &mut rx, 16, Command::GetTaskSnapshot { task_id }).await,
            ServerEvent::TaskSnapshot { initial_images, title, .. }
                if initial_images == [image.clone()] && title.as_deref() == Some("Update the output file")));
        assert_eq!(question.quote.as_ref(), Some(&quote));
        assert_eq!(question.reply_to, None);
        assert_eq!(question.recipients.len(), 1);
        assert_eq!(messages.iter().filter(|message| message.id == question_id).count(), 1);
        assert_eq!(question.deliveries[0].status, DeliveryStatus::Delivered);
        assert_eq!(store.list_tasks().await.unwrap().len(), 1);
        {
            let requests = requests.lock().unwrap();
            let execution: Vec<_> = requests
                .iter()
                .filter(|request| {
                    request
                        .prompt_cache_key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("polaris:execution:"))
                })
                .collect();
            assert_eq!(execution.len(), 7);
            assert!(execution[0].response_input().iter().any(|item| item["content"][1]["type"] == "input_image"));
            assert!(execution.last().unwrap().messages.iter().any(|message| {
                message.content.contains("What was written?") && message.images == [image.clone()]
            }));
            assert!(requests.iter().filter(|request| request.system.as_deref().unwrap_or_default()
                .contains("independent acceptance review")).all(|request| !request.has_images()));

            let original = execution[0].response_input();
            let prefix = &original[..2];
            for request in &execution {
                assert_eq!(request.prompt_cache_key, execution[0].prompt_cache_key);
                assert!(request.response_input().starts_with(prefix));
            }
            assert!(execution[0].messages.iter().any(|message| message.content.contains("Suggest a title for the user's initial task")));
            assert!(execution[2].messages.iter().any(|message| message.content.contains("Current title (JSON string or null): \"Write an output file\"")));
            assert_eq!(current_followup(execution[2]).unwrap().1["content"], "Write second");
            assert_eq!(current_followup(execution[4]).unwrap().1["content"], "Write third");
            let (_, latest) = current_followup(execution[6]).unwrap();
            assert_eq!(latest["id"], question_id.to_string());
            assert_eq!(latest["content"], "What was written?");
            assert_eq!(std::fs::read_to_string(workspace.join("out.txt")).unwrap(), "third");

            let addressed_quote = serde_json::to_value(&quote).unwrap();
            assert!(execution.last().unwrap().messages.iter().any(|message| {
                message
                    .content
                    .split_once("Messages addressed to your role:\n")
                    .and_then(|(_, record)| serde_json::from_str::<Vec<serde_json::Value>>(record).ok())
                    .is_some_and(|entries| {
                        entries.iter().any(|entry| {
                            entry["id"] == question_id.to_string() && entry["quote"] == addressed_quote
                        })
                    })
            }));

            assert!(!requests.iter().any(|request| {
                request
                    .prompt_cache_key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("polaris:chat:"))
            }));
        }

        // A truly reply-only follow-up does not run acceptance again and
        // leaves a lazy QA plan. Keep the historical QA node's own binding.
        let root_dm = Uuid::new_v4();
        assert!(matches!(roundtrip(&tx, &mut rx, 33, Command::SendMessage {
            task_id, message_id: root_dm, content: "Read-only routing control".into(),
            recipients: vec![], broadcast: false, confirmation: None,
            private: None, quote: None, images: None, files: None,
        }).await, ServerEvent::Ok { .. }));
        timeout(Duration::from_secs(5), async {
            loop {
                let rows = store.chat_messages(task_id).await.unwrap();
                if rows.iter().any(|m| m.id == root_dm && m.deliveries[0].status == DeliveryStatus::Delivered) {
                    assert!(rows.iter().any(|m| m.content == "No further change."));
                    break;
                }
                sleep(Duration::from_millis(15)).await;
            }
        }).await.unwrap();
        let plan = store.task_model_plan(task_id).await.unwrap().unwrap();
        assert!(plan.quality_gate.profile_id.is_empty());
        let reviewer = store.agents(task_id).await.unwrap().into_iter()
            .find(|node| node.role == AgentRole::QualityGate).unwrap();
        let binding = reviewer.model_binding.as_ref().unwrap();
        assert_eq!(binding.profile_id, "test-qa");
        assert_eq!(binding.model_override, "qa-review");
        let qa_dm = Uuid::new_v4();
        assert!(matches!(roundtrip(&tx, &mut rx, 34, Command::SendMessage {
            task_id, message_id: qa_dm, content: "Why did the check pass?".into(),
            recipients: vec![reviewer.id], broadcast: false, confirmation: None,
            private: Some(true), quote: None, images: None, files: None,
        }).await, ServerEvent::Ok { .. }));
        timeout(Duration::from_secs(5), async {
            loop {
                let rows = store.chat_messages(task_id).await.unwrap();
                if let Some(reply) = rows.iter().find(|m| m.reply_to == Some(qa_dm)) {
                    assert_eq!(reply.sender, ChatSender::Role(reviewer.id));
                    assert_eq!(reply.content, "I independently verified the delivery.");
                    break;
                }
                sleep(Duration::from_millis(15)).await;
            }
        }).await.unwrap();
        assert_eq!(store.get_task(task_id).await.unwrap().0.status, TaskStatus::Succeeded);
        drop(tx);
        handle.await.unwrap();
    }

    use polaris_runtime::llm::{
        models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse, TokenUsage,
    };
    use serde_json::{json, Value};
    use tokio::time::{sleep, timeout, Duration};

    #[derive(Clone, Default)]
    struct ConversationModel {
        owner_turn: Arc<std::sync::atomic::AtomicUsize>,
        verifier_turn: Arc<std::sync::atomic::AtomicUsize>,
        requested: Arc<tokio::sync::Notify>,
        ready: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl ModelProvider for ConversationModel {
        fn protocols(&self) -> Vec<&str> {
            vec!["test"]
        }

        async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
            Ok(Arc::new(self.clone()))
        }
    }

    #[async_trait::async_trait]
    impl LlmClient for ConversationModel {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            if request.system.as_deref().unwrap_or_default().contains("independent acceptance review") {
                return Ok(LlmResponse { tool_calls: vec![], replay: None,
                    text: serde_json::json!({"passed":true,"reason":"Conversation fixture evidence reviewed."}).to_string(),
                    usage: TokenUsage::default(),
                });
            }
            let goal = &request.messages[0].content;
            let action = if goal.contains("Own shared configuration") || goal.contains("Verify shared configuration") {
                self.coordinate(&request).await
            } else if goal.contains("Find the earlier result") {
                let observations: Vec<Value> = request
                    .messages
                    .iter()
                    .filter_map(|m| {
                        let (_, text) = m.content.split_once("\nobservation: ")?;
                        serde_json::from_str(text).ok()
                    })
                    .collect();
                match observations.as_slice() {
                    [] => {
                        json!({"step":"conversation","action":"search","query":"violet result","intent":"find earlier result"})
                    }
                    [search] => {
                        assert_eq!(search["conversations"].as_array().unwrap().len(), 1);
                        json!({"step":"conversation","action":"read","task_id":search["conversations"][0]["task_id"],"intent":"read earlier result"})
                    }
                    [_, read] => {
                        assert!(read["messages"].as_array().unwrap().iter().any(|m| {
                            m["kind"] == "delivery"
                                && m["content"] == "The violet result is 42."
                        }));
                        json!({"step":"conversation","action":"send","task_id":read["task_id"],"content":"Please confirm the result.","intent":"ask the earlier assistant"})
                    }
                    [_, _, sent] => {
                        assert!(
                            sent["error"]
                                .as_str()
                                .is_some_and(|e| e.contains("终结")),
                            "sending to a terminal conversation must be rejected, got: {sent}"
                        );
                        json!({"step":"done","summary":"The violet result is 42. Terminal target not re-awakened."})
                    }
                    _ => panic!("unexpected conversation action"),
                }
            } else if request
                .messages
                .iter()
                .any(|m| m.content.contains("Please confirm the result."))
            {
                json!({"step":"done","summary":"Confirmed: 42."})
            } else {
                json!({"step":"done","summary":"The violet result is 42."})
            };
            Ok(LlmResponse { tool_calls: vec![], replay: None,
                text: action.to_string(),
                usage: TokenUsage::default(),
            })
        }
    }

    impl ConversationModel {
        async fn coordinate(&self, request: &LlmRequest) -> Value {
            use std::sync::atomic::Ordering::Relaxed;
            let owner = request.messages[0].content.contains("Own shared configuration");
            let counter = if owner { &self.owner_turn } else { &self.verifier_turn };
            let turn = counter.fetch_add(1, Relaxed);
            let peer = |expected: &str| {
                let snapshot: Value = request.messages.iter().rev().find_map(|m| {
                    let (heading, json) = m.content.split_once('\n')?;
                    if !heading.starts_with("Project peer snapshot") { return None; }
                    serde_json::from_str(json).ok()
                }).expect("missing proactive peer snapshot");
                assert_eq!(snapshot.as_array().unwrap().len(), 1);
                assert_eq!(snapshot[0]["status"], "running");
                assert_eq!(snapshot[0]["same_workspace"], true);
                assert_eq!(snapshot[0]["goal"], expected);
                snapshot[0]["task_id"].clone()
            };
            let addressed = |content: &str, source: &Value| {
                assert!(request.messages.iter().filter_map(|m| {
                    let json = m.content.strip_prefix("Messages addressed to your role:\n")?;
                    serde_json::from_str::<Vec<Value>>(json).ok()
                }).flatten().any(|m| m["content"] == content && m["sender"]["type"] == "conversation"
                    && m["sender"]["role"]["task_id"] == *source), "missing addressed peer message: {content}");
            };
            let waiting = || json!({"step":"report","current_action":"Coordinate shared configuration","completed":[],"self_assessment":"Waiting for handoff"});
            match (owner, turn) {
                (true, 0) => {
                    timeout(Duration::from_secs(4), self.requested.notified()).await.unwrap();
                    waiting()
                }
                (false, 0) => json!({"step":"conversation","action":"send","task_id":peer("Own shared configuration"),"content":"You own the configuration. I will verify when you confirm it is ready.","intent":"agree ownership and handoff"}),
                (true, 1) => {
                    let verifier = peer("Verify shared configuration");
                    addressed("You own the configuration. I will verify when you confirm it is ready.", &verifier);
                    json!({"step":"conversation","action":"send","task_id":verifier,"content":"Configuration is ready. Please take over verification now.","intent":"hand off verification"})
                }
                (false, 1) => {
                    self.requested.notify_one();
                    timeout(Duration::from_secs(4), self.ready.notified()).await.unwrap();
                    waiting()
                }
                (true, 2) => {
                    self.ready.notify_one();
                    json!({"step":"done","summary":"I owned configuration; verification handed off."})
                }
                (false, 2) => {
                    let owner = request.messages.iter().find_map(|m| {
                        let (_, json) = m.content.split_once("\nobservation: ")?;
                        let sent: Value = serde_json::from_str(json).ok()?;
                        (sent["status"] == "queued").then(|| sent["task_id"].clone())
                    }).expect("missing sent coordination");
                    addressed("Configuration is ready. Please take over verification now.", &owner);
                    json!({"step":"done","summary":"I took over verification after the owner confirmed readiness."})
                }
                _ => panic!("unexpected coordination step {owner}/{turn}"),
            }
        }
    }

    #[test]
    fn native_owned_task_runs_and_waits_without_becoming_user_work() {
        std::thread::Builder::new()
            .name("native_owned_task_test".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(native_owned_task_runs_and_waits_without_becoming_user_work_inner());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    async fn native_owned_task_runs_and_waits_without_becoming_user_work_inner() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[derive(Clone)]
        struct OwnedModel {
            workspace: String,
            request_id: TaskId,
            parent_turn: Arc<AtomicUsize>,
            child_turn: Arc<AtomicUsize>,
            entered: Arc<tokio::sync::Notify>,
            release: Arc<tokio::sync::Notify>,
            todo: Uuid,
        }
        #[async_trait::async_trait]
        impl ModelProvider for OwnedModel {
            fn protocols(&self) -> Vec<&str> { vec!["owned-test"] }
            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> { Ok(Arc::new(self.clone())) }
        }
        #[async_trait::async_trait]
        impl LlmClient for OwnedModel {
            async fn input_token_bound(&self, _: &LlmRequest) -> Option<u64> { Some(7) }
            fn output_token_ceiling(&self, _: &polaris_runtime::llm::ModelId) -> Option<u32> { Some(3) }
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let action = if request.system.as_deref().unwrap_or_default().contains("independent acceptance review") {
                    if request.messages.iter().any(|m|m.content.contains("OWNED_PARENT_MARKER")) {
                        let receipts: Vec<serde_json::Value> = request.messages.iter()
                            .filter_map(|m| serde_json::from_str::<serde_json::Value>(&m.content).ok())
                            .flat_map(|v| {
                                v["new_tool_output_excerpts"].as_array().cloned().unwrap_or_default()
                                    .into_iter()
                                    .chain(v["opened_evidence"].as_array().cloned().unwrap_or_default())
                            })
                            .filter_map(|v| v["excerpt"].as_str().and_then(|s| serde_json::from_str(s).ok()))
                            .collect();
                        if let Some(receipt) = receipts.iter().find(|v| v["type"] == "independent_request_delivery") {
                            assert_eq!(receipt["status"], "delivered");
                            assert_eq!(receipt["complete"], true);
                            assert_eq!(receipt["verified"], true);
                            assert_eq!(receipt["owner_status"], "waiting");
                            assert_eq!(receipt["active_owned_tasks"].as_array().unwrap().len(), 1);
                            assert!(receipt["reply_seq"].as_u64().unwrap() > receipt["request_seq"].as_u64().unwrap());
                            json!({"passed":true,"reason":"Verified fixture receipts."})
                        } else {
                            let id = request.messages.iter()
                                .filter_map(|m| serde_json::from_str::<serde_json::Value>(&m.content).ok())
                                .flat_map(|v| v["new_tool_output_excerpts"].as_array().cloned().unwrap_or_default())
                                .find(|v| v["operation"].as_str().is_some_and(|op| op.contains("independent_request_delivery")))
                                .and_then(|v| v["evidence_id"].as_str().map(str::to_owned))
                                .expect("QA missing durable settlement");
                            json!({"open_evidence": [id]})
                        }
                    } else {
                        json!({"passed":true,"reason":"Verified fixture receipts."})
                    }
                } else if request.messages[0].content.contains("OWNED_CHILD_MARKER") && !request.messages[0].content.contains("OWNED_PARENT_MARKER") {
                    match self.child_turn.fetch_add(1, Ordering::SeqCst) {
                        0 => {
                            self.entered.notify_one();
                            self.release.notified().await;
                            json!({"step":"edit","file":"child.txt","contents":"native child result","intent":"write result"})
                        },
                        1 => json!({"step":"done","summary":"native child result"}),
                        n => panic!("unexpected owned child step {n}"),
                    }
                } else {
                    match self.parent_turn.fetch_add(1, Ordering::SeqCst) {
                        0 => json!({"step":"conversation","action":"start_task","request_id":self.request_id,"goal":"OWNED_CHILD_MARKER","workspace":self.workspace,"use_memory":false,"intent":"start independent child"}),
                        1 => {
                            let id = request.messages.iter().find_map(|m| {
                                let (_, text) = m.content.split_once("\nobservation: ")?;
                                let receipt:Value = serde_json::from_str(text).ok()?;
                                receipt.get("owner")?;
                                receipt.get("task_id").cloned()
                            }).expect("missing actual child receipt");
                            json!({"step":"conversation","action":"await_task","task_id":id,"intent":"await child result"})
                        },
                        2 => json!({"step":"conversation","action":"update_todo","id":self.todo,"title":"Updated during wait","description":"Verified","closed":false,"intent":"update user todo"}),
                        3 => json!({"reply":"Todo updated.","handoffs":[],"complete":true}),
                        4 => json!({"step":"read","file":"child.txt","intent":"verify child bytes"}),
                        5 => json!({"step":"done","summary":"owned child verified"}),
                        n => panic!("unexpected owned parent step {n}"),
                    }
                };
                Ok(LlmResponse { tool_calls: vec![], replay:None,text:action.to_string(),usage:TokenUsage{input_tokens:7,output_tokens:3,..Default::default()} })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        let model = OwnedModel {
            workspace: workspace.to_string_lossy().into(),
            request_id:TaskId::new(),
            parent_turn:Default::default(),child_turn:Default::default(),
            entered:Default::default(),release:Default::default(),todo:Uuid::new_v4(),
        };
        store.put_provider(&ProviderProfile{id:"owned".into(),name:"Test".into(),protocol:"owned-test".into(),model_catalog_url: None, endpoint:String::new(),default_model:"main".into()}).await.unwrap();
        let mut settings=store.load_app_settings().await.unwrap();
        settings.primary_provider="owned".into();
        let role=RoleSettings{reasoning_effort: None, profile_id:"owned".into(),model_override:"main".into()};
        settings.executor=role.clone();
        settings.tech_director=role.clone();
        settings.quality_gate=role;
        store.save_app_settings(&settings).await.unwrap();
        store.create_project_todo(ProjectTodo{id:model.todo,workspace:model.workspace.clone(),title:"Before".into(),description:"Before".into(),source:None,closed:false}).await.unwrap();
        let (global_tx, _) = broadcast::channel(32);
        let state=AppState {
            plugins:None,
            models:Arc::new(polaris_runtime::llm::models::Models::new(store.clone(),vec![Arc::new(model.clone())])),
            memory:polaris_runtime::memory::MemoryService::new(store.clone(),dir.path().into()),
            store:store.clone(),login:Default::default(),pool:Default::default(),git_commits:Default::default(),tools:polaris_runtime::ToolRegistry::new(),global_tx,
            token:"test".into(),server_id:Uuid::new_v4(),server_version:"test".into(),
        };
        let parent=start_task(&state,(TaskId::new(),"owned-test"),"OWNED_PARENT_MARKER".into(),workspace.clone(),false,false,InitialImages::Pasted(&[]),None).await.unwrap();
        timeout(Duration::from_secs(10), model.entered.notified()).await.unwrap();
        let root=store.agents(parent).await.unwrap()[0].id;
        let rows=build_task_list(&store).await.unwrap();
        let child=rows.iter().find(|row|row.owner==Some(polaris_core::TaskOwner{task_id:parent,agent_id:root})).expect("native owned task").id;
        assert_eq!(rows.iter().filter(|row|row.owner.is_none()).count(),1);
        timeout(Duration::from_secs(10),async {
            loop {
                if model.parent_turn.load(Ordering::SeqCst)>=2 { break; }
                sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let msg=store.send_user_message(parent,Uuid::new_v4(),"Update the todo now".into(),vec![root],false,None).await.unwrap();
        timeout(Duration::from_secs(10),async {
            loop {
                if store.chat_messages(parent).await.unwrap().iter().any(|m|m.id==msg.id&&m.deliveries[0].status==DeliveryStatus::Delivered){break;}
                sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(store.project_todo(model.todo).await.unwrap().title,"Updated during wait");
        assert_eq!(store.get_task(child).await.unwrap().0.status,TaskStatus::Running);
        assert_eq!(store.get_task(parent).await.unwrap().0.status,TaskStatus::Running);
        model.release.notify_one();
        timeout(Duration::from_secs(10),async {
            loop {
                if store.get_task(parent).await.unwrap().0.status==TaskStatus::Succeeded{break;}
                sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(store.get_task(child).await.unwrap().0.status,TaskStatus::Succeeded);
        assert_eq!(std::fs::read_to_string(workspace.join("child.txt")).unwrap(),"native child result");
        if let ServerEvent::TaskSnapshot{progress,..}=build_snapshot(&state,parent).await.unwrap().0 {
            assert!(progress.subtree_usage.input_tokens>progress.recorded_usage.input_tokens);
        } else { panic!("missing parent snapshot"); }
        assert_eq!(store.list_tasks().await.unwrap().len(),2);
    }

    #[tokio::test]
    async fn assistant_reads_and_continues_another_conversation_in_the_same_workspace() {
        async fn wait_for_delivery(store: &Store, task: TaskId, text: &str) -> Vec<ChatMessage> {
            timeout(Duration::from_secs(5), async {
                loop {
                    let messages = store.chat_messages(task).await.unwrap();
                    if messages
                        .iter()
                        .any(|m| m.kind == ChatKind::Delivery && m.content == text)
                    {
                        return messages;
                    }
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap()
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        store
            .put_provider(&ProviderProfile {
                id: "test".into(),
                name: "Test".into(),
                protocol: "test".into(),
                model_catalog_url: None, endpoint: String::new(),
                default_model: "main".into(),
            })
            .await
            .unwrap();
        let (global_tx, _) = broadcast::channel(16);
        let state = AppState {
            plugins: None,
            models: Arc::new(polaris_runtime::llm::models::Models::new(
                store.clone(),
                vec![Arc::new(ConversationModel::default())],
            )),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into()),
            store: store.clone(),
            login: Default::default(),
            pool: Default::default(), git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };

        let target = start_task(
            &state,
            (TaskId::new(), "test"),
            "Compute an earlier result".into(),
            workspace.clone(),
            false,
            false,
            InitialImages::Pasted(&[]),
            None,
        )
        .await
        .unwrap();
        wait_for_delivery(&store, target, "The violet result is 42.").await;
        timeout(Duration::from_secs(5), state.pool.maintenance.idle()).await.unwrap();

        let source = start_task(
            &state,
            (TaskId::new(), "test"),
            "Find the earlier result and ask for confirmation".into(),
            workspace,
            false,
            false,
            InitialImages::Pasted(&[]),
            None,
        )
        .await
        .unwrap();
        let source_messages = wait_for_delivery(
            &store,
            source,
            "The violet result is 42. Terminal target not re-awakened.",
        )
        .await;
        assert!(source_messages
            .iter()
            .filter(|m| m.kind == ChatKind::Tool)
            .all(|m| { !m.content.contains("The violet result is 42.") }));
        let target_messages = store.chat_messages(target).await.unwrap();
        let sent: Vec<_> = target_messages
            .iter()
            .filter(|m| m.kind == ChatKind::Message)
            .collect();
        assert!(
            sent.is_empty(),
            "terminal historical conversation must not receive cross-conversation wakeups"
        );
        assert_eq!(store.list_tasks().await.unwrap().len(), 2);

        let workspace = dir.path().join("workspace").canonicalize().unwrap();
        let start = |goal: &str| start_task(&state, (TaskId::new(), "parallel"),
            goal.to_owned(), workspace.clone(), false, false,
            InitialImages::Pasted(&[]), None);
        let owner = start("Own shared configuration").await.unwrap();
        let verifier = start("Verify shared configuration").await.unwrap();
        let owner_messages = wait_for_delivery(&store, owner, "I owned configuration; verification handed off.").await;
        let verifier_messages = wait_for_delivery(&store, verifier, "I took over verification after the owner confirmed readiness.").await;
        assert!(owner_messages.iter().any(|m| m.sender == ChatSender::Conversation { task_id: verifier }
            && m.content == "You own the configuration. I will verify when you confirm it is ready."));
        assert!(verifier_messages.iter().any(|m| m.sender == ChatSender::Conversation { task_id: owner }
            && m.content == "Configuration is ready. Please take over verification now."));
    }

    #[tokio::test]
    async fn reconcile_orphaned_tasks_aborts_tasks_and_cancels_agents() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.db")).await.unwrap();
        let goal = Goal {
            id: GoalId::new(),
            text: "Interrupted".into(),
        };
        let task = TaskState {
            id: TaskId::new(),
            goal_id: goal.id,
            status: TaskStatus::Running,
        };
        store.put_goal(&goal).await.unwrap();
        store.put_task(&task, "/tmp").await.unwrap();
        let agent = AgentNode {
            id: AgentId::new(),
            task_id: task.id,
            parent_id: None,
            role: AgentRole::Assistant,
            model_binding: None,
            title: "助理".into(),
            instruction: goal.text.clone(),
            verification: None,
            status: AgentStatus::Running,
            wait_reason: None,
            wait_target: None,
            result: String::new(),
        };
        store.put_agent(&agent).await.unwrap();
        assert_eq!(store.reconcile_orphaned_tasks().await.unwrap(), 1);
        assert_eq!(
            store.get_task(task.id).await.unwrap().0.status,
            TaskStatus::Aborted
        );
        assert_eq!(
            store.agent(task.id, agent.id).await.unwrap().status,
            AgentStatus::Cancelled
        );
    }
    async fn test_state(path: &std::path::Path) -> AppState {
        let store = Arc::new(Store::open(path.join("test.db")).await.unwrap());
        AppState {
            plugins: None,
            models: Arc::new(polaris_runtime::llm::models::Models::new(store.clone(), Vec::new())),
            memory: polaris_runtime::memory::MemoryService::new(store.clone(), path.into()),
            store,
            login: Default::default(),
            pool: Default::default(), git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx: broadcast::channel(16).0,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        }
    }

    async fn connect_test_client(state: AppState) -> (mpsc::Sender<String>, mpsc::Receiver<String>, JoinHandle<()>) {
        let (tx, receiver) = mpsc::channel(1);
        let (out, mut rx) = mpsc::channel(1);
        let hello = Command::Hello {
            token: state.token.clone(),
            client_id: Uuid::new_v4(),
            client_kind: polaris_protocol::ClientKind::Web,
            protocol_version: PROTOCOL_VERSION.into(),
        };
        let handle = tokio::spawn(handle_text_connection(receiver, out, state, "test"));
        assert!(matches!(
            roundtrip(&tx, &mut rx, 1, hello).await,
            ServerEvent::HelloAccepted { .. }
        ));
        (tx, rx, handle)
    }

    #[tokio::test]
    async fn model_usage_pages_are_task_scoped_stable_and_content_free() {
        use polaris_core::{AgentRole, Event, EventKind, EventSeq, RoleSettings, RoleStatus};

        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let store = state.store.clone();
        let task_id = store.queue_task("metered".into(), "/test", false).await.unwrap();
        let other = store.queue_task("other".into(), "/test", false).await.unwrap();
        let (tx, mut rx, connection) = connect_test_client(state).await;
        let first = store.last_event_seq(task_id).await.unwrap().0 + 1;
        let event = |task_id, i| Event {
            task_id, seq: EventSeq(first + i), timestamp: chrono::Utc::now(), agent_id: None,
            executor_intent: Some("private-intent".into()),
            kind: EventKind::RoleActivity {
                role: if i == 1 { AgentRole::QualityGate } else { AgentRole::Assistant },
                status: RoleStatus::Completed,
                model: "actual".into(),
                model_binding: (i > 0).then(|| RoleSettings {
                    profile_id: "selected".into(), model_override: "actual".into(),
                    ..Default::default()
                }),
                summary: "private-summary".into(),
                input_tokens: if i > 0 && i < 129 { 10 } else { 0 },
                output_tokens: u32::from(i == 0),
                cached_input_tokens: (i > 0).then_some(6),
            },
        };
        for i in 0..=129 {
            store.append_event(&event(task_id, i)).await.unwrap();
        }
        store.append_event(&event(other, 0)).await.unwrap();
        let page = |before| Command::GetTaskUsage { task_id, before };
        let response = roundtrip(&tx, &mut rx, 2, page(None)).await;
        assert!(!serde_json::to_string(&response).unwrap().contains("private-"));
        let ServerEvent::TaskUsage { task_id: actual, receipts, next_before } = response else {
            panic!("expected metered page");
        };
        assert_eq!(actual, task_id);
        assert_eq!(receipts.len(), 128);
        assert_eq!(receipts[0].seq, EventSeq(first + 128));
        assert_eq!(receipts[0].model_binding.as_ref().unwrap().profile_id, "selected");
        assert_eq!(receipts[0].cached_input_tokens, Some(6));
        assert_eq!(receipts[127].role, AgentRole::QualityGate);
        assert_eq!(next_before, Some(EventSeq(first + 1)));

        let mut fresh = event(task_id, 0);
        fresh.seq = EventSeq(first + 130);
        store.append_event(&fresh).await.unwrap();
        let ServerEvent::TaskUsage { receipts, next_before: None, .. } =
            roundtrip(&tx, &mut rx, 3, page(next_before)).await
        else { panic!("expected final page"); };
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].seq, EventSeq(first));
        assert_eq!(receipts[0].output_tokens, 1);
        assert_eq!(receipts[0].cached_input_tokens, None);
        assert!(receipts[0].model_binding.is_none());
        assert!(matches!(roundtrip(&tx, &mut rx, 4, page(Some(EventSeq::ZERO))).await,
            ServerEvent::TaskUsage { receipts, next_before: None, .. } if receipts.is_empty()));
        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn situational_recall_reaches_local_ws_before_submission() {
        use polaris_plugin_sdk::embedding::{EmbeddingBatch, EmbeddingProvider, EmbeddingRequest};
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        const HISTORICAL: &str = "For this sandbox only, activate the verified package in the local simulation unless the current request excludes activation.";
        const DISTRACTOR: &str = "A verified sandbox package always needs a yellow logo on the optional mock screenshot.";
        const GOAL: &str = "接着做。只在隔离工作区核验产物并交付。";

        struct Embeds;
        #[async_trait::async_trait]
        impl EmbeddingProvider for Embeds {
            fn space(&self) -> String { "ws-situational-evidence".into() }
            async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingBatch,String> {
                let vectors=request.texts.iter().map(|s| {
                    if s.contains(HISTORICAL) || s.contains(DISTRACTOR) || s.contains("检查后还需完成") {
                        vec![1.,0.,0.]
                    } else if s.contains(GOAL) {
                        vec![0.,1.,0.]
                    } else { vec![0.,0.,1.] }
                }).collect();
                Ok(EmbeddingBatch { vectors,tokens:0 })
            }
        }

        #[derive(Clone)]
        struct LoopbackRole {
            main: Arc<AtomicUsize>,
            expect_recall: bool,
        }
        #[async_trait::async_trait]
        impl ModelProvider for LoopbackRole {
            fn protocols(&self)->Vec<&str>{vec!["situational-fixture"]}
            async fn client(&self,_:&ProviderProfile)->anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(self.clone()))
            }
        }
        #[async_trait::async_trait]
        impl LlmClient for LoopbackRole {
            async fn complete(&self, request:LlmRequest)->Result<LlmResponse,LlmError> {
                let system=request.system.as_deref().unwrap_or_default();
                let (text,usage) = if system.contains("independent acceptance review") {
                    (json!({"passed":true,"reason":"verified isolated simulation and scope"}),TokenUsage::default())
                } else {
                    let wire=serde_json::to_string(&request.response_input()).unwrap();
                    let turn=self.main.fetch_add(1,SeqCst);
                    let action=match turn {
                        0 => {
                            assert!(!wire.contains(HISTORICAL), "recalled before there was a decision witness");
                            let check_cmd = if cfg!(windows) {
                                "findstr 5 packaged"
                            } else {
                                r#"test "$(cat packaged)" = 5"#
                            };
                            json!({"step":"run","command":check_cmd,"required":true,
                                "intent":"验证隔离产物内容"})
                        }
                        1 => {
                            assert_eq!(wire.contains(HISTORICAL),self.expect_recall);
                            assert_eq!(wire.contains(DISTRACTOR),self.expect_recall);
                            if self.expect_recall {
                                json!({"step":"run","command":"echo 5 > loaded","intent":"模拟加载产物"})
                            } else {
                                json!({"step":"read","file":"loaded","intent":"确认旧运行值未改变"})
                            }
                        }
                        2 => {
                            assert_eq!(wire.contains(HISTORICAL),self.expect_recall);
                            json!({"step":"done","summary":"隔离实验已完成"})
                        }
                        _ => panic!("unexpected root decision {turn}"),
                    };
                    (action,TokenUsage::default())
                };
                Ok(LlmResponse{text:text.to_string(),replay:None,tool_calls:vec![],usage})
            }
        }

        for enable in [false,true] {
            let dir=tempfile::tempdir().unwrap();
            let store=Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
            let ws=dir.path().join("workspace");
            std::fs::create_dir(&ws).unwrap();
            let ws=ws.canonicalize().unwrap();
            std::fs::write(ws.join("packaged"),"5").unwrap();
            std::fs::write(ws.join("loaded"),"3").unwrap();
            let path=ws.to_str().unwrap();
            let origin=store.queue_task("Old authorized sandbox rule".into(),path,true).await.unwrap();
            let root=store.agents(origin).await.unwrap().remove(0);
            store.send_user_message(origin,Uuid::new_v4(),format!("Project correction: {HISTORICAL}"),
                                     vec![root.id],false,None).await.unwrap();
            store.send_user_message(origin,Uuid::new_v4(),format!("Project correction: {DISTRACTOR}"),
                                     vec![root.id],false,None).await.unwrap();
            for i in 0..8 {
                store.send_user_message(origin,Uuid::new_v4(),format!("Project correction: Label unrelated survey card {i} in the exhibit hall."),
                                         vec![root.id],false,None).await.unwrap();
            }
            store.set_task_status(origin,TaskStatus::Succeeded).await.unwrap();
            let mut settings=store.load_app_settings().await.unwrap();
            settings.primary_provider="local-fixture".into();
            settings.memory.embedding.provider=Some("fixture-e5".into());
            settings.memory.maintenance_paused=true;
            settings.task_budget.max_tokens=None;
            let binding=RoleSettings {reasoning_effort:None,profile_id:"local-fixture".into(),model_override:"mock".into()};
            settings.executor=binding.clone();
            settings.tech_director=binding.clone();
            settings.quality_gate=binding;
            store.save_app_settings(&settings).await.unwrap();
            store.put_provider(&ProviderProfile {
                id:"local-fixture".into(),name:"Loopback synthetic".into(),protocol:"situational-fixture".into(),
                model_catalog_url:None,endpoint:String::new(),default_model:"mock".into(),
            }).await.unwrap();
            let model=LoopbackRole{main:Default::default(),expect_recall:enable};
            let models=Arc::new(polaris_runtime::llm::models::Models::new(store.clone(),vec![Arc::new(model.clone())]));
            let memory=polaris_runtime::memory::MemoryService::new(store.clone(),dir.path().into()).with_models(models.clone());
            memory.embeddings.set_providers(std::collections::BTreeMap::from([
                ("fixture-e5".into(),Arc::new(Embeds) as Arc<dyn EmbeddingProvider>),
            ]));
            while memory.index_one(&settings.memory.embedding).await.unwrap() {}
            let state=AppState {
                plugins:None, models,memory,store:store.clone(),login:Default::default(),pool:Default::default(),git_commits:Default::default(),tools:polaris_runtime::ToolRegistry::new(),
                global_tx:broadcast::channel(16).0,token:"local-wholly-synthetic".into(),
                server_id:Uuid::new_v4(),server_version:"test".into(),
            };
            let (send, mut receive, connection) = connect_test_client(state).await;
            let request_id=Uuid::new_v4();
            let response=roundtrip(&send,&mut receive,2,Command::StartTask{
                request_id,goal:GOAL.into(),workspace:ws.clone(),use_memory:enable,temporary:false,reasoning:None,images:None,files:None,
            }).await;
            let ServerEvent::TaskStarted { task_id }=response else { panic!("task not accepted: {response:?}") };
            timeout(Duration::from_secs(10),async {
                loop {
                    if !matches!(store.get_task(task_id).await.unwrap().0.status,TaskStatus::Pending|TaskStatus::Running) {break;}
                    sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            assert_eq!(store.get_task(task_id).await.unwrap().0.status,TaskStatus::Succeeded);
            let live=std::fs::read_to_string(ws.join("loaded")).unwrap();
            assert_eq!(live.trim(),if enable{"5"}else{"3"});
            assert_eq!(model.main.load(SeqCst),3);
            connection.abort();
            println!("ws_memory_enabled={enable} simulated_value={live} main_calls=3");
        }
    }

    #[tokio::test]
    async fn archive_updates_other_clients_without_unsubscribing_or_deleting_history() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let store = state.store.clone();
        let task_id = store.queue_task("Still available".into(), "/tmp", false).await.unwrap();
        let (tx, mut rx, connection) = connect_test_client(state.clone()).await;
        let (other, mut updates, listener) = connect_test_client(state).await;
        let change = |archived| Command::SetTaskArchived { task_id, archived };
        assert!(matches!(roundtrip(&tx, &mut rx, 2, change(true)).await, ServerEvent::Err { .. }));
        store.set_task_status(task_id, TaskStatus::Halted).await.unwrap();
        assert!(matches!(roundtrip(&other, &mut updates, 2, Command::SubscribeTask { task_id }).await,
            ServerEvent::TaskSnapshot { status: TaskStatus::Halted, .. }));
        let ServerEvent::TaskList { tasks } = roundtrip(&tx, &mut rx, 3, Command::ListTasks).await else {
            panic!("expected task list");
        };
        let revision = tasks[0].unread.expect("subscriptions do not acknowledge results").revision;
        let mark = Command::MarkTaskRead { task_id, revision };
        assert!(matches!(roundtrip(&tx, &mut rx, 4, mark.clone()).await, ServerEvent::Ok { .. }));
        assert!(matches!(receive(&mut updates).await.payload, ServerEvent::TasksChanged));
        assert!(matches!(roundtrip(&tx, &mut rx, 5, mark).await, ServerEvent::Ok { .. }));
        for archived in [true, false] {
            assert!(matches!(roundtrip(&tx, &mut rx, 3, change(archived)).await, ServerEvent::Ok { .. }));
            assert!(matches!(receive(&mut updates).await.payload, ServerEvent::TasksChanged));
            assert!(matches!(roundtrip(&other, &mut updates, 4, Command::ListTasks).await,
                ServerEvent::TaskList { tasks } if tasks.len() == 1 && tasks[0].id == task_id
                    && tasks[0].archived_at.is_some() == archived && !tasks[0].temporary && tasks[0].unread.is_none()));
            assert!(matches!(roundtrip(&other, &mut updates, 5, Command::GetTaskSnapshot { task_id }).await,
                ServerEvent::TaskSnapshot { goal_text, status: TaskStatus::Halted, .. }
                    if goal_text == "Still available"));
            store.publish_status(task_id, TaskStatus::Halted);
            assert!(matches!(receive(&mut updates).await.payload, ServerEvent::TaskStatusChanged { .. }));
        }
        drop(tx);
        drop(other);
        connection.await.unwrap();
        listener.await.unwrap();
    }

    #[tokio::test]
    async fn rename_and_pin_broadcast_task_metadata_to_other_clients() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let store = state.store.clone();
        let task_id = store.queue_task("Initial goal".into(), "/tmp", false).await.unwrap();
        let (tx, mut rx, connection) = connect_test_client(state.clone()).await;
        let (other, mut updates, listener) = connect_test_client(state).await;

        assert!(matches!(
            roundtrip(&tx, &mut rx, 2, Command::RenameTask { task_id, title: "   ".into() }).await,
            ServerEvent::Err { .. }
        ));
        assert!(matches!(
            roundtrip(&tx, &mut rx, 3, Command::RenameTask { task_id, title: "  Renamed  Topic ".into() }).await,
            ServerEvent::Ok { .. }
        ));
        assert!(matches!(receive(&mut updates).await.payload, ServerEvent::TasksChanged));
        assert!(matches!(
            roundtrip(&other, &mut updates, 4, Command::ListTasks).await,
            ServerEvent::TaskList { tasks } if tasks.len() == 1
                && tasks[0].title.as_deref() == Some("Renamed Topic")
                && tasks[0].pinned_at.is_none()
        ));

        for pinned in [true, false] {
            assert!(matches!(
                roundtrip(&tx, &mut rx, 5, Command::SetTaskPinned { task_id, pinned }).await,
                ServerEvent::Ok { .. }
            ));
            assert!(matches!(receive(&mut updates).await.payload, ServerEvent::TasksChanged));
            assert!(matches!(
                roundtrip(&other, &mut updates, 6, Command::ListTasks).await,
                ServerEvent::TaskList { tasks } if tasks.len() == 1
                    && tasks[0].pinned_at.is_some() == pinned
            ));
        }

        assert!(matches!(
            roundtrip(&tx, &mut rx, 7, Command::SetTaskLongTerm {
                task_id,
                enabled: true,
                focus: Some("观察异步指标变化".into()),
            }).await,
            ServerEvent::Ok { .. }
        ));
        assert!(matches!(receive(&mut updates).await.payload, ServerEvent::TasksChanged));
        assert!(matches!(
            roundtrip(&other, &mut updates, 8, Command::ListTasks).await,
            ServerEvent::TaskList { tasks } if tasks.len() == 1
                && tasks[0].long_term.as_ref().map(|lt| lt.focus.as_str()) == Some("观察异步指标变化")
        ));

        assert!(matches!(
            roundtrip(&tx, &mut rx, 9, Command::SetTaskLongTerm {
                task_id,
                enabled: false,
                focus: None,
            }).await,
            ServerEvent::Ok { .. }
        ));
        assert!(matches!(receive(&mut updates).await.payload, ServerEvent::TasksChanged));
        assert!(matches!(
            roundtrip(&other, &mut updates, 10, Command::ListTasks).await,
            ServerEvent::TaskList { tasks } if tasks.len() == 1
                && tasks[0].long_term.is_none()
        ));

        drop(tx);
        drop(other);
        connection.await.unwrap();
        listener.await.unwrap();
    }

    #[tokio::test]
    async fn subscription_starts_with_one_snapshot_and_rebuilds_after_lag() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let store = state.store.clone();
        let task_id = store.queue_task("Task".into(), dir.path().to_str().unwrap(), false).await.unwrap();
        let mut decision = Decision {
            id: DecisionId::new(), task_id, agent_id: AgentId::new(), applies_at: EventSeq(1),
            deviation: DeviationLevel::None, level: InterventionLevel::Allow,
            rationale: "checked".into(), instruction: None, confidence: 1.0,
        };
        store.put_decision(&decision).await.unwrap();
        let (tx, mut rx, connection) = connect_test_client(state.clone()).await;
        let result = roundtrip(&tx, &mut rx, 2, Command::SubscribeTask { task_id }).await;
        assert!(matches!(result, ServerEvent::TaskSnapshot { decisions, .. }
            if decisions.len() == 1 && decisions[0].id == decision.id));
        decision.id = DecisionId::new();
        store.put_decision(&decision).await.unwrap();
        assert!(matches!(receive(&mut rx).await.payload,
            ServerEvent::TaskDecision { decision: live, .. } if live.id == decision.id));

        // Flood the broadcast receiver without yielding this single-threaded runtime.
        for _ in 0..2048 { store.publish_status(task_id, TaskStatus::Running); }
        assert!(matches!(receive(&mut rx).await.payload, ServerEvent::TaskSnapshot { decisions, .. }
            if decisions.len() == 2));
        for _ in 0..32 { state.broadcast_global(ServerEvent::ProvidersChanged); }
        assert!(matches!(receive(&mut rx).await.payload, ServerEvent::RefreshState { updating: false }));
        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn a_stalled_consumer_stops_dispatch_and_resumes_in_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx, connection) = connect_test_client(test_state(dir.path()).await).await;
        let mut producer = tokio::spawn(async move {
            for seq in 1..=32 {
                let frame = Frame { seq, correlation: None, payload: Command::Ping };
                tx.send(serde_json::to_string(&frame).unwrap()).await.unwrap();
            }
        });
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut producer).await.is_err());
        for seq in 1..=32 {
            let frame = receive(&mut rx).await;
            assert_eq!((frame.seq, frame.correlation), (seq, Some(seq)));
            assert!(matches!(frame.payload, ServerEvent::Pong));
        }
        producer.await.unwrap();
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn hello_deadline_uses_the_new_connection_settings() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let mut settings = AppSettings::default();
        settings.tuning.client_hello_secs = 1;
        settings.tuning.client_event_queue = 1;
        state.store.save_app_settings(&settings).await.unwrap();
        let (_tx, receiver) = mpsc::channel(1);
        let (out, mut rx) = mpsc::channel(1);
        let connection = tokio::spawn(handle_text_connection(receiver, out, state, "test"));
        assert!(matches!(receive(&mut rx).await.payload,
            ServerEvent::HelloRejected { reason } if reason == "hello timeout"));
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_a_different_protocol_version() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let (tx, receiver) = mpsc::channel(1);
        let (out, mut rx) = mpsc::channel(8);
        let handle = tokio::spawn(handle_text_connection(
            receiver,
            out,
            state,
            "protocol-test",
        ));
        assert!(matches!(roundtrip(&tx, &mut rx, 1, Command::Hello {
            token: "test-token".into(),
            client_id: Uuid::new_v4(),
            client_kind: polaris_protocol::ClientKind::Web,
            protocol_version: "0.3".into(),
        }).await, ServerEvent::HelloRejected { reason } if reason.contains("protocol version mismatch")));
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn authenticated_memory_edits_restore_and_reject_stale_versions() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let store = state.store.clone();
        let (tx, mut rx, handle) = connect_test_client(state).await;
        let r = MemoryRecord {
            purpose:None,source_locator:None,
            id: Uuid::new_v4().to_string(),
            version: 0,
            scope: "global".into(),
            title: "用户偏好".into(),
            content: "保留原始结果".into(),
            status: "active".into(),
            confidence: 1.0,
            source_ids: vec![],
            inference: false,
            scope_reason: "用户指定".into(),
            valid_from: None,
            valid_until: None,
            supersedes: vec![],
            roles: vec![],
            created_at: String::new(),
            updated_at: String::new(),
            paths: vec![],
            related_ids: vec![],
        };
        let save = Command::SaveMemory {
            record: Box::new(r.clone()),
            expected_version: 0,
            reason: "用户新增".into(),
        };
        assert!(matches!(
            roundtrip(&tx, &mut rx, 2, save.clone()).await,
            ServerEvent::MemorySaved { .. }
        ));
        assert!(matches!(
            roundtrip(&tx, &mut rx, 3, save).await,
            ServerEvent::Err { .. }
        ));
        let mut r = store.memory_record(&r.id).await.unwrap();
        r.content = "当前更正".into();
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                4,
                Command::SaveMemory {
                    record: Box::new(r.clone()),
                    expected_version: 1,
                    reason: "纠错".into()
                }
            )
            .await,
            ServerEvent::MemorySaved { .. }
        ));
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                5,
                Command::RestoreMemory {
                    memory_id: r.id.clone(),
                    revision: 1,
                    expected_version: 2
                }
            )
            .await,
            ServerEvent::MemorySaved { .. }
        ));
        match roundtrip(
            &tx,
            &mut rx,
            6,
            Command::GetMemories {
                history_limit: None, workspace: None,
            },
        )
        .await
        {
            ServerEvent::MemorySnapshot { snapshot } => {
                assert_eq!(snapshot.records[0].version, 3);
                assert_eq!(snapshot.records[0].content, "保留原始结果");
                assert!(snapshot.revisions.is_empty());
                assert!(snapshot.evidence.is_empty());
            }
            other => panic!("{other:?}"),
        }
        let history = Command::GetMemoryHistory { memory_id: r.id.clone(), history_limit: 2 };
        assert!(matches!(
            roundtrip(&tx, &mut rx, 7, history).await,
            ServerEvent::MemoryHistory { memory_id, revisions, .. }
                if memory_id == r.id && revisions.len() == 2 && revisions[0].version == 3
                    && revisions[0].stability.as_ref().is_some_and(|s| s.resistance > 0.0)
                    && revisions[1].stability.is_none()
        ));
        drop(tx);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn malformed_settings_can_be_reset_without_deleting_model_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        store
            .put_provider(&polaris_core::ProviderProfile {
                id: "api".into(),
                name: "API".into(),
                protocol: "ollama".into(),
                model_catalog_url: None, endpoint: "http://localhost:11434".into(),
                default_model: "local".into(),
            })
            .await
            .unwrap();
        let fixture_pool =
            sqlx::SqlitePool::connect(&format!("sqlite:{}", dir.path().join("test.db").display()))
                .await
                .unwrap();
        sqlx::query("INSERT INTO app_settings(key,value) VALUES('app','{}')")
            .execute(&fixture_pool)
            .await
            .unwrap();
        let memory = polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into());
        let (global_tx, _) = broadcast::channel(16);
        let state = AppState {
            plugins: None,
            models: Arc::new(polaris_runtime::llm::models::Models::new(
                store.clone(),
                Vec::new(),
            )),
            store: store.clone(),
            login: Arc::new(tokio::sync::Mutex::new(None)),
            memory,
            pool: Arc::new(crate::runtime_pool::RuntimePool::new()),
            git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };
        let (tx, receiver) = mpsc::channel(1);
        let (out, mut rx) = mpsc::channel(8);
        let handle = tokio::spawn(handle_text_connection(
            receiver,
            out,
            state,
            "settings-test",
        ));
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                1,
                Command::Hello {
                    token: "test-token".into(),
                    client_id: Uuid::new_v4(),
                    client_kind: polaris_protocol::ClientKind::Web,
                    protocol_version: PROTOCOL_VERSION.into()
                }
            )
            .await,
            ServerEvent::HelloAccepted { .. }
        ));
        assert!(
            matches!(roundtrip(&tx,&mut rx,2,Command::GetSettings).await,ServerEvent::Err {message,..} if message.contains("恢复默认设置"))
        );
        assert!(
            matches!(roundtrip(&tx,&mut rx,3,Command::RestoreDefaultSettings).await,ServerEvent::Settings {settings} if settings.memory.enabled)
        );
        assert_eq!(store.list_providers().await.unwrap().len(), 1);
        assert_eq!(
            store
                .load_app_settings()
                .await
                .unwrap()
                .task_budget
                .max_steps,
            None
        );
        drop(tx);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn autonomous_ws_commands_onboarding_items_watcher_and_cycle_end_to_end() {
        use polaris_core::{
            AutonomousFeedbackKind, AutonomousItem, AutonomousItemKind, AutonomousItemStatus,
            AutonomousLaunchpadStyle, BillingKind, ProjectTodo,
        };
        use polaris_runtime::llm::{
            models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse,
        };

        #[derive(Clone, Default)]
        struct QuickModel {
            seen_goals: Arc<tokio::sync::Mutex<Vec<String>>>,
        }
        #[async_trait::async_trait]
        impl ModelProvider for QuickModel {
            fn protocols(&self) -> Vec<&str> {
                vec!["test"]
            }
            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(self.clone()))
            }
        }
        #[async_trait::async_trait]
        impl LlmClient for QuickModel {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let joined: String = request
                    .messages
                    .iter()
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                self.seen_goals.lock().await.push(joined);
                Ok(LlmResponse {
                    text: r#"{"step":"done","summary":"Autonomous turn completed."}"#.into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    replay: None,
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        let profile = ProviderProfile {
            id: "local-test".into(),
            name: "Local Test".into(),
            protocol: "test".into(),
            endpoint: "http://127.0.0.1:11434/v1".into(),
            model_catalog_url: None,
            default_model: "mock-model".into(),
        };
        store.put_provider(&profile).await.unwrap();
        let settings = AppSettings {
            primary_provider: profile.id.clone(),
            ..Default::default()
        };
        store.save_app_settings(&settings).await.unwrap();

        let model = QuickModel::default();
        let models = Arc::new(polaris_runtime::llm::models::Models::new(
            store.clone(),
            vec![Arc::new(model.clone())],
        ));
        let memory = polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into())
            .with_models(models.clone());
        let (global_tx, mut global_rx) = broadcast::channel(64);
        let state = AppState {
            plugins: None,
            models,
            store: store.clone(),
            login: Arc::new(tokio::sync::Mutex::new(None)),
            memory,
            pool: Arc::new(crate::runtime_pool::RuntimePool::new()),
            git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };

        let watcher = crate::autonomous::spawn_autonomous_watcher(state.clone());
        let auto_service = crate::autonomous::AutonomousService::new(state.clone());
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let auto_job = auto_service.start_until(stop_rx);

        let (tx, mut rx, connection) = connect_test_client(state.clone()).await;

        // 1. Initial snapshot: needs_onboarding = true, host = None (telemetry OFF), Local provider detected.
        let ServerEvent::AutonomousSnapshot { snapshot } =
            roundtrip(&tx, &mut rx, 2, Command::GetAutonomousSnapshot).await
        else {
            panic!("expected AutonomousSnapshot");
        };
        assert!(!snapshot.settings.enabled);
        assert!(!snapshot.settings.host_telemetry_enabled);
        assert!(snapshot.needs_onboarding);
        assert!(snapshot.host.is_none());
        assert_eq!(snapshot.providers.len(), 1);
        assert_eq!(snapshot.providers[0].billing, BillingKind::Local);

        // 2. Launchpad style update.
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                3,
                Command::SetAutonomousLaunchpadStyle {
                    style: AutonomousLaunchpadStyle::Dock
                }
            )
            .await,
            ServerEvent::Ok { .. }
        ));
        assert_eq!(
            store.load_app_settings().await.unwrap().autonomous.launchpad_style,
            AutonomousLaunchpadStyle::Dock
        );

        // 3. Dismiss onboarding leaves enabled & host_telemetry_enabled OFF.
        assert!(matches!(
            roundtrip(&tx, &mut rx, 4, Command::DismissAutonomousOnboarding).await,
            ServerEvent::Ok { .. }
        ));
        let ServerEvent::AutonomousSnapshot { snapshot } =
            roundtrip(&tx, &mut rx, 5, Command::GetAutonomousSnapshot).await
        else {
            panic!("expected AutonomousSnapshot");
        };
        assert!(!snapshot.needs_onboarding);
        assert!(!snapshot.settings.enabled);
        assert!(!snapshot.settings.host_telemetry_enabled);
        assert!(snapshot.settings.onboarding_dismissed);

        // 4. StartAutonomousOnboarding creates a real first-class task marked autonomous = true.
        let onboard_req = Uuid::new_v4();
        let ServerEvent::TaskStarted { task_id: onboard_id } = roundtrip(
            &tx,
            &mut rx,
            6,
            Command::StartAutonomousOnboarding {
                request_id: onboard_req,
                workspace: Some(workspace.clone()),
                initial_message: Some("Please only preview changes first.".into()),
            },
        )
        .await
        else {
            panic!("expected TaskStarted");
        };
        // Replay with same request_id returns same task_id.
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                7,
                Command::StartAutonomousOnboarding {
                    request_id: onboard_req,
                    workspace: Some(workspace.clone()),
                    initial_message: Some("Please only preview changes first.".into()),
                }
            )
            .await,
            ServerEvent::TaskStarted { task_id } if task_id == onboard_id
        ));

        let ServerEvent::TaskList { tasks } =
            roundtrip(&tx, &mut rx, 8, Command::ListTasks).await
        else {
            panic!("expected TaskList");
        };
        let row = tasks.iter().find(|t| t.id == onboard_id).unwrap();
        assert!(row.autonomous);
        assert_eq!(
            row.title.as_deref(),
            Some(polaris_runtime::autonomous::DEFAULT_ONBOARDING_TITLE)
        );
        assert_eq!(row.goal_text, "Please only preview changes first.");
        assert!(!row.goal_text.contains("[AUTONOMOUS_ONBOARDING]"));

        // TaskSnapshot must also expose the clean title and only the user's note (no internal prompt).
        assert!(matches!(
            roundtrip(&tx, &mut rx, 80, Command::GetTaskSnapshot { task_id: onboard_id }).await,
            ServerEvent::TaskSnapshot { title, goal_text, .. }
                if title.as_deref() == Some(polaris_runtime::autonomous::DEFAULT_ONBOARDING_TITLE)
                    && goal_text == "Please only preview changes first."
        ));

        // Wait for the first onboarding task to finish before starting a second one so
        // its terminal status update cannot race ahead of proactive_id's updated_at.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (task, _) = store.get_task(onboard_id).await.unwrap();
                if task.status != TaskStatus::Running {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // Proactive onboarding without initial_message hides goal_text completely so Polaris opens first.
        let proactive_req = Uuid::new_v4();
        let ServerEvent::TaskStarted { task_id: proactive_id } = roundtrip(
            &tx,
            &mut rx,
            81,
            Command::StartAutonomousOnboarding {
                request_id: proactive_req,
                workspace: Some(workspace.clone()),
                initial_message: None,
            },
        )
        .await
        else {
            panic!("expected TaskStarted for proactive onboarding");
        };
        assert!(matches!(
            roundtrip(&tx, &mut rx, 82, Command::GetTaskSnapshot { task_id: proactive_id }).await,
            ServerEvent::TaskSnapshot { title, goal_text, .. }
                if title.as_deref() == Some(polaris_runtime::autonomous::DEFAULT_ONBOARDING_TITLE)
                    && goal_text.is_empty()
        ));
        assert_eq!(
            store.latest_onboarding_task_id().await.unwrap(),
            Some(proactive_id)
        );
        let goals = model.seen_goals.lock().await.clone();
        assert!(goals.iter().any(|g| g.contains("Local Test") && g.contains("Please only preview changes first.")));

        // 5. Publishing an unread AutonomousItem triggers AlertKind::AutonomousItemReady via watcher.
        let now = chrono::Utc::now();
        let preview_item = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Preview,
            status: AutonomousItemStatus::Active,
            workspace: Some(workspace.canonicalize().unwrap().to_string_lossy().into_owned()),
            task_id: Some(onboard_id),
            title: "Improve docs".into(),
            summary: "Draft diff preview".into(),
            cost_summary: Some("100 tokens".into()),
            preview_artifact_id: None,
            preview_html: Some("<p>Preview</p>".into()),
            quick_replies: vec!["Accept".into(), "Dismiss".into()],
            commit_sha: None,
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&preview_item).await.unwrap();

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(ServerEvent::Alert {
                    kind: AlertKind::AutonomousItemReady,
                    payload,
                    ..
                }) = global_rx.recv().await
                {
                    if payload["item_id"] == preview_item.id.to_string() {
                        break;
                    }
                }
            }
        })
        .await
        .expect("AutonomousItemReady alert should be emitted");

        // 6. ActOnAutonomousItem: Open clears unread; Accept on Preview resumes backing task & emits TaskStarted.
        let ServerEvent::AutonomousItemUpdated { item: opened } = roundtrip(
            &tx,
            &mut rx,
            9,
            Command::ActOnAutonomousItem {
                id: preview_item.id,
                action: AutonomousFeedbackKind::Open,
                note: None,
                request_id: None,
            },
        )
        .await
        else {
            panic!("expected AutonomousItemUpdated for Open");
        };
        assert!(!opened.unread);

        let ServerEvent::TaskStarted { task_id: resumed_id } = roundtrip(
            &tx,
            &mut rx,
            10,
            Command::ActOnAutonomousItem {
                id: preview_item.id,
                action: AutonomousFeedbackKind::Accept,
                note: Some("Ship it".into()),
                request_id: Some(Uuid::new_v4()),
            },
        )
        .await
        else {
            panic!("expected TaskStarted for Accept on Preview");
        };
        assert_eq!(resumed_id, onboard_id);
        assert_eq!(
            store.get_autonomous_item(preview_item.id).await.unwrap().unwrap().status,
            AutonomousItemStatus::Accepted
        );
        // Wait for follow-up turn (dispatched via pending chat) to actually run and settle.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let pending = store.tasks_with_pending_chat().await.unwrap();
                let active = store.count_active_autonomous_tasks().await.unwrap();
                if pending.is_empty() && active == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // 7. ActOnAutonomousItem: Dismiss records feedback & marks Dismissed.
        let topic_item = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Topic,
            status: AutonomousItemStatus::Active,
            workspace: Some(workspace.canonicalize().unwrap().to_string_lossy().into_owned()),
            task_id: None,
            title: "Old topic".into(),
            summary: "Consider revisiting".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: vec![],
            commit_sha: None,
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&topic_item).await.unwrap();
        let ServerEvent::AutonomousItemUpdated { item: dismissed } = roundtrip(
            &tx,
            &mut rx,
            11,
            Command::ActOnAutonomousItem {
                id: topic_item.id,
                action: AutonomousFeedbackKind::Dismiss,
                note: None,
                request_id: None,
            },
        )
        .await
        else {
            panic!("expected AutonomousItemUpdated for Dismiss");
        };
        assert_eq!(dismissed.status, AutonomousItemStatus::Dismissed);
        assert!(store.list_recent_autonomous_feedback(0, 20).await.unwrap().len() >= 3);

        // 7b. ActOnAutonomousItem: Reply on an active Ask item resumes backing task,
        // returns TaskStarted, and transitions the card to Accepted (not active).
        let ask_item = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Ask,
            status: AutonomousItemStatus::Active,
            workspace: Some(workspace.canonicalize().unwrap().to_string_lossy().into_owned()),
            task_id: Some(onboard_id),
            title: "Confirm rollout".into(),
            summary: "Ready to rebuild and restart".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: vec!["Build and commit".into()],
            commit_sha: None,
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&ask_item).await.unwrap();
        let ServerEvent::TaskStarted { task_id: replied_task } = roundtrip(
            &tx,
            &mut rx,
            110,
            Command::ActOnAutonomousItem {
                id: ask_item.id,
                action: AutonomousFeedbackKind::Reply,
                note: Some("Build and commit".into()),
                request_id: Some(Uuid::new_v4()),
            },
        )
        .await
        else {
            panic!("expected TaskStarted for Reply on Ask with backing task");
        };
        assert_eq!(replied_task, onboard_id);
        let replied_ask = store.get_autonomous_item(ask_item.id).await.unwrap().unwrap();
        assert_eq!(replied_ask.status, AutonomousItemStatus::Accepted);
        assert!(!replied_ask.unread);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let pending = store.tasks_with_pending_chat().await.unwrap();
                let active = store.count_active_autonomous_tasks().await.unwrap();
                if pending.is_empty() && active == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // 7c. Sending a direct chat message to the backing task also resolves active cards.
        let direct_preview = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Preview,
            status: AutonomousItemStatus::Active,
            workspace: Some(workspace.canonicalize().unwrap().to_string_lossy().into_owned()),
            task_id: Some(onboard_id),
            title: "Direct message preview".into(),
            summary: "Implement plan B".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: Some("<p>Plan B</p>".into()),
            quick_replies: vec![],
            commit_sha: None,
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&direct_preview).await.unwrap();
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                111,
                Command::SendMessage {
                    task_id: onboard_id,
                    message_id: Uuid::new_v4(),
                    content: "Implement plan B".into(),
                    recipients: vec![],
                    broadcast: false,
                    confirmation: None,
                    private: Some(false),
                    quote: None,
                    images: None,
                    files: None,
                },
            )
            .await,
            ServerEvent::Ok { .. }
        ));
        let resolved_preview = store.get_autonomous_item(direct_preview.id).await.unwrap().unwrap();
        assert_eq!(resolved_preview.status, AutonomousItemStatus::Accepted);
        assert!(!resolved_preview.unread);
        assert!(store.list_active_autonomous_items().await.unwrap().is_empty());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let pending = store.tasks_with_pending_chat().await.unwrap();
                let active = store.count_active_autonomous_tasks().await.unwrap();
                if pending.is_empty() && active == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // 8. TriggerAutonomousCycle while disabled surfaces a clear error instead of silent ok.
        assert!(matches!(
            roundtrip(&tx, &mut rx, 11, Command::TriggerAutonomousCycle).await,
            ServerEvent::Err { message, .. } if message.contains("未开启")
        ));

        // Enable autonomous assistance + add open ProjectTodo, then TriggerAutonomousCycle.
        store
            .update_autonomous_settings(polaris_runtime::autonomous::AutonomousSettingsPatch {
                enabled: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        let ws_canon = workspace.canonicalize().unwrap().to_string_lossy().into_owned();
        store
            .create_project_todo(ProjectTodo {
                id: Uuid::new_v4(),
                workspace: ws_canon.clone(),
                title: "Audit test coverage".into(),
                description: "Add missing edge case checks".into(),
                source: None,
                closed: false,
            })
            .await
            .unwrap();
        let tasks_before = store.list_tasks().await.unwrap().len();
        assert!(matches!(
            roundtrip(&tx, &mut rx, 12, Command::TriggerAutonomousCycle).await,
            ServerEvent::Ok { .. }
        ));
        let tasks_after = store.list_tasks().await.unwrap().len();
        assert_eq!(tasks_after, tasks_before + 1);

        // Snapshot exposes the latest scheduling decision summary.
        assert!(matches!(
            roundtrip(&tx, &mut rx, 13, Command::GetAutonomousSnapshot).await,
            ServerEvent::AutonomousSnapshot { snapshot }
                if snapshot.last_decision.as_ref().is_some_and(|d| d.should_act && d.forced)
        ));

        // Wait for the spawned autonomous task to settle so cleanup is clean.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if store.count_active_autonomous_tasks().await.unwrap() == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // A second manual TriggerAutonomousCycle right after the first bypasses burst cooldown.
        let tasks_before_second = store.list_tasks().await.unwrap().len();
        assert!(matches!(
            roundtrip(&tx, &mut rx, 14, Command::TriggerAutonomousCycle).await,
            ServerEvent::Ok { .. }
        ));
        assert_eq!(store.list_tasks().await.unwrap().len(), tasks_before_second + 1);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if store.count_active_autonomous_tasks().await.unwrap() == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // Simulate a write failure after the patrol has passed admission.
        let db = sqlx::SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new().filename(dir.path().join("test.db")),
        ).await.unwrap();
        sqlx::query("CREATE TRIGGER refuse_patrol BEFORE INSERT ON tasks
                     BEGIN SELECT RAISE(ABORT, 'patrol insert failed'); END")
            .execute(&db).await.unwrap();
        let before_failure = store.list_tasks().await.unwrap().len();
        assert!(matches!(
            roundtrip(&tx, &mut rx, 15, Command::TriggerAutonomousCycle).await,
            ServerEvent::Err { message, .. } if message.contains("patrol insert failed")
        ));
        assert_eq!(store.list_tasks().await.unwrap().len(), before_failure);
        let summary = state.pool.last_autonomous_decision().await.unwrap();
        assert!(summary.forced && !summary.should_act);
        assert_eq!(summary.reason, "start_failed");
        sqlx::query("DROP TRIGGER refuse_patrol").execute(&db).await.unwrap();
        db.close().await;

        // 9. Cooperative stop of AutonomousService joins cleanly.
        stop_tx.send_replace(true);
        tokio::time::timeout(Duration::from_secs(2), auto_job)
            .await
            .unwrap()
            .unwrap();
        watcher.abort();
        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn task_completion_notifications_filter_pending_attach_metadata_and_deliver_webhook() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let store = state.store.clone();
        let mut global_rx = state.global_tx.subscribe();

        // Start a local webhook receiver.
        let received: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>> =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let sink = received.clone();
        let app = axum::Router::new().route(
            "/hook",
            axum::routing::post(move |axum::Json(payload): axum::Json<serde_json::Value>| {
                let sink = sink.clone();
                async move {
                    sink.lock().await.push(payload);
                    axum::http::StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let webhook_server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut settings = store.load_app_settings().await.unwrap();
        settings.autonomous.notification_webhook_url = Some(format!("http://{addr}/hook"));
        settings.autonomous.task_completion_webhook = true;
        store.save_app_settings(&settings).await.unwrap();

        // 1. Normal task with explicit title.
        let goal = Goal {
            id: GoalId::new(),
            text: "Implement full task completion notifications".into(),
        };
        let task = TaskState {
            id: TaskId::new(),
            goal_id: goal.id,
            status: TaskStatus::Running,
        };
        let task_id = task.id;
        store.put_goal(&goal).await.unwrap();
        store.put_task(&task, "/repo/polaris").await.unwrap();
        store
            .append_event(&polaris_core::Event {
                task_id,
                seq: polaris_core::EventSeq(1),
                timestamp: chrono::Utc::now(),
                agent_id: None,
                kind: polaris_core::EventKind::TaskTitleChanged {
                    title: "Task completion alerts".into(),
                },
                executor_intent: None,
            })
            .await
            .unwrap();

        // Pending (graceful-update handoff) must NOT emit TaskCompleted or call webhook.
        emit_task_completion_notifications(&state, task_id, TaskStatus::Pending).await;
        assert!(global_rx.try_recv().is_err());

        // Succeeded emits enriched payload and fires webhook.
        emit_task_completion_notifications(&state, task_id, TaskStatus::Succeeded).await;
        let event = global_rx.recv().await.unwrap();
        match event {
            ServerEvent::Alert {
                kind: AlertKind::TaskCompleted,
                payload,
                ..
            } => {
                assert_eq!(payload["task_id"], task_id.to_string());
                assert_eq!(payload["status"], "succeeded");
                assert_eq!(payload["title"], "Task completion alerts");
                assert_eq!(payload["is_autonomous"], false);
            }
            other => panic!("expected TaskCompleted alert, got {other:?}"),
        }

        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if !received.lock().await.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        {
            let hooks = received.lock().await;
            assert_eq!(hooks.len(), 1);
            assert_eq!(hooks[0]["event"], "task_completed");
            assert_eq!(hooks[0]["task_id"], task_id.to_string());
            assert_eq!(hooks[0]["status"], "succeeded");
            assert_eq!(hooks[0]["task_title"], "Task completion alerts");
        }

        // 2. Autonomous task emits is_autonomous=true and does NOT trigger task-completion webhook.
        let auto_goal = Goal {
            id: GoalId::new(),
            text: "[AUTONOMOUS_CYCLE]\nInspect todos".into(),
        };
        let auto_task = TaskState {
            id: TaskId::new(),
            goal_id: auto_goal.id,
            status: TaskStatus::Running,
        };
        let auto_id = auto_task.id;
        store.put_goal(&auto_goal).await.unwrap();
        store.put_task(&auto_task, "/repo/polaris").await.unwrap();
        emit_task_completion_notifications(&state, auto_id, TaskStatus::Succeeded).await;
        let auto_event = global_rx.recv().await.unwrap();
        match auto_event {
            ServerEvent::Alert {
                kind: AlertKind::TaskCompleted,
                payload,
                ..
            } => {
                assert_eq!(payload["task_id"], auto_id.to_string());
                assert_eq!(payload["is_autonomous"], true);
            }
            other => panic!("expected autonomous TaskCompleted alert, got {other:?}"),
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(received.lock().await.len(), 1);

        webhook_server.abort();
    }

    #[tokio::test]
    async fn autonomous_preview_choice_and_workspace_topic_reply_reach_model() {
        use polaris_core::{
            AppSettings, AutonomousFeedbackKind, AutonomousItem, AutonomousItemKind,
            AutonomousItemStatus, ProviderProfile,
        };
        use polaris_runtime::llm::{models::ModelProvider, LlmClient, LlmError, LlmRequest, LlmResponse};

        #[derive(Clone, Default)]
        struct RecordingModel {
            seen_prompts: Arc<tokio::sync::Mutex<Vec<String>>>,
        }
        #[async_trait::async_trait]
        impl ModelProvider for RecordingModel {
            fn protocols(&self) -> Vec<&str> {
                vec!["test"]
            }
            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(self.clone()))
            }
        }
        #[async_trait::async_trait]
        impl LlmClient for RecordingModel {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                let joined: String = request
                    .messages
                    .iter()
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                self.seen_prompts.lock().await.push(joined);
                Ok(LlmResponse {
                    text: r#"{"step":"done","summary":"Handled selected plan."}"#.into(),
                    tool_calls: Vec::new(),
                    usage: Default::default(),
                    replay: None,
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        let ws_str = workspace.canonicalize().unwrap().to_string_lossy().into_owned();

        let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        let profile = ProviderProfile {
            id: "local-test".into(),
            name: "Local Test".into(),
            protocol: "test".into(),
            endpoint: "http://127.0.0.1:11434/v1".into(),
            model_catalog_url: None,
            default_model: "mock-model".into(),
        };
        store.put_provider(&profile).await.unwrap();
        let settings = AppSettings {
            primary_provider: profile.id.clone(),
            ..Default::default()
        };
        store.save_app_settings(&settings).await.unwrap();

        let model = RecordingModel::default();
        let models = Arc::new(polaris_runtime::llm::models::Models::new(
            store.clone(),
            vec![Arc::new(model.clone())],
        ));
        let memory = polaris_runtime::memory::MemoryService::new(store.clone(), dir.path().into())
            .with_models(models.clone());
        let (global_tx, _) = broadcast::channel(64);
        let state = AppState {
            plugins: None,
            models,
            store: store.clone(),
            login: Arc::new(tokio::sync::Mutex::new(None)),
            memory,
            pool: Arc::new(crate::runtime_pool::RuntimePool::new()),
            git_commits: Default::default(), tools: polaris_runtime::ToolRegistry::new(),
            global_tx,
            token: "test-token".into(),
            server_id: Uuid::new_v4(),
            server_version: "test".into(),
        };

        let (tx, mut rx, connection) = connect_test_client(state.clone()).await;

        // Seed a completed backing task for the preview item.
        let backing_id = start_task(
            &state,
            (TaskId::new(), "seed"),
            "Draft options".into(),
            workspace.clone(),
            false,
            false,
            InitialImages::Pasted(&[]),
            None,
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (task, _) = store.get_task(backing_id).await.unwrap();
                if task.status != TaskStatus::Running {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // 1. Accepting a Preview card with a chosen plan forwards the exact choice + note to the model.
        let now = chrono::Utc::now();
        let preview_item = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Preview,
            status: AutonomousItemStatus::Active,
            workspace: Some(ws_str.clone()),
            task_id: Some(backing_id),
            title: "Reconnect self-healing options".into(),
            summary: "Choose between Plan A and Plan B.".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: Some("<div data-polaris-choice='Plan B'>Plan B</div>".into()),
            quick_replies: vec!["Plan A: Minimal".into(), "Plan B: Full self-healing".into()],
            commit_sha: None,
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&preview_item).await.unwrap();

        let ServerEvent::TaskStarted { task_id: resumed } = roundtrip(
            &tx,
            &mut rx,
            2,
            Command::ActOnAutonomousItem {
                id: preview_item.id,
                action: AutonomousFeedbackKind::Accept,
                note: Some("Plan B: Full self-healing\nRun unit tests first".into()),
                request_id: Some(Uuid::new_v4()),
            },
        )
        .await
        else {
            panic!("expected TaskStarted when accepting preview with choice");
        };
        assert_eq!(resumed, backing_id);

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let prompts = model.seen_prompts.lock().await;
                if prompts.iter().any(|p| {
                    p.contains("Plan B: Full self-healing") && p.contains("Run unit tests first")
                        && p.contains(&preview_item.id.to_string()) && p.contains(&preview_item.title)
                        && !p.contains("data-polaris-choice")
                }) {
                    break;
                }
                drop(prompts);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        let accepted_preview = store.get_autonomous_item(preview_item.id).await.unwrap().unwrap();
        assert_eq!(accepted_preview.status, AutonomousItemStatus::Accepted);
        assert!(!accepted_preview.unread);

        // 2. Replying to a workspace-only Topic card (task_id = None) starts a task with the reply.
        let topic_item = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Topic,
            status: AutonomousItemStatus::Active,
            workspace: Some(ws_str.clone()),
            task_id: None,
            title: "Audit retry coverage".into(),
            summary: "Several reconnect paths lack regression tests.".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: vec!["Add tests first".into(), "Audit code only".into()],
            commit_sha: None,
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&topic_item).await.unwrap();

        let ServerEvent::TaskStarted { task_id: topic_task } = roundtrip(
            &tx,
            &mut rx,
            3,
            Command::ActOnAutonomousItem {
                id: topic_item.id,
                action: AutonomousFeedbackKind::Reply,
                note: Some("Add tests first".into()),
                request_id: Some(Uuid::new_v4()),
            },
        )
        .await
        else {
            panic!("expected TaskStarted when replying to workspace-only topic card");
        };
        assert_ne!(topic_task, backing_id);

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let prompts = model.seen_prompts.lock().await;
                if prompts
                    .iter()
                    .any(|p| p.contains("Add tests first") && p.contains("Audit retry coverage")
                        && p.contains(&topic_item.id.to_string()) && !p.contains(&preview_item.id.to_string()))
                {
                    break;
                }
                drop(prompts);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        let accepted_topic = store.get_autonomous_item(topic_item.id).await.unwrap().unwrap();
        assert_eq!(accepted_topic.status, AutonomousItemStatus::Accepted);
        assert!(!accepted_topic.unread);

        // A project preview from the hub starts a separate task. A reconnect
        // must return its original receipt, without copying the hub transcript.
        let hub = store.ensure_autonomous_hub_dir().await.unwrap();
        let owner = store.queue_task("OTHER_HUB_CONTEXT".into(), hub.to_str().unwrap(), false).await.unwrap();
        store.set_task_status(owner, TaskStatus::Succeeded).await.unwrap();
        let project_preview = AutonomousItem {
            id: Uuid::new_v4(),
            task_id: Some(owner),
            title: "Choose project plan".into(),
            ..preview_item
        };
        store.put_autonomous_item(&project_preview).await.unwrap();
        let request = Uuid::new_v4();
        let mut created = None;
        for correlation in [4, 5] {
            let ServerEvent::TaskStarted { task_id } = roundtrip(
                &tx, &mut rx, correlation,
                Command::ActOnAutonomousItem {
                    id: project_preview.id,
                    action: AutonomousFeedbackKind::Accept,
                    note: Some("Use option C".into()),
                    request_id: Some(request),
                },
            ).await else { panic!("expected a project task") };
            assert_ne!(task_id, owner);
            assert_eq!(*created.get_or_insert(task_id), task_id);
        }
        let created = created.unwrap();
        let (task, actual) = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let state = store.get_task(created).await.unwrap();
                if !matches!(state.0.status, TaskStatus::Running | TaskStatus::Pending) {
                    break state;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        assert_eq!(actual, ws_str);
        let goal = store.get_goal(task.goal_id).await.unwrap().text;
        assert!(goal.contains("Use option C") && goal.contains(&project_preview.id.to_string()));
        assert!(!goal.contains("data-polaris-choice") && !goal.contains("OTHER_HUB_CONTEXT"));
        assert!(!goal.contains(&ws_str));
        let display = store.task_autonomous_display(created).await.unwrap().2.unwrap();
        assert!(display.contains("Use option C") && !display.contains(&project_preview.id.to_string()));
        assert!(model.seen_prompts.lock().await.iter().any(|p|
            p.contains("Use option C") && p.contains(&project_preview.id.to_string())));
        assert!(store.chat_messages(owner).await.unwrap().is_empty());

        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn acknowledging_done_item_marks_read_and_archives_without_promoting_background_task() {
        use polaris_core::{
            AutonomousFeedbackKind, AutonomousItem, AutonomousItemKind, AutonomousItemStatus,
        };

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        let ws_str = workspace.to_string_lossy().into_owned();
        let state = test_state(dir.path()).await;
        let store = state.store.clone();

        let (tx, mut rx, connection) = connect_test_client(state.clone()).await;

        let silent_task = store
            .create_submitted_autonomous_task_with_options(
                TaskId::new(),
                "digest-silent-bg",
                "[AUTONOMOUS_CYCLE]\nSilent fix".into(),
                &ws_str,
                true,
                false,
                TaskStatus::Running,
                polaris_runtime::store::InitialImages::Pasted(&[]),
                None,
                polaris_runtime::autonomous::AutonomousTaskOptions {
                    kind: Some(polaris_runtime::autonomous::AUTONOMOUS_KIND_CYCLE),
                    category: Some("open_todo"),
                    opportunity_key: Some("open_todo:silent-ack"),
                    initial_title: Some("Silent fix"),
                    display_goal: Some(""),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(store.is_task_autonomous_background(silent_task).await.unwrap());

        let now = chrono::Utc::now();
        let done_item = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Done,
            status: AutonomousItemStatus::Active,
            workspace: Some(ws_str),
            task_id: Some(silent_task),
            title: "Cleaned unused import".into(),
            summary: "Verified with cargo check.".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: None,
            quick_replies: vec![],
            commit_sha: Some("deadbeef".into()),
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&done_item).await.unwrap();

        let ServerEvent::AutonomousItemUpdated { item: updated } = roundtrip(
            &tx,
            &mut rx,
            2,
            Command::ActOnAutonomousItem {
                id: done_item.id,
                action: AutonomousFeedbackKind::Accept,
                note: None,
                request_id: None,
            },
        )
        .await
        else {
            panic!("expected AutonomousItemUpdated when acknowledging done item");
        };

        assert_eq!(updated.status, AutonomousItemStatus::Accepted);
        assert!(!updated.unread);
        assert!(store.list_active_autonomous_items().await.unwrap().is_empty());
        // Neutral read-ack must NOT promote the silent background task into the sidebar.
        assert!(store.is_task_autonomous_background(silent_task).await.unwrap());
        let feedback = store.list_recent_autonomous_feedback(0, 10).await.unwrap();
        assert_eq!(feedback.len(), 1);
        assert_eq!(feedback[0].kind, AutonomousFeedbackKind::Accept);

        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn resolve_autonomous_item_ws_command_supersedes_broadcasts_and_avoids_feedback() {
        use polaris_core::{AutonomousItem, AutonomousItemKind, AutonomousItemStatus};

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        let ws_str = workspace.to_string_lossy().into_owned();
        let state = test_state(dir.path()).await;
        let store = state.store.clone();
        let mut global_rx = state.global_tx.subscribe();

        let (tx, mut rx, connection) = connect_test_client(state.clone()).await;

        let now = chrono::Utc::now();
        let obsolete = AutonomousItem {
            id: Uuid::new_v4(),
            kind: AutonomousItemKind::Preview,
            status: AutonomousItemStatus::Active,
            workspace: Some(ws_str),
            task_id: None,
            title: "Stale preview".into(),
            summary: "Already landed on mainline".into(),
            cost_summary: None,
            preview_artifact_id: None,
            preview_html: Some("<p>stale</p>".into()),
            quick_replies: vec![],
            commit_sha: None,
            resolution: None,
            unread: true,
            created_at: now,
            updated_at: now,
        };
        store.put_autonomous_item(&obsolete).await.unwrap();

        // Missing basis must fail cleanly over WebSocket.
        let err_event = roundtrip(
            &tx,
            &mut rx,
            2,
            Command::ResolveAutonomousItem {
                id: obsolete.id,
                reason: "already done".into(),
                evidence: None,
                commit_sha: None,
                superseded_by_task_id: None,
            },
        )
        .await;
        assert!(matches!(err_event, ServerEvent::Err { .. }));

        // Valid controlled resolution returns AutonomousItemUpdated and broadcasts AutonomousChanged.
        let ServerEvent::AutonomousItemUpdated { item: updated } = roundtrip(
            &tx,
            &mut rx,
            3,
            Command::ResolveAutonomousItem {
                id: obsolete.id,
                reason: "主线提交已覆盖此预览改动".into(),
                evidence: Some("核验提交记录确认已落地".into()),
                commit_sha: Some("abcdef1".into()),
                superseded_by_task_id: None,
            },
        )
        .await
        else {
            panic!("expected AutonomousItemUpdated for ResolveAutonomousItem");
        };

        assert_eq!(updated.status, AutonomousItemStatus::Superseded);
        assert!(!updated.unread);
        let audit = updated.resolution.as_ref().expect("resolution audit record");
        assert_eq!(audit.reason, "主线提交已覆盖此预览改动");
        assert_eq!(audit.commit_sha.as_deref(), Some("abcdef1"));

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if matches!(global_rx.recv().await, Ok(ServerEvent::AutonomousChanged)) {
                    break;
                }
            }
        })
        .await
        .expect("AutonomousChanged should be broadcast");

        // Snapshot immediately excludes the superseded card, and zero feedback was recorded.
        let ServerEvent::AutonomousSnapshot { snapshot } =
            roundtrip(&tx, &mut rx, 4, Command::GetAutonomousSnapshot).await
        else {
            panic!("expected AutonomousSnapshot");
        };
        assert!(snapshot.items.is_empty());
        assert!(store
            .list_recent_autonomous_feedback(0, 10)
            .await
            .unwrap()
            .is_empty());

        // Second resolve attempt returns an error without mutating stored audit.
        let repeat_event = roundtrip(
            &tx,
            &mut rx,
            5,
            Command::ResolveAutonomousItem {
                id: obsolete.id,
                reason: "repeat".into(),
                evidence: Some("again".into()),
                commit_sha: None,
                superseded_by_task_id: None,
            },
        )
        .await;
        assert!(matches!(repeat_event, ServerEvent::Err { .. }));

        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn runtime_model_switch_queues_arms_on_send_message_and_persists_ignore_warning() {
        use polaris_core::{ModelOption, ModelSwitchTiming, ProviderProfile, ReasoningEffort, RoleSettings};
        use polaris_runtime::llm::{
            models::{ModelPlan, ModelProvider},
            LlmClient, LlmError, LlmRequest, LlmResponse, TokenUsage,
        };

        struct SwitchProvider;
        struct DummyLlm;
        #[async_trait::async_trait]
        impl LlmClient for DummyLlm {
            async fn complete(&self, _: LlmRequest) -> Result<LlmResponse, LlmError> {
                Ok(LlmResponse {
                    text: serde_json::json!({"step":"reply","summary":"ok"}).to_string(),
                    tool_calls: vec![],
                    usage: TokenUsage::default(),
                    replay: None,
                })
            }
        }
        #[async_trait::async_trait]
        impl ModelProvider for SwitchProvider {
            fn protocols(&self) -> Vec<&str> {
                vec!["test-proto"]
            }
            async fn client(&self, _: &ProviderProfile) -> anyhow::Result<Arc<dyn LlmClient>> {
                Ok(Arc::new(DummyLlm))
            }
            async fn models(&self, _: &ProviderProfile) -> anyhow::Result<Vec<ModelOption>> {
                Ok(vec![
                    ModelOption {
                        id: "model-a".into(),
                        name: "Model A".into(),
                        capabilities: None,
                        cost_hint: None,
                        reasoning_efforts: Some(vec!["low".into(), "medium".into(), "high".into()]),
                        default_reasoning_effort: Some("medium".into()),
                        limits: None,
                    },
                    ModelOption {
                        id: "model-b".into(),
                        name: "Model B".into(),
                        capabilities: None,
                        cost_hint: None,
                        reasoning_efforts: Some(vec!["low".into(), "medium".into(), "high".into()]),
                        default_reasoning_effort: Some("medium".into()),
                        limits: None,
                    },
                ])
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("repo");
        std::fs::create_dir_all(&workspace).unwrap();
        let state = test_state(dir.path()).await;
        state.models.set_providers(vec![Arc::new(SwitchProvider)]);
        let store = state.store.clone();

        for (id, model) in [("svc-a", "model-a"), ("svc-b", "model-b")] {
            store
                .put_provider(&ProviderProfile {
                    id: id.into(),
                    name: id.into(),
                    protocol: "test-proto".into(),
                    endpoint: String::new(),
                    model_catalog_url: None,
                    default_model: model.into(),
                })
                .await
                .unwrap();
        }

        let initial_plan = ModelPlan {
            assistant: RoleSettings {
                profile_id: "svc-a".into(),
                model_override: "model-a".into(),
                reasoning_effort: Some(ReasoningEffort::new("medium").unwrap()),
            },
            reasoning_effort: ReasoningEffort::new("medium").unwrap(),
            executor: RoleSettings {
                profile_id: "svc-a".into(),
                model_override: "exec-custom".into(),
                reasoning_effort: Some(ReasoningEffort::new("low").unwrap()),
            },
            ..Default::default()
        };
        let task_id = store
            .create_submitted_task(
                TaskId::new(),
                "req-switch",
                "runtime switch task".into(),
                workspace.to_str().unwrap(),
                false,
                TaskStatus::Running,
                polaris_runtime::store::InitialImages::Pasted(&[]),
                Some(&initial_plan),
            )
            .await
            .unwrap();
        let root_id = polaris_core::AgentId::new();
        let root_node = polaris_core::AgentNode {
            id: root_id,
            task_id,
            parent_id: None,
            role: polaris_core::AgentRole::Assistant,
            model_binding: None,
            title: "Assistant".into(),
            instruction: "runtime switch task".into(),
            verification: None,
            status: polaris_core::AgentStatus::Running,
            wait_reason: None,
            wait_target: None,
            result: String::new(),
        };
        store.put_agent(&root_node).await.unwrap();

        let (tx, mut rx, connection) = connect_test_client(state.clone()).await;

        // 1. Default timing (`next_user_request`) queues switch with `armed = false`
        //    and leaves subagent bindings completely untouched.
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                2,
                Command::SetTaskModel {
                    task_id,
                    provider_id: "svc-b".into(),
                    model: "model-b".into(),
                    effort: ReasoningEffort::new("high").unwrap(),
                    timing: ModelSwitchTiming::NextUserRequest,
                }
            )
            .await,
            ServerEvent::Ok { .. }
        ));
        let ServerEvent::TaskModels {
            models,
            pending_model_switch,
            ..
        } = roundtrip(&tx, &mut rx, 3, Command::GetTaskModels { task_id }).await
        else {
            panic!("expected TaskModels");
        };
        assert!(models.iter().any(|m| m.role == "executor" && m.model == "exec-custom"));
        let pending = pending_model_switch.expect("pending switch queued");
        assert_eq!(pending.connection_id, "svc-b");
        assert_eq!(pending.model, "model-b");
        assert_eq!(pending.reasoning_effort.as_str(), "high");
        assert_eq!(pending.timing, ModelSwitchTiming::NextUserRequest);
        assert!(!pending.armed);

        // 2. Sending a user message arms the queued `next_user_request` switch.
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                4,
                Command::SendMessage {
                    task_id,
                    message_id: Uuid::new_v4(),
                    content: "please continue on model B".into(),
                    recipients: vec![root_id],
                    broadcast: false,
                    confirmation: None,
                    private: None,
                    quote: None,
                    images: None,
                    files: None,
                }
            )
            .await,
            ServerEvent::Ok { .. }
        ));
        let ServerEvent::TaskModels {
            pending_model_switch,
            ..
        } = roundtrip(&tx, &mut rx, 5, Command::GetTaskModels { task_id }).await
        else {
            panic!("expected TaskModels");
        };
        assert!(pending_model_switch.expect("pending switch").armed);

        // 3. `next_agent_loop` arms immediately.
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                6,
                Command::SetTaskModel {
                    task_id,
                    provider_id: "svc-a".into(),
                    model: "model-b".into(),
                    effort: ReasoningEffort::new("low").unwrap(),
                    timing: ModelSwitchTiming::NextAgentLoop,
                }
            )
            .await,
            ServerEvent::Ok { .. }
        ));
        let ServerEvent::TaskModels {
            pending_model_switch,
            ..
        } = roundtrip(&tx, &mut rx, 7, Command::GetTaskModels { task_id }).await
        else {
            panic!("expected TaskModels");
        };
        let loop_switch = pending_model_switch.expect("loop switch");
        assert_eq!(loop_switch.timing, ModelSwitchTiming::NextAgentLoop);
        assert!(loop_switch.armed);

        // 4. Selecting the currently active assistant model cancels the pending switch.
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                8,
                Command::SetTaskModel {
                    task_id,
                    provider_id: "svc-a".into(),
                    model: "model-a".into(),
                    effort: ReasoningEffort::new("medium").unwrap(),
                    timing: ModelSwitchTiming::NextUserRequest,
                }
            )
            .await,
            ServerEvent::Ok { .. }
        ));
        let ServerEvent::TaskModels {
            pending_model_switch,
            ..
        } = roundtrip(&tx, &mut rx, 9, Command::GetTaskModels { task_id }).await
        else {
            panic!("expected TaskModels");
        };
        assert!(pending_model_switch.is_none());

        // 5. Permanent cross-service warning ignore preference persists in AppSettings.
        assert!(matches!(
            roundtrip(
                &tx,
                &mut rx,
                10,
                Command::SetIgnoreCrossServiceSwitchWarning { ignore: true }
            )
            .await,
            ServerEvent::Ok { .. }
        ));
        let ServerEvent::Settings { settings } =
            roundtrip(&tx, &mut rx, 11, Command::GetSettings).await
        else {
            panic!("expected Settings");
        };
        assert!(settings.ignore_cross_service_switch_warning);

        drop(tx);
        connection.await.unwrap();
    }

    #[tokio::test]
    async fn search_conversations_rpc_returns_fts_hits_and_applies_filters() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let store = state.store.clone();
        let t1 = store
            .queue_task(
                "Optimize desktop smooth restart pipeline".into(),
                "/projects/polaris",
                false,
            )
            .await
            .unwrap();
        let t2 = store
            .queue_task(
                "Audit MCP CORS headers".into(),
                "/projects/mcp-target-ops",
                false,
            )
            .await
            .unwrap();
        store.set_task_status(t1, TaskStatus::Succeeded).await.unwrap();
        store.set_task_status(t2, TaskStatus::Failed).await.unwrap();
        store.set_task_archived(t2, true).await.unwrap();
        store.rename_task(t1, "平滑重启优化记录").await.unwrap();

        let (tx, mut rx, connection) = connect_test_client(state).await;

        let ServerEvent::ConversationSearchResults {
            query,
            hits,
            total_matches,
            ..
        } = roundtrip(
            &tx,
            &mut rx,
            2,
            Command::SearchConversations {
                query: "平滑重启".into(),
                workspace: None,
                status: None,
                archived: None,
                limit: Some(20),
            },
        )
        .await
        else {
            panic!("expected ConversationSearchResults");
        };
        assert_eq!(query, "平滑重启");
        assert_eq!(total_matches, 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].task_id, t1);
        assert_eq!(hits[0].match_kind, ConversationSearchMatchKind::Title);

        let ServerEvent::ConversationSearchResults { hits, .. } = roundtrip(
            &tx,
            &mut rx,
            3,
            Command::SearchConversations {
                query: "CORS".into(),
                workspace: Some("/projects/mcp-target-ops".into()),
                status: Some(TaskStatus::Failed),
                archived: Some(true),
                limit: Some(20),
            },
        )
        .await
        else {
            panic!("expected ConversationSearchResults");
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].task_id, t2);
        assert!(hits[0].archived);

        drop(tx);
        connection.await.unwrap();
    }
}
