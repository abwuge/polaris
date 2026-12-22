use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::{ConnectInfo, State, WebSocketUpgrade};
use axum::http::{header::AUTHORIZATION, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json};
use axum::routing::{any, get, post};
use axum::Router;
use clap::{Parser, Subcommand};
use fs2::FileExt;
use polaris_runtime::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::{broadcast, mpsc, watch};
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing::info;
use tracing_subscriber::EnvFilter;

use polaris_server::app::AppState;
use polaris_server::maintenance::{Maintenance, Phase};
use polaris_server::runtime_pool::{PreAuthReject, RuntimePool};
use polaris_server::ws::{handle_ws_with_permit, restore_queued_work};
use polaris_server::{paths, plugins::Plugins};

#[derive(Parser, Debug)]
#[command(name = "polaris-server", about = "Polaris runtime server")]
struct Args {
    #[command(subcommand)]
    command: Option<ServerCommand>,

    /// Address to bind. Use 0.0.0.0:0 to listen on all interfaces with an
    /// OS-allocated port. Default: 127.0.0.1:0.
    #[arg(long, default_value = "127.0.0.1:0")]
    bind: String,

    /// Override data directory (default: $POLARIS_HOME or ~/.polaris).
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Print bind addr + token on a single line for parent processes to parse,
    /// in addition to writing server.json.
    #[arg(long, default_value_t = false)]
    print_endpoint: bool,

    #[arg(long, hide = true)]
    wait_for_server_lock: bool,
}

#[derive(Subcommand, Debug)]
enum ServerCommand {
    /// Print server.json status and verify whether the recorded pid is alive.
    Status,
    /// Stop the running server recorded in server.json.
    Stop,
    /// Replace the running server without stopping its tasks, or start it if stopped.
    Restart,
    /// Ask the running local server to drain work and start a replacement.
    #[command(
        long_about = "Ask the running local server to finish admitted work and replace itself on the same address, port, and data directory. The command returns when the request is accepted. Check the server log and status for the outcome. If spawning fails, the server resumes accepting work and restores deferred requests. A server that does not support update is left running."
    )]
    Update {
        /// Replacement polaris-server executable. Defaults to this executable.
        #[arg(long)]
        binary: Option<PathBuf>,
        /// Replace only polaris-server without restarting the desktop UI shell.
        #[arg(long, default_value_t = false)]
        server_only: bool,
    },
    /// Inspect installed plugins for compatibility with this binary.
    #[command(hide = true)]
    CheckPlugins,
}

#[derive(Deserialize)]
struct ServerJson {
    host: IpAddr,
    token: String,
    bound_ip: IpAddr,
    port: u16,
    pid: u32,
    server_id: String,
    version: String,
    started_at: String,
    control_timeout_secs: u32,
    update: UpdateEndpoint,
}

impl ServerJson {
    fn control_timeout(&self) -> Duration {
        Duration::from_secs(self.control_timeout_secs.into())
    }
}

fn default_restart_ui() -> bool {
    true
}

#[derive(Deserialize, Serialize)]
struct UpdateRequest {
    binary: PathBuf,
    #[serde(default = "default_restart_ui")]
    restart_ui: bool,
}

#[derive(Debug, Deserialize, Serialize)]
struct DesktopJson {
    pid: u32,
    port: u16,
    token: String,
    app_path: PathBuf,
    ui_binary: PathBuf,
}

#[derive(Debug, Deserialize)]
struct DesktopRestartResponse {
    #[serde(default = "default_restart_ui")]
    was_visible: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct UpdateHandoff {
    bind: String,
    server_binary: PathBuf,
    previous_server_pid: u32,
    previous_ui_pid: u32,
    #[serde(default = "default_restart_ui")]
    restore_visible: bool,
    created_at_unix: i64,
}

#[derive(Debug, PartialEq, Eq)]
enum DesktopLaunchTarget {
    #[cfg(target_os = "macos")]
    MacAppBundle(PathBuf),
    Executable(PathBuf),
}

#[derive(Debug, Deserialize, Serialize)]
struct UpdateEndpoint {
    port: u16,
    token: String,
}

#[derive(Clone)]
struct UpdateControl {
    token: String,
    gate: Arc<Maintenance>,
    requests: mpsc::UnboundedSender<PendingUpdate>,
    global_tx: tokio::sync::broadcast::Sender<polaris_protocol::ServerEvent>,
}

struct PendingUpdate {
    binary: PathBuf,
    restart_ui: bool,
    admitted_at: Instant,
    idle_retries: u8,
}

struct DeferredUpdate {
    binary: PathBuf,
    restart_ui: bool,
    idle_retries: u8,
}

const MAX_IDLE_UPDATE_RETRIES: u8 = 3;
const IDLE_UPDATE_RETRY_BACKOFF: Duration = Duration::from_secs(15);

async fn next_update_request(
    requested: &mut mpsc::UnboundedReceiver<PendingUpdate>,
    deferred: &mut Option<DeferredUpdate>,
    gate: &Maintenance,
    global_tx: &tokio::sync::broadcast::Sender<polaris_protocol::ServerEvent>,
    idle_backoff: Duration,
) -> Option<PendingUpdate> {
    let mut active_rx = gate.active_signal();
    loop {
        let Some(pending_retries) = deferred.as_ref().map(|d| d.idle_retries) else {
            return requested.recv().await;
        };
        let wait_idle = async {
            if pending_retries > 0 {
                tokio::time::sleep(idle_backoff).await;
            }
            let _ = active_rx.wait_for(|count| *count == 0).await;
        };
        tokio::select! {
            maybe = requested.recv() => {
                *deferred = None;
                return maybe;
            }
            () = wait_idle => {
                let mut admission = gate.admission().await;
                if *admission != Phase::Open {
                    continue;
                }
                if gate.active_count() > 0 {
                    continue;
                }
                let Some(armed) = deferred.take() else {
                    continue;
                };
                if !canonical_executable(&armed.binary)
                    .is_ok_and(|path| path.as_os_str() == armed.binary.as_os_str())
                {
                    tracing::warn!(
                        binary = %armed.binary.display(),
                        "dropping deferred server update because replacement binary changed or disappeared"
                    );
                    continue;
                }
                gate.set_draining(&mut admission, true);
                let _ = global_tx.send(polaris_protocol::ServerEvent::UpdateStatus { updating: true });
                drop(admission);
                info!(
                    binary = %armed.binary.display(),
                    restart_ui = armed.restart_ui,
                    "active work became idle; executing deferred server update"
                );
                return Some(PendingUpdate {
                    binary: armed.binary,
                    restart_ui: armed.restart_ui,
                    admitted_at: Instant::now(),
                    idle_retries: armed.idle_retries,
                });
            }
        }
    }
}

fn main() -> Result<()> {
    let args = Args::parse();

    let default_home = paths::polaris_home();
    let home = args.data_dir.clone().unwrap_or_else(|| default_home.clone());
    ensure_private_dir(&home)?;
    ensure_private_dir(&home.join("logs")).ok();
    ensure_private_dir(&home.join("artifact-staging")).ok();
    ensure_private_dir(&home.join("user-attachments")).ok();

    match &args.command {
        Some(ServerCommand::Status) => return status_command(&home),
        Some(ServerCommand::Stop) => return stop_command(&home),
        Some(ServerCommand::Restart) => return restart_command(&home, &args),
        Some(ServerCommand::Update {
            binary,
            server_only,
        }) => {
            return tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(update_command(&home, binary.as_deref(), !*server_only));
        }
        Some(ServerCommand::CheckPlugins) => return check_plugins_command(&home),
        None => {}
    }

    let home = home
        .canonicalize()
        .context("resolving server data directory")?;
    std::env::set_var("POLARIS_HOME", &home);
    init_tracing();

    // Serialize initialization until the winner publishes a ready endpoint.
    // Keep the lifetime lock separate for CLI, desktop and replacement starts.
    let startup = open_lock(&paths::server_start_lock_path(&home))?;
    FileExt::lock_exclusive(&startup).context("waiting for server initialization")?;
    let lifetime = open_lock(&paths::server_lock_path(&home))?;
    if args.wait_for_server_lock {
        FileExt::lock_exclusive(&lifetime).context("waiting for previous server to exit")?;
    } else if let Err(error) = FileExt::try_lock_exclusive(&lifetime) {
        if error.raw_os_error() != fs2::lock_contended_error().raw_os_error() {
            return Err(error).context("locking server data directory");
        }
        if args.print_endpoint {
            let active = read_server_json(&home)?.context("running server did not publish an endpoint")?;
            return print_endpoint(active.host, active.port, &active.token);
        }
        anyhow::bail!("another polaris-server is running; shut it down first");
    }

    // The lifetime lock outlives the runtime and all its background tasks.
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve(args, home, startup))
}

fn open_lock(path: &Path) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))
}

fn print_endpoint(host: IpAddr, port: u16, token: &str) -> Result<()> {
    use std::io::Write;
    let mut pipe = std::io::stdout().lock();
    writeln!(pipe, "POLARIS_ENDPOINT host={host} port={port} token={token}")?;
    pipe.flush()?;
    Ok(())
}

async fn serve(args: Args, home: PathBuf, startup: std::fs::File) -> Result<()> {
    let bind: SocketAddr = args.bind.parse().context("--bind must be host:port")?;
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    let local = listener.local_addr()?;
    // Keep the update route off the application listener, including any proxy in front of it.
    let update_listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let update = UpdateEndpoint {
        port: update_listener.local_addr()?.port(),
        token: generate_token(),
    };
    let token = load_or_create_device_token(&home)?;
    let store = Arc::new(
        Store::open(paths::db_path(&home))
            .await
            .context("opening Store")?,
    );
    match store.reconcile_orphaned_tasks().await {
        Ok(0) => {}
        Ok(n) => info!("reconciled {n} orphaned running task(s) from previous server session"),
        Err(e) => tracing::warn!("reconciling orphaned tasks failed: {e}"),
    }

    let (mut archive_stop, archive_rx) = watch::channel(false);
    let mut archive_job = tokio::spawn(store.clone().maintain_archives_until(archive_rx));

    let (global_tx, _) = broadcast::channel(store.tuning().system_event_queue as usize);
    let server_id = uuid::Uuid::new_v4();
    let server_version = env!("CARGO_PKG_VERSION").to_string();

    let providers = polaris_api_models::providers(home.clone(), store.subscribe_tuning());
    let models = Arc::new(polaris_runtime::llm::models::Models::new(
        store.clone(),
        providers.clone(),
    ));
    let memory = polaris_runtime::memory::MemoryService::new(store.clone(), home.clone())
        .with_models(models.clone());
    let tools = polaris_runtime::ToolRegistry::new();
    let plugins = Arc::new(
        Plugins::open(
            home.clone(),
            local,
            token.clone(),
            providers,
            models.clone(),
            memory.embeddings.clone(),
            tools.clone(),
        )
        .await?,
    );
    let (mut memory_stop, memory_rx) = watch::channel(false);
    let mut memory_job = memory.start_until(memory_rx);
    let notify_memory = memory.clone();
    let state = AppState {
        plugins: Some(plugins),
        models,
        login: Arc::new(tokio::sync::Mutex::new(None)),
        memory: memory.clone(),
        tools,
        store: store.clone(),
        pool: Arc::new(RuntimePool::new()),
        git_commits: Arc::new(polaris_server::git_commits::GitCommitCache::new()),
        global_tx,
        token: token.clone(),
        server_id,
        server_version: server_version.clone(),
    };

    let autonomous = polaris_server::autonomous::AutonomousService::new(state.clone());
    let (mut autonomous_stop, autonomous_rx) = watch::channel(false);
    let mut autonomous_job = autonomous.start_until(autonomous_rx);
    polaris_server::autonomous::spawn_autonomous_watcher(state.clone());

    let (mut worktree_stop, worktree_rx) = watch::channel(false);
    let mut worktree_job =
        polaris_server::worktree_coordinator::WorktreeIntegrationCoordinator::new(state.clone())
            .start_until(worktree_rx);

    if let Some(plugins) = state.plugins.clone() {
        let events = state.global_tx.clone();
        let changed = plugins.changed();
        tokio::spawn(async move {
            loop {
                changed.notified().await;
                let _ = events.send(polaris_protocol::ServerEvent::PluginsChanged);
                let _ = events.send(polaris_protocol::ServerEvent::ProvidersChanged);
            }
        });
    }

    let memory_tx = state.global_tx.clone();
    let mut memory_events = store.subscribe_memory_changed();
    let tuning = store.subscribe_tuning();
    let embedding_status = notify_memory.embeddings.status_changed();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                res = memory_events.changed() => if res.is_err() { break; },
                () = embedding_status.notified() => {}
            }
            // Coalesce bursty memory writes into one client refresh.
            let delay = tuning.borrow().memory_refresh_ms;
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay.into())).await;
            }
            memory_events.borrow_and_update();
            let _ = memory_tx.send(polaris_protocol::ServerEvent::MemoryChanged);
        }
    });

    let host = write_server_json(
        &home,
        &local,
        &token,
        &server_id.to_string(),
        &server_version,
        &update,
        &store.tuning(),
    )?;
    restore_queued_work(&state).await.context("restoring queued work")?;
    drop(startup);
    if args.print_endpoint {
        // A desktop can close during startup. Never abort restored work just
        // because its parent stopped listening for the acknowledgement.
        if let Err(error) = print_endpoint(host, local.port(), &token) {
            tracing::warn!(%error, "unable to notify launching process");
        }
    }

    info!(
        "polaris-server listening on {}, token written to {}",
        local,
        paths::server_json_path(&home).display()
    );

    // The web frontend is shipped separately as a static bundle. polaris-server
    // only exposes the runtime API:
    //
    //   GET  /health           — liveness probe
    //   GET  /info             — server_id / version / protocol_version
    //                            (used by the web client to validate its
    //                            saved profile + protocol validation)
    //   GET  /ws               — WebSocket upgrade (auth via Hello frame)
    //
    // CORS is permissive on the HTTP routes so the web client, hosted on
    // any origin, can probe /info before opening the WebSocket. The WS
    // handshake itself is not gated by CORS — token check happens in
    // the Hello frame.
    let gate = state.pool.maintenance.clone();
    let (requests, mut requested) = mpsc::unbounded_channel();
    let control = Router::new()
        .route("/update", post(request_update))
        .with_state(UpdateControl {
            token: update.token,
            gate: gate.clone(),
            requests,
            global_tx: state.global_tx.clone(),
        });
    let (control_stop, mut control_stopped) = watch::channel(false);
    let control_task = tokio::spawn(async move {
        axum::serve(
            update_listener,
            control.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = control_stopped.wait_for(|stop| *stop).await;
        })
        .await
    });
    let app = Router::new()
        .route("/health", get(health))
        .route("/info", get(info_handler))
        .route("/ws", any(ws_handler))
        .with_state(state.clone())
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http());

    let replacement_home = home.clone();
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let sig = signal_shutdown();
            tokio::pin!(sig);
            let mut deferred: Option<DeferredUpdate> = None;
            loop {
                let pending = tokio::select! {
                    _ = &mut sig => {
                        let control_timeout =
                            Duration::from_secs(store.tuning().control_timeout_secs.into());
                        cooperative_signal_shutdown(
                            &gate,
                            &memory_stop,
                            &mut memory_job,
                            &autonomous_stop,
                            &mut autonomous_job,
                            &worktree_stop,
                            &mut worktree_job,
                            &archive_stop,
                            &mut archive_job,
                            control_timeout,
                        )
                        .await;
                        return;
                    }
                    req = next_update_request(
                        &mut requested,
                        &mut deferred,
                        &gate,
                        &state.global_tx,
                        IDLE_UPDATE_RETRY_BACKOFF,
                    ) => match req {
                        Some(pending) => pending,
                        None => {
                            (&mut sig).await;
                            let control_timeout =
                                Duration::from_secs(store.tuning().control_timeout_secs.into());
                            cooperative_signal_shutdown(
                                &gate,
                                &memory_stop,
                                &mut memory_job,
                                &autonomous_stop,
                                &mut autonomous_job,
                                &worktree_stop,
                                &mut worktree_job,
                                &archive_stop,
                                &mut archive_job,
                                control_timeout,
                            )
                            .await;
                            return;
                        }
                    },
                };

                let PendingUpdate {
                    binary,
                    restart_ui,
                    admitted_at,
                    idle_retries,
                } = pending;
                info!(binary = %binary.display(), restart_ui, "draining for server update");
                let background_stop_at = Instant::now();
                memory_stop.send_replace(true);
                autonomous_stop.send_replace(true);
                worktree_stop.send_replace(true);
                archive_stop.send_replace(true);
                let drained = gate
                    .wait_for_update(
                        &mut memory_job,
                        &mut autonomous_job,
                        &mut worktree_job,
                        &mut archive_job,
                        admitted_at,
                        background_stop_at,
                        Duration::from_secs(store.tuning().update_drain_secs.into()),
                    )
                    .await;
                if !drained.ready() {
                    // Keep the old stop signal asserted. A maintenance, autonomous, worktree,
                    // or archive iteration may still own durable writes. Chain replacement
                    // loops AFTER those workers join rather than running duplicate workers.
                    let (next_stop, next_rx) = watch::channel(false);
                    memory_stop = next_stop;
                    if drained.memory_joined {
                        memory_job = memory.start_until(next_rx);
                    } else {
                        let service = memory.clone();
                        let previous = memory_job;
                        memory_job = tokio::spawn(async move {
                            let _ = previous.await;
                            if !*next_rx.borrow() {
                                let _ = service.start_until(next_rx).await;
                            }
                        });
                    }
                    let (next_auto_stop, next_auto_rx) = watch::channel(false);
                    autonomous_stop = next_auto_stop;
                    if drained.autonomous_joined {
                        autonomous_job = autonomous.start_until(next_auto_rx);
                    } else {
                        let service = autonomous.clone();
                        let previous = autonomous_job;
                        autonomous_job = tokio::spawn(async move {
                            let _ = previous.await;
                            if !*next_auto_rx.borrow() {
                                let _ = service.start_until(next_auto_rx).await;
                            }
                        });
                    }
                    let (next_wt_stop, next_wt_rx) = watch::channel(false);
                    worktree_stop = next_wt_stop;
                    if drained.worktree_joined {
                        worktree_job =
                            polaris_server::worktree_coordinator::WorktreeIntegrationCoordinator::new(
                                state.clone(),
                            )
                            .start_until(next_wt_rx);
                    } else {
                        let st = state.clone();
                        let previous = worktree_job;
                        worktree_job = tokio::spawn(async move {
                            let _ = previous.await;
                            if !*next_wt_rx.borrow() {
                                let _ = polaris_server::worktree_coordinator::WorktreeIntegrationCoordinator::new(st)
                                    .start_until(next_wt_rx)
                                    .await;
                            }
                        });
                    }
                    let (next_archive_stop, next_archive_rx) = watch::channel(false);
                    archive_stop = next_archive_stop;
                    if drained.archive_joined {
                        archive_job =
                            tokio::spawn(store.clone().maintain_archives_until(next_archive_rx));
                    } else {
                        let st = store.clone();
                        let previous = archive_job;
                        archive_job = tokio::spawn(async move {
                            let _ = previous.await;
                            if !*next_archive_rx.borrow() {
                                st.maintain_archives_until(next_archive_rx).await;
                            }
                        });
                    }
                    let mut admission = gate.admission().await;
                    gate.set_draining(&mut admission, false);
                    let _ = state
                        .global_tx
                        .send(polaris_protocol::ServerEvent::UpdateStatus { updating: false });
                    drop(admission);
                    if let Err(error) = restore_queued_work(&state).await {
                        tracing::error!(%error, "could not restore work after update timeout");
                    }
                    if !drained.work_drained {
                        info!(
                            binary = %binary.display(),
                            restart_ui,
                            "armed deferred server update; will apply automatically once active work finishes"
                        );
                        deferred = Some(DeferredUpdate {
                            binary,
                            restart_ui,
                            idle_retries: 0,
                        });
                    } else if idle_retries < MAX_IDLE_UPDATE_RETRIES {
                        info!(
                            binary = %binary.display(),
                            restart_ui,
                            next_attempt = idle_retries + 1,
                            "background worker still draining; retrying deferred server update shortly"
                        );
                        deferred = Some(DeferredUpdate {
                            binary,
                            restart_ui,
                            idle_retries: idle_retries + 1,
                        });
                    } else {
                        tracing::warn!(
                            binary = %binary.display(),
                            "giving up deferred server update after repeated background drain timeouts"
                        );
                    }
                    continue;
                }
                let spawn_started = Instant::now();
                let mut admission = gate.admission().await;
                let validated = canonical_executable(&binary).and_then(|path| {
                    anyhow::ensure!(
                        path.as_os_str() == binary.as_os_str(),
                        "replacement path changed during drain"
                    );
                    Ok(path)
                });
                match validated {
                    Ok(path) => {
                        if restart_ui {
                            let control_timeout =
                                Duration::from_secs(store.tuning().control_timeout_secs.into());
                            if let Some(target) = try_desktop_coordinated_handoff(
                                &replacement_home,
                                &path,
                                local,
                                control_timeout,
                            )
                            .await
                            {
                                gate.seal(admission);
                                info!(
                                    target = %target.display(),
                                    spawn_ms = spawn_started.elapsed().as_millis() as u64,
                                    elapsed_ms = admitted_at.elapsed().as_millis() as u64,
                                    "desktop graceful restart launched; shutting down"
                                );
                                return;
                            }
                        }
                        match spawn_server(
                            &path,
                            &replacement_home,
                            &local.to_string(),
                            false,
                            true,
                        ) {
                            Ok(child) => {
                                gate.seal(admission);
                                info!(
                                    pid = child.id(),
                                    spawn_ms = spawn_started.elapsed().as_millis() as u64,
                                    elapsed_ms = admitted_at.elapsed().as_millis() as u64,
                                    "replacement spawned; shutting down"
                                );
                                return;
                            }
                            Err(error) => {
                                tracing::error!(
                                    %error,
                                    spawn_ms = spawn_started.elapsed().as_millis() as u64,
                                    elapsed_ms = admitted_at.elapsed().as_millis() as u64,
                                    "server update failed; resuming service"
                                );
                                memory_stop.send_replace(false);
                                memory_job = memory.start_until(memory_stop.subscribe());
                                autonomous_stop.send_replace(false);
                                autonomous_job = autonomous.start_until(autonomous_stop.subscribe());
                                worktree_stop.send_replace(false);
                                worktree_job =
                                    polaris_server::worktree_coordinator::WorktreeIntegrationCoordinator::new(
                                        state.clone(),
                                    )
                                    .start_until(worktree_stop.subscribe());
                                archive_stop.send_replace(false);
                                archive_job = tokio::spawn(
                                    store
                                        .clone()
                                        .maintain_archives_until(archive_stop.subscribe()),
                                );
                                gate.set_draining(&mut admission, false);
                                let _ = state.global_tx.send(
                                    polaris_protocol::ServerEvent::UpdateStatus { updating: false },
                                );
                                drop(admission);
                                if let Err(error) = restore_queued_work(&state).await {
                                    tracing::error!(%error, "could not restore queued work");
                                }
                            }
                        }
                    }
                    Err(error) => {
                        tracing::error!(
                            %error,
                            spawn_ms = spawn_started.elapsed().as_millis() as u64,
                            elapsed_ms = admitted_at.elapsed().as_millis() as u64,
                            "server update failed; resuming service"
                        );
                        memory_stop.send_replace(false);
                        memory_job = memory.start_until(memory_stop.subscribe());
                        autonomous_stop.send_replace(false);
                        autonomous_job = autonomous.start_until(autonomous_stop.subscribe());
                        worktree_stop.send_replace(false);
                        worktree_job =
                            polaris_server::worktree_coordinator::WorktreeIntegrationCoordinator::new(
                                state.clone(),
                            )
                            .start_until(worktree_stop.subscribe());
                        archive_stop.send_replace(false);
                        archive_job = tokio::spawn(
                            store
                                .clone()
                                .maintain_archives_until(archive_stop.subscribe()),
                        );
                        gate.set_draining(&mut admission, false);
                        let _ = state.global_tx.send(
                            polaris_protocol::ServerEvent::UpdateStatus { updating: false },
                        );
                        drop(admission);
                        if let Err(error) = restore_queued_work(&state).await {
                            tracing::error!(%error, "could not restore queued work");
                        }
                    }
                }
            }
        })
        .await;

    control_stop.send_replace(true);
    let control_result = control_task.await;
    let _ = std::fs::remove_file(paths::server_json_path(&home));
    result.context("axum server")?;
    control_result
        .context("joining update listener")?
        .context("update listener")?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cooperative_signal_shutdown(
    gate: &Maintenance,
    memory_stop: &watch::Sender<bool>,
    memory_job: &mut tokio::task::JoinHandle<()>,
    autonomous_stop: &watch::Sender<bool>,
    autonomous_job: &mut tokio::task::JoinHandle<()>,
    worktree_stop: &watch::Sender<bool>,
    worktree_job: &mut tokio::task::JoinHandle<()>,
    archive_stop: &watch::Sender<bool>,
    archive_job: &mut tokio::task::JoinHandle<()>,
    timeout: Duration,
) -> polaris_server::maintenance::DrainOutcome {
    info!("received shutdown signal; draining active work and background jobs");
    let shutdown_at = Instant::now();
    {
        let mut admission = gate.admission().await;
        gate.set_draining(&mut admission, true);
        gate.seal(admission);
    }
    memory_stop.send_replace(true);
    autonomous_stop.send_replace(true);
    worktree_stop.send_replace(true);
    archive_stop.send_replace(true);
    gate.wait_for_update(
        memory_job,
        autonomous_job,
        worktree_job,
        archive_job,
        shutdown_at,
        shutdown_at,
        timeout,
    )
    .await
}

async fn signal_shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        let mut s = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM");
        s.recv().await;
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => info!("Ctrl-C received, shutting down"),
        _ = term => info!("SIGTERM received, shutting down"),
    }
}

async fn request_update(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(control): State<UpdateControl>,
    headers: HeaderMap,
    Json(request): Json<UpdateRequest>,
) -> Result<StatusCode, (StatusCode, &'static str)> {
    if !peer.ip().is_loopback() {
        return Err((StatusCode::FORBIDDEN, "updates require a local connection"));
    }
    let bearer = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if !bearer.is_some_and(|token| bool::from(token.as_bytes().ct_eq(control.token.as_bytes()))) {
        return Err((StatusCode::UNAUTHORIZED, "invalid update token"));
    }
    if !request.binary.is_absolute()
        || !canonical_executable(&request.binary)
            .is_ok_and(|path| path.as_os_str() == request.binary.as_os_str())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "expected a canonical absolute executable path",
        ));
    }
    let mut admission = control.gate.admission().await;
    if *admission != Phase::Open {
        return Err((
            StatusCode::CONFLICT,
            "a server update is already in progress",
        ));
    }
    if control
        .requests
        .send(PendingUpdate {
            binary: request.binary,
            restart_ui: request.restart_ui,
            admitted_at: Instant::now(),
            idle_retries: 0,
        })
        .is_err()
    {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "server is shutting down"));
    }
    control.gate.set_draining(&mut admission, true);
    let _ = control.global_tx.send(polaris_protocol::ServerEvent::UpdateStatus { updating: true });
    Ok(StatusCode::ACCEPTED)
}

fn check_plugins_command(home: &Path) -> Result<()> {
    let incompatible = polaris_server::plugins::check_installed_plugin_compatibility(home)?;
    if let Some(warning) =
        polaris_server::plugins::format_incompatible_plugins_warning(&incompatible)
    {
        eprintln!("{warning}");
    }
    Ok(())
}

fn check_plugins_for_update(home: &Path, binary: Option<&Path>) -> Option<String> {
    let current = std::env::current_exe()
        .ok()
        .and_then(|path| canonical_executable(&path).ok());
    let target = match binary {
        Some(path) => canonical_executable(path).ok(),
        None => current.clone(),
    };
    let same_binary = match (&target, &current) {
        (Some(target), Some(current)) => target == current,
        (None, _) => true,
        _ => false,
    };
    if same_binary {
        match polaris_server::plugins::check_installed_plugin_compatibility(home) {
            Ok(incompatible) => {
                polaris_server::plugins::format_incompatible_plugins_warning(&incompatible)
            }
            Err(error) => {
                Some(format!(
                    "polaris-server: warning: failed to check installed plugin compatibility: {error:#}"
                ))
            }
        }
    } else if let Some(target_binary) = target {
        match ProcessCommand::new(&target_binary)
            .arg("--data-dir")
            .arg(home)
            .arg("check-plugins")
            .stdin(Stdio::null())
            .output()
        {
            Ok(output) if output.status.success() => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                (!stderr.is_empty()).then_some(stderr)
            }
            Ok(_) | Err(_) => None,
        }
    } else {
        None
    }
}

async fn update_command(home: &Path, binary: Option<&Path>, restart_ui: bool) -> Result<()> {
    let info = read_server_json(home)?.context("polaris-server is not running")?;
    if let Some(warning) = check_plugins_for_update(home, binary) {
        eprintln!("{warning}");
    }
    request_replacement(info, binary, restart_ui).await
}

async fn request_replacement(
    info: ServerJson,
    binary: Option<&Path>,
    restart_ui: bool,
) -> Result<()> {
    let timeout = info.control_timeout();
    let endpoint = info.update;
    validate_token(&endpoint.token).context("invalid local update token")?;
    let binary = match binary {
        Some(path) => canonical_executable(path)?,
        None => canonical_executable(&std::env::current_exe()?)?,
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()?;
    let response = client
        .post(format!("http://127.0.0.1:{}/update", endpoint.port))
        .bearer_auth(endpoint.token)
        .json(&UpdateRequest { binary, restart_ui })
        .send()
        .await
        .context("contacting the local server for update")?;
    let status = response.status();
    anyhow::ensure!(
        status == StatusCode::ACCEPTED,
        "local server did not accept the update (HTTP {status})"
    );
    println!("polaris-server: update accepted; check status and the server log for the outcome");
    Ok(())
}

impl DesktopLaunchTarget {
    fn display(&self) -> std::path::Display<'_> {
        match self {
            #[cfg(target_os = "macos")]
            DesktopLaunchTarget::MacAppBundle(path) => path.display(),
            DesktopLaunchTarget::Executable(path) => path.display(),
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_app_bundle_for_binary(binary: &Path) -> Option<PathBuf> {
    let macos_dir = binary.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    if app_dir.extension()?.to_str()? == "app" && app_dir.is_dir() {
        Some(app_dir.to_path_buf())
    } else {
        None
    }
}

fn ui_bin_name() -> &'static str {
    if cfg!(windows) {
        "polaris-ui.exe"
    } else {
        "polaris-ui"
    }
}

fn resolve_desktop_launch_target(
    server_binary: &Path,
    desktop: &DesktopJson,
) -> Option<DesktopLaunchTarget> {
    #[cfg(target_os = "macos")]
    {
        if let Some(bundle) = macos_app_bundle_for_binary(server_binary) {
            return Some(DesktopLaunchTarget::MacAppBundle(bundle));
        }
        if desktop.app_path.extension().and_then(|e| e.to_str()) == Some("app")
            && desktop.app_path.is_dir()
        {
            return Some(DesktopLaunchTarget::MacAppBundle(desktop.app_path.clone()));
        }
    }
    if let Some(sibling) = server_binary.parent().map(|dir| dir.join(ui_bin_name())) {
        if let Ok(path) = canonical_executable(&sibling) {
            return Some(DesktopLaunchTarget::Executable(path));
        }
    }
    if let Ok(path) = canonical_executable(&desktop.ui_binary) {
        return Some(DesktopLaunchTarget::Executable(path));
    }
    None
}

fn read_desktop_json(home: &Path) -> Result<Option<DesktopJson>> {
    let path = paths::desktop_json_path(home);
    if !path.exists() {
        return Ok(None);
    }
    let raw =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let parsed =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(parsed))
}

fn write_update_handoff(home: &Path, handoff: &UpdateHandoff) -> Result<()> {
    let path = paths::update_handoff_path(home);
    let tmp_path = home.join(format!("update-handoff.json.tmp.{}", std::process::id()));
    let text = serde_json::to_string_pretty(handoff)?;
    write_private_text_file(&tmp_path, &text)?;
    std::fs::rename(&tmp_path, &path)?;
    Ok(())
}

async fn wait_for_pid_exit(pid: u32, max_wait: Duration) -> bool {
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        if !pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    !pid_alive(pid)
}

fn launch_desktop_target(target: &DesktopLaunchTarget, home: &Path) -> Result<()> {
    match target {
        #[cfg(target_os = "macos")]
        DesktopLaunchTarget::MacAppBundle(app_path) => {
            let status = ProcessCommand::new("open")
                .arg("-n")
                .arg("-a")
                .arg(app_path)
                .env("POLARIS_HOME", home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .with_context(|| format!("launching {}", app_path.display()))?;
            anyhow::ensure!(
                status.success(),
                "open -n -a {} exited with {status}",
                app_path.display()
            );
            Ok(())
        }
        DesktopLaunchTarget::Executable(exe) => {
            let mut cmd = ProcessCommand::new(exe);
            cmd.env("POLARIS_HOME", home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const DETACHED_PROCESS: u32 = 0x0000_0008;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
                cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
            }
            cmd.spawn()
                .with_context(|| format!("spawning {}", exe.display()))?;
            Ok(())
        }
    }
}

async fn try_desktop_coordinated_handoff(
    home: &Path,
    server_binary: &Path,
    local: SocketAddr,
    control_timeout: Duration,
) -> Option<DesktopLaunchTarget> {
    let desktop = match read_desktop_json(home) {
        Ok(Some(info)) => info,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(%error, "ignoring unreadable desktop.json during update");
            return None;
        }
    };
    if !pid_alive(desktop.pid) {
        let _ = std::fs::remove_file(paths::desktop_json_path(home));
        return None;
    }
    if let Err(error) = validate_token(&desktop.token) {
        tracing::warn!(%error, "ignoring invalid desktop.json token during update");
        return None;
    }
    let Some(target) = resolve_desktop_launch_target(server_binary, &desktop) else {
        tracing::warn!(
            server = %server_binary.display(),
            ui = %desktop.ui_binary.display(),
            "could not resolve desktop app launch target; falling back to server-only update"
        );
        return None;
    };

    let client = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(control_timeout.min(Duration::from_secs(5)))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(%error, "could not build HTTP client for desktop handoff");
            return None;
        }
    };

    let response = match client
        .post(format!("http://127.0.0.1:{}/graceful-restart", desktop.port))
        .bearer_auth(&desktop.token)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp,
        Ok(resp) => {
            tracing::warn!(
                status = %resp.status(),
                pid = desktop.pid,
                "desktop UI rejected graceful-restart; falling back to server-only update"
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(
                %error,
                pid = desktop.pid,
                "could not contact desktop UI for graceful-restart; falling back to server-only update"
            );
            return None;
        }
    };

    let restore_visible = response
        .json::<DesktopRestartResponse>()
        .await
        .map(|r| r.was_visible)
        .unwrap_or(true);

    let handoff = UpdateHandoff {
        bind: local.to_string(),
        server_binary: server_binary.to_path_buf(),
        previous_server_pid: std::process::id(),
        previous_ui_pid: desktop.pid,
        restore_visible,
        created_at_unix: chrono::Utc::now().timestamp(),
    };
    if let Err(error) = write_update_handoff(home, &handoff) {
        tracing::error!(%error, "failed to write update-handoff.json; falling back to server-only update");
        return None;
    }

    let exited = wait_for_pid_exit(desktop.pid, Duration::from_millis(1500)).await;
    info!(
        old_ui_pid = desktop.pid,
        old_ui_exited = exited,
        restore_visible,
        target = %target.display(),
        "launching replacement desktop app"
    );

    if let Err(error) = launch_desktop_target(&target, home) {
        tracing::error!(
            %error,
            target = %target.display(),
            "failed to launch replacement desktop app; falling back to server-only update"
        );
        let _ = std::fs::remove_file(paths::update_handoff_path(home));
        return None;
    }

    Some(target)
}

fn canonical_executable(path: &Path) -> Result<PathBuf> {
    let canonical = path
        .canonicalize()
        .with_context(|| format!("resolving {}", path.display()))?;
    let metadata = canonical.metadata()?;
    anyhow::ensure!(metadata.is_file(), "{} is not a file", canonical.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            metadata.permissions().mode() & 0o111 != 0,
            "{} is not executable",
            canonical.display()
        );
    }
    #[cfg(windows)]
    anyhow::ensure!(
        canonical
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
        "{} is not an .exe file",
        canonical.display()
    );
    Ok(canonical)
}

fn status_command(home: &Path) -> Result<()> {
    let Some(info) = read_server_json(home)? else {
        println!("polaris-server: stopped");
        return Ok(());
    };

    let alive = pid_alive(info.pid);
    let state = if alive { "running" } else { "stale" };
    let url = format!("http://{}/info", SocketAddr::new(info.host, info.port));
    println!("polaris-server: {state}");
    println!("  pid: {}", info.pid);
    println!("  bind: {}", SocketAddr::new(info.bound_ip, info.port));
    println!("  url: {url}");
    println!("  server_id: {}", info.server_id);
    println!("  version: {}", info.version);
    println!("  started_at: {}", info.started_at);
    if !alive {
        println!(
            "  note: {} exists but pid is not alive",
            paths::server_json_path(home).display()
        );
    }
    Ok(())
}

const MAX_INFO_PROBE_BYTES: usize = 64 * 1024;

fn ensure_private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("setting 0700 permissions on {}", path.display()))?;
    }
    Ok(())
}

fn server_lock_is_held(home: &Path) -> Result<bool> {
    let lock = open_lock(&paths::server_lock_path(home))?;
    match FileExt::try_lock_exclusive(&lock) {
        Ok(()) => {
            let _ = FileExt::unlock(&lock);
            Ok(false)
        }
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(true)
        }
        Err(error) => Err(error).context("probing server.lock"),
    }
}

fn probe_server_identity(info: &ServerJson, timeout: Duration) -> Result<bool> {
    use std::io::{Read, Write};

    let addr = SocketAddr::new(info.host, info.port);
    let deadline = Instant::now() + timeout;
    let mut stream = std::net::TcpStream::connect_timeout(&addr, timeout)?;
    let write_rem = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .context("timed out before writing /info probe")?;
    stream.set_write_timeout(Some(write_rem))?;
    write!(
        stream,
        "GET /info HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;

    let mut response = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let rem = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .context("timed out reading /info response")?;
        stream.set_read_timeout(Some(rem))?;
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        anyhow::ensure!(
            response.len() + n <= MAX_INFO_PROBE_BYTES,
            "/info response exceeded {MAX_INFO_PROBE_BYTES} byte limit"
        );
        response.extend_from_slice(&chunk[..n]);
    }
    let Some((head, body)) = std::str::from_utf8(&response)?.split_once("\r\n\r\n") else {
        return Ok(false);
    };
    if !head.starts_with("HTTP/1.1 200 ") {
        return Ok(false);
    }
    let parsed: serde_json::Value = serde_json::from_str(body)?;
    Ok(parsed["server_id"] == info.server_id)
}

fn stop_command(home: &Path) -> Result<()> {
    stop_command_with(home, terminate_pid, pid_alive, wait_for_stop)
}

fn stop_command_with<F, P, W>(
    home: &Path,
    terminate: F,
    is_alive: P,
    wait_stop: W,
) -> Result<()>
where
    F: FnOnce(u32) -> Result<()>,
    P: Fn(u32) -> bool,
    W: FnOnce(&Path, Duration) -> Result<bool>,
{
    let Some(info) = read_server_json(home)? else {
        println!("polaris-server: already stopped");
        return Ok(());
    };

    if !is_alive(info.pid) {
        let _ = std::fs::remove_file(paths::server_json_path(home));
        println!(
            "polaris-server: removed stale server.json for pid {}",
            info.pid
        );
        return Ok(());
    }

    if !server_lock_is_held(home)? {
        let _ = std::fs::remove_file(paths::server_json_path(home));
        println!(
            "polaris-server: server.lock is not held; removed stale server.json without signaling pid {}",
            info.pid
        );
        return Ok(());
    }

    let probe_timeout = info.control_timeout().min(Duration::from_secs(2));
    if !probe_server_identity(&info, probe_timeout).unwrap_or(false) {
        anyhow::bail!(
            "refusing to stop pid {}: /info server_id did not match server.json ({})",
            info.pid,
            info.server_id
        );
    }

    terminate(info.pid).with_context(|| format!("stopping pid {}", info.pid))?;
    if wait_stop(home, info.control_timeout())? {
        println!("polaris-server: stopped pid {}", info.pid);
    } else {
        println!("polaris-server: stop requested for pid {}, still shutting down", info.pid);
    }
    Ok(())
}

fn restart_command(home: &Path, args: &Args) -> Result<()> {
    let bind = match read_server_json(home)? {
        Some(info) if pid_alive(info.pid) => {
            return tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(request_replacement(info, None, true));
        }
        Some(info) => SocketAddr::new(info.bound_ip, info.port).to_string(),
        None => args.bind.clone(),
    };

    let exe = std::env::current_exe().context("resolving current executable")?;
    let child = spawn_server(&exe, home, &bind, args.print_endpoint, false)?;
    println!(
        "polaris-server: restart spawned pid {} on {}",
        child.id(),
        bind
    );
    Ok(())
}

fn spawn_server(
    exe: &Path,
    home: &Path,
    bind: &str,
    print_endpoint: bool,
    wait_for_lock: bool,
) -> Result<std::process::Child> {
    ensure_private_dir(&home.join("logs")).ok();
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("logs/server.log"))
        .context("opening server log")?;
    let mut cmd = ProcessCommand::new(exe);
    cmd.arg("--bind").arg(bind);
    cmd.arg("--data-dir").arg(home);
    if wait_for_lock {
        cmd.arg("--wait-for-server-lock");
    }
    if print_endpoint {
        // Only an explicit foreground CLI request may receive the credential.
        cmd.arg("--print-endpoint").stdout(Stdio::inherit());
    } else {
        cmd.stdout(Stdio::null());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(Stdio::null()).stderr(Stdio::from(log_file));
    cmd.spawn()
        .with_context(|| format!("starting {} on {bind}", exe.display()))
}

fn read_server_json(home: &Path) -> Result<Option<ServerJson>> {
    let path = paths::server_json_path(home);
    if !path.exists() {
        return Ok(None);
    }
    let raw =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let parsed =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(parsed))
}

fn wait_for_stop(home: &Path, timeout: Duration) -> Result<bool> {
    // The lifetime lock is released on clean exit and process termination.
    // Stop is a short-lived CLI command, so a timeout can leave the waiter
    // blocked until the command exits without affecting the running service.
    let lifetime = open_lock(&paths::server_lock_path(home))?;
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let result = FileExt::lock_shared(&lifetime);
        drop(lifetime);
        let _ = sender.send(result);
    })?;
    match receiver.recv_timeout(timeout) {
        Ok(result) => result.map(|()| true).context("waiting for server shutdown"),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}")])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

#[cfg(unix)]
fn terminate_pid(pid: u32) -> Result<()> {
    let status = std::process::Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("kill -TERM exited with {status}");
    }
}

#[cfg(not(unix))]
fn terminate_pid(pid: u32) -> Result<()> {
    let status = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T"])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("taskkill exited with {status}");
    }
}

async fn health() -> impl IntoResponse {
    Json(json!({"ok": true}))
}

async fn info_handler(State(state): State<AppState>) -> impl IntoResponse {
    Json(json!({
        "server_id": state.server_id,
        "version": state.server_version,
        "protocol": polaris_protocol::PROTOCOL_VERSION,
    }))
}

const MAX_WS_PAYLOAD_BYTES: usize = 128 * 1024 * 1024;

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    match state.pool.pre_auth.try_acquire() {
        Ok(permit) => ws
            .max_frame_size(MAX_WS_PAYLOAD_BYTES)
            .max_message_size(MAX_WS_PAYLOAD_BYTES)
            .on_upgrade(move |socket| handle_ws_with_permit(socket, state, Some(permit)))
            .into_response(),
        Err(PreAuthReject::TooManyPending) => (
            StatusCode::TOO_MANY_REQUESTS,
            "too many unauthenticated websocket connections",
        )
            .into_response(),
        Err(PreAuthReject::Backoff(_)) => (
            StatusCode::TOO_MANY_REQUESTS,
            "authentication backoff in effect",
        )
            .into_response(),
    }
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();
}

fn load_or_create_device_token(home: &Path) -> Result<String> {
    let path = paths::device_token_path(home);
    if path.exists() {
        let token = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let token = token.trim().to_string();
        validate_token(&token).with_context(|| format!("invalid token in {}", path.display()))?;
        #[cfg(unix)]
        set_private_permissions(&path)?;
        return Ok(token);
    }

    let token = generate_token();
    write_private_text_file(&path, &format!("{token}\n"))?;
    Ok(token)
}

fn validate_token(token: &str) -> Result<()> {
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!("expected 64 hex characters");
    }
    Ok(())
}

fn generate_token() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn write_private_text_file(path: &PathBuf, text: &str) -> Result<()> {
    use std::io::Write;

    let mut f = private_file(path)?;
    f.write_all(text.as_bytes())?;
    Ok(())
}

#[cfg(unix)]
fn private_file(path: &PathBuf) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))
}

#[cfg(not(unix))]
fn private_file(path: &PathBuf) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))
}

#[cfg(unix)]
fn set_private_permissions(path: &PathBuf) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let perms = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(path, perms)
        .with_context(|| format!("setting permissions on {}", path.display()))
}

fn write_server_json(
    home: &Path,
    addr: &SocketAddr,
    token: &str,
    server_id: &str,
    version: &str,
    update: &UpdateEndpoint,
    tuning: &polaris_core::RuntimeTuning,
) -> Result<IpAddr> {
    let path = paths::server_json_path(home);
    let tmp_path = home.join(format!("server.json.tmp.{}", std::process::id()));
    let pid = std::process::id();
    let host = match addr.ip() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED) => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED) => std::net::Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    let json = serde_json::json!({
        "host": host,
        "bound_ip": addr.ip().to_string(),
        "port": addr.port(),
        "token": token,
        "pid": pid,
        "server_id": server_id,
        "version": version,
        "started_at": chrono::Utc::now().to_rfc3339(),
        "desktop_probe_ms": tuning.desktop_probe_ms,
        "control_timeout_secs": tuning.control_timeout_secs,
        "update": update,
    });
    let text = serde_json::to_string_pretty(&json)?;
    write_private_text_file(&tmp_path, &text)?;
    std::fs::rename(&tmp_path, &path)?;
    Ok(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_records_the_active_probe_and_control_timeouts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tuning = polaris_core::RuntimeTuning {
            desktop_probe_ms: 930,
            control_timeout_secs: 17,
            ..Default::default()
        };
        let control = UpdateEndpoint { port: 3388, token: generate_token() };
        write_server_json(
            dir.path(), &SocketAddr::from((Ipv4Addr::UNSPECIFIED, 1234)),
            &generate_token(), "fixture", "test", &control, &tuning,
        )?;
        let info = read_server_json(dir.path())?.unwrap();
        assert_eq!(info.control_timeout(), Duration::from_secs(17));
        assert_eq!(info.host, Ipv4Addr::LOCALHOST);
        let path = paths::server_json_path(dir.path());
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(json["desktop_probe_ms"], 930);
        json.as_object_mut().unwrap().remove("control_timeout_secs");
        assert!(serde_json::from_value::<ServerJson>(json).is_err());

        write_server_json(
            dir.path(), &"[::]:1234".parse()?,
            &generate_token(), "fixture", "test", &control, &tuning,
        )?;
        let info = read_server_json(dir.path())?.unwrap();
        assert_eq!(info.host, std::net::Ipv6Addr::LOCALHOST);
        assert_eq!(SocketAddr::new(info.host, info.port).to_string(), "[::1]:1234");
        Ok(())
    }

    #[test]
    fn stop_observes_the_server_lifetime_lock_and_respects_its_deadline() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let lifetime = open_lock(&paths::server_lock_path(dir.path()))?;
        FileExt::lock_exclusive(&lifetime)?;
        assert!(!wait_for_stop(dir.path(), Duration::ZERO)?);
        drop(lifetime);
        assert!(wait_for_stop(dir.path(), Duration::from_secs(5))?);
        Ok(())
    }

    #[tokio::test]
    async fn update_without_a_receiver_leaves_admission_open() -> Result<()> {
        let (requests, receiver) = mpsc::unbounded_channel();
        drop(receiver);
        let gate = Arc::new(Maintenance::default());
        let control = UpdateControl {
            token: "test-token".into(),
            gate: gate.clone(),
            requests,
            global_tx: tokio::sync::broadcast::channel(8).0,
        };
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, "Bearer test-token".parse()?);
        let result = request_update(
            ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 12345))),
            State(control),
            headers,
            Json(UpdateRequest {
                binary: std::env::current_exe()?.canonicalize()?,
                restart_ui: true,
            }),
        )
        .await;
        assert!(matches!(result, Err((StatusCode::SERVICE_UNAVAILABLE, _))));
        assert_eq!(*gate.admission().await, Phase::Open);
        assert!(!*gate.closing().borrow());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn resolves_macos_app_bundle_from_server_binary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let app = dir.path().join("Polaris.app");
        let macos = app.join("Contents/MacOS");
        std::fs::create_dir_all(&macos)?;
        let server_bin = macos.join("polaris-server");
        let ui_bin = macos.join("polaris-ui");
        std::fs::write(&server_bin, b"#!/bin/sh\n")?;
        std::fs::write(&ui_bin, b"#!/bin/sh\n")?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&server_bin, std::fs::Permissions::from_mode(0o755))?;
        std::fs::set_permissions(&ui_bin, std::fs::Permissions::from_mode(0o755))?;

        let desktop = DesktopJson {
            pid: std::process::id(),
            port: 12345,
            token: generate_token(),
            app_path: PathBuf::from("/nonexistent/Old.app"),
            ui_binary: PathBuf::from("/nonexistent/polaris-ui"),
        };
        let target = resolve_desktop_launch_target(&server_bin, &desktop);
        assert_eq!(target, Some(DesktopLaunchTarget::MacAppBundle(app)));
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn desktop_coordinated_handoff_writes_handoff_and_launches_replacement() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().to_path_buf();
        let marker = home.join("launched.txt");
        let server_bin = home.join("polaris-server");
        let ui_bin = home.join(ui_bin_name());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&server_bin, "#!/bin/sh\nexit 0\n")?;
            std::fs::write(
                &ui_bin,
                format!(
                    "#!/bin/sh\nprintf '%s' \"$POLARIS_HOME\" > \"{}\"\n",
                    marker.display()
                ),
            )?;
            std::fs::set_permissions(&server_bin, std::fs::Permissions::from_mode(0o755))?;
            std::fs::set_permissions(&ui_bin, std::fs::Permissions::from_mode(0o755))?;
        }

        let token = generate_token();
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let expected_auth = format!("Bearer {token}");
        let got_restart = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let got_restart_server = got_restart.clone();
        let mock_ui = tokio::spawn(async move {
            let app = Router::new().route(
                "/graceful-restart",
                post(move |headers: HeaderMap| {
                    let expected = expected_auth.clone();
                    let flag = got_restart_server.clone();
                    async move {
                        let auth = headers
                            .get(AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default();
                        if auth == expected {
                            flag.store(true, std::sync::atomic::Ordering::Release);
                            (StatusCode::OK, Json(json!({ "was_visible": false })))
                        } else {
                            (StatusCode::UNAUTHORIZED, Json(json!({})))
                        }
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });

        // Spawn a short-lived dummy process so wait_for_pid_exit observes a real PID exit.
        #[cfg(unix)]
        let mut dummy = ProcessCommand::new("sh")
            .args(["-c", "sleep 0.05"])
            .spawn()?;
        let desktop = DesktopJson {
            pid: dummy.id(),
            port,
            token,
            app_path: ui_bin.clone(),
            ui_binary: ui_bin.clone(),
        };
        write_private_text_file(
            &paths::desktop_json_path(&home),
            &serde_json::to_string_pretty(&desktop)?,
        )?;

        let local: SocketAddr = "127.0.0.1:49999".parse()?;
        let target = try_desktop_coordinated_handoff(
            &home,
            &server_bin.canonicalize()?,
            local,
            Duration::from_secs(5),
        )
        .await;
        let _ = dummy.wait();
        mock_ui.abort();

        assert!(got_restart.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(
            target,
            Some(DesktopLaunchTarget::Executable(ui_bin.canonicalize()?))
        );
        let handoff: UpdateHandoff =
            serde_json::from_str(&std::fs::read_to_string(paths::update_handoff_path(&home))?)?;
        assert_eq!(handoff.bind, "127.0.0.1:49999");
        assert_eq!(handoff.server_binary, server_bin.canonicalize()?);
        assert!(!handoff.restore_visible);

        // Wait briefly for the spawned replacement UI script to finish writing the marker.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut marker_content = String::new();
        while marker_content.is_empty() && Instant::now() < deadline {
            marker_content = std::fs::read_to_string(&marker).unwrap_or_default();
            if marker_content.is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        assert_eq!(marker_content, home.display().to_string());
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn desktop_coordinated_handoff_falls_back_when_desktop_is_stale() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().to_path_buf();
        let server_bin = std::env::current_exe()?.canonicalize()?;
        // Use a child process that has already exited so pid_alive is guaranteed false.
        #[cfg(unix)]
        let dead_pid = {
            let mut child = ProcessCommand::new("sh").args(["-c", "exit 0"]).spawn()?;
            let id = child.id();
            let _ = child.wait();
            id
        };
        let desktop = DesktopJson {
            pid: dead_pid,
            port: 1,
            token: generate_token(),
            app_path: server_bin.clone(),
            ui_binary: server_bin.clone(),
        };
        write_private_text_file(
            &paths::desktop_json_path(&home),
            &serde_json::to_string_pretty(&desktop)?,
        )?;
        let result = try_desktop_coordinated_handoff(
            &home,
            &server_bin,
            "127.0.0.1:49998".parse()?,
            Duration::from_secs(2),
        )
        .await;
        assert!(result.is_none());
        assert!(!paths::desktop_json_path(&home).exists());
        assert!(!paths::update_handoff_path(&home).exists());
        Ok(())
    }

    #[test]
    fn creates_and_reuses_device_token() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().to_path_buf();

        let first = load_or_create_device_token(&home)?;
        let second = load_or_create_device_token(&home)?;

        assert_eq!(first, second);
        validate_token(&first)?;
        assert_eq!(
            std::fs::read_to_string(paths::device_token_path(&home))?.trim(),
            first
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mode = std::fs::metadata(paths::device_token_path(&home))?
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        Ok(())
    }

    #[test]
    fn device_tokens_are_independent_across_data_dirs() -> Result<()> {
        let first_home = tempfile::tempdir()?;
        let second_home = tempfile::tempdir()?;

        let first = load_or_create_device_token(first_home.path())?;
        let second = load_or_create_device_token(second_home.path())?;

        assert_ne!(first, second);
        Ok(())
    }

    #[test]
    fn rejects_invalid_persisted_device_token() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().to_path_buf();
        std::fs::write(paths::device_token_path(&home), "not-a-token")?;

        assert!(load_or_create_device_token(&home).is_err());
        Ok(())
    }

    #[test]
    fn update_compatibility_check_reports_incompatible_plugins() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        assert!(check_plugins_for_update(home, None).is_none());

        let legacy_dir = home.join("plugins").join("antigravity-agent");
        std::fs::create_dir_all(&legacy_dir)?;
        std::fs::write(
            legacy_dir.join("plugin.json"),
            serde_json::to_vec(&json!({
                "version": 3,
                "id": "antigravity-agent",
                "name": "Antigravity",
                "description": "Legacy agent",
                "kind": "agent",
                "settings": [],
                "browser_extension": false
            }))?,
        )?;

        let warning = check_plugins_for_update(home, None)
            .expect("should emit compatibility warning for legacy agent plugin");
        assert!(warning.contains("Antigravity"));
        assert!(warning.contains("antigravity-agent"));
        assert!(warning.contains("替换更新"));
        Ok(())
    }

    #[tokio::test]
    async fn deferred_update_fires_automatically_when_active_work_finishes() -> Result<()> {
        let gate = Arc::new(Maintenance::default());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (global_tx, mut global_rx) = tokio::sync::broadcast::channel(8);
        let binary = canonical_executable(&std::env::current_exe()?)?;

        let activity = gate.activity();
        let mut deferred = Some(DeferredUpdate {
            binary: binary.clone(),
            restart_ui: true,
            idle_retries: 0,
        });

        let gate_clone = gate.clone();
        let handle = tokio::spawn(async move {
            let next = next_update_request(
                &mut rx,
                &mut deferred,
                &gate_clone,
                &global_tx,
                Duration::from_millis(5),
            )
            .await;
            (next, deferred)
        });

        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(!handle.is_finished(), "deferred update must wait while active work exists");
        assert_eq!(*gate.admission().await, Phase::Open);

        drop(activity);
        let (next, remaining) = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("deferred update must trigger once active work finishes")?;
        let next = next.expect("should yield deferred PendingUpdate");
        assert_eq!(next.binary, binary);
        assert!(next.restart_ui);
        assert!(remaining.is_none());
        assert_eq!(*gate.admission().await, Phase::Draining);
        let event = global_rx.try_recv().expect("should broadcast UpdateStatus");
        assert!(matches!(
            event,
            polaris_protocol::ServerEvent::UpdateStatus { updating: true }
        ));
        drop(tx);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_dir_sets_0700_for_home_and_subdirs() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let home = dir.path().join("polaris-home");
        std::fs::create_dir_all(&home)?;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755))?;

        for target in [
            home.clone(),
            home.join("logs"),
            home.join("artifact-staging"),
            home.join("user-attachments"),
        ] {
            ensure_private_dir(&target)?;
            let mode = std::fs::metadata(&target)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "expected 0700 on {}", target.display());
        }
        Ok(())
    }

    #[test]
    fn stop_command_requires_held_server_lock_and_matching_info_server_id() -> Result<()> {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let dir = tempfile::tempdir()?;
        let home = dir.path();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();

        let write_srv_json = |server_id: &str| {
            let payload = json!({
                "host": "127.0.0.1",
                "token": "0".repeat(64),
                "bound_ip": "127.0.0.1",
                "port": port,
                "pid": 42424u32,
                "server_id": server_id,
                "version": "0.1.0",
                "started_at": "2026-01-01T00:00:00Z",
                "control_timeout_secs": 2,
                "update": {
                    "host": "127.0.0.1",
                    "port": 1,
                    "token": "1".repeat(64)
                }
            });
            std::fs::write(paths::server_json_path(home), payload.to_string()).unwrap();
        };

        // 1. server.lock is NOT held -> must remove stale server.json and NOT signal PID.
        write_srv_json("srv-expected");
        let mut killed = Vec::new();
        stop_command_with(
            home,
            |pid| {
                killed.push(pid);
                Ok(())
            },
            |_| true,
            |_, _| Ok(true),
        )?;
        assert!(killed.is_empty());
        assert!(!paths::server_json_path(home).exists());

        // Hold server.lock exclusively from here on.
        let lock = open_lock(&paths::server_lock_path(home))?;
        FileExt::lock_exclusive(&lock)?;

        // 2. server.lock IS held, but /info returns mismatched server_id -> must fail and NOT signal.
        write_srv_json("srv-expected");
        let l_mismatch = listener.try_clone()?;
        let t_mismatch = std::thread::spawn(move || {
            let (mut stream, _) = l_mismatch.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let body = json!({"server_id": "srv-other", "protocol": "v1"}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
            stream.flush().unwrap();
        });
        assert!(stop_command_with(
            home,
            |pid| {
                killed.push(pid);
                Ok(())
            },
            |_| true,
            |_, _| Ok(true),
        )
        .is_err());
        t_mismatch.join().unwrap();
        assert!(killed.is_empty());

        // 3. server.lock IS held AND /info returns matching server_id -> terminates exact PID.
        let t_match = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let body = json!({"server_id": "srv-expected", "protocol": "v1"}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
            stream.flush().unwrap();
        });
        stop_command_with(
            home,
            |pid| {
                killed.push(pid);
                Ok(())
            },
            |_| true,
            |_, _| Ok(true),
        )?;
        t_match.join().unwrap();
        assert_eq!(killed, vec![42424u32]);
        drop(lock);
        Ok(())
    }

    #[tokio::test]
    async fn explicit_update_request_supersedes_deferred_update() -> Result<()> {
        let gate = Maintenance::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (global_tx, _global_rx) = tokio::sync::broadcast::channel(8);
        let binary = canonical_executable(&std::env::current_exe()?)?;

        let _activity = gate.activity();
        let mut deferred = Some(DeferredUpdate {
            binary: binary.clone(),
            restart_ui: false,
            idle_retries: 0,
        });
        tx.send(PendingUpdate {
            binary: binary.clone(),
            restart_ui: true,
            admitted_at: Instant::now(),
            idle_retries: 0,
        })
        .unwrap();

        let next = tokio::time::timeout(
            Duration::from_secs(1),
            next_update_request(
                &mut rx,
                &mut deferred,
                &gate,
                &global_tx,
                Duration::from_millis(5),
            ),
        )
        .await
        .expect("explicit request must wake immediately")
        .expect("should receive explicit PendingUpdate");
        assert!(next.restart_ui);
        assert!(deferred.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn cooperative_signal_shutdown_drains_all_four_background_jobs_and_broadcasts_closing() {
        let gate = Maintenance::default();
        let mut closing_rx = gate.closing();
        let activity = gate.activity();

        let (memory_stop, mut memory_rx) = watch::channel(false);
        let (autonomous_stop, mut autonomous_rx) = watch::channel(false);
        let (worktree_stop, mut worktree_rx) = watch::channel(false);
        let (archive_stop, mut archive_rx) = watch::channel(false);

        let mut memory_job = tokio::spawn(async move {
            let _ = memory_rx.wait_for(|v| *v).await;
        });
        let mut autonomous_job = tokio::spawn(async move {
            let _ = autonomous_rx.wait_for(|v| *v).await;
        });
        let mut worktree_job = tokio::spawn(async move {
            let _ = worktree_rx.wait_for(|v| *v).await;
        });
        let mut archive_job = tokio::spawn(async move {
            let _ = archive_rx.wait_for(|v| *v).await;
        });

        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            drop(activity);
        });

        let outcome = cooperative_signal_shutdown(
            &gate,
            &memory_stop,
            &mut memory_job,
            &autonomous_stop,
            &mut autonomous_job,
            &worktree_stop,
            &mut worktree_job,
            &archive_stop,
            &mut archive_job,
            Duration::from_secs(2),
        )
        .await;
        release.await.unwrap();

        assert!(outcome.ready());
        assert_eq!(*gate.admission().await, Phase::Closing);
        assert!(*closing_rx.borrow_and_update());
        assert!(*memory_stop.borrow());
        assert!(*autonomous_stop.borrow());
        assert!(*worktree_stop.borrow());
        assert!(*archive_stop.borrow());
    }
}
