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
use polaris_server::runtime_pool::RuntimePool;
use polaris_server::ws::{handle_ws, restore_queued_work};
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
    },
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

#[derive(Deserialize, Serialize)]
struct UpdateRequest {
    binary: PathBuf,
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
    admitted_at: Instant,
}

fn main() -> Result<()> {
    let args = Args::parse();

    let default_home = paths::polaris_home();
    let home = args.data_dir.clone().unwrap_or_else(|| default_home.clone());
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(home.join("logs")).ok();

    match &args.command {
        Some(ServerCommand::Status) => return status_command(&home),
        Some(ServerCommand::Stop) => return stop_command(&home),
        Some(ServerCommand::Restart) => return restart_command(&home, &args),
        Some(ServerCommand::Update { binary }) => {
            return tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(update_command(&home, binary.as_deref()));
        }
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

    tokio::spawn(store.clone().maintain_archives());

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
    let plugins = Arc::new(
        Plugins::open(
            home.clone(),
            local,
            token.clone(),
            providers,
            models.clone(),
            memory.embeddings.clone(),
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
        store: store.clone(),
        pool: Arc::new(RuntimePool::new()),
        global_tx,
        token: token.clone(),
        server_id,
        server_version: server_version.clone(),
    };

    let autonomous = polaris_server::autonomous::AutonomousService::new(state.clone());
    let (mut autonomous_stop, autonomous_rx) = watch::channel(false);
    let mut autonomous_job = autonomous.start_until(autonomous_rx);
    polaris_server::autonomous::spawn_autonomous_watcher(state.clone());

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
            let update_shutdown = async {
                while let Some(PendingUpdate { binary, admitted_at }) = requested.recv().await {
                    info!(binary = %binary.display(), "draining for server update");
                    let background_stop_at = Instant::now();
                    memory_stop.send_replace(true);
                    autonomous_stop.send_replace(true);
                    let drained = gate.wait_for_update(
                        &mut memory_job,
                        &mut autonomous_job,
                        admitted_at,
                        background_stop_at,
                        Duration::from_secs(store.tuning().update_drain_secs.into()),
                    ).await;
                    if !drained.ready() {
                        // Keep the old stop signal asserted. A maintenance or autonomous iteration
                        // may still own durable writes. Chain replacement loops AFTER those workers
                        // join rather than running duplicate background workers.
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
                        let mut admission = gate.admission().await;
                        gate.set_draining(&mut admission, false);
                        let _ = state.global_tx.send(polaris_protocol::ServerEvent::UpdateStatus { updating: false });
                        drop(admission);
                        if let Err(error) = restore_queued_work(&state).await {
                            tracing::error!(%error, "could not restore work after update timeout");
                        }
                        continue;
                    }
                    let spawn_started = Instant::now();
                    let mut admission = gate.admission().await;
                    match canonical_executable(&binary).and_then(|path| {
                        anyhow::ensure!(
                            path.as_os_str() == binary.as_os_str(),
                            "replacement path changed during drain"
                        );
                        spawn_server(
                            &path,
                            &replacement_home,
                            &local.to_string(),
                            false,
                            true,
                        )
                    }) {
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
                            gate.set_draining(&mut admission, false);
                            let _ = state.global_tx.send(polaris_protocol::ServerEvent::UpdateStatus { updating: false });
                            drop(admission);
                            if let Err(error) = restore_queued_work(&state).await {
                                tracing::error!(%error, "could not restore queued work");
                            }
                        }
                    }
                }
                std::future::pending::<()>().await;
            };
            tokio::select! {
                _ = signal_shutdown() => {},
                _ = update_shutdown => {},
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
            admitted_at: Instant::now(),
        })
        .is_err()
    {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "server is shutting down"));
    }
    control.gate.set_draining(&mut admission, true);
    let _ = control.global_tx.send(polaris_protocol::ServerEvent::UpdateStatus { updating: true });
    Ok(StatusCode::ACCEPTED)
}

async fn update_command(home: &Path, binary: Option<&Path>) -> Result<()> {
    let info = read_server_json(home)?.context("polaris-server is not running")?;
    request_replacement(info, binary).await
}

async fn request_replacement(info: ServerJson, binary: Option<&Path>) -> Result<()> {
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
        .json(&UpdateRequest { binary })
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

fn stop_command(home: &Path) -> Result<()> {
    let Some(info) = read_server_json(home)? else {
        println!("polaris-server: already stopped");
        return Ok(());
    };

    if !pid_alive(info.pid) {
        let _ = std::fs::remove_file(paths::server_json_path(home));
        println!(
            "polaris-server: removed stale server.json for pid {}",
            info.pid
        );
        return Ok(());
    }

    terminate_pid(info.pid).with_context(|| format!("stopping pid {}", info.pid))?;
    if wait_for_stop(home, info.control_timeout())? {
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
                .block_on(request_replacement(info, None));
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
    std::fs::create_dir_all(home.join("logs")).ok();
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
    ws.max_frame_size(MAX_WS_PAYLOAD_BYTES)
        .max_message_size(MAX_WS_PAYLOAD_BYTES)
        .on_upgrade(move |socket| handle_ws(socket, state))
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
            }),
        )
        .await;
        assert!(matches!(result, Err((StatusCode::SERVICE_UNAVAILABLE, _))));
        assert_eq!(*gate.admission().await, Phase::Open);
        assert!(!*gate.closing().borrow());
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
}
