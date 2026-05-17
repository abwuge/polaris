use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{State, WebSocketUpgrade};
use axum::response::{IntoResponse, Json};
use axum::routing::{any, get};
use clap::Parser;
use fs2::FileExt;
use polaris_runtime::Store;
use serde_json::json;
use tokio::sync::broadcast;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use polaris_server::app::AppState;
use polaris_server::paths;
use polaris_server::runtime_pool::RuntimePool;
use polaris_server::ws::handle_ws;

#[derive(Parser, Debug)]
#[command(name = "polaris-server", about = "Polaris runtime server")]
struct Args {
    /// Address to bind. Use 0.0.0.0:0 to listen on all interfaces with an
    /// OS-allocated port. Default: 127.0.0.1:0.
    #[arg(long, default_value = "127.0.0.1:0")]
    bind: String,

    /// Override data directory (default: $POLARIS_HOME or ~/.polaris).
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Static directory served at /. Empty = ~/.polaris/web.
    #[arg(long)]
    web_dir: Option<PathBuf>,

    /// Print bind addr + token on a single line for parent processes to parse,
    /// in addition to writing server.json.
    #[arg(long, default_value_t = false)]
    print_endpoint: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let home = args
        .data_dir
        .clone()
        .unwrap_or_else(paths::polaris_home);
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(home.join("logs")).ok();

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

    let token = generate_token();
    let store = Arc::new(
        Store::open(paths::db_path(&home))
            .await
            .context("opening Store")?,
    );

    let (global_tx, _) = broadcast::channel(256);
    let server_id = uuid::Uuid::new_v4();
    let server_version = env!("CARGO_PKG_VERSION").to_string();

    let state = AppState {
        store: store.clone(),
        pool: Arc::new(RuntimePool::new()),
        global_tx,
        token: token.clone(),
        server_id,
        server_version: server_version.clone(),
        index_html: None, // populated below once we know the static dir
    };

    write_server_json(
        &home,
        &local,
        &token,
        &server_id.to_string(),
        &server_version,
    )?;

    if args.print_endpoint {
        println!(
            "POLARIS_ENDPOINT host={} port={} token={}",
            local.ip(),
            local.port(),
            token
        );
    }

    info!(
        "polaris-server listening on {}, token written to {}",
        local,
        paths::server_json_path(&home).display()
    );

    let static_dir = args
        .web_dir
        .clone()
        .unwrap_or_else(|| paths::web_dir(&home));
    if !static_dir.exists() {
        warn!(
            "web dir {} does not exist — serving JSON 404 at /",
            static_dir.display()
        );
    }

    // Pre-render index.html with token + server_id baked in. This eliminates
    // the /auth.js round-trip and lets the browser kick off the wasm preload
    // as soon as it parses the HTML head.
    let index_html = render_index_html(&static_dir, &token, &server_id, &server_version);
    let mut state = state;
    state.index_html = index_html.clone();

    // Static asset serving:
    //   /pkg/*  immutable wasm bundle, served pre-compressed (.br/.gz next to
    //           the file) and with Cache-Control: immutable so a reload doesn't
    //           re-fetch 12 MB.
    //   else    the index.html + small assets, no aggressive caching.
    let pkg_dir = static_dir.join("pkg");
    let pkg_service = ServeDir::new(&pkg_dir)
        .precompressed_br()
        .precompressed_gzip();
    let immutable_cache = SetResponseHeaderLayer::if_not_present(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    let pkg_router = axum::Router::new()
        .nest_service("/", pkg_service)
        .layer(immutable_cache);

    let app = Router::new()
        .route("/health", get(health))
        .route("/info", get(info_handler))
        .route("/auth.js", get(auth_js))
        .route("/ws", any(ws_handler))
        .route("/", get(index_handler))
        .route("/index.html", get(index_handler))
        .nest_service("/pkg", pkg_router)
        .fallback_service(
            ServeDir::new(&static_dir)
                .append_index_html_on_directories(true)
                .precompressed_br()
                .precompressed_gzip(),
        )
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

async fn auth_js(State(state): State<AppState>) -> impl IntoResponse {
    let body = format!(
        "window.POLARIS_TOKEN={};window.POLARIS_SERVER_ID={};window.POLARIS_PROTOCOL_VERSION={};\n",
        serde_json::to_string(&state.token).unwrap_or_else(|_| "\"\"".into()),
        serde_json::to_string(&state.server_id.to_string()).unwrap_or_else(|_| "\"\"".into()),
        serde_json::to_string(polaris_protocol::PROTOCOL_VERSION).unwrap_or_else(|_| "\"\"".into()),
    );
    (
        [(axum::http::header::CONTENT_TYPE, "application/javascript")],
        body,
    )
}

async fn index_handler(State(state): State<AppState>) -> axum::response::Response {
    use axum::http::header;
    use axum::response::IntoResponse;

    if let Some(html) = &state.index_html {
        let body = (**html).clone();
        let mut resp = (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            body,
        )
            .into_response();
        // Don't cache the rendered HTML — it changes per server boot
        // (server_id) and per token rotation.
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        return resp;
    }
    (
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        "no index.html template",
    )
        .into_response()
}

fn render_index_html(
    static_dir: &std::path::Path,
    token: &str,
    server_id: &uuid::Uuid,
    _server_version: &str,
) -> Option<std::sync::Arc<String>> {
    let path = static_dir.join("index.html");
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| {
            warn!(
                "could not read index.html at {}: {e}",
                path.display()
            );
            e
        })
        .ok()?;
    let server_id_s = server_id.to_string();
    let html = raw
        .replace("__POLARIS_TOKEN__", token)
        .replace("__POLARIS_SERVER_ID__", &server_id_s)
        .replace(
            "__POLARIS_PROTOCOL_VERSION__",
            polaris_protocol::PROTOCOL_VERSION,
        )
        .replace("__V__", &server_id_s);
    Some(std::sync::Arc::new(html))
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

fn generate_token() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn write_server_json(
    home: &PathBuf,
    addr: &SocketAddr,
    token: &str,
    server_id: &str,
    version: &str,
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
