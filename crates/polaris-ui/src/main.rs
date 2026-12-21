use std::borrow::Cow;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use tracing::info;
use tracing_subscriber::EnvFilter;
use wry::http::{header, Request, Response, StatusCode};
use wry::WebViewBuilder;

mod bootstrap;
mod desktop_control;
use bootstrap::{ensure_server, stop_managed_server, ServerJson};
use desktop_control::DesktopControlGuard;

#[cfg(any(target_os = "macos", test))]
mod conversation_link;
#[cfg(target_os = "macos")]
mod macos_document;
#[cfg(any(target_os = "macos", test))]
mod macos_notify;
#[cfg(target_os = "macos")]
mod macos_open_urls;
#[cfg(target_os = "macos")]
mod macos_status_bar;
#[cfg(target_os = "windows")]
mod windows_tray;

static WEB_ASSETS: include_dir::Dir<'_> =
    include_dir::include_dir!("$CARGO_MANIFEST_DIR/../polaris-web/web");

enum DesktopEvent {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    ShowWindow,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    QuitApp,
    GracefulRestartExit,
    #[cfg(target_os = "macos")]
    ConversationReady(u64),
    #[cfg(target_os = "macos")]
    ConversationDocumentCommitted,
    #[cfg(target_os = "macos")]
    ConversationDelivered {
        generation: u64,
        sequence: u64,
    },
    #[cfg(target_os = "macos")]
    SaveConversation(ConversationExport),
    #[cfg(target_os = "macos")]
    ConversationSaved(Option<bool>),
    #[cfg(target_os = "macos")]
    PickWorkspace(String),
    #[cfg(target_os = "macos")]
    WorkspacePicked(Option<String>),
    #[cfg(target_os = "macos")]
    Notify(macos_notify::DesktopNotificationPayload),
    #[cfg(target_os = "macos")]
    NotificationClicked(macos_notify::NotificationTarget),
    #[cfg(target_os = "macos")]
    FindInConversation,
    #[cfg(target_os = "macos")]
    FindTitle(String),
    #[cfg(target_os = "macos")]
    OpenCommandPalette,
    #[cfg(target_os = "macos")]
    SearchTitle(String),
    #[cfg(target_os = "macos")]
    ToggleSidebar,
    #[cfg(target_os = "macos")]
    SidebarTitle(String),
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let session = ensure_server()?;
    let profile = desktop_profile_script(&session.server);
    let home = session.home;
    let managed_server = session.managed_server;
    let initial_visible = session.restore_visible;

    let event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event().build();
    let event_proxy = event_loop.create_proxy();
    #[cfg(target_os = "macos")]
    let (edit_menu_target, find_item, search_item, sidebar_item) = {
        macos_open_urls::install();
        macos_edit_menu::install(event_proxy.clone())
    };
    #[cfg(target_os = "macos")]
    macos_notify::install(event_proxy.clone());
    #[cfg(target_os = "macos")]
    let status_bar = macos_status_bar::MacStatusBar::install(event_proxy.clone(), initial_visible);
    #[cfg(target_os = "windows")]
    let windows_tray = windows_tray::WindowsTray::install(event_proxy.clone());

    let window_visible = Arc::new(AtomicBool::new(initial_visible));
    let exiting_for_restart = Arc::new(AtomicBool::new(false));
    let restart_proxy = event_proxy.clone();
    let desktop_control = match DesktopControlGuard::start(
        &home,
        window_visible.clone(),
        exiting_for_restart.clone(),
        move || {
            let _ = restart_proxy.send_event(DesktopEvent::GracefulRestartExit);
        },
    ) {
        Ok(guard) => Some(guard),
        Err(error) => {
            tracing::warn!(%error, "could not start desktop control endpoint");
            None
        }
    };

    #[cfg(target_os = "macos")]
    let ipc_proxy = event_proxy.clone();
    let window = WindowBuilder::new()
        .with_title("Polaris")
        .with_visible(initial_visible)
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
            if let Ok(FindTitle { find_title }) = serde_json::from_str(request.body()) {
                if find_title.len() <= 128 && !find_title.contains(char::is_control) {
                    let _ = ipc_proxy.send_event(DesktopEvent::FindTitle(find_title));
                }
                return;
            }
            #[cfg(target_os = "macos")]
            if let Ok(SearchTitle { search_title }) = serde_json::from_str(request.body()) {
                if search_title.len() <= 128 && !search_title.contains(char::is_control) {
                    let _ = ipc_proxy.send_event(DesktopEvent::SearchTitle(search_title));
                }
                return;
            }
            #[cfg(target_os = "macos")]
            if let Ok(SidebarTitle { sidebar_title }) = serde_json::from_str(request.body()) {
                if sidebar_title.len() <= 128 && !sidebar_title.contains(char::is_control) {
                    let _ = ipc_proxy.send_event(DesktopEvent::SidebarTitle(sidebar_title));
                }
                return;
            }
            #[cfg(target_os = "macos")]
            if let Ok(export) = serde_json::from_str::<ConversationExport>(request.body()) {
                let _ = ipc_proxy.send_event(DesktopEvent::SaveConversation(export));
                return;
            }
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
            #[cfg(target_os = "macos")]
            if let Ok(DesktopNotifyRequest { desktop_notify }) =
                serde_json::from_str(request.body())
            {
                let _ = ipc_proxy.send_event(DesktopEvent::Notify(desktop_notify));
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
    let show_window = |window: &tao::window::Window, visible_flag: &AtomicBool| {
        window.set_minimized(false);
        window.set_visible(true);
        window.set_focus();
        visible_flag.store(true, Ordering::Release);
        #[cfg(target_os = "macos")]
        macos_status_bar::activate_app();
    };

    event_loop.run(move |event, _, control_flow| {
        let _keep_alive = (&window, &webview, &desktop_control);
        #[cfg(target_os = "macos")]
        let _keep_status = (&status_bar, &edit_menu_target);
        #[cfg(target_os = "windows")]
        let _keep_tray = &windows_tray;
        if !matches!(*control_flow, ControlFlow::ExitWithCode(_)) {
            *control_flow = ControlFlow::Wait;
        }
        match event {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Event::Reopen { .. } | Event::UserEvent(DesktopEvent::ShowWindow) => {
                show_window(&window, &window_visible);
                #[cfg(target_os = "macos")]
                status_bar.set_window_visible(true);
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            Event::Reopen { .. } => {
                show_window(&window, &window_visible);
            }
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Event::UserEvent(DesktopEvent::QuitApp) => {
                info!("explicit desktop quit requested");
                exiting_for_restart.store(false, Ordering::Release);
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(DesktopEvent::GracefulRestartExit) => {
                info!("exiting desktop shell for coordinated graceful restart");
                exiting_for_restart.store(true, Ordering::Release);
                window.set_visible(false);
                window_visible.store(false, Ordering::Release);
                *control_flow = ControlFlow::Exit;
            }
            #[cfg(target_os = "macos")]
            Event::Opened { urls } => {
                if let Some(uuid) = urls
                    .iter()
                    .rev()
                    .find_map(|url| conversation_link::parse(url.as_str()))
                {
                    show_window(&window, &window_visible);
                    status_bar.set_window_visible(true);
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
            Event::UserEvent(DesktopEvent::ConversationDelivered {
                generation,
                sequence,
            }) => {
                conversations.confirm(macos_document::current(), generation, sequence);
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::SaveConversation(export)) => {
                save_conversation(&window, export, event_proxy.clone());
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::ConversationSaved(saved)) => {
                let result = serde_json::json!(saved);
                let _ = webview.evaluate_script(&format!(
                    "window.dispatchEvent(new CustomEvent('polaris-saved', {{detail: {result}}}));"
                ));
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
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::Notify(payload)) => {
                macos_notify::deliver(&payload);
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::NotificationClicked(target)) => {
                show_window(&window, &window_visible);
                status_bar.set_window_visible(true);
                let detail = match target {
                    macos_notify::NotificationTarget::Task(task_id) => {
                        serde_json::json!({ "taskId": task_id })
                    }
                    macos_notify::NotificationTarget::AutonomousItem(item_id) => {
                        serde_json::json!({ "itemId": item_id })
                    }
                };
                let _ = webview.evaluate_script(&format!(
                    "window.dispatchEvent(new CustomEvent('polaris-desktop-notification-click', {{detail: {detail}}}));"
                ));
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::FindTitle(title)) => {
                find_item.setTitle(&objc2_foundation::NSString::from_str(&title));
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::FindInConversation) => {
                if let Err(error) = webview.evaluate_script(find_in_conversation_script()) {
                    tracing::warn!(%error, "could not dispatch desktop find event");
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::SearchTitle(title)) => {
                search_item.setTitle(&objc2_foundation::NSString::from_str(&title));
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::OpenCommandPalette) => {
                if let Err(error) = webview.evaluate_script(open_command_palette_script()) {
                    tracing::warn!(%error, "could not dispatch desktop command palette event");
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::SidebarTitle(title)) => {
                sidebar_item.setTitle(&objc2_foundation::NSString::from_str(&title));
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::ToggleSidebar) => {
                if let Err(error) = webview.evaluate_script(toggle_sidebar_script()) {
                    tracing::warn!(%error, "could not dispatch desktop toggle sidebar event");
                }
            }
            Event::NewEvents(StartCause::Init) => info!("desktop event loop started"),
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                {
                    info!("desktop window hidden to background");
                    window.set_visible(false);
                    window_visible.store(false, Ordering::Release);
                    #[cfg(target_os = "macos")]
                    status_bar.set_window_visible(false);
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    info!("desktop window close requested");
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Destroyed,
                ..
            } => info!("desktop window destroyed"),
            Event::LoopDestroyed => {
                info!(
                    exiting_for_restart = exiting_for_restart.load(Ordering::Acquire),
                    manages_server = managed_server.is_some(),
                    "desktop event loop destroyed"
                );
                if let Some(guard) = desktop_control.as_ref() {
                    guard.cleanup();
                }
                #[cfg(target_os = "macos")]
                status_bar.remove();
                #[cfg(target_os = "windows")]
                if let Some(tray) = windows_tray.as_ref() {
                    tray.remove();
                }
                if let Some(managed) = managed_server.as_ref() {
                    if !exiting_for_restart.load(Ordering::Acquire) {
                        stop_managed_server(&home, managed);
                    }
                }
            }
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

fn desktop_profile_script(server: &ServerJson) -> String {
    let profile = serde_json::json!({
        "id": "desktop-local",
        "label": "Local",
        "url": server.address().to_string(),
        "token": server.token,
        "ws": format!("ws://{}/ws", server.address()),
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

            window.__POLARIS_FIND_TITLE__ = find_title => window.ipc.postMessage(JSON.stringify({ find_title }));
            window.__POLARIS_SEARCH_TITLE__ = search_title => window.ipc.postMessage(JSON.stringify({ search_title }));
            window.__POLARIS_SIDEBAR_TITLE__ = sidebar_title => window.ipc.postMessage(JSON.stringify({ sidebar_title }));
            let saving = false;
            window.__POLARIS_SAVE_CONVERSATION__ = (filename, content) => {
                if (saving) return Promise.resolve(null);
                saving = true;
                return new Promise(resolve => {
                    window.addEventListener('polaris-saved', event => {
                        saving = false;
                        resolve(event.detail);
                    }, { once: true });
                    window.ipc.postMessage(JSON.stringify({ filename, conversation: content }));
                });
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

            window.__POLARIS_DESKTOP_NOTIFY__ = payload => {
                window.ipc.postMessage(JSON.stringify({ desktopNotify: payload }));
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

#[cfg(any(target_os = "macos", test))]
fn find_in_conversation_script() -> &'static str {
    "window.dispatchEvent(new CustomEvent('polaris-find'));"
}

#[cfg(any(target_os = "macos", test))]
fn open_command_palette_script() -> &'static str {
    "window.dispatchEvent(new CustomEvent('polaris-command-palette'));"
}

#[cfg(any(target_os = "macos", test))]
fn toggle_sidebar_script() -> &'static str {
    "window.dispatchEvent(new CustomEvent('polaris-toggle-sidebar'));"
}

#[cfg(target_os = "macos")]
mod macos_edit_menu {
    use std::sync::OnceLock;

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{define_class, msg_send, sel, AnyThread, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
    use objc2_foundation::{NSObject, NSObjectProtocol, NSString};
    use tao::event_loop::EventLoopProxy;

    use crate::DesktopEvent;

    static EDIT_MENU_PROXY: OnceLock<EventLoopProxy<DesktopEvent>> = OnceLock::new();

    pub(crate) struct EditMenuTargetIvars;

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "PolarisEditMenuTarget"]
        #[ivars = EditMenuTargetIvars]
        pub(crate) struct EditMenuTarget;

        unsafe impl NSObjectProtocol for EditMenuTarget {}

        impl EditMenuTarget {
            #[unsafe(method(findInConversation:))]
            fn find_in_conversation(&self, _sender: Option<&AnyObject>) {
                if let Some(proxy) = EDIT_MENU_PROXY.get() {
                    let _ = proxy.send_event(DesktopEvent::FindInConversation);
                }
            }

            #[unsafe(method(openCommandPalette:))]
            fn open_command_palette(&self, _sender: Option<&AnyObject>) {
                if let Some(proxy) = EDIT_MENU_PROXY.get() {
                    let _ = proxy.send_event(DesktopEvent::OpenCommandPalette);
                }
            }

            #[unsafe(method(toggleSidebar:))]
            fn toggle_sidebar(&self, _sender: Option<&AnyObject>) {
                if let Some(proxy) = EDIT_MENU_PROXY.get() {
                    let _ = proxy.send_event(DesktopEvent::ToggleSidebar);
                }
            }
        }
    );

    impl EditMenuTarget {
        fn new() -> Retained<Self> {
            let this = Self::alloc().set_ivars(EditMenuTargetIvars);
            unsafe { msg_send![super(this), init] }
        }
    }

    pub(crate) fn install(
        proxy: EventLoopProxy<DesktopEvent>,
    ) -> (
        Retained<EditMenuTarget>,
        Retained<NSMenuItem>,
        Retained<NSMenuItem>,
        Retained<NSMenuItem>,
    ) {
        let _ = EDIT_MENU_PROXY.set(proxy);
        let target = EditMenuTarget::new();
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
        edit.addItem(&NSMenuItem::separatorItem(main_thread));
        let find_item = unsafe {
            edit.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str("Find…"),
                Some(sel!(findInConversation:)),
                &NSString::from_str("f"),
            )
        };
        find_item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        unsafe {
            find_item.setTarget(Some(&target));
        }
        let search_item = unsafe {
            edit.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str("Search Conversations…"),
                Some(sel!(openCommandPalette:)),
                &NSString::from_str("k"),
            )
        };
        search_item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        unsafe {
            search_item.setTarget(Some(&target));
        }
        edit_item.setSubmenu(Some(&edit));
        main.addItem(&edit_item);

        let view_item = NSMenuItem::new(main_thread);
        let view_menu =
            NSMenu::initWithTitle(NSMenu::alloc(main_thread), &NSString::from_str("View"));
        let sidebar_item = unsafe {
            view_menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str("Toggle Sidebar"),
                Some(sel!(toggleSidebar:)),
                &NSString::from_str("b"),
            )
        };
        sidebar_item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        unsafe {
            sidebar_item.setTarget(Some(&target));
        }
        view_item.setSubmenu(Some(&view_menu));
        main.addItem(&view_item);

        let window_item = NSMenuItem::new(main_thread);
        let window_menu =
            NSMenu::initWithTitle(NSMenu::alloc(main_thread), &NSString::from_str("Window"));
        let close_item = unsafe {
            window_menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str("Close Window"),
                Some(sel!(performClose:)),
                &NSString::from_str("w"),
            )
        };
        close_item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        window_item.setSubmenu(Some(&window_menu));
        main.addItem(&window_item);

        app.setMainMenu(Some(&main));
        (target, find_item, search_item, sidebar_item)
    }
}

#[cfg(test)]
mod find_menu_tests {
    use super::{
        find_in_conversation_script, open_command_palette_script, toggle_sidebar_script,
    };

    #[test]
    fn find_script_dispatches_polaris_find_event() {
        assert_eq!(
            find_in_conversation_script(),
            "window.dispatchEvent(new CustomEvent('polaris-find'));"
        );
    }

    #[test]
    fn command_palette_and_sidebar_scripts_dispatch_expected_events() {
        assert_eq!(
            open_command_palette_script(),
            "window.dispatchEvent(new CustomEvent('polaris-command-palette'));"
        );
        assert_eq!(
            toggle_sidebar_script(),
            "window.dispatchEvent(new CustomEvent('polaris-toggle-sidebar'));"
        );
    }
}

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationExport {
    filename: String,
    conversation: String,
}

#[cfg(target_os = "macos")]
fn save_conversation(
    window: &tao::window::Window,
    export: ConversationExport,
    events: tao::event_loop::EventLoopProxy<DesktopEvent>,
) {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSSavePanel, NSWindow};
    use objc2_foundation::{NSData, NSString};
    use tao::platform::macos::WindowExtMacOS;

    // Only the native sheet can supply a destination, never the webview.
    let name = &export.filename;
    if !name.starts_with("polaris-")
        || name.contains(['/', ':', '\\', '\0'])
        || !(name.ends_with(".md") || name.ends_with(".json"))
    {
        let _ = events.send_event(DesktopEvent::ConversationSaved(Some(false)));
        return;
    }
    let panel = NSSavePanel::savePanel(MainThreadMarker::new().expect("desktop event thread"));
    panel.setNameFieldStringValue(&NSString::from_str(name));
    let selection = panel.clone();
    // Tao owns the NSWindow throughout the event loop.
    let parent = unsafe { &*window.ns_window().cast::<NSWindow>() };
    panel.beginSheetModalForWindow_completionHandler(
        parent,
        &RcBlock::new(move |result: NSModalResponse| {
            let saved = (result == NSModalResponseOK).then(|| {
                selection.URL().is_some_and(|url| {
                    NSData::with_bytes(export.conversation.as_bytes())
                        .writeToURL_atomically(&url, true)
                })
            });
            let _ = events.send_event(DesktopEvent::ConversationSaved(saved));
        }),
    );
}

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
struct FindTitle {
    find_title: String,
}

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
struct SearchTitle {
    search_title: String,
}

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
struct SidebarTitle {
    sidebar_title: String,
}

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
struct WorkspaceRequest {
    workspace: String,
}

#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DesktopNotifyRequest {
    desktop_notify: macos_notify::DesktopNotificationPayload,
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
