//! The server owns initialization and the singleton lock. A launched child
//! advertises readiness on stdout, and all diagnostics go to the server log.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};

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

pub(super) fn ensure_server() -> Result<ServerJson> {
    let home = polaris_home();
    std::fs::create_dir_all(&home)?;
    let path = home.join("server.json");
    if let Ok(server) = read_server_json(&path) {
        if server_reachable(&server).unwrap_or(false) {
            return Ok(server);
        }
    }
    await_startup(spawn_server(&home)?, &path)
}

fn await_startup(mut child: Child, path: &Path) -> Result<ServerJson> {
    let pipe = child.stdout.take().context("missing server readiness pipe")?;
    let mut line = String::new();
    if BufReader::new(pipe).read_line(&mut line)? == 0 {
        let status = child.wait()?;
        anyhow::bail!("polaris-server exited before startup ({status}), see logs/server.log");
    }
    let server = read_server_json(path)?;
    // Do not include the credential-bearing line in errors or logs.
    ensure!(
        line.trim_end() == format!(
            "POLARIS_ENDPOINT host={} port={} token={}",
            server.host, server.port, server.token
        ),
        "server readiness signal did not match server.json"
    );
    if child.id() != server.pid {
        // Another launcher got the lock first. Our short-lived child only
        // relayed its endpoint, so reap it and verify that server's identity.
        ensure!(
            child.wait()?.success() && server_reachable(&server)?,
            "existing polaris-server did not answer its identity probe"
        );
    }
    Ok(server)
}

fn server_reachable(server: &ServerJson) -> Result<bool> {
    let addr = server.address();
    let timeout = Duration::from_millis(server.desktop_probe_ms.into());
    let deadline = Instant::now() + timeout;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
    write!(stream, "GET /info HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")?;

    // TCP can split even a tiny /info body across reads. Keep one total
    // deadline so a slow or stale listener cannot restart the timeout.
    let mut response = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        stream.set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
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

fn spawn_server(home: &Path) -> Result<Child> {
    let exe = locate_server_binary()?;
    let logs = home.join("logs");
    let log = std::fs::create_dir_all(&logs)
        .and_then(|()| std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(logs.join("server.log")))
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--data-dir")
        .arg(home)
        .arg("--print-endpoint")
        .stdout(Stdio::piped())
        .stderr(log)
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
        .with_context(|| format!("spawning {}", exe.display()))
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
}
