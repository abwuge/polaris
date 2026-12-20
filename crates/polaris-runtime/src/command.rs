use polaris_core::{CommandTimeout, RuntimeTuning};
use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub(crate) type ProgressCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;

// The host interrupted this operation. A program exiting with code 124
// remains an ordinary failed command, and signal termination remains -1.
pub(crate) const HOST_TIMEOUT_EXIT_CODE: i32 = -2;

#[derive(Default)]
struct CapturedStream {
    prefix: Vec<u8>,
    tail: VecDeque<u8>,
    truncated: bool,
}

impl CapturedStream {
    fn push(&mut self, chunk: &[u8], limit: usize, tail_bytes: usize) {
        let take = chunk.len().min(limit.saturating_sub(self.prefix.len()));
        self.prefix.extend_from_slice(&chunk[..take]);
        self.truncated |= take < chunk.len();
        if chunk.len() >= tail_bytes {
            self.tail.clear();
            self.tail.extend(&chunk[chunk.len() - tail_bytes..]);
        } else {
            let overflow = (self.tail.len() + chunk.len()).saturating_sub(tail_bytes);
            self.tail.drain(..overflow);
            self.tail.extend(chunk);
        }
    }

    fn finish(mut self, timed_out: bool) -> String {
        if self.truncated {
            // Preserve the last progress before a stall within the same data
            // limit. Completed commands keep their usual bounded prefix.
            let tail_len = if timed_out {
                self.tail.len().min(self.prefix.len() / 2)
            } else {
                0
            };
            self.prefix.truncate(self.prefix.len() - tail_len);
            self.prefix.extend_from_slice(b"\n... (output truncated)");
            if tail_len > 0 {
                self.prefix.push(b'\n');
                self.prefix.extend(self.tail.range(self.tail.len() - tail_len..));
            }
        }
        String::from_utf8(self.prefix)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
    }
}

pub(crate) struct ExecOutput {
    pub(crate) exit_code: i32,
    pub(crate) timeout: Option<CommandTimeout>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) truncated: bool,
}

impl ExecOutput {
    /// Keep the host diagnostic separate from the program's stderr for the UI.
    pub(crate) fn timeout_notice(&self) -> String {
        let Some(timeout) = self.timeout else { return String::new() };
        let phase = timeout.shell_exit.map(|code| format!(" waiting for output pipes (shell exit={code})"))
            .unwrap_or_default();
        format!(
            "[Polaris] command timed out after {}s{phase}. Output may be incomplete. Check for side effects before retrying.\n",
            timeout.seconds,
        )
    }
}

struct ProcessGroupGuard {
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            #[cfg(unix)]
            {
                // Cancellation must not depend on starting another program
                // or waiting on it from inside a Tokio worker.
                use rustix::process::{kill_process_group, Pid, Signal};
                if let Some(group) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
                    let _ = kill_process_group(group, Signal::KILL);
                }
            }
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("taskkill")
                    .args(["/T", "/F", "/PID", &pid.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
}

#[cfg(test)]
pub(crate) async fn run(workspace: &Path, command: &str) -> io::Result<ExecOutput> {
    run_with_progress(workspace, command, &RuntimeTuning::default(), None).await
}

pub(crate) async fn run_with_progress(
    workspace: &Path,
    command: &str,
    tuning: &RuntimeTuning,
    on_progress: Option<ProgressCallback>,
) -> io::Result<ExecOutput> {
    let timeout = Duration::from_secs(tuning.command_timeout_secs.into());
    let max_bytes = tuning.command_output_kib as usize * 1024;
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

    let mut pg_guard = ProcessGroupGuard { pid: child.id() };
    let mut stdout_pipe = child.stdout.take().expect("stdout is piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr is piped");
    let mut stdout = CapturedStream::default();
    let mut stderr = CapturedStream::default();
    let mut out_chunk = vec![0u8; 8192];
    let mut err_chunk = vec![0u8; 8192];
    let tail_bytes = tuning.command_preview_kib as usize * 1024;
    let interval = Duration::from_millis(tuning.command_interval_ms.into());
    let mut last_emit: Option<Instant> = None;
    let mut status = None;
    let mut out_done = false;
    let mut err_done = false;
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    // Keep the pipe readers in this future. A timeout preserves bytes already
    // read, and cancellation cannot leave a detached reader publishing progress.
    let (exit_code, timeout) = loop {
        if let Some(code) = status {
            if out_done && err_done {
                pg_guard.disarm();
                break (code, None);
            }
        }
        tokio::select! {
            _ = &mut deadline => {
                drop(pg_guard);
                if status.is_none() {
                    let _ = child.kill().await;
                }
                break (HOST_TIMEOUT_EXIT_CODE, Some(CommandTimeout {
                    seconds: tuning.command_timeout_secs,
                    shell_exit: status,
                }));
            }
            result = child.wait(), if status.is_none() => {
                status = Some(result?.code().unwrap_or(-1));
                // taskkill targets a live process ID. Never reuse an exited
                // shell's ID while a descendant still holds a pipe open.
                #[cfg(windows)]
                pg_guard.disarm();
                continue;
            }
            result = stdout_pipe.read(&mut out_chunk), if !out_done => {
                let n = result?;
                out_done = n == 0;
                if out_done { continue; }
                stdout.push(&out_chunk[..n], max_bytes, tail_bytes);
            }
            result = stderr_pipe.read(&mut err_chunk), if !err_done => {
                let n = result?;
                err_done = n == 0;
                if err_done { continue; }
                stderr.push(&err_chunk[..n], max_bytes, tail_bytes);
            }
        }
        if let Some(callback) = &on_progress {
            if last_emit.is_none_or(|last| last.elapsed() >= interval) {
                last_emit = Some(Instant::now());
                let out = String::from_utf8_lossy(stdout.tail.make_contiguous());
                let err = String::from_utf8_lossy(stderr.tail.make_contiguous());
                callback(&out, &err);
            }
        }
    };

    let timed_out = timeout.is_some();
    let truncated = timed_out || stdout.truncated || stderr.truncated;
    Ok(ExecOutput {
        exit_code,
        timeout,
        stdout: stdout.finish(timed_out),
        stderr: stderr.finish(timed_out),
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    mod deadlines;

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
    async fn configured_stream_limits_keep_live_tail_and_bounded_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let data = format!("{}end", "a".repeat(4093));
        std::fs::write(dir.path().join("out"), &data).unwrap();
        let command = if cfg!(windows) { "type out" } else { "cat out" };
        let tuning = RuntimeTuning {
            command_output_kib: 2, command_preview_kib: 1, ..RuntimeTuning::default()
        };
        let preview = Arc::new(Mutex::new(String::new()));
        let live = preview.clone();
        let callback: ProgressCallback = Arc::new(move |out, _| {
            *live.lock().unwrap() = out.to_owned();
        });
        let output = run_with_progress(dir.path(), command, &tuning, Some(callback)).await.unwrap();
        assert!(output.truncated);
        assert_eq!(output.stdout, format!("{}\n... (output truncated)", &data[..2048]));
        let preview = preview.lock().unwrap();
        assert!(!preview.is_empty() && preview.len() <= 1024);
    }

    #[tokio::test]
    async fn timeout_terminates_stalled_command() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = if cfg!(windows) {
            "echo before & echo warning 1>&2 & ping -n 4 127.0.0.1 >nul"
        } else {
            "printf before; printf warning >&2; sleep 3"
        };
        let tuning = RuntimeTuning { command_timeout_secs: 1, ..RuntimeTuning::default() };
        let output = run_with_progress(dir.path(), cmd, &tuning, None).await.unwrap();
        assert_eq!(output.exit_code, HOST_TIMEOUT_EXIT_CODE);
        assert_eq!(output.stdout.trim(), "before");
        assert_eq!(output.timeout, Some(CommandTimeout { seconds: 1, shell_exit: None }));
        assert_eq!(output.stderr.trim(), "warning");
        assert!(output.truncated);
    }
}
