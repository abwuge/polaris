//! The server owns initialization and the singleton lock. A launched child
//! advertises readiness on stdout, and all diagnostics go to the server log.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};

const HANDOFF_MAX_AGE_SECS: i64 = 120;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const STARTUP_LINE_MAX_BYTES: usize = 8 * 1024;
const MAX_INFO_RESPONSE_BYTES: usize = 64 * 1024;
#[cfg(target_os = "macos")]
const LOGIN_SHELL_PATH_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(any(target_os = "macos", all(unix, test)))]
const MAX_SHELL_STDOUT_BYTES: usize = 64 * 1024;

#[derive(serde::Deserialize)]
pub(super) struct ServerJson {
    host: IpAddr,
    port: u16,
    pub(super) token: String,
    pid: u32,
    server_id: String,
    desktop_probe_ms: u32,
}

impl ServerJson {
    pub(super) fn address(&self) -> SocketAddr {
        SocketAddr::new(self.host, self.port)
    }
}

pub(super) struct ManagedServer {
    pub(super) pid: u32,
    pub(super) server_id: String,
    exited: Arc<AtomicBool>,
}

impl ManagedServer {
    fn from_child(mut child: Child, pid: u32, server_id: String) -> Self {
        let exited = Arc::new(AtomicBool::new(false));
        let exited_flag = exited.clone();
        if std::thread::Builder::new()
            .name("polaris-server-reaper".into())
            .spawn(move || {
                let _ = child.wait();
                exited_flag.store(true, Ordering::Release);
            })
            .is_err()
        {
            // Fallback: avoid panicking if thread spawn fails; PID check still guards exit.
            tracing::warn!(pid, "failed to spawn polaris-server child reaper thread");
        }
        Self {
            pid,
            server_id,
            exited,
        }
    }

    pub(super) fn has_exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }
}

pub(super) struct ServerSession {
    pub(super) home: PathBuf,
    pub(super) server: ServerJson,
    pub(super) managed_server: Option<ManagedServer>,
    pub(super) restore_visible: bool,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct UpdateHandoff {
    bind: String,
    server_binary: PathBuf,
    #[allow(dead_code)]
    previous_server_pid: u32,
    #[allow(dead_code)]
    previous_ui_pid: u32,
    #[serde(default = "default_true")]
    restore_visible: bool,
    created_at_unix: i64,
}

fn default_true() -> bool {
    true
}

pub(super) fn ensure_server() -> Result<ServerSession> {
    let home = polaris_home();
    std::fs::create_dir_all(&home)?;
    let path = home.join("server.json");

    if let Some(handoff) = take_update_handoff(&home)? {
        let exe = resolve_handoff_binary(&handoff)?;
        let primary = spawn_server_with(&exe, &home, &handoff.bind, true)
            .and_then(|child| await_startup(child, &path));
        let (server, managed_server) = match primary {
            Ok(result) => result,
            Err(error) => {
                tracing::warn!(
                    %error,
                    bind = %handoff.bind,
                    "handoff bind failed; falling back to ephemeral local port"
                );
                await_startup(spawn_server_with(&exe, &home, "127.0.0.1:0", true)?, &path)?
            }
        };
        return Ok(ServerSession {
            home,
            server,
            managed_server,
            restore_visible: handoff.restore_visible,
        });
    }

    if let Ok(server) = read_server_json(&path) {
        if server_reachable(&server).unwrap_or(false) {
            return Ok(ServerSession {
                home,
                server,
                managed_server: None,
                restore_visible: true,
            });
        }
    }
    let exe = locate_server_binary()?;
    let (server, managed_server) =
        await_startup(spawn_server_with(&exe, &home, "127.0.0.1:0", false)?, &path)?;
    Ok(ServerSession {
        home,
        server,
        managed_server,
        restore_visible: true,
    })
}

fn take_update_handoff(home: &Path) -> Result<Option<UpdateHandoff>> {
    let path = home.join("update-handoff.json");
    if !path.exists() {
        return Ok(None);
    }
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(_) => return Ok(None),
    };
    let _ = std::fs::remove_file(&path);
    let Ok(handoff) = serde_json::from_str::<UpdateHandoff>(&raw) else {
        tracing::warn!("ignoring unreadable update-handoff.json");
        return Ok(None);
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if now.saturating_sub(handoff.created_at_unix) > HANDOFF_MAX_AGE_SECS {
        tracing::warn!(
            age_secs = now.saturating_sub(handoff.created_at_unix),
            "ignoring stale update-handoff.json"
        );
        return Ok(None);
    }
    Ok(Some(handoff))
}

fn resolve_handoff_binary(handoff: &UpdateHandoff) -> Result<PathBuf> {
    if handoff.server_binary.is_file() {
        return Ok(handoff.server_binary.clone());
    }
    locate_server_binary()
}

pub(super) fn stop_managed_server(home: &Path, managed: &ManagedServer) {
    let _ = stop_managed_server_with(home, managed, terminate_pid, pid_alive);
}

fn stop_managed_server_with<F, P>(
    home: &Path,
    managed: &ManagedServer,
    terminate: F,
    is_alive: P,
) -> bool
where
    F: FnOnce(u32) -> Result<()>,
    P: Fn(u32) -> bool,
{
    if managed.has_exited() {
        return false;
    }
    let path = home.join("server.json");
    let Ok(server) = read_server_json(&path) else {
        return false;
    };
    if server.pid != managed.pid || server.server_id != managed.server_id {
        tracing::info!(
            expected_pid = managed.pid,
            actual_pid = server.pid,
            expected_server_id = %managed.server_id,
            actual_server_id = %server.server_id,
            "skipping managed server shutdown because server.json belongs to a different instance"
        );
        return false;
    }
    if !is_alive(managed.pid) {
        return false;
    }
    if !server_reachable(&server).unwrap_or(false) {
        tracing::warn!(
            pid = managed.pid,
            server_id = %managed.server_id,
            "skipping managed server shutdown because /info identity probe did not match"
        );
        return false;
    }
    if let Err(error) = terminate(managed.pid) {
        tracing::warn!(pid = managed.pid, %error, "failed to stop managed polaris-server on quit");
        return false;
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if managed.has_exited() || !is_alive(managed.pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

fn await_startup(child: Child, path: &Path) -> Result<(ServerJson, Option<ManagedServer>)> {
    await_startup_with_timeout(child, path, STARTUP_TIMEOUT)
}

fn await_startup_with_timeout(
    mut child: Child,
    path: &Path,
    timeout: Duration,
) -> Result<(ServerJson, Option<ManagedServer>)> {
    let pipe = child.stdout.take().context("missing server readiness pipe")?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("polaris-startup-read".into())
        .spawn(move || {
            let mut reader = BufReader::new(pipe.take(STARTUP_LINE_MAX_BYTES as u64));
            let mut line = String::new();
            let res = reader.read_line(&mut line).map(|n| (n, line));
            let _ = tx.send(res);
        })
        .context("spawning startup readiness reader")?;

    let (read_bytes, line) = match rx.recv_timeout(timeout) {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "timed out after {}s waiting for polaris-server startup readiness, see logs/server.log",
                timeout.as_secs()
            );
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("polaris-server startup reader disconnected unexpectedly");
        }
    };

    if read_bytes == 0 {
        let status = child.wait()?;
        anyhow::bail!("polaris-server exited before startup ({status}), see logs/server.log");
    }

    let server = match read_server_json(path) {
        Ok(server) => server,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    // Do not include the credential-bearing line in errors or logs.
    if line.trim_end()
        != format!(
            "POLARIS_ENDPOINT host={} port={} token={}",
            server.host, server.port, server.token
        )
    {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("server readiness signal did not match server.json");
    }
    let launched_owner = child.id() == server.pid;
    if !launched_owner {
        // Another launcher got the lock first. Our short-lived child only
        // relayed its endpoint, so reap it and verify that server's identity.
        ensure!(
            child.wait()?.success() && server_reachable(&server)?,
            "existing polaris-server did not answer its identity probe"
        );
        return Ok((server, None));
    }
    let managed = ManagedServer::from_child(child, server.pid, server.server_id.clone());
    Ok((server, Some(managed)))
}

fn server_reachable(server: &ServerJson) -> Result<bool> {
    let addr = server.address();
    let timeout = Duration::from_millis(server.desktop_probe_ms.into());
    let deadline = Instant::now() + timeout;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    let write_remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .context("timed out before writing /info probe")?;
    stream.set_write_timeout(Some(write_remaining))?;
    write!(stream, "GET /info HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")?;

    // TCP can split even a tiny /info body across reads. Keep one total
    // deadline and a bounded response size cap so a slow or abusive listener
    // cannot restart the timeout or exhaust memory.
    let mut response = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .context("timed out reading /info response")?;
        stream.set_read_timeout(Some(remaining))?;
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        ensure!(
            response.len() + n <= MAX_INFO_RESPONSE_BYTES,
            "server /info response exceeded {MAX_INFO_RESPONSE_BYTES} byte limit"
        );
        response.extend_from_slice(&chunk[..n]);
    }
    let Some((head, body)) = std::str::from_utf8(&response)?.split_once("\r\n\r\n") else {
        return Ok(false);
    };
    if !head.starts_with("HTTP/1.1 200 ") {
        return Ok(false);
    }
    let info: serde_json::Value = serde_json::from_str(body)?;
    Ok(info["server_id"] == server.server_id && info["protocol"].is_string())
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

fn spawn_server_with(exe: &Path, home: &Path, bind: &str, wait_for_lock: bool) -> Result<Child> {
    let logs = home.join("logs");
    let log = std::fs::create_dir_all(&logs)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(logs.join("server.log"))
        })
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--bind")
        .arg(bind)
        .arg("--data-dir")
        .arg(home)
        .arg("--print-endpoint")
        .stdout(Stdio::piped())
        .stderr(log)
        .stdin(Stdio::null());
    if wait_for_lock {
        cmd.arg("--wait-for-server-lock");
    }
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
        .with_context(|| format!("spawning {}", exe.display()))
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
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
    ensure!(status.success(), "kill -TERM exited with {status}");
    Ok(())
}

#[cfg(not(unix))]
fn terminate_pid(pid: u32) -> Result<()> {
    let status = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T"])
        .status()?;
    ensure!(status.success(), "taskkill exited with {status}");
    Ok(())
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn run_command_stdout_with_timeout(
    cmd: &mut std::process::Command,
    timeout: Duration,
) -> Option<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("polaris-shell-stdout".into())
        .spawn(move || {
            let mut buf = Vec::new();
            let res = stdout
                .take(MAX_SHELL_STDOUT_BYTES as u64)
                .read_to_end(&mut buf)
                .map(|_| buf);
            let _ = tx.send(res);
        })
        .ok()?;

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(50));
    rx.recv_timeout(remaining).ok()?.ok()
}

// LaunchServices does not inherit tool paths from the user's login shell.
#[cfg(target_os = "macos")]
fn login_shell_path() -> Option<String> {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
    let mut cmd = std::process::Command::new(shell);
    cmd.args(["-lc", "exec /usr/bin/printenv PATH"]);
    let stdout = run_command_stdout_with_timeout(&mut cmd, LOGIN_SHELL_PATH_TIMEOUT)?;
    String::from_utf8(stdout)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn endpoint(listener: &TcpListener) -> ServerJson {
        let addr = listener.local_addr().unwrap();
        ServerJson {
            host: addr.ip(),
            port: addr.port(),
            pid: std::process::id(),
            token: "private".into(),
            server_id: "expected".into(),
            desktop_probe_ms: 2000,
        }
    }

    #[test]
    fn probe_reads_the_complete_response_and_matches_server_identity() {
        for id in ["expected", "other"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let server = endpoint(&listener);
            let response = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = BufReader::new(&stream);
                let mut line = String::new();
                while request.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                    assert!(!line.contains("private"));
                    line.clear();
                }
                let body = serde_json::json!({"server_id": id, "protocol": "test"}).to_string();
                write!(stream, "HTTP/1.1 200 OK\r\nX-Padding: {}\r\nContent-Length: {}\r\n\r\n",
                    "x".repeat(2048), body.len()).unwrap();
                stream.write_all(body.as_bytes()).unwrap();
            });
            assert_eq!(server_reachable(&server).unwrap(), id == "expected");
            response.join().unwrap();
        }
    }

    #[test]
    fn probe_times_out_on_a_listener_that_never_replies() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut server = endpoint(&listener);
        server.desktop_probe_ms = 25;
        assert!(server_reachable(&server).is_err());
    }

    #[test]
    fn endpoint_eof_reports_child_failure_instead_of_waiting_for_a_file() {
        #[cfg(windows)]
        let mut command = {
            let mut cmd = std::process::Command::new("cmd");
            cmd.args(["/C", "exit", "7"]);
            cmd
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", "exit 7"]);
            cmd
        };
        let child = command.stdout(Stdio::piped()).spawn().unwrap();
        let Err(error) = await_startup(child, Path::new("missing.json")) else {
            panic!("child failed without an endpoint")
        };
        assert!(error.to_string().contains("exited before startup"));
    }

    #[test]
    fn take_update_handoff_consumes_fresh_and_ignores_stale() {
        let dir = tempfile::tempdir().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let handoff_path = dir.path().join("update-handoff.json");

        let fresh = UpdateHandoff {
            bind: "127.0.0.1:51234".into(),
            server_binary: PathBuf::from("/Applications/Polaris.app/Contents/MacOS/polaris-server"),
            previous_server_pid: 100,
            previous_ui_pid: 99,
            restore_visible: false,
            created_at_unix: now,
        };
        std::fs::write(&handoff_path, serde_json::to_string(&fresh).unwrap()).unwrap();
        let got = take_update_handoff(dir.path()).unwrap().unwrap();
        assert_eq!(got.bind, "127.0.0.1:51234");
        assert!(!got.restore_visible);
        assert!(!handoff_path.exists());
        assert!(take_update_handoff(dir.path()).unwrap().is_none());

        let stale = UpdateHandoff {
            created_at_unix: now - HANDOFF_MAX_AGE_SECS - 10,
            ..fresh
        };
        std::fs::write(&handoff_path, serde_json::to_string(&stale).unwrap()).unwrap();
        assert!(take_update_handoff(dir.path()).unwrap().is_none());
        assert!(!handoff_path.exists());
    }

    #[test]
    fn probe_rejects_oversized_info_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = endpoint(&listener);
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = BufReader::new(&stream);
            let mut line = String::new();
            while request.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let huge = "x".repeat(MAX_INFO_RESPONSE_BYTES + 1024);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                huge.len(),
                huge
            );
            let _ = stream.flush();
        });
        let err = server_reachable(&server).expect_err("oversized /info must fail");
        assert!(
            err.to_string().contains("exceeded"),
            "unexpected error: {err:#}"
        );
        let _ = handle.join();
    }

    #[test]
    fn await_startup_times_out_and_reaps_hanging_child() {
        #[cfg(windows)]
        let mut command = {
            let mut cmd = std::process::Command::new("cmd");
            cmd.args(["/C", "ping -n 10 127.0.0.1 >nul"]);
            cmd
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", "sleep 10"]);
            cmd
        };
        let child = command.stdout(Stdio::piped()).spawn().unwrap();
        let started = Instant::now();
        let Err(error) =
            await_startup_with_timeout(child, Path::new("missing.json"), Duration::from_millis(120))
        else {
            panic!("hanging child must time out");
        };
        assert!(error.to_string().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn stop_managed_server_checks_pid_server_id_and_info_probe() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_json_path = dir.path().join("server.json");

        let write_info = |pid: u32, server_id: &str| {
            let payload = serde_json::json!({
                "host": "127.0.0.1",
                "port": port,
                "token": "tok",
                "pid": pid,
                "server_id": server_id,
                "desktop_probe_ms": 500
            });
            std::fs::write(&server_json_path, payload.to_string()).unwrap();
        };

        // 1. Mismatched server_id in server.json must NOT terminate.
        write_info(4242, "other-server");
        let managed = ManagedServer {
            pid: 4242,
            server_id: "owned-server".into(),
            exited: Arc::new(AtomicBool::new(false)),
        };
        let mut killed = Vec::new();
        assert!(!stop_managed_server_with(
            dir.path(),
            &managed,
            |pid| {
                killed.push(pid);
                Ok(())
            },
            |_| true,
        ));
        assert!(killed.is_empty());

        // 2. Matching server.json but /info returns wrong server_id must NOT terminate.
        write_info(4242, "owned-server");
        let srv_wrong = {
            let l = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (mut stream, _) = l.accept().unwrap();
                let mut request = BufReader::new(&stream);
                let mut line = String::new();
                while request.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                    line.clear();
                }
                let body = serde_json::json!({"server_id": "reused-pid-other", "protocol": "v1"})
                    .to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
                stream.flush().unwrap();
            })
        };
        assert!(!stop_managed_server_with(
            dir.path(),
            &managed,
            |pid| {
                killed.push(pid);
                Ok(())
            },
            |_| true,
        ));
        srv_wrong.join().unwrap();
        assert!(killed.is_empty());

        // 3. Matching server.json + matching /info terminates the exact managed PID.
        let srv_match = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = BufReader::new(&stream);
            let mut line = String::new();
            while request.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let body =
                serde_json::json!({"server_id": "owned-server", "protocol": "v1"}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
            stream.flush().unwrap();
        });
        let exited_clone = managed.exited.clone();
        assert!(stop_managed_server_with(
            dir.path(),
            &managed,
            |pid| {
                killed.push(pid);
                exited_clone.store(true, Ordering::Release);
                Ok(())
            },
            |_| true,
        ));
        srv_match.join().unwrap();
        assert_eq!(killed, vec![4242]);

        // 4. Already-exited managed child must NOT terminate even if PID appears alive.
        assert!(!stop_managed_server_with(
            dir.path(),
            &managed,
            |pid| {
                killed.push(pid);
                Ok(())
            },
            |_| true,
        ));
        assert_eq!(killed, vec![4242]);
    }

    #[test]
    fn login_shell_command_timeout_kills_hanging_shell() {
        #[cfg(not(windows))]
        {
            let mut fast = std::process::Command::new("sh");
            fast.args(["-c", "printf '/usr/bin:/bin\\n'"]);
            let out = run_command_stdout_with_timeout(&mut fast, Duration::from_secs(2))
                .expect("fast command should succeed");
            assert_eq!(String::from_utf8(out).unwrap().trim(), "/usr/bin:/bin");

            let mut slow = std::process::Command::new("sh");
            slow.args(["-c", "sleep 10"]);
            let started = Instant::now();
            assert!(run_command_stdout_with_timeout(&mut slow, Duration::from_millis(120)).is_none());
            assert!(started.elapsed() < Duration::from_secs(3));
        }
    }
}
