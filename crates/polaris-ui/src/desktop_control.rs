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
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use uuid::Uuid;

const HTTP_HEAD_TIMEOUT: Duration = Duration::from_secs(2);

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
    exited: Arc<AtomicBool>,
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
        let exited = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let exited_thread = exited.clone();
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
                    &exited_thread,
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
            exited,
            port,
        })
    }

    pub(crate) fn cleanup(&self) {
        self.stop.store(true, Ordering::Release);
        // Unblock accept() cleanly only while the listener thread is still
        // alive and owns `self.port`; otherwise we might connect to an
        // unrelated service that has already reused the port.
        if !self.exited.load(Ordering::Acquire) {
            let _ = TcpStream::connect_timeout(
                &std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
                Duration::from_millis(50),
            );
        }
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
    let tmp = home.join(format!(
        "desktop.json.tmp.{}.{}",
        std::process::id(),
        Uuid::new_v4().as_simple()
    ));
    let text = serde_json::to_string_pretty(info)?;
    let write_res = (|| -> Result<()> {
        let mut file = open_private_file(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.flush()?;
        drop(file);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res
}

#[cfg(unix)]
fn open_private_file(path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("setting 0600 permissions on {}", path.display()))?;
    Ok(file)
}

#[cfg(not(unix))]
fn open_private_file(path: &Path) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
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

struct ExitFlag<'a>(&'a AtomicBool);

impl Drop for ExitFlag<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)]
fn serve_control<F>(
    listener: TcpListener,
    token: &str,
    pid: u32,
    desktop_json: &Path,
    stop: &AtomicBool,
    exited: &AtomicBool,
    window_visible: &AtomicBool,
    exiting_for_restart: &AtomicBool,
    on_restart: F,
) where
    F: Fn(),
{
    let _exit_guard = ExitFlag(exited);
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
        let _ = stream.set_read_timeout(Some(HTTP_HEAD_TIMEOUT));
        let _ = stream.set_write_timeout(Some(HTTP_HEAD_TIMEOUT));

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
        // Mark exited BEFORE dropping `listener` so `cleanup()` never connects
        // after the port is released for reuse.
        exited.store(true, Ordering::Release);
        drop(listener);
        on_restart();
        return;
    }
    exited.store(true, Ordering::Release);
}

fn read_http_head(stream: &mut TcpStream) -> Option<(String, String, Option<String>)> {
    read_http_head_with_timeout(stream, HTTP_HEAD_TIMEOUT)
}

fn read_http_head_with_timeout(
    stream: &mut TcpStream,
    timeout: Duration,
) -> Option<(String, String, Option<String>)> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    let header_end = loop {
        if buf.len() >= 8192 {
            return None;
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())?;
        stream.set_read_timeout(Some(remaining)).ok()?;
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

    #[test]
    fn read_http_head_enforces_total_deadline_against_slow_drip() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        let slow_client = std::thread::spawn(move || {
            let mut client = TcpStream::connect(addr).unwrap();
            // Drip 1 byte every 40ms without completing "\r\n\r\n"
            for _ in 0..15 {
                if client.write_all(b"X").is_err() {
                    break;
                }
                let _ = client.flush();
                std::thread::sleep(Duration::from_millis(40));
            }
        });

        let (mut server_stream, _) = listener.accept().unwrap();
        let started = Instant::now();
        let res = read_http_head_with_timeout(&mut server_stream, Duration::from_millis(180));
        let elapsed = started.elapsed();
        assert!(res.is_none(), "slow drip request must fail at total deadline");
        assert!(
            elapsed < Duration::from_millis(450),
            "read_http_head should abort near 180ms total deadline, took {elapsed:?}"
        );
        drop(server_stream);
        let _ = slow_client.join();
    }

    #[test]
    fn cleanup_does_not_probe_port_after_listener_exited() {
        let dir = tempfile::tempdir().unwrap();
        let visible = Arc::new(AtomicBool::new(true));
        let exiting = Arc::new(AtomicBool::new(false));
        let triggered = Arc::new(AtomicBool::new(false));
        let triggered_cb = triggered.clone();

        let guard = DesktopControlGuard::start_with_paths(
            dir.path(),
            dir.path().join("Polaris.app"),
            dir.path().join("polaris-ui"),
            visible,
            exiting,
            move || triggered_cb.store(true, Ordering::Release),
        )
        .unwrap();

        let json_path = dir.path().join("desktop.json");
        let info: DesktopJson =
            serde_json::from_str(&std::fs::read_to_string(&json_path).unwrap()).unwrap();

        let ok = send_raw(
            info.port,
            &format!(
                "POST /graceful-restart HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nContent-Length: 0\r\n\r\n",
                info.token
            ),
        );
        assert!(ok.starts_with("HTTP/1.1 200 "));

        let deadline = Instant::now() + Duration::from_secs(2);
        while !guard.exited.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(guard.exited.load(Ordering::Acquire));

        // Bind a new listener on the exact same port (if OS allows immediate reuse)
        // and ensure cleanup() does not send any spurious wakeup connection.
        if let Ok(rebound) = TcpListener::bind((Ipv4Addr::LOCALHOST, info.port)) {
            rebound.set_nonblocking(true).unwrap();
            guard.cleanup();
            std::thread::sleep(Duration::from_millis(40));
            assert!(
                matches!(rebound.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
                "cleanup must not connect to a reused port after listener exit"
            );
        } else {
            guard.cleanup();
        }
    }

    #[cfg(unix)]
    #[test]
    fn write_desktop_json_enforces_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let json_path = dir.path().join("desktop.json");
        // Pre-create a permissive file at the destination path to confirm atomic replacement tightens mode.
        std::fs::write(&json_path, "stale").unwrap();
        std::fs::set_permissions(&json_path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let info = DesktopJson {
            pid: std::process::id(),
            port: 12345,
            token: generate_token(),
            app_path: PathBuf::from("/Applications/Polaris.app"),
            ui_binary: PathBuf::from("/Applications/Polaris.app/Contents/MacOS/polaris-ui"),
        };
        write_desktop_json(&json_path, dir.path(), &info).unwrap();

        let mode = std::fs::metadata(&json_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
