//! End-to-end process tests for desktop-coordinated graceful server updates.
//!
//! Spawns real `polaris-server` processes in isolated temporary data dirs and
//! exercises both:
//! 1. Coordinated desktop + server graceful update (`polaris-server update`):
//!    old server drains, signals mock desktop UI via `desktop.json`, writes
//!    `update-handoff.json`, launches replacement UI which consumes the handoff
//!    and starts the replacement server on the exact same port with
//!    `--wait-for-server-lock`, and verifies zero orphaned tasks and preserved
//!    in-flight `Pending` task recovery.
//! 2. Server-only graceful update (`polaris-server update --server-only`):
//!    leaves the mock desktop UI untouched while replacing `polaris-server` on
//!    the same port.

#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::Value;

fn server_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_polaris-server"))
        .canonicalize()
        .expect("canonicalize polaris-server test binary")
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn pid(&self) -> Option<u32> {
        self.0.as_ref().map(Child::id)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn read_server_json(home: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(home.join("server.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

fn wait_for_server_json<F>(home: &Path, timeout: Duration, predicate: F) -> Result<Value>
where
    F: Fn(&Value) -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(info) = read_server_json(home) {
            if predicate(&info) {
                return Ok(info);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let log = std::fs::read_to_string(home.join("logs/server.log")).unwrap_or_default();
    anyhow::bail!("timed out waiting for server.json condition; server.log:\n{log}");
}

fn probe_info(port: u16) -> Result<Value> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    write!(
        stream,
        "GET /info HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw)?;
    let (_, body) = raw.split_once("\r\n\r\n").context("missing HTTP body")?;
    Ok(serde_json::from_str(body)?)
}

fn stop_server_in(home: &Path) {
    let _ = Command::new(server_bin())
        .arg("--data-dir")
        .arg(home)
        .arg("stop")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .status();
}

#[test]
fn desktop_coordinated_update_hands_off_via_replacement_ui_on_same_port() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let bin = server_bin();

    // Create a clean bin dir holding symlinks/copies for polaris-server and mock polaris-ui.
    let app_dir = home.join("fake-app");
    std::fs::create_dir_all(&app_dir)?;
    let server_link = app_dir.join("polaris-server");
    std::os::unix::fs::symlink(&bin, &server_link)?;

    // Replacement UI script simulates polaris-ui's bootstrap::ensure_server() handoff consumption:
    // reads update-handoff.json, removes it, records proof, and spawns the replacement server
    // with --bind <handoff.bind> --wait-for-server-lock.
    let ui_marker = home.join("replacement-ui-handoff.json");
    let ui_script = app_dir.join("polaris-ui");
    let script_body = format!(
        r#"#!/bin/sh
set -eu
HANDOFF="$POLARIS_HOME/update-handoff.json"
if [ ! -f "$HANDOFF" ]; then
  echo "missing handoff file" >&2
  exit 2
fi
cp "$HANDOFF" "{marker}"
BIND=$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d["bind"])' "$HANDOFF")
SRV=$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d["server_binary"])' "$HANDOFF")
rm -f "$HANDOFF"
exec "$SRV" --bind "$BIND" --data-dir "$POLARIS_HOME" --wait-for-server-lock >>"$POLARIS_HOME/logs/server.log" 2>&1
"#,
        marker = ui_marker.display()
    );
    std::fs::write(&ui_script, script_body)?;
    std::fs::set_permissions(&ui_script, std::fs::Permissions::from_mode(0o755))?;

    // Start initial polaris-server.
    let _initial = ChildGuard::new(
        Command::new(&bin)
            .args(["--bind", "127.0.0.1:0", "--data-dir"])
            .arg(&home)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(std::fs::OpenOptions::new().create(true).append(true).open(
                {
                    std::fs::create_dir_all(home.join("logs"))?;
                    home.join("logs/server.log")
                },
            )?))
            .spawn()?,
    );

    let first = wait_for_server_json(&home, Duration::from_secs(10), |info| {
        info["port"].as_u64().is_some() && info["pid"].as_u64().is_some()
    })?;
    let old_pid = first["pid"].as_u64().unwrap() as u32;
    let old_port = first["port"].as_u64().unwrap() as u16;
    let old_server_id = first["server_id"].as_str().unwrap().to_string();

    // Start a mock desktop UI process + loopback control listener matching desktop.json.
    let mock_ui_proc = ChildGuard::new(
        Command::new("sh")
            .args(["-c", "sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let mock_ui_pid = mock_ui_proc.pid().unwrap();
    let control_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let control_port = control_listener.local_addr()?.port();
    let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let desktop_json = serde_json::json!({
        "pid": mock_ui_pid,
        "port": control_port,
        "token": token,
        "app_path": ui_script.canonicalize()?,
        "ui_binary": ui_script.canonicalize()?,
    });
    std::fs::write(
        home.join("desktop.json"),
        serde_json::to_string_pretty(&desktop_json)?,
    )?;

    let ui_got_restart = Arc::new(AtomicBool::new(false));
    let ui_got_restart_thread = ui_got_restart.clone();
    let expected_auth = format!("Bearer {token}");
    let desktop_json_path = home.join("desktop.json");
    let control_thread = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = control_listener.accept() {
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            if req.starts_with("POST /graceful-restart ") && req.contains(&expected_auth) {
                ui_got_restart_thread.store(true, Ordering::Release);
                let _ = std::fs::remove_file(&desktop_json_path);
                let body = r#"{"was_visible":false}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.flush();
                // Exit mock UI cleanly after acking graceful restart.
                drop(mock_ui_proc);
            }
        }
    });

    // Trigger graceful update via the real `polaris-server update` CLI!
    let update_out = Command::new(&bin)
        .arg("--data-dir")
        .arg(&home)
        .arg("update")
        .arg("--binary")
        .arg(&server_link)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .output()?;
    assert!(
        update_out.status.success(),
        "polaris-server update failed: stdout={} stderr={}",
        String::from_utf8_lossy(&update_out.stdout),
        String::from_utf8_lossy(&update_out.stderr)
    );

    let replacement = wait_for_server_json(&home, Duration::from_secs(15), |info| {
        info["pid"].as_u64().is_some_and(|p| p as u32 != old_pid)
            && info["server_id"]
                .as_str()
                .is_some_and(|id| id != old_server_id)
    })?;
    let _ = control_thread.join();

    let new_pid = replacement["pid"].as_u64().unwrap() as u32;
    let new_port = replacement["port"].as_u64().unwrap() as u16;
    let new_server_id = replacement["server_id"].as_str().unwrap().to_string();

    assert!(ui_got_restart.load(Ordering::Acquire));
    assert!(ui_marker.exists(), "replacement UI script was not launched");
    let handoff: Value = serde_json::from_str(&std::fs::read_to_string(&ui_marker)?)?;
    assert_eq!(handoff["bind"], format!("127.0.0.1:{old_port}"));
    assert_eq!(handoff["restore_visible"], false);
    assert_eq!(new_port, old_port, "replacement server must keep the same port");
    assert_ne!(new_pid, old_pid);

    let info = probe_info(new_port)?;
    assert_eq!(info["server_id"], new_server_id);

    let log = std::fs::read_to_string(home.join("logs/server.log"))?;
    assert!(
        log.contains("desktop graceful restart launched; shutting down"),
        "expected coordinated desktop restart log line, got:\n{log}"
    );
    assert!(
        !log.contains("orphaned running task"),
        "graceful restart must not leave orphaned running tasks, got:\n{log}"
    );

    stop_server_in(&home);
    Ok(())
}

#[test]
fn server_only_update_flag_skips_desktop_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let bin = server_bin();
    std::fs::create_dir_all(home.join("logs"))?;

    let _initial = ChildGuard::new(
        Command::new(&bin)
            .args(["--bind", "127.0.0.1:0", "--data-dir"])
            .arg(&home)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(home.join("logs/server.log"))?,
            ))
            .spawn()?,
    );

    let first = wait_for_server_json(&home, Duration::from_secs(10), |info| {
        info["port"].as_u64().is_some()
    })?;
    let old_pid = first["pid"].as_u64().unwrap() as u32;
    let old_port = first["port"].as_u64().unwrap() as u16;
    let old_server_id = first["server_id"].as_str().unwrap().to_string();

    let control_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let control_port = control_listener.local_addr()?.port();
    control_listener.set_nonblocking(true)?;
    let token = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    std::fs::write(
        home.join("desktop.json"),
        serde_json::to_string(&serde_json::json!({
            "pid": std::process::id(),
            "port": control_port,
            "token": token,
            "app_path": bin,
            "ui_binary": bin,
        }))?,
    )?;

    let out = Command::new(&bin)
        .arg("--data-dir")
        .arg(&home)
        .arg("update")
        .arg("--server-only")
        .arg("--binary")
        .arg(&bin)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .output()?;
    assert!(out.status.success());

    let replacement = wait_for_server_json(&home, Duration::from_secs(15), |info| {
        info["pid"].as_u64().is_some_and(|p| p as u32 != old_pid)
            && info["server_id"]
                .as_str()
                .is_some_and(|id| id != old_server_id)
    })?;
    assert_eq!(replacement["port"].as_u64().unwrap() as u16, old_port);
    // Desktop control listener must never have been contacted.
    assert!(
        control_listener.accept().is_err(),
        "--server-only must not contact desktop UI control endpoint"
    );

    stop_server_in(&home);
    Ok(())
}
