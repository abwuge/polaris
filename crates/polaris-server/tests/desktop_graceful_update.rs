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

#[test]
fn graceful_update_resumes_in_flight_task_on_replacement_server() -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    std::fs::create_dir_all(home.join("logs"))?;
    let bin = server_bin();

    // Local mock Ollama NDJSON server: holds request #1 in flight until the test
    // triggers `polaris-server update`, then lets the old server finish step 1,
    // drain the task to Pending, and hand off to the replacement server process.
    let llm_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let llm_port = llm_listener.local_addr()?.port();
    let first_entered = Arc::new(AtomicBool::new(false));
    let release_first = Arc::new(AtomicBool::new(false));
    let llm_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stop_llm = Arc::new(AtomicBool::new(false));

    let first_entered_t = first_entered.clone();
    let release_first_t = release_first.clone();
    let llm_calls_t = llm_calls.clone();
    let stop_llm_t = stop_llm.clone();
    let llm_thread = std::thread::spawn(move || {
        llm_listener.set_nonblocking(true).unwrap();
        while !stop_llm_t.load(Ordering::Acquire) {
            match llm_listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let mut content_len = 0usize;
                    let mut body_start = None;
                    while let Ok(n) = stream.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        req.extend_from_slice(&buf[..n]);
                        if body_start.is_none() {
                            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                let headers = String::from_utf8_lossy(&req[..pos]);
                                content_len = headers
                                    .lines()
                                    .find_map(|line| {
                                        line.to_ascii_lowercase()
                                            .strip_prefix("content-length:")
                                            .and_then(|v| v.trim().parse().ok())
                                    })
                                    .unwrap_or(0);
                                body_start = Some(pos + 4);
                            }
                        }
                        if let Some(start) = body_start {
                            if req.len() >= start + content_len {
                                break;
                            }
                        }
                    }

                    let req_line = String::from_utf8_lossy(&req)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    if req_line.starts_with("GET ") {
                        let body = r#"{"models":[{"name":"mock-model"}]}"#;
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.flush();
                        continue;
                    }

                    let call_idx = llm_calls_t.fetch_add(1, Ordering::SeqCst);
                    let content = match call_idx {
                        0 => {
                            first_entered_t.store(true, Ordering::Release);
                            let wait_deadline = Instant::now() + Duration::from_secs(15);
                            while !release_first_t.load(Ordering::Acquire)
                                && Instant::now() < wait_deadline
                            {
                                std::thread::sleep(Duration::from_millis(20));
                            }
                            r#"{"step":"edit","file":"handoff-proof.txt","contents":"written-once","intent":"create proof file"}"#
                        }
                        1 => {
                            r#"{"step":"done","summary":"completed automatically after graceful update"}"#
                        }
                        _ => {
                            r#"{"passed":true,"criteria":[],"reason":"verified"}"#
                        }
                    };
                    let body = [
                        serde_json::json!({"message":{"content":content},"done":false}).to_string(),
                        serde_json::json!({"done":true,"done_reason":"stop","prompt_eval_count":10,"eval_count":5}).to_string(),
                    ]
                    .join("\n")
                        + "\n";
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.flush();
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(_) => break,
            }
        }
    });

    // Seed provider + queued task in polaris.db before launching initial server.
    // The initial server immediately picks it up and transitions it to Running.
    let task_id = rt.block_on(async {
        let store = polaris_runtime::Store::open(home.join("polaris.db")).await?;
        store
            .put_provider(&polaris_core::ProviderProfile {
                id: "local-mock".into(),
                name: "Local Mock".into(),
                protocol: "ollama".into(),
                model_catalog_url: None,
                endpoint: format!("http://127.0.0.1:{llm_port}/v1/"),
                default_model: "mock-model".into(),
            })
            .await?;
        let mut settings = store.load_app_settings().await?;
        settings.memory.enabled = false;
        settings.autonomous.enabled = false;
        store.save_app_settings(&settings).await?;
        let task_id = store
            .queue_task(
                "Create handoff-proof.txt and finish".into(),
                workspace.to_str().unwrap(),
                false,
            )
            .await?;
        anyhow::Ok(task_id)
    })?;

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
        info["port"].as_u64().is_some() && info["pid"].as_u64().is_some()
    })?;
    let old_pid = first["pid"].as_u64().unwrap() as u32;
    let old_port = first["port"].as_u64().unwrap() as u16;
    let old_server_id = first["server_id"].as_str().unwrap().to_string();

    // Wait until the task is genuinely Running in flight on the initial server.
    let entered_deadline = Instant::now() + Duration::from_secs(15);
    while !first_entered.load(Ordering::Acquire) && Instant::now() < entered_deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        first_entered.load(Ordering::Acquire),
        "initial server never started the in-flight task; server.log:\n{}",
        std::fs::read_to_string(home.join("logs/server.log")).unwrap_or_default()
    );
    let in_flight_status = rt.block_on(async {
        let store = polaris_runtime::Store::open(home.join("polaris.db")).await?;
        anyhow::Ok(store.get_task(task_id).await?.0.status)
    })?;
    assert_eq!(in_flight_status, polaris_core::TaskStatus::Running);

    // Trigger real `polaris-server update --server-only` while the task is actively Running!
    let update_out = Command::new(&bin)
        .arg("--data-dir")
        .arg(&home)
        .arg("update")
        .arg("--server-only")
        .arg("--binary")
        .arg(&bin)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .output()?;
    assert!(
        update_out.status.success(),
        "polaris-server update failed: stdout={} stderr={}",
        String::from_utf8_lossy(&update_out.stdout),
        String::from_utf8_lossy(&update_out.stderr)
    );

    // Release the in-flight model call so the old server completes step 1 and drains to Pending.
    release_first.store(true, Ordering::Release);

    // Wait for the replacement server process to come up on the same port.
    let replacement = wait_for_server_json(&home, Duration::from_secs(20), |info| {
        info["pid"].as_u64().is_some_and(|p| p as u32 != old_pid)
            && info["server_id"]
                .as_str()
                .is_some_and(|id| id != old_server_id)
    })?;
    assert_eq!(replacement["port"].as_u64().unwrap() as u16, old_port);

    // Wait for the replacement server to automatically resume and complete the task
    // WITHOUT any manual Continue action.
    let done_deadline = Instant::now() + Duration::from_secs(20);
    let mut final_status = polaris_core::TaskStatus::Pending;
    while Instant::now() < done_deadline {
        final_status = rt.block_on(async {
            let store = polaris_runtime::Store::open(home.join("polaris.db")).await?;
            anyhow::Ok(store.get_task(task_id).await?.0.status)
        })?;
        if !matches!(
            final_status,
            polaris_core::TaskStatus::Pending | polaris_core::TaskStatus::Running
        ) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    stop_llm.store(true, Ordering::Release);
    let _ = llm_thread.join();
    let log = std::fs::read_to_string(home.join("logs/server.log")).unwrap_or_default();
    stop_server_in(&home);

    assert_eq!(
        final_status,
        polaris_core::TaskStatus::Succeeded,
        "in-flight task must automatically resume and succeed after graceful update; llm_calls={} server.log:\n{log}",
        llm_calls.load(Ordering::SeqCst)
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("handoff-proof.txt"))?,
        "written-once"
    );
    assert!(
        llm_calls.load(Ordering::SeqCst) >= 2,
        "replacement server must have continued execution with subsequent model calls"
    );
    assert!(
        !log.contains("orphaned running task"),
        "graceful update must not leave orphaned running tasks:\n{log}"
    );
    assert!(
        !log.contains("update drain deadline reached"),
        "graceful update must drain cleanly without timeout:\n{log}"
    );
    Ok(())
}
