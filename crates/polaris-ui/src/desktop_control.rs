//! Loopback control endpoint for desktop-coordinated graceful updates.
//!
//! Writes `~/.polaris/desktop.json` (0600 on Unix) with a random 64-hex token so
//! `polaris-server update` can request a clean UI exit (without killing the
//! server) before relaunching the updated desktop bundle.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DesktopJson {
    pid: u32,
    port: u16,
    token: String,
    app_path: PathBuf,
    ui_binary: PathBuf,
}

pub(crate) struct DesktopControlGuard {
    desktop_json: PathBuf,
    pid: u32,
    stop: Arc<AtomicBool>,
    port: u16,
}

impl DesktopControlGuard {
    pub(crate) fn start<F>(
        home: &Path,
        window_visible: Arc<AtomicBool>,
        exiting_for_restart: Arc<AtomicBool>,
        on_restart: F,
    ) -> Result<Self>
    where
        F: Fn() + Send + 'static,
    {
        let ui_binary = std::env::current_exe()
            .context("resolving current polaris-ui executable")?
            .canonicalize()
            .context("canonicalizing current polaris-ui executable")?;
        let app_path = resolve_app_path(&ui_binary);
        Self::start_with_paths(
            home,
            app_path,
            ui_binary,
            window_visible,
            exiting_for_restart,
            on_restart,
        )
    }

    fn start_with_paths<F>(
        home: &Path,
        app_path: PathBuf,
        ui_binary: PathBuf,
        window_visible: Arc<AtomicBool>,
        exiting_for_restart: Arc<AtomicBool>,
        on_restart: F,
    ) -> Result<Self>
    where
        F: Fn() + Send + 'static,
    {
        std::fs::create_dir_all(home)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .context("binding desktop control listener")?;
        let port = listener.local_addr()?.port();
        let pid = std::process::id();
        let token = generate_token();
        let desktop_json = home.join("desktop.json");
        let payload = DesktopJson {
            pid,
            port,
            token: token.clone(),
            app_path,
            ui_binary,
        };
        write_desktop_json(&desktop_json, home, &payload)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let json_thread = desktop_json.clone();
        std::thread::Builder::new()
            .name("polaris-desktop-control".into())
            .spawn(move || {
                serve_control(
                    listener,
                    &token,
                    pid,
                    &json_thread,
                    &stop_thread,
                    &window_visible,
                    &exiting_for_restart,
                    on_restart,
                );
            })
            .context("spawning desktop control thread")?;

        Ok(Self {
            desktop_json,
            pid,
            stop,
            port,
        })
    }

    pub(crate) fn cleanup(&self) {
        self.stop.store(true, Ordering::Release);
        // Unblock accept() cleanly if the listener thread is still waiting.
        let _ = TcpStream::connect_timeout(
            &std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_millis(50),
        );
        remove_desktop_json_if_owned(&self.desktop_json, self.pid);
    }
}

impl Drop for DesktopControlGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn resolve_app_path(ui_binary: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(macos_dir) = ui_binary.parent() {
            if macos_dir.file_name().and_then(|n| n.to_str()) == Some("MacOS") {
                if let Some(contents_dir) = macos_dir.parent() {
                    if contents_dir.file_name().and_then(|n| n.to_str()) == Some("Contents") {
                        if let Some(app_dir) = contents_dir.parent() {
                            if app_dir.extension().and_then(|e| e.to_str()) == Some("app")
                                && app_dir.is_dir()
                            {
                                return app_dir.to_path_buf();
                            }
                        }
                    }
                }
            }
        }
    }
    ui_binary.to_path_buf()
}

fn generate_token() -> String {
    format!("{:x}{:x}", Uuid::new_v4().as_simple(), Uuid::new_v4().as_simple())
}

fn write_desktop_json(path: &Path, home: &Path, info: &DesktopJson) -> Result<()> {
    let tmp = home.join(format!("desktop.json.tmp.{}", std::process::id()));
    let text = serde_json::to_string_pretty(info)?;
    let mut file = open_private_file(&tmp)?;
    file.write_all(text.as_bytes())?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(unix)]
fn open_private_file(path: &Path) -> Result<std::fs::File> {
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
fn open_private_file(path: &Path) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))
}

fn remove_desktop_json_if_owned(path: &Path, pid: u32) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    if let Ok(info) = serde_json::from_str::<DesktopJson>(&raw) {
        if info.pid == pid {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[allow(clippy::too_many_arguments)]
fn serve_control<F>(
    listener: TcpListener,
    token: &str,
    pid: u32,
    desktop_json: &Path,
    stop: &AtomicBool,
    window_visible: &AtomicBool,
    exiting_for_restart: &AtomicBool,
    on_restart: F,
) where
    F: Fn(),
{
    for incoming in listener.incoming() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Ok(mut stream) = incoming else {
            continue;
        };
        if let Ok(peer) = stream.peer_addr() {
            if !peer.ip().is_loopback() {
                continue;
            }
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

        let Some((method, path, bearer)) = read_http_head(&mut stream) else {
            continue;
        };
        if method != "POST" || path != "/graceful-restart" {
            let _ = write_http_response(&mut stream, "404 Not Found", "{}");
            continue;
        }
        let authorized = bearer
            .as_deref()
            .is_some_and(|got| constant_time_eq(got.as_bytes(), token.as_bytes()));
        if !authorized {
            let _ = write_http_response(&mut stream, "401 Unauthorized", "{}");
            continue;
        }

        let was_visible = window_visible.load(Ordering::Acquire);
        exiting_for_restart.store(true, Ordering::Release);
        remove_desktop_json_if_owned(desktop_json, pid);
        let body = serde_json::json!({ "was_visible": was_visible }).to_string();
        if let Err(error) = write_http_response(&mut stream, "200 OK", &body) {
            warn!(%error, "failed writing graceful-restart ack");
        }
        let _ = stream.flush();
        drop(stream);
        debug!(was_visible, "accepted graceful-restart request from local server");
        on_restart();
        break;
    }
}

fn read_http_head(stream: &mut TcpStream) -> Option<(String, String, Option<String>)> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    let header_end = loop {
        if buf.len() >= 8192 {
            return None;
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut bearer = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("authorization") {
                if let Some(tok) = value.trim().strip_prefix("Bearer ") {
                    bearer = Some(tok.trim().to_string());
                }
            }
        }
    }
    Some((method, path, bearer))
}

fn write_http_response(stream: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_raw(port: u16, req: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn control_endpoint_requires_valid_bearer_token_and_reports_visibility() {
        let dir = tempfile::tempdir().unwrap();
        let visible = Arc::new(AtomicBool::new(false));
        let exiting = Arc::new(AtomicBool::new(false));
        let triggered = Arc::new(AtomicBool::new(false));
        let triggered_cb = triggered.clone();

        let guard = DesktopControlGuard::start_with_paths(
            dir.path(),
            dir.path().join("Polaris.app"),
            dir.path().join("polaris-ui"),
            visible,
            exiting.clone(),
            move || triggered_cb.store(true, Ordering::Release),
        )
        .unwrap();

        let json_path = dir.path().join("desktop.json");
        let info: DesktopJson =
            serde_json::from_str(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
        assert_eq!(info.pid, std::process::id());
        assert_eq!(info.token.len(), 64);

        let unauth = send_raw(
            info.port,
            "POST /graceful-restart HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer wrong\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(unauth.starts_with("HTTP/1.1 401 "));
        assert!(!exiting.load(Ordering::Acquire));

        let not_found = send_raw(
            info.port,
            &format!(
                "GET /other HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\n\r\n",
                info.token
            ),
        );
        assert!(not_found.starts_with("HTTP/1.1 404 "));
        assert!(!exiting.load(Ordering::Acquire));

        let ok = send_raw(
            info.port,
            &format!(
                "POST /graceful-restart HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nContent-Length: 0\r\n\r\n",
                info.token
            ),
        );
        assert!(ok.starts_with("HTTP/1.1 200 "));
        assert!(ok.ends_with(r#"{"was_visible":false}"#));
        assert!(exiting.load(Ordering::Acquire));
        assert!(!json_path.exists());

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !triggered.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(triggered.load(Ordering::Acquire));
        drop(guard);
    }

    #[test]
    fn cleanup_does_not_remove_desktop_json_owned_by_another_pid() {
        let dir = tempfile::tempdir().unwrap();
        let json_path = dir.path().join("desktop.json");
        let other = DesktopJson {
            pid: std::process::id().wrapping_add(1),
            port: 9999,
            token: generate_token(),
            app_path: PathBuf::from("/Applications/Polaris.app"),
            ui_binary: PathBuf::from("/Applications/Polaris.app/Contents/MacOS/polaris-ui"),
        };
        write_desktop_json(&json_path, dir.path(), &other).unwrap();
        remove_desktop_json_if_owned(&json_path, std::process::id());
        assert!(json_path.exists());
    }
}
