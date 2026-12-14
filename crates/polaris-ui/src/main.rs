use std::borrow::Cow;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use tracing::info;
use tracing_subscriber::EnvFilter;
use wry::http::{header, Request, Response, StatusCode};
use wry::WebViewBuilder;

#[cfg(any(target_os = "macos", test))]
mod conversation_link;
#[cfg(target_os = "macos")]
mod macos_document;
#[cfg(target_os = "macos")]
mod macos_open_urls;

static WEB_ASSETS: include_dir::Dir<'_> =
    include_dir::include_dir!("$CARGO_MANIFEST_DIR/../polaris-web/web");

enum DesktopEvent {
    #[cfg(target_os = "macos")]
    ConversationReady(u64),
    #[cfg(target_os = "macos")]
    ConversationDocumentCommitted,
    #[cfg(target_os = "macos")]
    ConversationDelivered { generation: u64, sequence: u64 },
    #[cfg(target_os = "macos")]
    PickWorkspace(String),
    #[cfg(target_os = "macos")]
    WorkspacePicked(Option<String>),
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let server = ensure_server()?;
    let profile = desktop_profile_script(&server);

    let event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        macos_open_urls::install();
        install_edit_menu();
    }
    #[cfg(target_os = "macos")]
    let event_proxy = event_loop.create_proxy();
    #[cfg(target_os = "macos")]
    let ipc_proxy = event_proxy.clone();
    let window = WindowBuilder::new()
        .with_title("Polaris")
        .with_inner_size(LogicalSize::new(1280.0, 860.0))
        .with_min_inner_size(LogicalSize::new(960.0, 640.0))
        .build(&event_loop)
        .context("creating desktop window")?;

    let builder = WebViewBuilder::new()
        .with_initialization_script(profile)
        .with_custom_protocol("polaris".into(), |_id, request| asset_response(request))
        .with_navigation_handler(|url| {
            if allow_navigation(&url) {
                return true;
            }
            if is_external_http_url(&url) {
                let _ = open_browser(&url);
            }
            false
        })
        .with_new_window_req_handler(|url, _features| {
            if is_external_http_url(&url) {
                let _ = open_browser(&url);
            }
            wry::NewWindowResponse::Deny
        })
        .with_ipc_handler(move |request| {
            #[cfg(target_os = "macos")]
            if let Ok(WorkspaceRequest { workspace }) = serde_json::from_str(request.body()) {
                let _ = ipc_proxy.send_event(DesktopEvent::PickWorkspace(workspace));
                return;
            }
            #[cfg(target_os = "macos")]
            if let Ok(ConversationReady { ready: true }) = serde_json::from_str(request.body()) {
                let _ = ipc_proxy.send_event(DesktopEvent::ConversationReady(
                    macos_document::current().generation,
                ));
                return;
            }
            if let Ok(url) = serde_json::from_str::<String>(request.body()) {
                if is_external_http_url(&url) {
                    let _ = open_browser(&url);
                }
            }
        })
        .with_url("polaris://app/index.html")
        .with_devtools(cfg!(debug_assertions));
    #[cfg(target_os = "macos")]
    let builder = {
        let proxy = event_proxy.clone();
        builder.with_on_page_load_handler(move |event, _| {
            // On macOS, Wry's Started callback is WebKit's didCommitNavigation.
            if matches!(event, wry::PageLoadEvent::Started) {
                macos_document::commit();
                let _ = proxy.send_event(DesktopEvent::ConversationDocumentCommitted);
            }
        })
    };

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

    #[cfg(target_os = "macos")]
    let mut conversations = {
        macos_document::install(&webview);
        ConversationDelivery::default()
    };
    event_loop.run(move |event, _, control_flow| {
        let _keep_alive = (&window, &webview);
        *control_flow = ControlFlow::Wait;
        match event {
            #[cfg(target_os = "macos")]
            Event::Opened { urls } => {
                if let Some(uuid) = urls.iter().rev().find_map(|url| conversation_link::parse(url.as_str())) {
                    window.set_minimized(false);
                    window.set_visible(true);
                    window.set_focus();
                    conversations.sequence += 1;
                    conversations.pending = Some(uuid);
                    conversations.flush(&webview, &event_proxy);
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::ConversationReady(generation)) => {
                if generation == macos_document::current().generation {
                    conversations.ready_generation = Some(generation);
                    conversations.flush(&webview, &event_proxy);
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::ConversationDocumentCommitted) => {
                conversations.flush(&webview, &event_proxy);
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::ConversationDelivered { generation, sequence }) => {
                conversations.confirm(macos_document::current(), generation, sequence);
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::PickWorkspace(current)) => {
                pick_workspace(&window, &current, event_proxy.clone());
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::WorkspacePicked(chosen)) => {
                let path = serde_json::to_string(&chosen).expect("serialize folder path");
                let _ = webview.evaluate_script(&format!(
                    "window.dispatchEvent(new CustomEvent('polaris-workspace', {{detail: {path}}}));"
                ));
            }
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

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationReady {
    #[serde(rename = "conversationReady")]
    ready: bool,
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct ConversationDelivery {
    ready_generation: Option<u64>,
    sequence: u64,
    pending: Option<String>,
}

#[cfg(target_os = "macos")]
impl ConversationDelivery {
    fn is_ready(&self, document: macos_document::Document) -> bool {
        document.committed && self.ready_generation == Some(document.generation)
    }

    fn confirm(&mut self, document: macos_document::Document, generation: u64, sequence: u64) {
        if self.is_ready(document) && document.generation == generation && self.sequence == sequence
        {
            self.pending = None;
        }
    }

    fn flush(&self, webview: &wry::WebView, proxy: &tao::event_loop::EventLoopProxy<DesktopEvent>) {
        let document = macos_document::current();
        let Some(uuid) = self.pending.as_ref().filter(|_| self.is_ready(document)) else {
            return;
        };
        let sequence = self.sequence;
        let detail = serde_json::to_string(uuid).expect("serialize conversation UUID");
        // Evaluation is asynchronous and can land in a new document. Keep the
        // UUID pending until a ready document confirms it dispatched the event.
        let script =
            format!("window.__POLARIS_DELIVER_CONVERSATION__?.({sequence}, {detail}) ?? false");
        let proxy = proxy.clone();
        if let Err(error) = webview.evaluate_script_with_callback(&script, move |result| {
            if result == "true" {
                let _ = proxy.send_event(DesktopEvent::ConversationDelivered {
                    generation: document.generation,
                    sequence,
                });
            }
        }) {
            tracing::warn!(%error, "could not evaluate desktop conversation delivery");
        }
    }
}

#[cfg(all(target_os = "macos", test))]
mod conversation_delivery_tests {
    use super::{macos_document::Document, ConversationDelivery};

    #[test]
    fn reload_keeps_delivery_pending_until_the_replacement_document_confirms() {
        let mut delivery = ConversationDelivery {
            ready_generation: Some(1),
            sequence: 2,
            pending: Some("550e8400-e29b-41d4-a716-446655440000".into()),
        };
        let outgoing = Document {
            generation: 1,
            committed: true,
        };
        let loading = Document {
            generation: 2,
            committed: false,
        };
        let replacement = Document {
            committed: true,
            ..loading
        };
        assert!(delivery.is_ready(outgoing));
        assert!(!delivery.is_ready(loading));
        delivery.confirm(loading, 1, 2);
        assert!(delivery.pending.is_some());
        assert!(!delivery.is_ready(replacement));

        delivery.ready_generation = Some(2);
        assert!(!delivery.is_ready(loading));
        assert!(delivery.is_ready(replacement));
        delivery.confirm(replacement, 1, 2);
        delivery.confirm(replacement, 2, 1);
        assert!(delivery.pending.is_some());
        delivery.confirm(replacement, 2, 2);
        assert!(delivery.pending.is_none());
    }
}

#[derive(serde::Deserialize)]
struct ServerJson {
    host: String,
    port: u16,
    token: String,
}

fn ensure_server() -> Result<ServerJson> {
    let home = polaris_home();
    std::fs::create_dir_all(&home)?;
    let server_json = home.join("server.json");

    if let Ok(server) = read_server_json(&server_json) {
        if server_reachable(&server) {
            return Ok(server);
        }
    }

    spawn_server(&home)?;
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(8) {
        std::thread::sleep(Duration::from_millis(150));
        if let Ok(server) = read_server_json(&server_json) {
            if server_reachable(&server) {
                return Ok(server);
            }
        }
    }

    anyhow::bail!("polaris-server failed to start within 8s")
}

fn desktop_profile_script(server: &ServerJson) -> String {
    let profile = serde_json::json!({
        "id": "desktop-local",
        "label": "Local",
        "url": format!("{}:{}", server.host, server.port),
        "token": server.token,
        "ws": format!("ws://{}:{}/ws", server.host, server.port),
        "transport": "websocket",
    });
    let macos_hooks = if cfg!(target_os = "macos") {
        r#"
            let conversationReady = false;
            let deliveredConversation = 0;
            window.__POLARIS_CONVERSATION_READY__ = () => {
                conversationReady = true;
                window.ipc.postMessage(JSON.stringify({conversationReady:true}));
            };
            window.addEventListener('pagehide', () => { conversationReady = false; });
            window.__POLARIS_DELIVER_CONVERSATION__ = (sequence, uuid) => {
                if (!conversationReady) return false;
                if (sequence > deliveredConversation) {
                    deliveredConversation = sequence;
                    window.dispatchEvent(new CustomEvent('polaris-conversation', {detail: uuid}));
                }
                return true;
            };

            let pendingPick = null;
            window.__POLARIS_PICK_WORKSPACE__ = workspace => {
                if (pendingPick) return pendingPick;
                pendingPick = new Promise(resolve => {
                    window.addEventListener('polaris-workspace', event => {
                        pendingPick = null;
                        resolve(event.detail);
                    }, { once: true });
                    window.ipc.postMessage(JSON.stringify({ workspace }));
                });
                return pendingPick;
            };
        "#
    } else {
        ""
    };
    format!(
        r#"(() => {{
            if (window.self !== window.top || window.location.protocol !== 'polaris:') return;
            window.__POLARIS_BOOTSTRAP__ = {profile};
            window.__POLARIS_OPEN_EXTERNAL__ = url => window.ipc.postMessage(JSON.stringify(url));
            {macos_hooks}
        }})();"#
    )
}

fn allow_navigation(url: &str) -> bool {
    url.starts_with("polaris://app/")
        || url == "about:blank"
        || url == "about:srcdoc"
        || url.starts_with("blob:")
}

fn is_external_http_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && !url.bytes().any(|b| b.is_ascii_control() || b == b' ')
}

#[cfg(target_os = "macos")]
fn install_edit_menu() {
    use objc2::{sel, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
    use objc2_foundation::NSString;

    let main_thread = MainThreadMarker::new().expect("install menu on the main thread");
    let app = NSApplication::sharedApplication(main_thread);
    let main = NSMenu::new(main_thread);

    let app_item = NSMenuItem::new(main_thread);
    let app_menu =
        NSMenu::initWithTitle(NSMenu::alloc(main_thread), &NSString::from_str("Polaris"));
    // These selectors are AppKit responder actions. The focused view handles them.
    unsafe {
        app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Quit Polaris"),
            Some(sel!(terminate:)),
            &NSString::from_str("q"),
        );
    }
    app_item.setSubmenu(Some(&app_menu));
    main.addItem(&app_item);

    let edit_item = NSMenuItem::new(main_thread);
    let edit = NSMenu::initWithTitle(NSMenu::alloc(main_thread), &NSString::from_str("Edit"));
    for (title, action, key, modifiers) in [
        ("Undo", sel!(undo:), "z", NSEventModifierFlags::Command),
        (
            "Redo",
            sel!(redo:),
            "z",
            NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
        ),
        ("Cut", sel!(cut:), "x", NSEventModifierFlags::Command),
        ("Copy", sel!(copy:), "c", NSEventModifierFlags::Command),
        ("Paste", sel!(paste:), "v", NSEventModifierFlags::Command),
        (
            "Select All",
            sel!(selectAll:),
            "a",
            NSEventModifierFlags::Command,
        ),
    ] {
        let item = unsafe {
            edit.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        item.setKeyEquivalentModifierMask(modifiers);
    }
    edit_item.setSubmenu(Some(&edit));
    main.addItem(&edit_item);
    app.setMainMenu(Some(&main));
}

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
struct WorkspaceRequest {
    workspace: String,
}

#[cfg(target_os = "macos")]
fn pick_workspace(
    window: &tao::window::Window,
    current: &str,
    events: tao::event_loop::EventLoopProxy<DesktopEvent>,
) {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel, NSWindow};
    use objc2_foundation::{NSString, NSURL};
    use tao::platform::macos::WindowExtMacOS;

    let panel = NSOpenPanel::openPanel(MainThreadMarker::new().expect("desktop event thread"));
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(true);
    panel.setPrompt(Some(&NSString::from_str("Select")));
    if Path::new(current).is_dir() {
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(current), true);
        panel.setDirectoryURL(Some(&url));
    }
    // Tao owns this NSWindow for the duration of the event loop.
    let parent = unsafe { &*window.ns_window().cast::<NSWindow>() };
    let selection = panel.clone();
    panel.beginSheetModalForWindow_completionHandler(
        parent,
        &RcBlock::new(move |result: NSModalResponse| {
            let chosen = if result == NSModalResponseOK {
                selection
                    .URL()
                    .and_then(|url| url.path())
                    .map(|path| path.to_string())
            } else {
                None
            };
            let _ = events.send_event(DesktopEvent::WorkspacePicked(chosen));
        }),
    );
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
        Some("ico") => "image/vnd.microsoft.icon",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn read_server_json(path: &Path) -> Result<ServerJson> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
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

fn spawn_server(home: &Path) -> Result<()> {
    let exe = locate_server_binary()?;
    let log_dir = home.join("logs");
    let (stdout, stderr) = match std::fs::create_dir_all(&log_dir).and_then(|()| {
        let out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join("server.log"))?;
        let err = out.try_clone()?;
        Ok((Stdio::from(out), Stdio::from(err)))
    }) {
        Ok(pair) => pair,
        Err(_) => (Stdio::null(), Stdio::null()),
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--data-dir")
        .arg(home)
        .stdout(stdout)
        .stderr(stderr)
        .stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(target_os = "macos")]
    if let Some(path) = login_shell_path() {
        cmd.env("PATH", path);
    }
    cmd.spawn()
        .with_context(|| format!("spawning {}", exe.display()))?;
    Ok(())
}

// LaunchServices does not inherit tool paths from the user's login shell.
#[cfg(target_os = "macos")]
fn login_shell_path() -> Option<String> {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
    let output = std::process::Command::new(shell)
        .args(["-lc", "exec /usr/bin/printenv PATH"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()?
        .lines()
        .last()
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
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

fn server_reachable(server: &ServerJson) -> bool {
    use std::io::{Read, Write};

    let Ok(addr) = format!("{}:{}", server.host, server.port).parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(250)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let req = format!(
        "GET /info HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n",
        server.host, server.port
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 1024];
    let Ok(n) = stream.read(&mut buf) else {
        return false;
    };
    let head = std::str::from_utf8(&buf[..n]).unwrap_or("");
    head.starts_with("HTTP/1.1 200")
        && head.contains("\"server_id\"")
        && head.contains("\"protocol\"")
}

#[cfg(test)]
mod navigation_tests {
    use super::allow_navigation;

    #[test]
    fn allows_app_and_sandbox_preview_urls_only() {
        assert!(allow_navigation("polaris://app/index.html"));
        assert!(allow_navigation("about:srcdoc"));
        assert!(allow_navigation("about:blank"));
        assert!(allow_navigation("blob:polaris://app/1234"));
        assert!(!allow_navigation("https://example.com"));
        assert!(!allow_navigation("http://127.0.0.1:8080/"));
        assert!(!allow_navigation("file:///etc/passwd"));
        assert!(!allow_navigation("javascript:alert(1)"));
    }
}
