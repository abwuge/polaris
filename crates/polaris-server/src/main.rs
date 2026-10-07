use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::extract::{State, WebSocketUpgrade};
use axum::response::{IntoResponse, Json};
use axum::routing::{any, get};
use axum::Router;
use clap::{Parser, Subcommand};
use fs2::FileExt;
use polaris_runtime::Store;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing::info;
use tracing_subscriber::EnvFilter;

use polaris_server::app::AppState;
use polaris_server::paths;
use polaris_server::runtime_pool::RuntimePool;
use polaris_server::ws::handle_ws;

mod p2p;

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

    /// P2P root rendezvous URL or host. Defaults to the public Polaris root.
    #[arg(long, default_value = p2p::DEFAULT_P2P_ROOT)]
    p2p_root: String,

    /// Disable automatic registration with the P2P root.
    #[arg(long, default_value_t = false)]
    no_p2p: bool,
}

#[derive(Subcommand, Debug)]
enum ServerCommand {
    /// Print server.json status and verify whether the recorded pid is alive.
    Status,
    /// Stop the running server recorded in server.json.
    Stop,
    /// Stop the running server, then start a new detached server process.
    Restart,
}

#[derive(Debug, Deserialize)]
struct ServerJson {
    host: String,
    bound_ip: String,
    port: u16,
    pid: u32,
    server_id: String,
    version: String,
    started_at: String,
    p2p_url: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let home = args.data_dir.clone().unwrap_or_else(paths::polaris_home);
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(home.join("logs")).ok();

    match &args.command {
        Some(ServerCommand::Status) => return status_command(&home),
        Some(ServerCommand::Stop) => return stop_command(&home),
        Some(ServerCommand::Restart) => return restart_command(&home, &args),
        None => {}
    }

    init_tracing(&home);

    // Single-instance lock.
    let lock_path = paths::server_lock_path(&home);
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    if lock_file.try_lock_exclusive().is_err() {
        anyhow::bail!(
            "another polaris-server is running (lock: {}); shut it down first",
            lock_path.display()
        );
    }

    let bind: SocketAddr = args.bind.parse().context("--bind must be host:port")?;
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    let local = listener.local_addr()?;
    let p2p_target = p2p::local_ws_target(local);
    let p2p_url = if args.no_p2p {
        None
    } else {
        Some(p2p::normalize_rendezvous_url(&args.p2p_root))
    };

    let token = load_or_create_device_token(&home)?;
    let store = Arc::new(
        Store::open(paths::db_path(&home))
            .await
            .context("opening Store")?,
    );

    let (global_tx, _) = broadcast::channel(256);
    let server_id = uuid::Uuid::new_v4();
    let server_version = env!("CARGO_PKG_VERSION").to_string();

    let memory = polaris_runtime::memory::MemoryService::new(store.clone(), home.clone());
    memory.start();
    let state = AppState {
        memory: memory.clone(),
        store: store.clone(),
        pool: Arc::new(RuntimePool::new()),
        global_tx,
        token: token.clone(),
        server_id,
        server_version: server_version.clone(),
    };

    let memory_tx = state.global_tx.clone();
    let memory_store = store.clone();
    tokio::spawn(async move {
        let mut last = String::new();
        loop {
            if let Ok(signature) = memory_store.memory_signature().await {
                let signature = format!("{}:{}", signature, memory.embeddings.status());
                if signature != last {
                    last = signature;
                    let _ = memory_tx.send(polaris_protocol::ServerEvent::MemoryChanged);
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    });

    write_server_json(
        &home,
        &local,
        &token,
        &server_id.to_string(),
        &server_version,
        p2p_url.as_deref(),
    )?;

    if let Some(p2p_url) = p2p_url.clone() {
        tokio::spawn(p2p::run_server_registration(
            p2p_url,
            token.clone(),
            token.clone(),
            p2p_target,
            state.clone(),
        ));
    }

    if args.print_endpoint {
        println!(
            "POLARIS_ENDPOINT host={} port={} token={} p2p_url={}",
            local.ip(),
            local.port(),
            token,
            p2p_url.as_deref().unwrap_or("")
        );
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
    //                            saved profile + protocol compat)
    //   GET  /ws               — WebSocket upgrade (auth via Hello frame)
    //
    // CORS is permissive on the HTTP routes so the web client, hosted on
    // any origin, can probe /info before opening the WebSocket. The WS
    // handshake itself is not gated by CORS — token check happens in
    // the Hello frame.
    let app = Router::new()
        .route("/health", get(health))
        .route("/info", get(info_handler))
        .route("/ws", any(ws_handler))
        .with_state(state.clone())
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http());

    // Graceful shutdown on Ctrl-C / SIGTERM.
    let shutdown = async {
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
    };

    let server = axum::serve(listener, app).with_graceful_shutdown(shutdown);
    let result = server.await;

    let _ = std::fs::remove_file(paths::server_json_path(&home));
    fs2::FileExt::unlock(&lock_file).ok();

    result.context("axum server")?;
    Ok(())
}

fn status_command(home: &PathBuf) -> Result<()> {
    let Some(info) = read_server_json(home)? else {
        println!("polaris-server: stopped");
        return Ok(());
    };

    let alive = pid_alive(info.pid);
    let state = if alive { "running" } else { "stale" };
    let url = format!("http://{}:{}/info", info.host, info.port);
    println!("polaris-server: {state}");
    println!("  pid: {}", info.pid);
    println!("  bind: {}:{}", info.bound_ip, info.port);
    println!("  url: {url}");
    println!("  server_id: {}", info.server_id);
    println!("  version: {}", info.version);
    println!("  started_at: {}", info.started_at);
    if let Some(p2p_url) = info.p2p_url.as_deref() {
        println!("  p2p_url: {p2p_url}");
    }
    if !alive {
        println!(
            "  note: {} exists but pid is not alive",
            paths::server_json_path(home).display()
        );
    }
    Ok(())
}

fn stop_command(home: &PathBuf) -> Result<()> {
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
    wait_for_stop(info.pid, Duration::from_secs(5));
    println!("polaris-server: stop requested for pid {}", info.pid);
    Ok(())
}

fn restart_command(home: &PathBuf, args: &Args) -> Result<()> {
    let previous = read_server_json(home)?;
    if previous.as_ref().is_some_and(|info| pid_alive(info.pid)) {
        stop_command(home)?;
    }

    let bind = previous
        .map(|info| format!("{}:{}", info.bound_ip, info.port))
        .unwrap_or_else(|| args.bind.clone());

    let exe = std::env::current_exe().context("resolving current executable")?;
    std::fs::create_dir_all(home.join("logs")).ok();
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("logs/server.log"))
        .context("opening server log")?;
    let log_file2 = log_file.try_clone().context("cloning server log")?;
    let mut cmd = ProcessCommand::new(exe);
    cmd.arg("--bind").arg(&bind);
    cmd.arg("--data-dir").arg(home);
    cmd.arg("--p2p-root").arg(&args.p2p_root);
    if args.no_p2p {
        cmd.arg("--no-p2p");
    }
    if args.print_endpoint {
        cmd.arg("--print-endpoint");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_file2));
    let child = cmd
        .spawn()
        .with_context(|| format!("starting server on {bind}"))?;
    println!(
        "polaris-server: restart spawned pid {} on {}",
        child.id(),
        bind
    );
    Ok(())
}

fn read_server_json(home: &PathBuf) -> Result<Option<ServerJson>> {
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

fn wait_for_stop(pid: u32, timeout: Duration) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !pid_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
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

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

fn init_tracing(home: &PathBuf) {
    let _ = home;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();
}

fn load_or_create_device_token(home: &PathBuf) -> Result<String> {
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

    if let Some(token) = read_legacy_server_token(home)? {
        write_private_text_file(&path, &format!("{token}\n"))?;
        return Ok(token);
    }

    let token = generate_token();
    write_private_text_file(&path, &format!("{token}\n"))?;
    Ok(token)
}

fn read_legacy_server_token(home: &PathBuf) -> Result<Option<String>> {
    let path = paths::server_json_path(home);
    if !path.exists() {
        return Ok(None);
    }

    let raw =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let value: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    let Some(token) = value.get("token").and_then(|x| x.as_str()) else {
        return Ok(None);
    };
    let token = token.to_string();
    validate_token(&token).with_context(|| format!("invalid token in {}", path.display()))?;
    Ok(Some(token))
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
    home: &PathBuf,
    addr: &SocketAddr,
    token: &str,
    server_id: &str,
    version: &str,
    p2p_url: Option<&str>,
) -> Result<()> {
    use std::io::Write;

    let path = paths::server_json_path(home);
    let pid = std::process::id();
    let host = if addr.ip() == IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
        "127.0.0.1".to_string()
    } else {
        addr.ip().to_string()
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
        "p2p_url": p2p_url,
    });
    let mut f = std::fs::File::create(&path)?;
    f.write_all(serde_json::to_string_pretty(&json)?.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        let _ = std::fs::set_permissions(&path, perms);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let first = load_or_create_device_token(&first_home.path().to_path_buf())?;
        let second = load_or_create_device_token(&second_home.path().to_path_buf())?;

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
    fn migrates_legacy_server_json_token() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().to_path_buf();
        let token = generate_token();
        std::fs::write(
            paths::server_json_path(&home),
            serde_json::json!({ "token": token }).to_string(),
        )?;

        let migrated = load_or_create_device_token(&home)?;

        assert_eq!(migrated, token);
        assert_eq!(
            std::fs::read_to_string(paths::device_token_path(&home))?.trim(),
            token
        );
        Ok(())
    }
}
