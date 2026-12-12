use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const LIVE_TAIL_BYTES: usize = 16 * 1024;
const LIVE_THROTTLE: Duration = Duration::from_millis(80);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(600);

pub(crate) type ProgressCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;

struct LiveOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    last_emit: Option<Instant>,
    callback: ProgressCallback,
}

impl LiveOutput {
    fn push(&mut self, is_stderr: bool, chunk: &[u8]) {
        let buf = if is_stderr { &mut self.stderr } else { &mut self.stdout };
        if chunk.len() >= LIVE_TAIL_BYTES {
            buf.clear();
            buf.extend_from_slice(&chunk[chunk.len() - LIVE_TAIL_BYTES..]);
        } else {
            let overflow = buf.len().saturating_add(chunk.len()).saturating_sub(LIVE_TAIL_BYTES);
            if overflow > 0 {
                buf.drain(..overflow);
            }
            buf.extend_from_slice(chunk);
        }
        if self.last_emit.is_some_and(|t| t.elapsed() < LIVE_THROTTLE) {
            return;
        }
        self.last_emit = Some(Instant::now());
        let out = String::from_utf8_lossy(&self.stdout);
        let err = String::from_utf8_lossy(&self.stderr);
        (self.callback)(&out, &err);
    }
}

pub(crate) struct ExecOutput {
    pub(crate) exit_code: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) truncated: bool,
}

#[cfg(unix)]
struct ProcessGroupGuard {
    pgid: Option<u32>,
}

#[cfg(unix)]
impl ProcessGroupGuard {
    fn disarm(&mut self) {
        self.pgid = None;
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &format!("-{pgid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[cfg(test)]
pub(crate) async fn run(workspace: &Path, command: &str) -> io::Result<ExecOutput> {
    run_with_timeout(workspace, command, COMMAND_TIMEOUT, None).await
}

pub(crate) async fn run_with_progress(
    workspace: &Path,
    command: &str,
    on_progress: Option<ProgressCallback>,
) -> io::Result<ExecOutput> {
    run_with_timeout(workspace, command, COMMAND_TIMEOUT, on_progress).await
}

async fn run_with_timeout(
    workspace: &Path,
    command: &str,
    timeout: Duration,
    on_progress: Option<ProgressCallback>,
) -> io::Result<ExecOutput> {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command).process_group(0);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        // cmd.exe parses the command string itself, not the conventional
        // Windows argv escaping used by Command::arg. /S strips the outer
        // quotes and preserves the command's embedded quotes and operators.
        c.args(["/D", "/S", "/C"])
            .raw_arg(format!("\"{command}\""));
        c
    };

    let mut child = cmd
        .kill_on_drop(true)
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    #[cfg(unix)]
    let mut pg_guard = ProcessGroupGuard { pgid: child.id() };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let live = on_progress.map(|callback| {
        Arc::new(Mutex::new(LiveOutput {
            stdout: Vec::new(),
            stderr: Vec::new(),
            last_emit: None,
            callback,
        }))
    });

    let exec = async {
        let stdout_live = live.clone();
        let stdout_task = tokio::spawn(async move {
            match stdout_pipe {
                Some(pipe) => read_bounded(pipe, MAX_OUTPUT_BYTES, stdout_live, false).await,
                None => Ok((String::new(), false)),
            }
        });
        let stderr_live = live;
        let stderr_task = tokio::spawn(async move {
            match stderr_pipe {
                Some(pipe) => read_bounded(pipe, MAX_OUTPUT_BYTES, stderr_live, true).await,
                None => Ok((String::new(), false)),
            }
        });

        let status = child.wait().await?;
        let (stdout, stdout_truncated) = stdout_task.await.map_err(io::Error::other)??;
        let (stderr, stderr_truncated) = stderr_task.await.map_err(io::Error::other)??;
        Ok::<_, io::Error>(ExecOutput {
            exit_code: status.code().unwrap_or(-1),
            stdout,
            stderr,
            truncated: stdout_truncated || stderr_truncated,
        })
    };

    match tokio::time::timeout(timeout, exec).await {
        Ok(result) => {
            #[cfg(unix)]
            pg_guard.disarm();
            result
        }
        Err(_) => {
            let _ = child.kill().await;
            #[cfg(unix)]
            drop(pg_guard);
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("command timed out after {}s", timeout.as_secs()),
            ))
        }
    }
}

async fn read_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
    live: Option<Arc<Mutex<LiveOutput>>>,
    is_stderr: bool,
) -> io::Result<(String, bool)> {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        if let Some(live) = &live {
            if let Ok(mut state) = live.lock() {
                state.push(is_stderr, &buf[..n]);
            }
        }
        let remaining = limit.saturating_sub(kept.len());
        if remaining > 0 {
            let take = n.min(remaining);
            kept.extend_from_slice(&buf[..take]);
            if take < n {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }
    let mut text = String::from_utf8_lossy(&kept).into_owned();
    if truncated {
        text.push_str("\n... (output truncated)");
    }
    Ok((text, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shell_preserves_quoted_arguments_and_operators() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("out file.txt");
        let expected = "edited after failure";
        std::fs::write(dir.path().join("expected file.txt"), expected).unwrap();
        // Compare the complete bytes, not lines: a file need not end in CRLF.
        let check = if cfg!(windows) {
            r#"fc /b "out file.txt" "expected file.txt" >nul && echo matched>marker.txt"#
        } else {
            r#"cmp -s 'out file.txt' 'expected file.txt' && printf matched >marker.txt"#
        };
        let marker = dir.path().join("marker.txt");
        for content in [expected, "edited after failure\n", "different contents", "Edited after failure"] {
            std::fs::write(&file, content).unwrap();
            let output = run(dir.path(), check).await.unwrap();
            assert_eq!(output.exit_code == 0, content == expected, "{content:?}: {}\n{}", output.stdout, output.stderr);
            if content == expected {
                assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "matched");
                std::fs::remove_file(&marker).unwrap();
            } else {
                assert!(!marker.exists());
            }
        }
    }

    #[tokio::test]
    async fn timeout_terminates_stalled_command() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = if cfg!(windows) {
            "ping -n 10 127.0.0.1"
        } else {
            "sleep 10"
        };
        let err = run_with_timeout(dir.path(), cmd, Duration::from_millis(150), None)
            .await
            .err()
            .expect("should time out");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}
