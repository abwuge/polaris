use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use tracing::info;
use tracing_subscriber::EnvFilter;
use wry::http::{header, Request, Response, StatusCode};
use wry::WebViewBuilder;

static WEB_ASSETS: include_dir::Dir<'_> =
    include_dir::include_dir!("$CARGO_MANIFEST_DIR/../polaris-web/web");

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let server = ensure_server()?;
    let profile = desktop_profile_script(&server);

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Polaris")
        .with_inner_size(LogicalSize::new(1280.0, 860.0))
        .with_min_inner_size(LogicalSize::new(960.0, 640.0))
        .build(&event_loop)
        .context("creating desktop window")?;

    let builder = WebViewBuilder::new()
        .with_initialization_script(profile)
        .with_custom_protocol("polaris".into(), |_id, request| asset_response(request))
        .with_ipc_handler(|request| {
            if let Ok(url) = serde_json::from_str::<String>(request.body()) {
                if url.starts_with("https://auth.openai.com/")
                    || url.starts_with("https://chatgpt.com/settings/")
                {
                    let _ = open_browser(&url);
                }
            }
        })
        .with_url("polaris://app/index.html")
        .with_devtools(cfg!(debug_assertions));

    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    ))]
    let webview = builder.build(&window).context("creating webview")?;

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    )))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window.default_vbox().context("missing gtk vbox")?;
        builder.build_gtk(vbox).context("creating gtk webview")?
    };

    event_loop.run(move |event, _, control_flow| {
        let _keep_alive = (&window, &webview);
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => info!("desktop event loop started"),
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                info!("desktop window close requested");
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::Destroyed,
                ..
            } => info!("desktop window destroyed"),
            Event::LoopDestroyed => info!("desktop event loop destroyed"),
            _ => {}
        }
    });
}

#[derive(Debug)]
struct ServerJson {
    host: String,
    port: u16,
    token: String,
    pid: u32,
}

fn ensure_server() -> Result<ServerJson> {
    let home = polaris_home();
    std::fs::create_dir_all(&home)?;
    let server_json = home.join("server.json");

    if let Ok(server) = read_server_json(&server_json) {
        if pid_alive(server.pid) {
            return Ok(server);
        }
    }

    spawn_server(&home)?;
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(8) {
        std::thread::sleep(Duration::from_millis(150));
        if let Ok(server) = read_server_json(&server_json) {
            if pid_alive(server.pid) {
                return Ok(server);
            }
        }
    }

    anyhow::bail!("polaris-server failed to start within 8s")
}

fn desktop_profile_script(server: &ServerJson) -> String {
    let profile = serde_json::json!({
        "id": "desktop-local",
        "label": "Local desktop",
        "url": format!("{}:{}", server.host, server.port),
        "token": server.token,
        "ws": format!("ws://{}:{}/ws", server.host, server.port),
        "info": format!("http://{}:{}/info", server.host, server.port),
        "transport": "websocket",
    });
    format!("window.__POLARIS_BOOTSTRAP__ = {profile}; window.__POLARIS_OPEN_EXTERNAL__ = url => window.ipc.postMessage(JSON.stringify(url));")
}

fn open_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut cmd = std::process::Command::new("rundll32");
        cmd.arg("url.dll,FileProtocolHandler");
        cmd
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = std::process::Command::new("xdg-open");
    command.arg(url).spawn().context("opening browser")?;
    Ok(())
}

fn asset_response(request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let path = asset_path(request.uri().path());
    let Some(file) = WEB_ASSETS.get_file(&path) else {
        return response(
            StatusCode::NOT_FOUND,
            "text/plain; charset=utf-8",
            Cow::Borrowed(b"not found"),
        );
    };

    response(
        StatusCode::OK,
        mime_for(&path),
        Cow::Borrowed(file.contents()),
    )
}

fn asset_path(path: &str) -> String {
    let clean = path.trim_start_matches('/');
    if clean.is_empty() {
        "index.html".to_string()
    } else {
        clean.to_string()
    }
}

fn response(
    status: StatusCode,
    content_type: &'static str,
    body: Cow<'static, [u8]>,
) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(body)
        .expect("static response should be valid")
}

fn mime_for(path: &str) -> &'static str {
    match Path::new(path).extension().and_then(|ext| ext.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn read_server_json(path: &PathBuf) -> Result<ServerJson> {
    let text = std::fs::read_to_string(path)?;
    let value: serde_json::Value = serde_json::from_str(&text)?;
    Ok(ServerJson {
        host: value
            .get("host")
            .and_then(|x| x.as_str())
            .ok_or_else(|| anyhow::anyhow!("server.json: host missing"))?
            .to_string(),
        port: value
            .get("port")
            .and_then(|x| x.as_u64())
            .ok_or_else(|| anyhow::anyhow!("server.json: port missing"))? as u16,
        token: value
            .get("token")
            .and_then(|x| x.as_str())
            .ok_or_else(|| anyhow::anyhow!("server.json: token missing"))?
            .to_string(),
        pid: value
            .get("pid")
            .and_then(|x| x.as_u64())
            .ok_or_else(|| anyhow::anyhow!("server.json: pid missing"))? as u32,
    })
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

fn spawn_server(home: &PathBuf) -> Result<()> {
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

fn locate_server_binary() -> Result<PathBuf> {
    let candidates = [
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(server_bin_name()))),
        Some(PathBuf::from("./target/release").join(server_bin_name())),
        Some(PathBuf::from("./target/debug").join(server_bin_name())),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    if let Ok(path) = which_binary("polaris-server") {
        return Ok(path);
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

fn which_binary(name: &str) -> Result<PathBuf> {
    let path = std::env::var_os("PATH").context("no PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    anyhow::bail!("{name} not in PATH");
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    unsafe {
        kill(pid as i32, 0) == 0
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
